//! 单条迁移的事务、advisory lock 与历史写入。

// [INPUT]: 依赖事务 API、迁移定义、历史行和门面的锁键。
// [OUTPUT]: 执行或跳过单条迁移，返回本次事务是否新应用该版本。
// [POS]: 持有事务级 advisory lock，锁内重读版本并写入 DDL 与历史记录。
// [PROTOCOL]: 变更时更新此头部，然后检查 CLAUDE.md

use crate::error::{map_tokio_error, PostgresError, PostgresResult};
use crate::pool::PostgresPool;
use crate::tx::PgTransaction;

use super::{
    AppliedMigration, Migration, MIGRATION_LOCK_KEY1, MIGRATION_LOCK_KEY2, SCHEMA_MIGRATIONS_TABLE,
};

/// 事务级 advisory lock SQL（commit/rollback 自动释放）。
const ADVISORY_XACT_LOCK_SQL: &str = "SELECT pg_advisory_xact_lock($1, $2)";

/// `PostgreSQL` 无法在事务块内执行的 DDL/DML 模式（保守拒绝，不假装原子）。
const NON_TRANSACTIONAL_DDL: &[(&str, &str)] = &[
    ("CREATE INDEX CONCURRENTLY", "CREATE INDEX CONCURRENTLY"),
    ("DROP INDEX CONCURRENTLY", "DROP INDEX CONCURRENTLY"),
    ("REINDEX CONCURRENTLY", "REINDEX CONCURRENTLY"),
    (
        "REFRESH MATERIALIZED VIEW CONCURRENTLY",
        "REFRESH MATERIALIZED VIEW CONCURRENTLY",
    ),
    ("CREATE DATABASE", "CREATE DATABASE"),
    ("VACUUM", "VACUUM"),
    ("CLUSTER ", "CLUSTER"),
];

/// 锁内对「是否已应用」的决策（纯逻辑，便于单元测试）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LockedApplyAction {
    /// 尚未落库，应执行 DDL 与历史写入。
    Apply,
    /// 已落库且 checksum 一致，跳过（并发 runner 已完成）。
    Skip,
}

/// 依据锁内重读结果决定 apply / skip；checksum 不一致 fail-closed。
fn decide_locked_apply(
    migration: &Migration,
    existing: Option<&AppliedMigration>,
) -> PostgresResult<LockedApplyAction> {
    match existing {
        None => Ok(LockedApplyAction::Apply),
        Some(row) => {
            let expected = migration.checksum();
            if row.checksum == expected {
                Ok(LockedApplyAction::Skip)
            } else {
                Err(PostgresError::Conflict(format!(
                    "phase=checksum_mismatch migration v{} ({}) checksum 不一致: expected={} actual={}",
                    migration.version, migration.name, expected, row.checksum
                )))
            }
        }
    }
}

fn non_transactional_ddl_reason(sql: &str) -> Option<&'static str> {
    let upper = sql.to_ascii_uppercase();
    NON_TRANSACTIONAL_DDL
        .iter()
        .find(|(needle, _)| upper.contains(needle))
        .map(|(_, label)| *label)
}

/// 单条 pending：事务内 `pg_advisory_xact_lock` → 重读版本 → DDL + 历史 → commit。
pub(super) async fn apply_one_migration(
    pool: &PostgresPool,
    migration: &Migration,
) -> PostgresResult<bool> {
    let conn = pool.acquire().await.map_err(|error| {
        error.context_message(&format!(
            "phase=apply_acquire version={} name={}",
            migration.version, migration.name
        ))
    })?;
    let mut tx = conn.begin().await.map_err(|error| {
        error.context_message(&format!(
            "phase=apply_begin version={} name={}",
            migration.version, migration.name
        ))
    })?;
    match apply_one_under_xact_lock(&mut tx, migration).await {
        Ok(newly_applied) => {
            tx.commit().await.map_err(|error| {
                error.context_message(&format!(
                    "phase=apply_commit version={} name={}",
                    migration.version, migration.name
                ))
            })?;
            Ok(newly_applied)
        }
        Err(apply_error) => match tx.rollback().await {
            Ok(()) => Err(apply_error),
            Err(rollback_error) => Err(apply_error.context_message(&format!(
                "phase=apply_rollback version={} name={} ROLLBACK 也失败: {rollback_error}",
                migration.version, migration.name
            ))),
        },
    }
}

async fn apply_one_under_xact_lock(
    tx: &mut PgTransaction,
    migration: &Migration,
) -> PostgresResult<bool> {
    tx.execute(
        ADVISORY_XACT_LOCK_SQL,
        &[&MIGRATION_LOCK_KEY1, &MIGRATION_LOCK_KEY2],
    )
    .await
    .map_err(|error| {
        error.context_message(&format!(
            "phase=apply_advisory_lock version={} name={}",
            migration.version, migration.name
        ))
    })?;

    let existing = load_applied_version(tx, migration.version)
        .await
        .map_err(|error| {
            error.context_message(&format!(
                "phase=apply_check_version version={} name={}",
                migration.version, migration.name
            ))
        })?;
    match decide_locked_apply(migration, existing.as_ref())? {
        LockedApplyAction::Skip => Ok(false),
        LockedApplyAction::Apply => {
            apply_migration_in_tx(tx, migration).await?;
            Ok(true)
        }
    }
}

async fn load_applied_version(
    tx: &mut PgTransaction,
    version: i64,
) -> PostgresResult<Option<AppliedMigration>> {
    let sql =
        format!("SELECT version, name, checksum FROM {SCHEMA_MIGRATIONS_TABLE} WHERE version = $1");
    match tx.query_opt(&sql, &[&version]).await? {
        None => Ok(None),
        Some(row) => {
            let version: i64 = row.try_get(0).map_err(map_tokio_error)?;
            let name: String = row.try_get(1).map_err(map_tokio_error)?;
            let checksum: String = row.try_get(2).map_err(map_tokio_error)?;
            Ok(Some(AppliedMigration {
                version,
                name,
                checksum,
            }))
        }
    }
}

/// 在已 `BEGIN` 的事务内执行单条迁移的 DDL 与历史写入。
///
/// DDL 走 `batch_execute`（simple query，支持多语句）；历史写入仍用参数化 `execute`。
async fn apply_migration_in_tx(
    tx: &mut PgTransaction,
    migration: &Migration,
) -> PostgresResult<()> {
    if let Some(reason) = non_transactional_ddl_reason(&migration.sql) {
        return Err(PostgresError::Unsupported(format!(
            "phase=apply_ddl migration v{} ({}) 含不可事务化 DDL（{reason}）；请拆分或由运维显式执行",
            migration.version, migration.name
        )));
    }

    if let Err(ddl_error) = tx.batch_execute(&migration.sql).await {
        return Err(ddl_error.context_message(&format!(
            "phase=apply_ddl version={} name={}",
            migration.version, migration.name
        )));
    }

    let checksum = migration.checksum();
    let insert = format!(
        "INSERT INTO {SCHEMA_MIGRATIONS_TABLE} (version, name, checksum) VALUES ($1, $2, $3)"
    );
    tx.execute(&insert, &[&migration.version, &migration.name, &checksum])
        .await
        .map_err(|error| {
            error.context_message(&format!(
                "phase=apply_record_history version={} name={} table={SCHEMA_MIGRATIONS_TABLE}",
                migration.version, migration.name
            ))
        })?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        decide_locked_apply, non_transactional_ddl_reason, AppliedMigration, LockedApplyAction,
        Migration, PostgresError, ADVISORY_XACT_LOCK_SQL, MIGRATION_LOCK_KEY1, MIGRATION_LOCK_KEY2,
        SCHEMA_MIGRATIONS_TABLE,
    };

    #[test]
    fn non_transactional_ddl_is_rejected() {
        assert!(non_transactional_ddl_reason("CREATE INDEX CONCURRENTLY idx ON t(c)").is_some());
        assert!(non_transactional_ddl_reason("VACUUM ANALYZE t").is_some());
        assert!(non_transactional_ddl_reason("CREATE TABLE t (id int);").is_none());
    }

    #[test]
    fn locked_apply_decisions() {
        let migration = Migration::new(1, "a", "CREATE TABLE t (id int);").expect("迁移");
        assert_eq!(
            decide_locked_apply(&migration, None).expect("apply"),
            LockedApplyAction::Apply
        );
        let matching = AppliedMigration {
            version: 1,
            name: "a".into(),
            checksum: migration.checksum(),
        };
        assert_eq!(
            decide_locked_apply(&migration, Some(&matching)).expect("skip"),
            LockedApplyAction::Skip
        );
        let stale = AppliedMigration {
            version: 1,
            name: "a".into(),
            checksum: "deadbeef".into(),
        };
        let error = decide_locked_apply(&migration, Some(&stale)).expect_err("mismatch");
        assert!(matches!(error, PostgresError::Conflict(_)));
        let msg = error.to_string();
        assert!(msg.contains("phase=checksum_mismatch"));
        assert!(msg.contains("v1"));
        assert!(msg.contains("(a)"));
        assert!(msg.contains(&migration.checksum()));
        assert!(msg.contains("deadbeef"));
    }

    #[test]
    fn constants_are_stable() {
        assert_eq!(SCHEMA_MIGRATIONS_TABLE, "infra_schema_migrations");
        assert_ne!(MIGRATION_LOCK_KEY1, 0);
        assert_ne!(MIGRATION_LOCK_KEY2, 0);
        assert!(ADVISORY_XACT_LOCK_SQL.contains("pg_advisory_xact_lock"));
        assert!(
            !ADVISORY_XACT_LOCK_SQL.contains("pg_advisory_lock("),
            "禁止会话级 pg_advisory_lock（错误路径会泄漏）"
        );
    }
}

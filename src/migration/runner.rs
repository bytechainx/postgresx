//! 迁移计划、历史查询与执行编排。

// [INPUT]: 依赖连接池、迁移状态判定和单条迁移事务。
// [OUTPUT]: 实现 Migrator 的计划、历史查询、启动校验和应用入口。
// [POS]: 按版本顺序编排迁移。单条迁移的事务由 transaction.rs 执行。
// [PROTOCOL]: 变更时更新此头部，然后检查 CLAUDE.md

use std::collections::{BTreeMap, BTreeSet};

use crate::error::{map_tokio_error, PostgresError, PostgresResult};
use crate::pool::PostgresPool;

use super::status::ensure_apply_allowed_with_plan;
use super::transaction::apply_one_migration;
use super::{
    AppliedMigration, Migration, MigrationReport, MigrationStatus, Migrator,
    SCHEMA_MIGRATIONS_TABLE,
};

impl Migrator {
    /// 构造执行器：`migrations` 按 version 排序，重复 version 直接拒绝。
    ///
    /// # Errors
    ///
    /// `migrations` 中存在重复版本号时返回 [`PostgresError::Config`]。
    pub fn new(pool: PostgresPool, migrations: Vec<Migration>) -> PostgresResult<Self> {
        let mut migrations = migrations;
        migrations.sort_by_key(|migration| migration.version);
        let mut seen = BTreeSet::new();
        for migration in &migrations {
            if !seen.insert(migration.version) {
                return Err(PostgresError::Config(format!(
                    "重复的 migration version: {}",
                    migration.version
                )));
            }
        }
        Ok(Self { pool, migrations })
    }

    /// 计划中的迁移（已按 version 升序）。
    #[must_use]
    pub fn plan(&self) -> &[Migration] {
        &self.migrations
    }
}

impl Migrator {
    /// 确保历史表存在。
    ///
    /// # Errors
    ///
    /// 建表 DDL 执行失败或连接池不可用时返回对应 [`PostgresError`]。
    pub async fn ensure_table(&self) -> PostgresResult<()> {
        let sql = format!(
            "CREATE TABLE IF NOT EXISTS {SCHEMA_MIGRATIONS_TABLE} (\
               version BIGINT PRIMARY KEY, \
               name TEXT NOT NULL, \
               checksum TEXT NOT NULL, \
               applied_at TIMESTAMPTZ NOT NULL DEFAULT now()\
             )"
        );
        self.pool.execute(&sql, &[]).await.map_err(|error| {
            error.context_message(&format!(
                "phase=verify_history_table_create table={SCHEMA_MIGRATIONS_TABLE}"
            ))
        })?;
        Ok(())
    }

    async fn query_applied_rows(&self, phase: &str) -> PostgresResult<Vec<AppliedMigration>> {
        let sql = format!(
            "SELECT version, name, checksum FROM {SCHEMA_MIGRATIONS_TABLE} ORDER BY version ASC"
        );
        let rows = self.pool.query(&sql, &[]).await.map_err(|error| {
            error.context_message(&format!("phase={phase} table={SCHEMA_MIGRATIONS_TABLE}"))
        })?;
        let mut applied = Vec::with_capacity(rows.len());
        for row in rows {
            let version: i64 = row.try_get(0).map_err(|error| {
                map_tokio_error(error)
                    .context_message(&format!("phase={phase} table={SCHEMA_MIGRATIONS_TABLE}"))
            })?;
            let name: String = row.try_get(1).map_err(|error| {
                map_tokio_error(error)
                    .context_message(&format!("phase={phase} table={SCHEMA_MIGRATIONS_TABLE}"))
            })?;
            let checksum: String = row.try_get(2).map_err(|error| {
                map_tokio_error(error)
                    .context_message(&format!("phase={phase} table={SCHEMA_MIGRATIONS_TABLE}"))
            })?;
            applied.push(AppliedMigration {
                version,
                name,
                checksum,
            });
        }
        Ok(applied)
    }

    /// 读取已应用行（不持锁；apply 路径的锁内重读由内部完成）。
    ///
    /// # Errors
    ///
    /// 确保历史表存在或查询历史行失败时返回对应 [`PostgresError`]。
    pub async fn list_applied(&self) -> PostgresResult<Vec<AppliedMigration>> {
        self.ensure_table().await?;
        self.query_applied_rows("verify_history_table_query").await
    }
}

impl Migrator {
    /// 计算状态（不持锁）。
    ///
    /// # Errors
    ///
    /// 读取已应用迁移记录失败时返回对应 [`PostgresError`]。
    pub async fn status(&self) -> PostgresResult<MigrationStatus> {
        let applied = self.list_applied().await?;
        Ok(MigrationStatus::compute(applied, &self.migrations))
    }

    /// 默认启动路径：校验 checksum 与未知版本；**不**执行 pending DDL。
    ///
    /// # Errors
    ///
    /// 数据库查询失败，或存在 checksum 不一致 / 未知已应用版本时返回 [`PostgresError`]。
    pub async fn verify(&self) -> PostgresResult<MigrationStatus> {
        let status = self.status().await?;
        ensure_apply_allowed_with_plan(&status, &self.migrations)?;
        Ok(status)
    }

    /// 只读启动校验：不创建历史表、不执行任何 DDL，校验已应用迁移的 checksum 与未知版本。
    ///
    /// 适用于只读副本或无 `CREATE TABLE` 权限的运行时账号。若历史表尚未存在
    /// （[`PostgresError::Missing`]），按尚无已应用迁移处理（计划迁移全部计入 `pending`）。
    ///
    /// # Errors
    ///
    /// 数据库查询失败（不含表不存在），或存在 checksum 不一致 / 未知已应用版本时返回 [`PostgresError`]。
    pub async fn verify_read_only(&self) -> PostgresResult<MigrationStatus> {
        let applied = match self.query_applied_rows("verify_read_only_query").await {
            Ok(rows) => rows,
            Err(PostgresError::Missing(_)) => Vec::new(),
            Err(error) => return Err(error),
        };
        let status = MigrationStatus::compute(applied, &self.migrations);
        ensure_apply_allowed_with_plan(&status, &self.migrations)?;
        Ok(status)
    }

    /// 显式应用全部 pending（按 version 升序）。
    ///
    /// 先 [`Self::verify`] fail-closed；每条 pending 在 [`crate::PgTransaction`] 内取得
    /// `pg_advisory_xact_lock`，锁内重读该版本：已存在且 checksum 一致则跳过，
    /// 否则执行 DDL 与历史写入。锁随 commit / rollback 自动释放。
    ///
    /// # Errors
    ///
    /// 前置校验失败、含不可事务化 DDL 或任一迁移事务执行/提交失败时返回对应 [`PostgresError`]。
    pub async fn apply(&self) -> PostgresResult<MigrationReport> {
        self.verify().await?;

        let applied = self.list_applied().await?;
        let mut applied_map: BTreeMap<i64, AppliedMigration> =
            applied.into_iter().map(|row| (row.version, row)).collect();

        let pre_status =
            MigrationStatus::compute(applied_map.values().cloned().collect(), &self.migrations);
        ensure_apply_allowed_with_plan(&pre_status, &self.migrations)?;

        let mut applied_now = Vec::new();
        for migration in &self.migrations {
            if applied_map.contains_key(&migration.version) {
                continue;
            }
            let newly_applied = apply_one_migration(&self.pool, migration).await?;
            applied_map.insert(
                migration.version,
                AppliedMigration {
                    version: migration.version,
                    name: migration.name.clone(),
                    checksum: migration.checksum(),
                },
            );
            if newly_applied {
                applied_now.push(migration.version);
            }
        }

        let status =
            MigrationStatus::compute(applied_map.into_values().collect(), &self.migrations);
        Ok(MigrationReport {
            applied_now,
            status,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{Migration, Migrator, PostgresPool, SCHEMA_MIGRATIONS_TABLE};

    #[tokio::test]
    async fn verify_and_verify_read_only_report_distinct_phases_when_closed() {
        let pool = PostgresPool::new(crate::PostgresConfig::default()).expect("建池");
        pool.close();
        let migrator = Migrator::new(
            pool,
            vec![Migration::new(1, "init_users", "CREATE TABLE users (id int);").expect("迁移")],
        )
        .expect("构造 migrator");

        let verify_err = migrator.verify().await.expect_err("关池 verify 必须失败");
        assert!(
            verify_err
                .to_string()
                .contains("phase=verify_history_table_create"),
            "{verify_err}"
        );
        assert!(
            verify_err.to_string().contains(SCHEMA_MIGRATIONS_TABLE),
            "{verify_err}"
        );

        let ro_err = migrator
            .verify_read_only()
            .await
            .expect_err("关池 verify_read_only 必须失败");
        assert!(
            ro_err.to_string().contains("phase=verify_read_only_query"),
            "{ro_err}"
        );
        assert!(
            ro_err.to_string().contains(SCHEMA_MIGRATIONS_TABLE),
            "{ro_err}"
        );

        let apply_err = migrator.apply().await.expect_err("关池 apply 必须失败");
        assert!(
            apply_err
                .to_string()
                .contains("phase=verify_history_table_create"),
            "{apply_err}"
        );
    }
}

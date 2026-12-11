//! 迁移状态计算与启动校验。

// [INPUT]: 依赖计划中的 checksum、历史记录与 PostgresError。
// [OUTPUT]: 计算待应用版本、checksum 差异和未知版本，生成校验错误。
// [POS]: 在连接池外比对计划和历史，为启动及执行入口提供放行判定。
// [PROTOCOL]: 变更时更新此头部，然后检查 CLAUDE.md

use std::collections::BTreeMap;

use crate::error::{PostgresError, PostgresResult};

use super::{AppliedMigration, ChecksumMismatch, Migration, MigrationStatus};

impl MigrationStatus {
    /// 由「已应用行 + 计划」计算状态（纯函数，便于离线测试）。
    #[must_use]
    pub fn compute(applied: Vec<AppliedMigration>, plan: &[Migration]) -> Self {
        let applied_map: BTreeMap<i64, &AppliedMigration> =
            applied.iter().map(|row| (row.version, row)).collect();
        let plan_map: BTreeMap<i64, &Migration> = plan.iter().map(|m| (m.version, m)).collect();

        let mut pending = Vec::new();
        let mut mismatches = Vec::new();
        for migration in plan {
            match applied_map.get(&migration.version) {
                None => pending.push(migration.version),
                Some(row) => {
                    let expected = migration.checksum();
                    if row.checksum != expected {
                        mismatches.push(ChecksumMismatch {
                            version: migration.version,
                            expected,
                            actual: row.checksum.clone(),
                        });
                    }
                }
            }
        }
        let unknown_applied: Vec<i64> = applied
            .iter()
            .filter(|row| !plan_map.contains_key(&row.version))
            .map(|row| row.version)
            .collect();

        Self {
            applied,
            pending,
            mismatches,
            unknown_applied,
        }
    }

    /// 是否完全同步：无 mismatch、无未知版本、无 pending。
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.mismatches.is_empty() && self.unknown_applied.is_empty() && self.pending.is_empty()
    }

    /// 启动是否可放行：无 mismatch / 未知版本；pending 允许（由运维显式 apply）。
    #[must_use]
    pub fn is_boot_ok(&self) -> bool {
        self.mismatches.is_empty() && self.unknown_applied.is_empty()
    }
}

fn format_mismatch_details(
    mismatches: &[ChecksumMismatch],
    applied: &[AppliedMigration],
    plan: &[Migration],
) -> String {
    mismatches
        .iter()
        .map(|mm| {
            let name = plan
                .iter()
                .find(|m| m.version == mm.version)
                .map(|m| m.name.as_str())
                .or_else(|| {
                    applied
                        .iter()
                        .find(|a| a.version == mm.version)
                        .map(|a| a.name.as_str())
                })
                .unwrap_or("unknown");
            format!(
                "v{} ({name}) expected={} actual={}",
                mm.version, mm.expected, mm.actual
            )
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn format_unknown_details(unknown: &[i64], applied: &[AppliedMigration]) -> String {
    unknown
        .iter()
        .map(|version| {
            let name = applied
                .iter()
                .find(|a| a.version == *version)
                .map_or("unknown", |a| a.name.as_str());
            format!("v{version} ({name})")
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn ensure_apply_allowed_with_plan(
    status: &MigrationStatus,
    plan: &[Migration],
) -> PostgresResult<()> {
    if !status.mismatches.is_empty() {
        return Err(PostgresError::Conflict(format!(
            "phase=checksum_mismatch migration checksum 不一致（{} 条）: {}",
            status.mismatches.len(),
            format_mismatch_details(&status.mismatches, &status.applied, plan)
        )));
    }
    if !status.unknown_applied.is_empty() {
        return Err(PostgresError::Conflict(format!(
            "phase=schema_drift 库中存在计划外 migration 版本: {}",
            format_unknown_details(&status.unknown_applied, &status.applied)
        )));
    }
    Ok(())
}

/// 将 [`MigrationStatus::is_boot_ok`] 失败映射为错误（与 [`super::Migrator::verify`] 同一判定）。
///
/// # Errors
///
/// 存在 checksum 不一致或未知已应用版本时返回 [`PostgresError::Conflict`]。
pub fn ensure_boot_ok(status: &MigrationStatus) -> PostgresResult<()> {
    if status.is_boot_ok() {
        Ok(())
    } else {
        let mut reasons = Vec::new();
        if !status.mismatches.is_empty() {
            reasons.push(format!(
                "phase=checksum_mismatch mismatches={} [{}]",
                status.mismatches.len(),
                format_mismatch_details(&status.mismatches, &status.applied, &[])
            ));
        }
        if !status.unknown_applied.is_empty() {
            reasons.push(format!(
                "phase=schema_drift unknown={:?} [{}]",
                status.unknown_applied,
                format_unknown_details(&status.unknown_applied, &status.applied)
            ));
        }
        Err(PostgresError::Conflict(format!(
            "migration 启动校验失败: {}",
            reasons.join("; ")
        )))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ensure_apply_allowed_with_plan, ensure_boot_ok, AppliedMigration, Migration,
        MigrationStatus, PostgresError,
    };

    #[test]
    fn compute_reports_mismatch_and_unknown() {
        let plan = vec![
            Migration::new(1, "a", "CREATE TABLE a (id int);").expect("迁移"),
            Migration::new(2, "b", "CREATE TABLE b (id int);").expect("迁移"),
        ];
        let applied = vec![
            AppliedMigration {
                version: 1,
                name: "a".into(),
                checksum: "deadbeef".into(),
            },
            AppliedMigration {
                version: 99,
                name: "orphan".into(),
                checksum: "x".into(),
            },
        ];
        let status = MigrationStatus::compute(applied, &plan);
        assert_eq!(status.mismatches.len(), 1);
        assert_eq!(status.mismatches[0].version, 1);
        assert_eq!(status.unknown_applied, vec![99]);
        assert_eq!(status.pending, vec![2]);
        assert!(!status.is_boot_ok());
        assert!(!status.is_clean());
    }

    #[test]
    fn compute_clean_when_synced() {
        let plan = vec![Migration::new(1, "a", "CREATE TABLE a (id int);").expect("迁移")];
        let applied = vec![AppliedMigration {
            version: 1,
            name: "a".into(),
            checksum: plan[0].checksum(),
        }];
        let status = MigrationStatus::compute(applied, &plan);
        assert!(status.is_clean());
        assert!(status.is_boot_ok());
        ensure_boot_ok(&status).expect("同步状态应放行");
    }

    #[test]
    fn ensure_boot_ok_rejects_unknown() {
        let status = MigrationStatus {
            applied: vec![],
            pending: vec![],
            mismatches: vec![],
            unknown_applied: vec![99],
        };
        let error = ensure_boot_ok(&status).expect_err("未知版本必须拒绝");
        assert!(matches!(error, PostgresError::Conflict(_)));
        assert!(error.to_string().contains("unknown"));
    }

    #[test]
    fn error_context_includes_phase_version_and_name() {
        let plan = vec![
            Migration::new(1, "init_users", "CREATE TABLE users (id int);").expect("迁移"),
            Migration::new(2, "add_orders", "CREATE TABLE orders (id int);").expect("迁移"),
        ];
        let applied = vec![
            AppliedMigration {
                version: 1,
                name: "init_users".into(),
                checksum: "bad_checksum".into(),
            },
            AppliedMigration {
                version: 77,
                name: "manual_hotfix".into(),
                checksum: "cafebabe".into(),
            },
        ];
        let status = MigrationStatus::compute(applied, &plan);
        let err = ensure_apply_allowed_with_plan(&status, &plan).expect_err("checksum 不一致");
        let msg = err.to_string();
        assert!(msg.contains("phase=checksum_mismatch"), "{msg}");
        assert!(msg.contains("v1 (init_users)"), "{msg}");
        assert!(msg.contains(&plan[0].checksum()), "{msg}");
        assert!(msg.contains("bad_checksum"), "{msg}");

        // 仅存在未知版本时，错误包含 phase=schema_drift、版本与名称。
        let drift_only = MigrationStatus::compute(
            vec![
                AppliedMigration {
                    version: 1,
                    name: "init_users".into(),
                    checksum: plan[0].checksum(),
                },
                AppliedMigration {
                    version: 77,
                    name: "manual_hotfix".into(),
                    checksum: "cafebabe".into(),
                },
            ],
            &plan,
        );
        let drift_err =
            ensure_apply_allowed_with_plan(&drift_only, &plan).expect_err("未知版本必须失败");
        let drift_msg = drift_err.to_string();
        assert!(drift_msg.contains("phase=schema_drift"), "{drift_msg}");
        assert!(drift_msg.contains("v77 (manual_hotfix)"), "{drift_msg}");

        let boot_err = ensure_boot_ok(&status).expect_err("boot_ok 拒绝");
        let boot_msg = boot_err.to_string();
        assert!(boot_msg.contains("phase=checksum_mismatch"), "{boot_msg}");
        assert!(boot_msg.contains("phase=schema_drift"), "{boot_msg}");
        assert!(boot_msg.contains("v1 (init_users)"), "{boot_msg}");
        assert!(boot_msg.contains("v77 (manual_hotfix)"), "{boot_msg}");
    }
}

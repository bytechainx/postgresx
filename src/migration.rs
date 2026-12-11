//! `PostgreSQL` schema 迁移的公开类型与入口。
//!
//! - [`Migrator::verify`] 校验历史记录。它确保历史表存在，不执行待应用的迁移。
//! - [`Migrator::verify_read_only`] 在只读校验时也不创建历史表。
//! - [`Migrator::apply`] 显式应用迁移，逐条持有事务级 advisory lock。

// [INPUT]: 依赖连接池，以及迁移定义、状态校验和事务执行子模块。
// [OUTPUT]: 暴露迁移类型、历史表名、锁键和启动校验入口。
// [POS]: 迁移模块门面。执行逻辑由私有子模块提供。
// [PROTOCOL]: 变更时更新此头部，然后检查 CLAUDE.md

use crate::pool::PostgresPool;

mod definition;
mod runner;
mod status;
mod transaction;

pub use status::ensure_boot_ok;

/// 迁移历史表名（固定字面量，非动态标识符）。
pub const SCHEMA_MIGRATIONS_TABLE: &str = "infra_schema_migrations";

/// advisory lock key1（稳定常量，避免与业务锁冲突）。
pub const MIGRATION_LOCK_KEY1: i32 = 0x7058_5f6d; // 'px_m'
/// advisory lock key2。
pub const MIGRATION_LOCK_KEY2: i32 = 0x6967_7261; // 'igra'

/// 单条迁移定义（仅 forward SQL）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Migration {
    /// 单调递增版本号（> 0）。
    pub version: i64,
    /// 人类可读短名（如 `create_records`）。
    pub name: String,
    /// 完整 SQL 脚本（可多语句；由调用方保证安全，禁止拼接用户输入）。
    pub sql: String,
}

/// 已落库的迁移行。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppliedMigration {
    /// 版本。
    pub version: i64,
    /// 名称。
    pub name: String,
    /// 落库 checksum。
    pub checksum: String,
}

/// checksum 不一致（计划中的 SQL 与库中记录不符）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChecksumMismatch {
    /// 版本。
    pub version: i64,
    /// 计划中的 checksum。
    pub expected: String,
    /// 库中已记录的 checksum。
    pub actual: String,
}

/// [`Migrator::verify`] / [`Migrator::status`] 快照。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct MigrationStatus {
    /// 已应用（按 version 升序）。
    pub applied: Vec<AppliedMigration>,
    /// 计划中尚未应用的版本。
    pub pending: Vec<i64>,
    /// 已应用但 checksum 与计划不符。
    pub mismatches: Vec<ChecksumMismatch>,
    /// 库中存在、计划中不存在的版本。
    pub unknown_applied: Vec<i64>,
}

/// [`Migrator::apply`] 结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MigrationReport {
    /// 本次新应用的版本。
    pub applied_now: Vec<i64>,
    /// apply 之后的状态。
    pub status: MigrationStatus,
}

/// schema 迁移执行器。
#[derive(Clone, Debug)]
pub struct Migrator {
    pool: PostgresPool,
    migrations: Vec<Migration>,
}

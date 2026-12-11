//! 单条迁移的元数据校验与 SQL checksum。

// [INPUT]: 依赖门面的 Migration 类型、PostgresError 与 sha2。
// [OUTPUT]: 提供迁移构造和 SQL 正文的 SHA-256 checksum。
// [POS]: 为迁移计划、状态计算与事务执行提供同一份迁移定义。
// [PROTOCOL]: 变更时更新此头部，然后检查 CLAUDE.md

use std::fmt::Write as _;

use sha2::{Digest, Sha256};

use crate::error::{PostgresError, PostgresResult};

use super::Migration;

impl Migration {
    /// 构造并做基础校验。
    ///
    /// # Errors
    ///
    /// `version <= 0`、`name`/`sql` 为空或 `name` 超过 256 字节时返回 [`PostgresError::Config`]。
    pub fn new(
        version: i64,
        name: impl Into<String>,
        sql: impl Into<String>,
    ) -> PostgresResult<Self> {
        let name = name.into();
        let sql = sql.into();
        if version <= 0 {
            return Err(PostgresError::Config(
                "migration version 必须 > 0".to_string(),
            ));
        }
        if name.trim().is_empty() {
            return Err(PostgresError::Config("migration name 不能为空".to_string()));
        }
        if sql.trim().is_empty() {
            return Err(PostgresError::Config("migration sql 不能为空".to_string()));
        }
        if name.len() > 256 {
            return Err(PostgresError::Config(
                "migration name 过长（≤256）".to_string(),
            ));
        }
        Ok(Self { version, name, sql })
    }

    /// SQL 正文的 SHA-256 十六进制 checksum（小写，64 字符）。
    #[must_use]
    pub fn checksum(&self) -> String {
        let digest = Sha256::digest(self.sql.as_bytes());
        let mut hex = String::with_capacity(digest.len() * 2);
        for byte in digest {
            let _ = write!(&mut hex, "{byte:02x}");
        }
        hex
    }
}

#[cfg(test)]
mod tests {
    use super::Migration;

    #[test]
    fn checksum_is_stable_and_sensitive() {
        let first = Migration::new(1, "a", "CREATE TABLE t (id int);").expect("迁移");
        assert_eq!(first.checksum(), first.checksum());
        assert_eq!(first.checksum().len(), 64);
        let second = Migration::new(1, "a", "CREATE TABLE t (id int); ").expect("迁移");
        assert_ne!(
            first.checksum(),
            second.checksum(),
            "空白变化必须改变 checksum"
        );
    }

    #[test]
    fn migration_rejects_bad_meta() {
        assert!(Migration::new(0, "a", "x").is_err());
        assert!(Migration::new(1, "", "x").is_err());
        assert!(Migration::new(1, "a", "  ").is_err());
        assert!(Migration::new(1, "n".repeat(257), "x").is_err());
    }
}

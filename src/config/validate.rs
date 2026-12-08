//! `PostgresConfig::validate`：配置合法性校验。
//!
//! 自 `src/config.rs` 下沉而来。`validate` 是 `pub`，无需可见性调整；`PostgresConfig` 的定义
//! 仍在门面，子模块可直接读写其私有字段；`host_is_local` 是门面的 `pub fn`，子模块可直接调用。

use crate::error::{PostgresError, PostgresResult};

use super::{host_is_local, PostgresConfig, SslMode};

impl PostgresConfig {
    /// 校验配置合法性。
    ///
    /// 覆盖：必填字段、端口/池上限非零、超时非零、mTLS 成对、
    /// 以及「非 loopback 必须 `sslmode=require`」。
    ///
    /// # Errors
    ///
    /// 任一配置项不满足校验约束时返回 [`PostgresError::Config`]。
    pub fn validate(&self) -> PostgresResult<()> {
        if self.host.trim().is_empty() {
            return Err(PostgresError::Config(
                "PostgresConfig.host 不能为空".to_string(),
            ));
        }
        if self.database.trim().is_empty() {
            return Err(PostgresError::Config(
                "PostgresConfig.database 不能为空".to_string(),
            ));
        }
        if self.user.trim().is_empty() {
            return Err(PostgresError::Config(
                "PostgresConfig.user 不能为空".to_string(),
            ));
        }
        if self.port == 0 {
            return Err(PostgresError::Config(
                "PostgresConfig.port 不能为 0".to_string(),
            ));
        }
        if self.max_pool_size == 0 {
            return Err(PostgresError::Config(
                "PostgresConfig.max_pool_size 不能为 0".to_string(),
            ));
        }
        if self
            .connect_timeout
            .is_some_and(|timeout| timeout.is_zero())
            || self.acquire_timeout.is_zero()
            || self.operation_timeout.is_zero()
        {
            return Err(PostgresError::Config(
                "PostgresConfig timeout 必须大于零".to_string(),
            ));
        }
        if self.sslmode != SslMode::Require && !host_is_local(&self.host) {
            return Err(PostgresError::Config(
                "远程 PostgreSQL 必须使用 sslmode=require；disable/prefer 仅允许本机".to_string(),
            ));
        }
        if let Some(path) = &self.tls_ca_file {
            if path.as_os_str().is_empty() {
                return Err(PostgresError::Config(
                    "PostgresConfig.tls_ca_file 不能为空路径".to_string(),
                ));
            }
        }
        if let Some(name) = &self.tls_server_name {
            if name.trim().is_empty() {
                return Err(PostgresError::Config(
                    "PostgresConfig.tls_server_name 不能为空".to_string(),
                ));
            }
        }
        match (&self.tls_client_cert, &self.tls_client_key) {
            (None, None) => {}
            (Some(cert), Some(key)) => {
                if cert.as_os_str().is_empty() || key.as_os_str().is_empty() {
                    return Err(PostgresError::Config(
                        "PostgresConfig.tls_client_cert/key 不能为空路径".to_string(),
                    ));
                }
            }
            _ => {
                return Err(PostgresError::Config(
                    "PostgresConfig mTLS 需要同时设置 tls_client_cert 与 tls_client_key"
                        .to_string(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::time::Duration;

    use super::*;

    #[test]
    fn validates_sslmode_against_local_and_remote_hosts() {
        for local in [
            "127.0.0.1",
            "localhost",
            "::1",
            "[::1]",
            "/var/run/postgresql",
        ] {
            for mode in [SslMode::Disable, SslMode::Prefer, SslMode::Require] {
                let cfg = PostgresConfig {
                    host: local.to_string(),
                    sslmode: mode,
                    ..PostgresConfig::default()
                };
                assert!(cfg.validate().is_ok(), "本机地址 {local} 应允许 {mode:?}");
            }
        }

        for remote in ["db.internal", "10.0.0.12", "prod.db.example.com"] {
            for mode in [SslMode::Disable, SslMode::Prefer] {
                let cfg = PostgresConfig {
                    host: remote.to_string(),
                    sslmode: mode,
                    ..PostgresConfig::default()
                };
                let err = cfg.validate().expect_err("远程非 require 必须拒绝");
                assert!(matches!(err, PostgresError::Config(_)));
                assert!(err.to_string().contains("sslmode=require"), "{err}");
            }
            let cfg = PostgresConfig {
                host: remote.to_string(),
                sslmode: SslMode::Require,
                ..PostgresConfig::default()
            };
            assert!(cfg.validate().is_ok());
        }
    }

    #[test]
    fn validates_required_fields_limits_and_tls_paths() {
        let empty_host = PostgresConfig {
            host: "   ".into(),
            ..PostgresConfig::default()
        };
        assert!(matches!(
            empty_host.validate(),
            Err(PostgresError::Config(_))
        ));

        let empty_db = PostgresConfig {
            database: String::new(),
            ..PostgresConfig::default()
        };
        assert!(matches!(empty_db.validate(), Err(PostgresError::Config(_))));

        let empty_user = PostgresConfig {
            user: "\t".into(),
            ..PostgresConfig::default()
        };
        assert!(matches!(
            empty_user.validate(),
            Err(PostgresError::Config(_))
        ));

        let zero_connect = PostgresConfig {
            connect_timeout: Some(Duration::ZERO),
            ..PostgresConfig::default()
        };
        assert!(matches!(
            zero_connect.validate(),
            Err(PostgresError::Config(_))
        ));

        let zero_acquire = PostgresConfig {
            acquire_timeout: Duration::ZERO,
            ..PostgresConfig::default()
        };
        assert!(matches!(
            zero_acquire.validate(),
            Err(PostgresError::Config(_))
        ));

        let empty_ca = PostgresConfig {
            tls_ca_file: Some(PathBuf::new()),
            ..PostgresConfig::default()
        };
        assert!(matches!(empty_ca.validate(), Err(PostgresError::Config(_))));

        let empty_sni = PostgresConfig {
            tls_server_name: Some("  ".into()),
            ..PostgresConfig::default()
        };
        assert!(matches!(
            empty_sni.validate(),
            Err(PostgresError::Config(_))
        ));

        let paired = PostgresConfig {
            tls_client_cert: Some(PathBuf::from("/tmp/client.crt")),
            tls_client_key: Some(PathBuf::new()),
            ..PostgresConfig::default()
        };
        assert!(matches!(paired.validate(), Err(PostgresError::Config(_))));
    }
}

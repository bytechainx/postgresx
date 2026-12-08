#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::unreachable,
    reason = "集成测试允许使用 unwrap/expect/panic/unreachable 以简化断言"
)]
//! 不可达地址：`ping` / `health_check` / `connect` 必须返回 `Err` 而非 panic 或挂起。

use std::time::Duration;

use postgresx::{PgStatement, PostgresConfig, PostgresError, PostgresPool, SslMode};

/// 必然被拒绝的地址（`127.0.0.1:1`），短超时避免测试拖长。
fn unreachable_config() -> PostgresConfig {
    PostgresConfig::builder()
        .host("127.0.0.1")
        .port(1)
        .database("postgres")
        .user("postgres")
        .sslmode(SslMode::Disable)
        .connect_timeout(Duration::from_millis(300))
        .acquire_timeout(Duration::from_millis(500))
        .operation_timeout(Duration::from_millis(500))
        .max_pool_size(2)
        .build()
        .expect("配置合法")
}

#[tokio::test]
async fn ping_unreachable_address_returns_error() {
    let pool = PostgresPool::new(unreachable_config()).expect("建池不联网");
    let outcome = tokio::time::timeout(Duration::from_secs(5), pool.ping()).await;
    match outcome {
        Ok(Err(error)) => {
            assert!(error.is_retryable(), "连接类失败应可重试: {error}");
            assert!(
                matches!(
                    error,
                    PostgresError::Connection(_) | PostgresError::Timeout(_)
                ),
                "分类应为连接失败或超时: {error}"
            );
        }
        Ok(Ok(())) => panic!("不可达地址不应 ping 成功"),
        Err(elapsed) => panic!("ping 必须受内部截止时间约束: {elapsed}"),
    }
}

#[tokio::test]
async fn health_check_unreachable_address_returns_error() {
    let pool = PostgresPool::new(unreachable_config()).expect("建池不联网");
    let outcome = tokio::time::timeout(Duration::from_secs(5), pool.health_check()).await;
    match outcome {
        Ok(Err(error)) => assert!(error.is_retryable(), "健康检查失败应可重试: {error}"),
        Ok(Ok(health)) => panic!("不可达地址不应返回健康结果: {health:?}"),
        Err(elapsed) => panic!("health_check 必须受内部截止时间约束: {elapsed}"),
    }
}

#[tokio::test]
async fn connect_unreachable_address_returns_error() {
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        PostgresPool::connect(unreachable_config()),
    )
    .await;
    match outcome {
        Ok(Err(error)) => assert!(error.is_retryable(), "connect 失败应可重试: {error}"),
        Ok(Ok(_)) => panic!("不可达地址不应连接成功"),
        Err(elapsed) => panic!("connect 必须受内部截止时间约束: {elapsed}"),
    }
}

#[tokio::test]
async fn execute_on_unreachable_pool_returns_error() {
    let pool = PostgresPool::new(unreachable_config()).expect("建池不联网");
    let outcome = tokio::time::timeout(
        Duration::from_secs(5),
        pool.query_one("SELECT $1::BIGINT", &[&1_i64]),
    )
    .await;
    match outcome {
        Ok(Err(error)) => assert!(error.is_retryable(), "查询失败应可重试: {error}"),
        Ok(Ok(row)) => panic!("不可达地址不应返回行: {row:?}"),
        Err(elapsed) => panic!("query_one 必须受内部截止时间约束: {elapsed}"),
    }
}

#[tokio::test]
async fn batch_operations_on_unreachable_pool_respect_pre_io_contract() {
    let pool = PostgresPool::new(unreachable_config()).expect("建池不联网");

    assert_eq!(
        pool.execute_batch(&[]).await.expect("空批次应为 no-op"),
        Vec::<u64>::new()
    );
    assert!(pool
        .query_batch(&[])
        .await
        .expect("空批次应为 no-op")
        .is_empty());

    let bad = [PgStatement {
        sql: "  ",
        params: &[],
    }];
    assert!(matches!(
        pool.execute_batch(&bad).await,
        Err(PostgresError::Config(_))
    ));
    assert!(matches!(
        pool.query_batch(&bad).await,
        Err(PostgresError::Config(_))
    ));

    let valid = [PgStatement {
        sql: "SELECT $1::BIGINT",
        params: &[&1_i64],
    }];
    let exec_err = tokio::time::timeout(Duration::from_secs(5), pool.execute_batch(&valid))
        .await
        .expect("execute_batch 必须受内部截止时间约束")
        .expect_err("不可达地址必须返回错误");
    assert!(exec_err.is_retryable(), "批量执行失败应可重试: {exec_err}");

    let query_err = tokio::time::timeout(Duration::from_secs(5), pool.query_batch(&valid))
        .await
        .expect("query_batch 必须受内部截止时间约束")
        .expect_err("不可达地址必须返回错误");
    assert!(
        query_err.is_retryable(),
        "批量查询失败应可重试: {query_err}"
    );
}

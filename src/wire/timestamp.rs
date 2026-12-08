//! `PostgreSQL` 6 位微秒时间戳无损截断校验。

use super::PgWireError;

/// 1 微秒对应的纳秒数。
const NANOS_PER_MICRO: i64 = 1_000;

/// 校验 Unix 纳秒时间戳能否无损落入 `PostgreSQL` 6 位微秒时间戳列。
///
/// 当 `unix_ns % 1_000 == 0` 时返回精确 Unix 微秒数；否则返回
/// [`PgWireError::SubMicrosecondTruncation`]（fail-closed 拒绝静默截断）。
///
/// # Errors
///
/// 亚微秒部分非零时返回 [`PgWireError::SubMicrosecondTruncation`]。
pub fn check_pg_timestamp_lossless(unix_ns: i64) -> Result<i64, PgWireError> {
    let sub_micro_ns = unix_ns % NANOS_PER_MICRO;
    if sub_micro_ns != 0 {
        return Err(PgWireError::SubMicrosecondTruncation {
            unix_ns,
            sub_micro_ns,
        });
    }
    Ok(unix_ns / NANOS_PER_MICRO)
}

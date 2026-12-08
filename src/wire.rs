//! `PostgreSQL` 二进制与文本 wire 编码边界：
//!
//! - [`PgNumericWire`]：受限于 `scale <= 18` 与 `i128` 尾数的精确 `NUMERIC` 二进制编解码，
//!   对 `NaN` / `+Infinity` / `-Infinity` / `dscale > 18` / `i128` 溢出 / 超精度截断一律 fail-closed；
//! - [`PgNumericText`]：用于承接超 `i128` 历史列（如 `bea.rs` 的 `NUMERIC(76, 28)`）的任意精度
//!   十进制文本载体，同样支持 `Type::NUMERIC` 二进制编解码并拒绝 `NaN` / `Infinity`；
//! - [`check_pg_timestamp_lossless`]：校验纳秒时间戳能否无损落入 `PostgreSQL` 6 位微秒精度。

mod frame;
mod numeric;
mod numeric_text;
mod timestamp;

#[cfg(test)]
mod tests;

pub use numeric::{PgNumericWire, MAX_NUMERIC_SCALE};
pub use numeric_text::PgNumericText;
pub use timestamp::check_pg_timestamp_lossless;

/// `PostgreSQL` wire 数值与时间戳边界错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PgWireError {
    /// 小数位数超出 [`MAX_NUMERIC_SCALE`] 或 `PostgreSQL` 协议上限。
    #[error("postgres numeric scale={scale} 超出允许上限 {max}")]
    ScaleOutOfRange {
        /// 实际 scale。
        scale: u16,
        /// 允许的最大 scale。
        max: u8,
    },
    /// 收到或构造了非有限特殊值（`NaN` / `+Infinity` / `-Infinity`）。
    #[error("postgres numeric 不允许特殊值: {kind}")]
    SpecialValueNotAllowed {
        /// 特殊值类型标识。
        kind: &'static str,
    },
    /// 数值超出 `i128` 尾数或 `PostgreSQL` `NUMERIC` 协议表示范围。
    #[error("postgres numeric 数值溢出: {detail}")]
    Overflow {
        /// 溢出说明。
        detail: String,
    },
    /// `PostgreSQL` `NUMERIC` 二进制帧损坏或违反无损约束。
    #[error("postgres numeric 二进制格式非法: {detail}")]
    InvalidWireFormat {
        /// 错误细节。
        detail: String,
    },
    /// 十进制规范字符串格式非法。
    #[error("十进制字符串格式非法: {detail}")]
    InvalidDecimalString {
        /// 错误细节。
        detail: String,
    },
    /// 纳秒时间戳含非零亚微秒分量，无法无损写入 `PostgreSQL` 6 位微秒列。
    #[error("postgres timestamp 亚微秒非零截断: unix_ns={unix_ns}, sub_micro_ns={sub_micro_ns}")]
    SubMicrosecondTruncation {
        /// 原始 Unix 纳秒时间戳。
        unix_ns: i64,
        /// 亚微秒余数（`unix_ns % 1_000`）。
        sub_micro_ns: i64,
    },
}

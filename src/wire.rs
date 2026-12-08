//! PostgreSQL 二进制与文本 wire 编码边界：
//!
//! - [`PgNumericWire`]：受限于 `scale <= 18` 与 `i128` 尾数的精确 `NUMERIC` 二进制编解码，
//!   对 `NaN` / `+Infinity` / `-Infinity` / `dscale > 18` / `i128` 溢出 / 超精度截断一律 fail-closed；
//! - [`PgNumericText`]：用于承接超 `i128` 历史列（如 `bea.rs` 的 `NUMERIC(76, 28)`）的任意精度
//!   十进制文本载体，同样支持 `Type::NUMERIC` 二进制编解码并拒绝 `NaN` / `Infinity`；
//! - [`check_pg_timestamp_lossless`]：校验纳秒时间戳能否无损落入 PostgreSQL 6 位微秒精度。

use std::error::Error;
use std::fmt;
use std::str::FromStr;

use bytes::{BufMut, BytesMut};
use tokio_postgres::types::{to_sql_checked, FromSql, IsNull, ToSql, Type};

/// [`PgNumericWire`] 允许的最大十进制小数位数（对齐 `NUMERIC(38, 18)` 语义上限）。
pub const MAX_NUMERIC_SCALE: u8 = 18;

/// PostgreSQL `NUMERIC` 二进制协议正数标志位。
const NUMERIC_SIGN_POS: u16 = 0x0000;
/// PostgreSQL `NUMERIC` 二进制协议负数标志位。
const NUMERIC_SIGN_NEG: u16 = 0x4000;
/// PostgreSQL `NUMERIC` 二进制协议 `NaN` 标志位。
const NUMERIC_SIGN_NAN: u16 = 0xC000;
/// PostgreSQL `NUMERIC` 二进制协议 `+Infinity` 标志位。
const NUMERIC_SIGN_PINF: u16 = 0xD000;
/// PostgreSQL `NUMERIC` 二进制协议 `-Infinity` 标志位。
const NUMERIC_SIGN_NINF: u16 = 0xF000;
/// PostgreSQL `NUMERIC` 二进制协议基数（base-10000）。
const NUMERIC_NBASE: u128 = 10_000;
/// PostgreSQL `NUMERIC` 二进制协议单组数字上限（不含）。
const NUMERIC_NBASE_U16: u16 = 10_000;
/// PostgreSQL `NUMERIC` 协议 `dscale` 上限（14 位掩码 `0x3FFF`）。
const PG_MAX_DSCALE: u16 = 0x3FFF;
/// PostgreSQL `NUMERIC` 二进制包头长度（`ndigits` + `weight` + `sign` + `dscale`）。
const NUMERIC_HEADER_LEN: usize = 8;
/// 1 微秒对应的纳秒数。
const NANOS_PER_MICRO: i64 = 1_000;

/// PostgreSQL wire 数值与时间戳边界错误。
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum PgWireError {
    /// 小数位数超出 [`MAX_NUMERIC_SCALE`] 或 PostgreSQL 协议上限。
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
    /// 数值超出 `i128` 尾数或 PostgreSQL `NUMERIC` 协议表示范围。
    #[error("postgres numeric 数值溢出: {detail}")]
    Overflow {
        /// 溢出说明。
        detail: String,
    },
    /// PostgreSQL `NUMERIC` 二进制帧损坏或违反无损约束。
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
    /// 纳秒时间戳含非零亚微秒分量，无法无损写入 PostgreSQL 6 位微秒列。
    #[error("postgres timestamp 亚微秒非零截断: unix_ns={unix_ns}, sub_micro_ns={sub_micro_ns}")]
    SubMicrosecondTruncation {
        /// 原始 Unix 纳秒时间戳。
        unix_ns: i64,
        /// 亚微秒余数（`unix_ns % 1_000`）。
        sub_micro_ns: i64,
    },
}

/// 精确固定小数位 `NUMERIC` wire 载体（`mantissa * 10^(-scale)`，`scale <= 18`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PgNumericWire {
    mantissa: i128,
    scale: u8,
}

impl PgNumericWire {
    /// 构造 [`PgNumericWire`]；当 `scale > MAX_NUMERIC_SCALE` 时 fail-closed 拒绝。
    ///
    /// # Errors
    ///
    /// `scale > 18` 时返回 [`PgWireError::ScaleOutOfRange`]。
    pub fn try_new(mantissa: i128, scale: u8) -> Result<Self, PgWireError> {
        if scale > MAX_NUMERIC_SCALE {
            return Err(PgWireError::ScaleOutOfRange {
                scale: u16::from(scale),
                max: MAX_NUMERIC_SCALE,
            });
        }
        Ok(Self { mantissa, scale })
    }

    /// 返回有符号 `i128` 尾数。
    #[must_use]
    pub const fn mantissa(&self) -> i128 {
        self.mantissa
    }

    /// 返回十进制小数位数（保证 `<= 18`）。
    #[must_use]
    pub const fn scale(&self) -> u8 {
        self.scale
    }

    /// 格式化为规范十进制字符串（无科学计数法、保留 `scale` 位小数）。
    #[must_use]
    pub fn to_canonical_decimal_string(&self) -> String {
        if self.scale == 0 {
            return self.mantissa.to_string();
        }
        let negative = self.mantissa < 0;
        let digits = self.mantissa.unsigned_abs().to_string();
        let scale = usize::from(self.scale);
        let sign = if negative { "-" } else { "" };
        if digits.len() <= scale {
            let zeros = "0".repeat(scale - digits.len());
            format!("{sign}0.{zeros}{digits}")
        } else {
            let split = digits.len() - scale;
            format!("{sign}{}.{}", &digits[..split], &digits[split..])
        }
    }

    /// 从规范十进制字符串解析 [`PgNumericWire`]。
    ///
    /// 仅接受 `^[+-]?[0-9]+(\.[0-9]+)?$`，拒绝空白、科学计数法、`NaN`、`Inf`、
    /// 小数位超 `18` 或尾数超 `i128` 范围的输入。
    ///
    /// # Errors
    ///
    /// 返回 [`PgWireError::SpecialValueNotAllowed`]、[`PgWireError::InvalidDecimalString`]、
    /// [`PgWireError::ScaleOutOfRange`] 或 [`PgWireError::Overflow`]。
    pub fn from_canonical_str(input: &str) -> Result<Self, PgWireError> {
        let (is_negative, int_part, frac_part) = parse_decimal_components(input)?;
        if frac_part.len() > usize::from(MAX_NUMERIC_SCALE) {
            let scale = u16::try_from(frac_part.len()).unwrap_or(u16::MAX);
            return Err(PgWireError::ScaleOutOfRange {
                scale,
                max: MAX_NUMERIC_SCALE,
            });
        }
        let mut abs: u128 = 0;
        for byte in int_part.bytes().chain(frac_part.bytes()) {
            let digit = u128::from(byte - b'0');
            abs = abs
                .checked_mul(10)
                .and_then(|v| v.checked_add(digit))
                .ok_or_else(|| PgWireError::Overflow {
                    detail: format!("十进制值超出 i128 范围: {input}"),
                })?;
        }
        let mantissa = signed_i128_from_magnitude(abs, is_negative)?;
        let scale = u8::try_from(frac_part.len()).map_err(|_| PgWireError::ScaleOutOfRange {
            scale: u16::MAX,
            max: MAX_NUMERIC_SCALE,
        })?;
        Ok(Self { mantissa, scale })
    }
}

impl fmt::Display for PgNumericWire {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical_decimal_string())
    }
}

impl FromStr for PgNumericWire {
    type Err = PgWireError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::from_canonical_str(s)
    }
}

impl ToSql for PgNumericWire {
    fn to_sql(
        &self,
        _ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        if self.scale > MAX_NUMERIC_SCALE {
            return Err(Box::new(PgWireError::ScaleOutOfRange {
                scale: u16::from(self.scale),
                max: MAX_NUMERIC_SCALE,
            }));
        }
        let dscale = u16::from(self.scale);
        if self.mantissa == 0 {
            out.put_u16(0);
            out.put_i16(0);
            out.put_u16(NUMERIC_SIGN_POS);
            out.put_u16(dscale);
            return Ok(IsNull::No);
        }

        let sign = if self.mantissa < 0 {
            NUMERIC_SIGN_NEG
        } else {
            NUMERIC_SIGN_POS
        };
        let abs = self.mantissa.unsigned_abs();
        let pow10 = 10_u128.pow(u32::from(self.scale));
        let mut int_part = abs / pow10;
        let frac_part = abs % pow10;

        let mut int_digits = Vec::with_capacity(10);
        while int_part > 0 {
            let rem = (int_part % NUMERIC_NBASE) as u16;
            int_digits.push(rem);
            int_part /= NUMERIC_NBASE;
        }
        int_digits.reverse();

        let frac_groups = usize::from(self.scale.div_ceil(4));
        let pad_zeros = frac_groups * 4 - usize::from(self.scale);
        let mut scaled_frac = frac_part * 10_u128.pow(pad_zeros as u32);
        let mut frac_digits = vec![0_u16; frac_groups];
        for slot in frac_digits.iter_mut().rev() {
            *slot = (scaled_frac % NUMERIC_NBASE) as u16;
            scaled_frac /= NUMERIC_NBASE;
        }

        let mut weight = i16::try_from(int_digits.len()).map_err(|_| {
            Box::new(PgWireError::Overflow {
                detail: "整数 base-10000 组数超出 i16".into(),
            }) as Box<dyn Error + Sync + Send>
        })? - 1;

        let mut digits = Vec::with_capacity(int_digits.len() + frac_digits.len());
        digits.extend_from_slice(&int_digits);
        digits.extend_from_slice(&frac_digits);

        let mut start = 0;
        while start < digits.len() && digits[start] == 0 {
            start += 1;
            weight -= 1;
        }
        let mut end = digits.len();
        while end > start && digits[end - 1] == 0 {
            end -= 1;
        }
        let trimmed = &digits[start..end];

        let ndigits = u16::try_from(trimmed.len()).map_err(|_| {
            Box::new(PgWireError::Overflow {
                detail: "base-10000 组数超出 u16".into(),
            }) as Box<dyn Error + Sync + Send>
        })?;
        out.put_u16(ndigits);
        out.put_i16(weight);
        out.put_u16(sign);
        out.put_u16(dscale);
        for &digit in trimmed {
            out.put_u16(digit);
        }
        Ok(IsNull::No)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }

    to_sql_checked!();
}

impl<'a> FromSql<'a> for PgNumericWire {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        decode_pg_numeric_wire(raw).map_err(|err| Box::new(err) as Box<dyn Error + Sync + Send>)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

/// 任意精度十进制文本载体（用于承接 `bea.rs` `NUMERIC(76, 28)` 等超 `i128` 历史列）。
///
/// 始终拒绝 `NaN` / `+Infinity` / `-Infinity` 与非十进制垃圾输入，同时支持
/// PostgreSQL `Type::NUMERIC` 二进制协议的无损编解码。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PgNumericText(String);

impl PgNumericText {
    /// 校验并构造 [`PgNumericText`]，拒绝 `NaN` / `Infinity` 与非法十进制格式。
    ///
    /// # Errors
    ///
    /// 返回 [`PgWireError::SpecialValueNotAllowed`] 或 [`PgWireError::InvalidDecimalString`]。
    pub fn try_new(value: impl Into<String>) -> Result<Self, PgWireError> {
        let text = value.into();
        let _ = parse_decimal_components(&text)?;
        Ok(Self(text))
    }

    /// 返回内部十进制字符串切片。
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// 取出内部 `String`。
    #[must_use]
    pub fn into_inner(self) -> String {
        self.0
    }
}

impl fmt::Display for PgNumericText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl AsRef<str> for PgNumericText {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl FromStr for PgNumericText {
    type Err = PgWireError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::try_new(s)
    }
}

impl ToSql for PgNumericText {
    fn to_sql(
        &self,
        _ty: &Type,
        out: &mut BytesMut,
    ) -> Result<IsNull, Box<dyn Error + Sync + Send>> {
        encode_decimal_text_to_pg_numeric(&self.0, out)
            .map_err(|err| Box::new(err) as Box<dyn Error + Sync + Send>)?;
        Ok(IsNull::No)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }

    to_sql_checked!();
}

impl<'a> FromSql<'a> for PgNumericText {
    fn from_sql(_ty: &Type, raw: &'a [u8]) -> Result<Self, Box<dyn Error + Sync + Send>> {
        let text = decode_pg_numeric_to_text(raw)
            .map_err(|err| Box::new(err) as Box<dyn Error + Sync + Send>)?;
        Ok(Self(text))
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

/// 校验 Unix 纳秒时间戳能否无损落入 PostgreSQL 6 位微秒时间戳列。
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

/// 解析后的 PostgreSQL `NUMERIC` 二进制头部与 base-10000 数字组。
struct ParsedPgNumeric {
    weight: i16,
    is_negative: bool,
    dscale: u16,
    digits: Vec<u16>,
}

/// 解析 PostgreSQL `NUMERIC` 二进制帧，拒绝特殊值、非法符号与越界数字组。
fn parse_pg_numeric_frame(raw: &[u8]) -> Result<ParsedPgNumeric, PgWireError> {
    if raw.len() < NUMERIC_HEADER_LEN {
        return Err(PgWireError::InvalidWireFormat {
            detail: format!("缓冲区长度 {} 小于 8 字节包头", raw.len()),
        });
    }
    let ndigits_i16 = i16::from_be_bytes([raw[0], raw[1]]);
    let weight = i16::from_be_bytes([raw[2], raw[3]]);
    let sign = u16::from_be_bytes([raw[4], raw[5]]);
    let dscale = u16::from_be_bytes([raw[6], raw[7]]);

    let is_negative = match sign {
        NUMERIC_SIGN_POS => false,
        NUMERIC_SIGN_NEG => true,
        NUMERIC_SIGN_NAN => {
            return Err(PgWireError::SpecialValueNotAllowed { kind: "NaN" });
        }
        NUMERIC_SIGN_PINF => {
            return Err(PgWireError::SpecialValueNotAllowed { kind: "+Infinity" });
        }
        NUMERIC_SIGN_NINF => {
            return Err(PgWireError::SpecialValueNotAllowed { kind: "-Infinity" });
        }
        other => {
            return Err(PgWireError::InvalidWireFormat {
                detail: format!("未知 sign 标志位: 0x{other:04X}"),
            });
        }
    };

    if ndigits_i16 < 0 {
        return Err(PgWireError::InvalidWireFormat {
            detail: format!("ndigits 不能为负: {ndigits_i16}"),
        });
    }
    let ndigits = usize::try_from(ndigits_i16).map_err(|_| PgWireError::InvalidWireFormat {
        detail: format!("ndigits 非法: {ndigits_i16}"),
    })?;
    let expected_len = ndigits
        .checked_mul(2)
        .and_then(|n| n.checked_add(NUMERIC_HEADER_LEN))
        .ok_or_else(|| PgWireError::InvalidWireFormat {
            detail: "ndigits 长度计算溢出".into(),
        })?;
    if raw.len() != expected_len {
        return Err(PgWireError::InvalidWireFormat {
            detail: format!(
                "期望 {expected_len} 字节（ndigits={ndigits}），实际 {} 字节",
                raw.len()
            ),
        });
    }

    let mut digits = Vec::with_capacity(ndigits);
    for chunk in raw[NUMERIC_HEADER_LEN..].as_chunks::<2>().0 {
        let digit = u16::from_be_bytes([chunk[0], chunk[1]]);
        if digit >= NUMERIC_NBASE_U16 {
            return Err(PgWireError::InvalidWireFormat {
                detail: format!("base-10000 数字组越界: {digit}"),
            });
        }
        digits.push(digit);
    }

    Ok(ParsedPgNumeric {
        weight,
        is_negative,
        dscale,
        digits,
    })
}

/// 将 PostgreSQL `NUMERIC` 二进制帧解码为 [`PgNumericWire`]。
fn decode_pg_numeric_wire(raw: &[u8]) -> Result<PgNumericWire, PgWireError> {
    let parsed = parse_pg_numeric_frame(raw)?;
    if parsed.dscale > u16::from(MAX_NUMERIC_SCALE) {
        return Err(PgWireError::ScaleOutOfRange {
            scale: parsed.dscale,
            max: MAX_NUMERIC_SCALE,
        });
    }
    let scale = parsed.dscale as u8;
    if parsed.digits.is_empty() || parsed.digits.iter().all(|&d| d == 0) {
        return Ok(PgNumericWire { mantissa: 0, scale });
    }

    let mut abs: u128 = 0;
    for (idx, &digit) in parsed.digits.iter().enumerate() {
        if digit == 0 {
            continue;
        }
        let idx_i32 = i32::try_from(idx).map_err(|_| PgWireError::Overflow {
            detail: "数字组下标超出 i32".into(),
        })?;
        let group_weight = i32::from(parsed.weight) - idx_i32;
        let exp10 = group_weight
            .checked_mul(4)
            .and_then(|v| v.checked_add(i32::from(scale)))
            .ok_or_else(|| PgWireError::Overflow {
                detail: "十进制幂次计算溢出".into(),
            })?;

        let term: u128 = if exp10 >= 0 {
            if exp10 > 38 {
                return Err(PgWireError::Overflow {
                    detail: format!("数值量级 10^{exp10} 超出 i128 表示范围"),
                });
            }
            let factor = 10_u128.pow(exp10 as u32);
            u128::from(digit)
                .checked_mul(factor)
                .ok_or_else(|| PgWireError::Overflow {
                    detail: "尾数乘法超出 u128 范围".into(),
                })?
        } else if exp10 <= -4 {
            return Err(PgWireError::InvalidWireFormat {
                detail: format!(
                    "存在超出 dscale={scale} 的非零小数位（group_weight={group_weight}, digit={digit}）"
                ),
            });
        } else {
            let divisor = 10_u16.pow((-exp10) as u32);
            if digit % divisor != 0 {
                return Err(PgWireError::InvalidWireFormat {
                    detail: format!("小数尾组 {digit} 在 dscale={scale} 下存在非零截断余数"),
                });
            }
            u128::from(digit / divisor)
        };

        abs = abs.checked_add(term).ok_or_else(|| PgWireError::Overflow {
            detail: "尾数累加超出 u128 范围".into(),
        })?;
    }

    let mantissa = signed_i128_from_magnitude(abs, parsed.is_negative)?;
    Ok(PgNumericWire { mantissa, scale })
}

/// 将 PostgreSQL `NUMERIC` 二进制帧解码为任意精度十进制字符串。
fn decode_pg_numeric_to_text(raw: &[u8]) -> Result<String, PgWireError> {
    let parsed = parse_pg_numeric_frame(raw)?;
    if parsed.dscale > PG_MAX_DSCALE {
        return Err(PgWireError::InvalidWireFormat {
            detail: format!(
                "dscale={} 超出 PostgreSQL 协议上限 {PG_MAX_DSCALE}",
                parsed.dscale
            ),
        });
    }
    let dscale = usize::from(parsed.dscale);

    // 剥离前导零与尾随零数字组。
    let mut start = 0;
    let mut weight = i32::from(parsed.weight);
    while start < parsed.digits.len() && parsed.digits[start] == 0 {
        start += 1;
        weight -= 1;
    }
    let mut end = parsed.digits.len();
    while end > start && parsed.digits[end - 1] == 0 {
        end -= 1;
    }
    let digits = &parsed.digits[start..end];

    if digits.is_empty() {
        return if dscale == 0 {
            Ok("0".to_string())
        } else {
            Ok(format!("0.{}", "0".repeat(dscale)))
        };
    }

    let mut out = String::new();
    if parsed.is_negative {
        out.push('-');
    }

    let first_frac_idx = if weight >= 0 {
        let int_group_count = usize::try_from(weight + 1).map_err(|_| PgWireError::Overflow {
            detail: "weight 转换失败".into(),
        })?;
        // 首位非零组不补前导零，其余整数位每组固定 4 位。
        let first = digits[0];
        let _ = fmt::Write::write_fmt(&mut out, format_args!("{first}"));
        for i in 1..int_group_count {
            let d = digits.get(i).copied().unwrap_or(0);
            let _ = fmt::Write::write_fmt(&mut out, format_args!("{d:04}"));
        }
        int_group_count
    } else {
        out.push('0');
        0
    };

    let has_frac_digits = first_frac_idx < digits.len();
    if dscale == 0 {
        if has_frac_digits {
            return Err(PgWireError::InvalidWireFormat {
                detail: "dscale=0 但存在非零小数数字组".into(),
            });
        }
        return Ok(out);
    }

    if weight < 0 {
        let leading_zero_groups =
            usize::try_from(-weight - 1).map_err(|_| PgWireError::Overflow {
                detail: "负 weight 转换失败".into(),
            })?;
        if leading_zero_groups.saturating_mul(4) >= dscale {
            return Err(PgWireError::InvalidWireFormat {
                detail: format!("非零小数数字组位于 dscale={dscale} 之外"),
            });
        }
    }

    let mut frac = String::with_capacity(dscale + 4);
    if weight < -1 {
        let leading_zero_groups = (-weight - 1) as usize;
        for _ in 0..leading_zero_groups {
            frac.push_str("0000");
        }
    }
    if has_frac_digits {
        for &d in &digits[first_frac_idx..] {
            let _ = fmt::Write::write_fmt(&mut frac, format_args!("{d:04}"));
        }
    }

    if frac.len() > dscale {
        if frac.as_bytes()[dscale..].iter().any(|&b| b != b'0') {
            return Err(PgWireError::InvalidWireFormat {
                detail: format!("小数部分存在超出 dscale={dscale} 的非零位"),
            });
        }
        frac.truncate(dscale);
    } else if frac.len() < dscale {
        for _ in 0..(dscale - frac.len()) {
            frac.push('0');
        }
    }

    out.push('.');
    out.push_str(&frac);
    Ok(out)
}

/// 将已校验的任意精度十进制字符串编码为 PostgreSQL `NUMERIC` 二进制帧。
fn encode_decimal_text_to_pg_numeric(input: &str, out: &mut BytesMut) -> Result<(), PgWireError> {
    let (is_negative, int_part, frac_part) = parse_decimal_components(input)?;
    let dscale = u16::try_from(frac_part.len()).map_err(|_| PgWireError::Overflow {
        detail: "小数位数超出 u16".into(),
    })?;
    if dscale > PG_MAX_DSCALE {
        return Err(PgWireError::Overflow {
            detail: format!("dscale={dscale} 超出 PostgreSQL 协议上限 {PG_MAX_DSCALE}"),
        });
    }

    let int_trimmed = int_part.trim_start_matches('0');
    let mut int_digits = Vec::with_capacity(int_trimmed.len().div_ceil(4));
    if !int_trimmed.is_empty() {
        let rem = int_trimmed.len() % 4;
        let mut idx = 0;
        if rem != 0 {
            int_digits.push(parse_ascii_group(&int_trimmed.as_bytes()[..rem]));
            idx = rem;
        }
        while idx < int_trimmed.len() {
            int_digits.push(parse_ascii_group(&int_trimmed.as_bytes()[idx..idx + 4]));
            idx += 4;
        }
    }

    let mut frac_digits = Vec::with_capacity(frac_part.len().div_ceil(4));
    let frac_bytes = frac_part.as_bytes();
    let mut idx = 0;
    while idx < frac_bytes.len() {
        let end = (idx + 4).min(frac_bytes.len());
        let mut value = parse_ascii_group(&frac_bytes[idx..end]);
        let missing = 4 - (end - idx);
        for _ in 0..missing {
            value *= 10;
        }
        frac_digits.push(value);
        idx += 4;
    }

    let mut weight = i32::try_from(int_digits.len()).map_err(|_| PgWireError::Overflow {
        detail: "整数数字组数量溢出".into(),
    })? - 1;

    let mut digits = Vec::with_capacity(int_digits.len() + frac_digits.len());
    digits.extend_from_slice(&int_digits);
    digits.extend_from_slice(&frac_digits);

    let mut start = 0;
    while start < digits.len() && digits[start] == 0 {
        start += 1;
        weight -= 1;
    }
    let mut end = digits.len();
    while end > start && digits[end - 1] == 0 {
        end -= 1;
    }
    let trimmed = &digits[start..end];

    if trimmed.is_empty() {
        out.put_u16(0);
        out.put_i16(0);
        out.put_u16(NUMERIC_SIGN_POS);
        out.put_u16(dscale);
        return Ok(());
    }

    let ndigits = i16::try_from(trimmed.len()).map_err(|_| PgWireError::Overflow {
        detail: "base-10000 数字组数超出 i16::MAX".into(),
    })?;
    let weight_i16 = i16::try_from(weight).map_err(|_| PgWireError::Overflow {
        detail: format!("weight={weight} 超出 i16 范围"),
    })?;
    let sign = if is_negative {
        NUMERIC_SIGN_NEG
    } else {
        NUMERIC_SIGN_POS
    };

    out.put_i16(ndigits);
    out.put_i16(weight_i16);
    out.put_u16(sign);
    out.put_u16(dscale);
    for &digit in trimmed {
        out.put_u16(digit);
    }
    Ok(())
}

/// 将 1..=4 位 ASCII 数字切片转为 `u16`（调用方已校验全为 ASCII 数字）。
fn parse_ascii_group(bytes: &[u8]) -> u16 {
    let mut value: u16 = 0;
    for &b in bytes {
        value = value * 10 + u16::from(b - b'0');
    }
    value
}

/// 校验并拆分规范十进制字符串为 `(is_negative, int_part, frac_part)`。
fn parse_decimal_components(input: &str) -> Result<(bool, &str, &str), PgWireError> {
    if input.is_empty() {
        return Err(PgWireError::InvalidDecimalString {
            detail: "输入不能为空".into(),
        });
    }
    if input.bytes().any(|b| b.is_ascii_whitespace()) {
        return Err(PgWireError::InvalidDecimalString {
            detail: format!("不允许包含空白字符: {input:?}"),
        });
    }

    if let Some(kind) = detect_special_decimal_literal(input) {
        return Err(PgWireError::SpecialValueNotAllowed { kind });
    }

    let (is_negative, body) = if let Some(rest) = input.strip_prefix('-') {
        (true, rest)
    } else if let Some(rest) = input.strip_prefix('+') {
        (false, rest)
    } else {
        (false, input)
    };

    let (int_part, frac_part) = match body.split_once('.') {
        Some((int_s, frac_s)) => {
            if int_s.is_empty() || frac_s.is_empty() {
                return Err(PgWireError::InvalidDecimalString {
                    detail: format!("小数点前后均须有数字: {input:?}"),
                });
            }
            (int_s, frac_s)
        }
        None => {
            if body.is_empty() {
                return Err(PgWireError::InvalidDecimalString {
                    detail: format!("缺少数字主体: {input:?}"),
                });
            }
            (body, "")
        }
    };

    if !int_part.bytes().all(|b| b.is_ascii_digit())
        || !frac_part.bytes().all(|b| b.is_ascii_digit())
    {
        return Err(PgWireError::InvalidDecimalString {
            detail: format!("仅允许 ASCII 数字与单个小数点: {input:?}"),
        });
    }

    Ok((is_negative, int_part, frac_part))
}

/// 识别大小写不敏感的 `NaN` / `Inf` / `Infinity` 特殊值字面量。
fn detect_special_decimal_literal(input: &str) -> Option<&'static str> {
    if input.eq_ignore_ascii_case("nan")
        || input.eq_ignore_ascii_case("+nan")
        || input.eq_ignore_ascii_case("-nan")
    {
        return Some("NaN");
    }
    if input.eq_ignore_ascii_case("inf")
        || input.eq_ignore_ascii_case("+inf")
        || input.eq_ignore_ascii_case("infinity")
        || input.eq_ignore_ascii_case("+infinity")
    {
        return Some("+Infinity");
    }
    if input.eq_ignore_ascii_case("-inf") || input.eq_ignore_ascii_case("-infinity") {
        return Some("-Infinity");
    }
    None
}

/// 将 `(magnitude: u128, is_negative: bool)` 安全转换为 `i128`（精确支持 `i128::MIN`）。
fn signed_i128_from_magnitude(abs: u128, is_negative: bool) -> Result<i128, PgWireError> {
    if abs == 0 {
        return Ok(0);
    }
    if !is_negative {
        i128::try_from(abs).map_err(|_| PgWireError::Overflow {
            detail: format!("正数尾数 {abs} 超出 i128::MAX"),
        })
    } else {
        let min_mag = i128::MIN.unsigned_abs();
        if abs == min_mag {
            Ok(i128::MIN)
        } else if abs < min_mag {
            Ok(-(abs as i128))
        } else {
            Err(PgWireError::Overflow {
                detail: format!("负数尾数 -{abs} 超出 i128::MIN"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode_raw_pg_numeric(
        ndigits: i16,
        weight: i16,
        sign: u16,
        dscale: u16,
        digits: &[u16],
    ) -> Vec<u8> {
        let mut buf = BytesMut::with_capacity(8 + digits.len() * 2);
        buf.put_i16(ndigits);
        buf.put_i16(weight);
        buf.put_u16(sign);
        buf.put_u16(dscale);
        for &d in digits {
            buf.put_u16(d);
        }
        buf.to_vec()
    }

    fn roundtrip_wire(val: PgNumericWire) -> PgNumericWire {
        let mut buf = BytesMut::new();
        let is_null = val.to_sql(&Type::NUMERIC, &mut buf).expect("to_sql 应成功");
        assert!(matches!(is_null, IsNull::No));
        PgNumericWire::from_sql(&Type::NUMERIC, &buf).expect("from_sql 应成功")
    }

    #[test]
    fn try_new_enforces_max_scale() {
        for scale in 0..=MAX_NUMERIC_SCALE {
            let wire = PgNumericWire::try_new(42, scale).expect("合法 scale");
            assert_eq!(wire.mantissa(), 42);
            assert_eq!(wire.scale(), scale);
        }
        assert_eq!(
            PgNumericWire::try_new(1, 19),
            Err(PgWireError::ScaleOutOfRange { scale: 19, max: 18 })
        );
        assert_eq!(
            PgNumericWire::try_new(0, u8::MAX),
            Err(PgWireError::ScaleOutOfRange {
                scale: u16::from(u8::MAX),
                max: 18,
            })
        );
    }

    #[test]
    fn canonical_string_roundtrip_and_formatting() {
        let cases = [
            (0_i128, 0_u8, "0"),
            (0, 2, "0.00"),
            (0, 18, "0.000000000000000000"),
            (-1, 0, "-1"),
            (1, 0, "1"),
            (-5, 3, "-0.005"),
            (12, 2, "0.12"),
            (12, 6, "0.000012"),
            (-123_456, 2, "-1234.56"),
            (1, 18, "0.000000000000000001"),
            (-1, 18, "-0.000000000000000001"),
            (i128::MAX, 0, "170141183460469231731687303715884105727"),
            (i128::MIN, 0, "-170141183460469231731687303715884105728"),
            (i128::MAX, 18, "170141183460469231731.687303715884105727"),
            (i128::MIN, 18, "-170141183460469231731.687303715884105728"),
        ];
        for (mantissa, scale, expected) in cases {
            let wire = PgNumericWire::try_new(mantissa, scale).expect("构造成功");
            assert_eq!(wire.to_canonical_decimal_string(), expected);
            assert_eq!(wire.to_string(), expected);
            let parsed = PgNumericWire::from_canonical_str(expected).expect("解析成功");
            assert_eq!(parsed, wire);
        }

        // `-0.00` 归一化为 mantissa = 0，保留 scale = 2。
        let neg_zero = PgNumericWire::from_canonical_str("-0.00").expect("-0.00 合法");
        assert_eq!(neg_zero.mantissa(), 0);
        assert_eq!(neg_zero.scale(), 2);
        // 支持显式正号。
        assert_eq!(
            PgNumericWire::from_canonical_str("+12.34").expect("+12.34 合法"),
            PgNumericWire::try_new(1234, 2).expect("构造")
        );
    }

    #[test]
    fn from_canonical_str_rejects_special_and_invalid_inputs() {
        for special in [
            "NaN",
            "nan",
            "+NaN",
            "-NaN",
            "Inf",
            "+Inf",
            "-Inf",
            "Infinity",
            "-Infinity",
        ] {
            assert!(
                matches!(
                    PgNumericWire::from_canonical_str(special),
                    Err(PgWireError::SpecialValueNotAllowed { .. })
                ),
                "必须拒绝特殊值: {special}"
            );
        }
        for bad in [
            "", " ", " 1", "1 ", "+", "-", ".", ".5", "5.", "1e5", "1_000", "1.2.3", "abc",
        ] {
            assert!(
                matches!(
                    PgNumericWire::from_canonical_str(bad),
                    Err(PgWireError::InvalidDecimalString { .. })
                ),
                "必须拒绝非法字符串: {bad:?}"
            );
        }
        assert!(matches!(
            PgNumericWire::from_canonical_str("0.0000000000000000001"),
            Err(PgWireError::ScaleOutOfRange { scale: 19, max: 18 })
        ));
        assert!(matches!(
            PgNumericWire::from_canonical_str("170141183460469231731687303715884105728"),
            Err(PgWireError::Overflow { .. })
        ));
        assert!(matches!(
            PgNumericWire::from_canonical_str("-170141183460469231731687303715884105729"),
            Err(PgWireError::Overflow { .. })
        ));
    }

    #[test]
    fn pg_binary_roundtrip_covers_extremes_weights_and_all_scales() {
        let mantissas = [
            0_i128,
            1,
            -1,
            9,
            -9,
            10,
            -10,
            9_999,
            10_000,
            -10_000,
            10_001,
            123_456_789,
            -123_456_789,
            1_000_000_000_000_000_000,
            -1_000_000_000_000_000_000,
            i128::MAX - 1,
            i128::MAX,
            i128::MIN + 1,
            i128::MIN,
        ];
        for &mantissa in &mantissas {
            for scale in 0..=MAX_NUMERIC_SCALE {
                let wire = PgNumericWire::try_new(mantissa, scale).expect("构造成功");
                let decoded = roundtrip_wire(wire);
                assert_eq!(
                    decoded, wire,
                    "roundtrip 不一致: mantissa={mantissa}, scale={scale}"
                );
            }
        }
    }

    #[test]
    fn pg_binary_encoding_matches_postgres_base10000_vectors() {
        // 0 (scale=2) -> ndigits=0, weight=0, sign=0x0000, dscale=2
        let mut buf = BytesMut::new();
        PgNumericWire::try_new(0, 2)
            .expect("0.00")
            .to_sql(&Type::NUMERIC, &mut buf)
            .expect("encode");
        assert_eq!(
            buf.as_ref(),
            encode_raw_pg_numeric(0, 0, NUMERIC_SIGN_POS, 2, &[])
        );

        // 12345.6789 -> ndigits=3, weight=1, sign=0x0000, dscale=4, digits=[1, 2345, 6789]
        buf.clear();
        PgNumericWire::try_new(123_456_789, 4)
            .expect("12345.6789")
            .to_sql(&Type::NUMERIC, &mut buf)
            .expect("encode");
        assert_eq!(
            buf.as_ref(),
            encode_raw_pg_numeric(3, 1, NUMERIC_SIGN_POS, 4, &[1, 2345, 6789])
        );

        // 0.000012 -> ndigits=1, weight=-2, sign=0x0000, dscale=6, digits=[1200]
        buf.clear();
        PgNumericWire::try_new(12, 6)
            .expect("0.000012")
            .to_sql(&Type::NUMERIC, &mut buf)
            .expect("encode");
        assert_eq!(
            buf.as_ref(),
            encode_raw_pg_numeric(1, -2, NUMERIC_SIGN_POS, 6, &[1200])
        );

        // -10000.00 -> ndigits=1, weight=1, sign=0x4000, dscale=2, digits=[1]
        buf.clear();
        PgNumericWire::try_new(-1_000_000, 2)
            .expect("-10000.00")
            .to_sql(&Type::NUMERIC, &mut buf)
            .expect("encode");
        assert_eq!(
            buf.as_ref(),
            encode_raw_pg_numeric(1, 1, NUMERIC_SIGN_NEG, 2, &[1])
        );
    }

    #[test]
    fn pg_binary_from_sql_rejects_nan_inf_scale_overflow_and_corrupt_frames() {
        // NaN (0xC000)
        let nan = encode_raw_pg_numeric(0, 0, NUMERIC_SIGN_NAN, 0, &[]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &nan).is_err());

        // +Inf (0xD000)
        let pinf = encode_raw_pg_numeric(0, 0, NUMERIC_SIGN_PINF, 0, &[]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &pinf).is_err());

        // -Inf (0xF000)
        let ninf = encode_raw_pg_numeric(0, 0, NUMERIC_SIGN_NINF, 0, &[]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &ninf).is_err());

        // 未知 sign
        let bad_sign = encode_raw_pg_numeric(0, 0, 0x8000, 0, &[]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &bad_sign).is_err());

        // dscale > 18
        let bad_scale = encode_raw_pg_numeric(1, -5, NUMERIC_SIGN_POS, 19, &[1000]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &bad_scale).is_err());

        // 尾数超出 i128::MAX（2^127 = 170141183460469231731687303715884105728）
        let i128_max_plus_one = encode_raw_pg_numeric(
            10,
            9,
            NUMERIC_SIGN_POS,
            0,
            &[170, 1411, 8346, 469, 2317, 3168, 7303, 7158, 8410, 5728],
        );
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &i128_max_plus_one).is_err());

        // 负数恰好等于 i128::MIN（-2^127）必须成功，再减 1 必须拒绝。
        let i128_min_raw = encode_raw_pg_numeric(
            10,
            9,
            NUMERIC_SIGN_NEG,
            0,
            &[170, 1411, 8346, 469, 2317, 3168, 7303, 7158, 8410, 5728],
        );
        assert_eq!(
            PgNumericWire::from_sql(&Type::NUMERIC, &i128_min_raw).expect("i128::MIN 合法"),
            PgNumericWire::try_new(i128::MIN, 0).expect("构造")
        );
        let i128_min_minus_one = encode_raw_pg_numeric(
            10,
            9,
            NUMERIC_SIGN_NEG,
            0,
            &[170, 1411, 8346, 469, 2317, 3168, 7303, 7158, 8410, 5729],
        );
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &i128_min_minus_one).is_err());

        // 超大 weight 溢出
        let huge_weight = encode_raw_pg_numeric(1, 100, NUMERIC_SIGN_POS, 0, &[1]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &huge_weight).is_err());

        // 小数位非零截断（dscale=2 但 digits=[1234] 在 10^-4 处）
        let extra_frac = encode_raw_pg_numeric(1, -1, NUMERIC_SIGN_POS, 2, &[1234]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &extra_frac).is_err());

        // base-10000 数字组 >= 10000
        let bad_digit = encode_raw_pg_numeric(1, 0, NUMERIC_SIGN_POS, 0, &[10_000]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &bad_digit).is_err());

        // 负 ndigits / 截断缓冲区 / 多余尾部字节
        let neg_ndigits = encode_raw_pg_numeric(-1, 0, NUMERIC_SIGN_POS, 0, &[]);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &neg_ndigits).is_err());
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &[0, 0, 0]).is_err());
        let mut trailing = encode_raw_pg_numeric(0, 0, NUMERIC_SIGN_POS, 0, &[]);
        trailing.push(0xFF);
        assert!(PgNumericWire::from_sql(&Type::NUMERIC, &trailing).is_err());

        // accepts 仅匹配 Type::NUMERIC
        assert!(<PgNumericWire as ToSql>::accepts(&Type::NUMERIC));
        assert!(!<PgNumericWire as ToSql>::accepts(&Type::INT8));
        assert!(<PgNumericWire as FromSql>::accepts(&Type::NUMERIC));
        assert!(!<PgNumericWire as FromSql>::accepts(&Type::TEXT));
    }

    #[test]
    fn pg_numeric_text_supports_decimal_76_28_and_rejects_nan_inf() {
        // 48 位整数 + 28 位小数 = Decimal(76, 28)，远超 i128 范围。
        let huge_pos =
            "123456789012345678901234567890123456789012345678.1234567890123456789012345678";
        let huge_neg =
            "-987654321098765432109876543210987654321098765432.0000000000000000000000000001";
        let tiny = "0.0000000000000000000000000001";
        for value in [huge_pos, huge_neg, tiny, "0", "0.00", "10000.00", "-0.5"] {
            let text = PgNumericText::try_new(value).expect("合法大精度十进制");
            assert_eq!(text.as_str(), value);
            let mut buf = BytesMut::new();
            text.to_sql(&Type::NUMERIC, &mut buf).expect("编码成功");
            let decoded = PgNumericText::from_sql(&Type::NUMERIC, &buf).expect("解码成功");
            assert_eq!(decoded.as_str(), value);
        }

        for special in ["NaN", "nan", "Inf", "+Inf", "-Inf", "Infinity", "-Infinity"] {
            assert!(matches!(
                PgNumericText::try_new(special),
                Err(PgWireError::SpecialValueNotAllowed { .. })
            ));
        }

        // 二进制 NaN / +Inf / -Inf 对 PgNumericText 同样 fail-closed 拒绝。
        for sign in [NUMERIC_SIGN_NAN, NUMERIC_SIGN_PINF, NUMERIC_SIGN_NINF] {
            let frame = encode_raw_pg_numeric(0, 0, sign, 0, &[]);
            assert!(PgNumericText::from_sql(&Type::NUMERIC, &frame).is_err());
        }
    }

    #[test]
    fn check_pg_timestamp_lossless_detects_sub_microsecond_truncation() {
        assert_eq!(check_pg_timestamp_lossless(0), Ok(0));
        assert_eq!(check_pg_timestamp_lossless(1_000), Ok(1));
        assert_eq!(check_pg_timestamp_lossless(-1_000), Ok(-1));
        assert_eq!(
            check_pg_timestamp_lossless(1_700_000_000_123_456_000),
            Ok(1_700_000_000_123_456)
        );
        assert_eq!(
            check_pg_timestamp_lossless(i64::MAX - 807),
            Ok(9_223_372_036_854_775)
        );
        assert_eq!(
            check_pg_timestamp_lossless(i64::MIN + 808),
            Ok(-9_223_372_036_854_775)
        );

        for (bad, rem) in [
            (1_i64, 1_i64),
            (-1, -1),
            (999, 999),
            (-999, -999),
            (1_001, 1),
            (-1_500, -500),
            (i64::MAX, 807),
            (i64::MIN, -808),
        ] {
            assert_eq!(
                check_pg_timestamp_lossless(bad),
                Err(PgWireError::SubMicrosecondTruncation {
                    unix_ns: bad,
                    sub_micro_ns: rem,
                })
            );
        }
    }
}

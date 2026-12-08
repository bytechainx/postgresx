//! 任意精度十进制文本载体 [`PgNumericText`] 与 PostgreSQL `NUMERIC` 二进制无损编解码。

use std::error::Error;
use std::fmt;
use std::str::FromStr;

use bytes::{BufMut, BytesMut};
use tokio_postgres::types::{to_sql_checked, FromSql, IsNull, ToSql, Type};

use super::frame::{
    parse_ascii_group, parse_decimal_components, parse_pg_numeric_frame, NUMERIC_SIGN_NEG,
    NUMERIC_SIGN_POS, PG_MAX_DSCALE,
};
use super::PgWireError;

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

    if dscale == 0 {
        if first_frac_idx < digits.len() {
            return Err(PgWireError::InvalidWireFormat {
                detail: "dscale=0 但存在非零小数数字组".into(),
            });
        }
        return Ok(out);
    }

    let frac = format_numeric_fraction(digits, first_frac_idx, weight, dscale)?;
    out.push('.');
    out.push_str(&frac);
    Ok(out)
}

/// 将剥离前后零后的 base-10000 小数数字组按 `dscale` 精确展开，超精度非零位 fail-closed 拒绝。
fn format_numeric_fraction(
    digits: &[u16],
    first_frac_idx: usize,
    weight: i32,
    dscale: usize,
) -> Result<String, PgWireError> {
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
    if first_frac_idx < digits.len() {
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
    Ok(frac)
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

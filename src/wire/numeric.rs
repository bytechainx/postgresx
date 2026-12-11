//! 受限于 `scale <= 18` 与 `i128` 尾数的精确 `NUMERIC` 二进制 wire 载体与编解码。

use std::error::Error;
use std::fmt;
use std::str::FromStr;

use bytes::{BufMut, BytesMut};
use tokio_postgres::types::{to_sql_checked, FromSql, IsNull, ToSql, Type};

use super::frame::{
    parse_decimal_components, parse_pg_numeric_frame, signed_i128_from_magnitude, NumericSign,
    NUMERIC_NBASE, NUMERIC_SIGN_NEG, NUMERIC_SIGN_POS,
};
use super::PgWireError;

/// [`PgNumericWire`] 允许的最大十进制小数位数（对齐 `NUMERIC(38, 18)` 语义上限）。
pub const MAX_NUMERIC_SCALE: u8 = 18;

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
        let sign = if is_negative {
            NumericSign::Negative
        } else {
            NumericSign::Positive
        };
        let mantissa = signed_i128_from_magnitude(abs, sign)?;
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
        let int_part = abs / pow10;
        let frac_part = abs % pow10;

        let int_digits = integer_base10000_digits(int_part)?;

        let frac_groups_u8 = self.scale.div_ceil(4);
        let frac_groups = usize::from(frac_groups_u8);
        let pad_zeros = u32::from(frac_groups_u8 * 4 - self.scale);
        let mut scaled_frac = frac_part * 10_u128.pow(pad_zeros);
        let mut frac_digits = vec![0_u16; frac_groups];
        for slot in frac_digits.iter_mut().rev() {
            *slot = u16::try_from(scaled_frac % NUMERIC_NBASE).map_err(|_| {
                Box::<dyn Error + Sync + Send>::from(PgWireError::Overflow {
                    detail: "小数 base-10000 余数超出 u16".into(),
                })
            })?;
            scaled_frac /= NUMERIC_NBASE;
        }

        let mut weight = i16::try_from(int_digits.len()).map_err(|_| {
            Box::<dyn Error + Sync + Send>::from(PgWireError::Overflow {
                detail: "整数 base-10000 组数超出 i16".into(),
            })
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
            Box::<dyn Error + Sync + Send>::from(PgWireError::Overflow {
                detail: "base-10000 组数超出 u16".into(),
            })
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
        decode_pg_numeric_wire(raw).map_err(Into::into)
    }

    fn accepts(ty: &Type) -> bool {
        *ty == Type::NUMERIC
    }
}

fn integer_base10000_digits(mut int_part: u128) -> Result<Vec<u16>, PgWireError> {
    let mut int_digits = Vec::with_capacity(10);
    while int_part > 0 {
        let rem = u16::try_from(int_part % NUMERIC_NBASE).map_err(|_| PgWireError::Overflow {
            detail: "整数 base-10000 余数超出 u16".into(),
        })?;
        int_digits.push(rem);
        int_part /= NUMERIC_NBASE;
    }
    int_digits.reverse();
    Ok(int_digits)
}

/// 将 `PostgreSQL` `NUMERIC` 二进制帧解码为 [`PgNumericWire`]。
fn decode_pg_numeric_wire(raw: &[u8]) -> Result<PgNumericWire, PgWireError> {
    let parsed = parse_pg_numeric_frame(raw)?;
    if parsed.dscale > u16::from(MAX_NUMERIC_SCALE) {
        return Err(PgWireError::ScaleOutOfRange {
            scale: parsed.dscale,
            max: MAX_NUMERIC_SCALE,
        });
    }
    let scale = u8::try_from(parsed.dscale).map_err(|_| PgWireError::ScaleOutOfRange {
        scale: parsed.dscale,
        max: MAX_NUMERIC_SCALE,
    })?;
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
            let exp_u32 = u32::try_from(exp10).map_err(|_| PgWireError::Overflow {
                detail: format!("十进制幂次 {exp10} 转换失败"),
            })?;
            let factor = 10_u128.pow(exp_u32);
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
            let neg_exp_u32 = u32::try_from(-exp10).map_err(|_| PgWireError::Overflow {
                detail: format!("十进制负幂次 {exp10} 转换失败"),
            })?;
            let divisor = 10_u16.pow(neg_exp_u32);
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

    let sign = if parsed.is_negative {
        NumericSign::Negative
    } else {
        NumericSign::Positive
    };
    let mantissa = signed_i128_from_magnitude(abs, sign)?;
    Ok(PgNumericWire { mantissa, scale })
}

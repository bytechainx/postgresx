//! `PostgreSQL` `NUMERIC` base-10000 二进制帧解析与规范十进制文本校验原语。

use super::PgWireError;

/// `PostgreSQL` `NUMERIC` 二进制协议正数标志位。
pub(super) const NUMERIC_SIGN_POS: u16 = 0x0000;
/// `PostgreSQL` `NUMERIC` 二进制协议负数标志位。
pub(super) const NUMERIC_SIGN_NEG: u16 = 0x4000;
/// `PostgreSQL` `NUMERIC` 二进制协议 `NaN` 标志位。
pub(super) const NUMERIC_SIGN_NAN: u16 = 0xC000;
/// `PostgreSQL` `NUMERIC` 二进制协议 `+Infinity` 标志位。
pub(super) const NUMERIC_SIGN_PINF: u16 = 0xD000;
/// `PostgreSQL` `NUMERIC` 二进制协议 `-Infinity` 标志位。
pub(super) const NUMERIC_SIGN_NINF: u16 = 0xF000;
/// `PostgreSQL` `NUMERIC` 二进制协议基数（base-10000）。
pub(super) const NUMERIC_NBASE: u128 = 10_000;
/// `PostgreSQL` `NUMERIC` 二进制协议单组数字上限（不含）。
pub(super) const NUMERIC_NBASE_U16: u16 = 10_000;
/// `PostgreSQL` `NUMERIC` 协议 `dscale` 上限（14 位掩码 `0x3FFF`）。
pub(super) const PG_MAX_DSCALE: u16 = 0x3FFF;
/// `PostgreSQL` `NUMERIC` 二进制包头长度（`ndigits` + `weight` + `sign` + `dscale`）。
pub(super) const NUMERIC_HEADER_LEN: usize = 8;

/// 解析后的 `PostgreSQL` `NUMERIC` 二进制头部与 base-10000 数字组。
pub(super) struct ParsedPgNumeric {
    pub(super) weight: i16,
    pub(super) is_negative: bool,
    pub(super) dscale: u16,
    pub(super) digits: Vec<u16>,
}

/// 解析 `PostgreSQL` `NUMERIC` 二进制帧，拒绝特殊值、非法符号与越界数字组。
pub(super) fn parse_pg_numeric_frame(raw: &[u8]) -> Result<ParsedPgNumeric, PgWireError> {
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

/// 将 1..=4 位 ASCII 数字切片转为 `u16`（调用方已校验全为 ASCII 数字）。
pub(super) fn parse_ascii_group(bytes: &[u8]) -> u16 {
    let mut value: u16 = 0;
    for &b in bytes {
        value = value * 10 + u16::from(b - b'0');
    }
    value
}

/// 校验并拆分规范十进制字符串为 `(is_negative, int_part, frac_part)`。
pub(super) fn parse_decimal_components(input: &str) -> Result<(bool, &str, &str), PgWireError> {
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

    let (int_part, frac_part) = if let Some((int_s, frac_s)) = body.split_once('.') {
        if int_s.is_empty() || frac_s.is_empty() {
            return Err(PgWireError::InvalidDecimalString {
                detail: format!("小数点前后均须有数字: {input:?}"),
            });
        }
        (int_s, frac_s)
    } else {
        if body.is_empty() {
            return Err(PgWireError::InvalidDecimalString {
                detail: format!("缺少数字主体: {input:?}"),
            });
        }
        (body, "")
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

/// 数值符号标记（避免函数签名中出现布尔参数）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum NumericSign {
    Positive,
    Negative,
}

/// 将 `(magnitude: u128, sign: NumericSign)` 安全转换为 `i128`（精确支持 `i128::MIN`）。
pub(super) fn signed_i128_from_magnitude(
    abs: u128,
    sign: NumericSign,
) -> Result<i128, PgWireError> {
    if abs == 0 {
        return Ok(0);
    }
    match sign {
        NumericSign::Positive => i128::try_from(abs).map_err(|_| PgWireError::Overflow {
            detail: format!("正数尾数 {abs} 超出 i128::MAX"),
        }),
        NumericSign::Negative => {
            let min_mag = i128::MIN.unsigned_abs();
            match abs.cmp(&min_mag) {
                std::cmp::Ordering::Equal => Ok(i128::MIN),
                std::cmp::Ordering::Less => {
                    i128::try_from(abs)
                        .map(|val| -val)
                        .map_err(|_| PgWireError::Overflow {
                            detail: format!("负数尾数 -{abs} 超出 i128::MIN"),
                        })
                }
                std::cmp::Ordering::Greater => Err(PgWireError::Overflow {
                    detail: format!("负数尾数 -{abs} 超出 i128::MIN"),
                }),
            }
        }
    }
}

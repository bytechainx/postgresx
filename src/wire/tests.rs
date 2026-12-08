//! `wire` 模块单元测试：覆盖 `PgNumericWire`、`PgNumericText` 与微秒时间戳无损校验。

use bytes::{BufMut, BytesMut};
use tokio_postgres::types::{FromSql, IsNull, ToSql, Type};

use super::frame::{
    NUMERIC_SIGN_NAN, NUMERIC_SIGN_NEG, NUMERIC_SIGN_NINF, NUMERIC_SIGN_PINF, NUMERIC_SIGN_POS,
};
use super::{
    check_pg_timestamp_lossless, PgNumericText, PgNumericWire, PgWireError, MAX_NUMERIC_SCALE,
};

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
    let huge_pos = "123456789012345678901234567890123456789012345678.1234567890123456789012345678";
    let huge_neg = "-987654321098765432109876543210987654321098765432.0000000000000000000000000001";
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

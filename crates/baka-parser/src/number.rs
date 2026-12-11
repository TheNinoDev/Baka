//! Number parsing helpers shared by the lexer and the sandbox.
//!
//! Hexadecimal floats are the one numeral form whose conversion the reference
//! interpreter implements itself instead of delegating to the C library. Lua
//! 5.4's `lua_strx2number` deliberately keeps at most 30 significant digits in
//! a `double`, folds every further digit into the binary exponent and then
//! scales once with `ldexp`. That is *not* always the correctly rounded value
//! of the literal (a 34-digit literal can differ in its last place), but the
//! reference is the behaviour the engine must reproduce: a fold is accepted
//! only when the sandbox and the output agree with the reference. `lua_hex_float`
//! is a digit-for-digit port; `exact_hex_float` is the correctly rounded form
//! Luau's `tonumber` uses, which delegates to a C `strtod`.

/// The nearest `f64` to `significand * 2^exp2`.
///
/// `significand` holds the kept bits of the literal (at most 128) and
/// `sticky` records that non-zero bits were dropped below it. `exp2` is the
/// binary exponent applied to those bits. Rounding is round-to-nearest,
/// ties-to-even, and gradual underflow is modelled exactly, so this is the
/// correctly rounded `ldexp` of an integer significand.
pub fn scaled_to_f64(significand: u128, sticky: bool, exp2: i64) -> f64 {
    if significand == 0 {
        // The sticky flag is only set for digits dropped *after* a kept
        // non-zero digit, so a zero significand can never carry information.
        return 0.0;
    }
    let bits = (128 - significand.leading_zeros()) as i64;
    // floor(log2(value)), so the value is in [2^e, 2^(e+1)).
    // The exponent may have saturated while parsing a numeral with a huge
    // `p` exponent; saturate here too instead of overflowing the addition.
    let e = (bits - 1).saturating_add(exp2);
    if e > 1023 {
        return f64::INFINITY;
    }
    if e >= -1022 {
        // Normal result: keep 53 significand bits and round the rest once.
        let shift = bits - 53;
        let (q, exp_out) = if shift > 0 {
            let s = shift as u32;
            let kept = significand >> s;
            let rem = significand & ((1u128 << s) - 1);
            let half = 1u128 << (s - 1);
            // A sticky bit is below the remainder, so it only breaks an
            // exact tie upward.
            let up = rem > half || (rem == half && (sticky || kept & 1 == 1));
            (kept + up as u128, exp2 + shift)
        } else {
            // No rounding point: the significand is exact at this scale.
            // Dropped bits are strictly below the least significant bit of
            // the significand and cannot move it to another double here.
            (significand << (-shift as u32), exp2 + shift)
        };
        // `q` is at most 2^53, exactly representable, and the power of two is
        // exact in the normal range, so the product is the rounded value.
        return q as f64 * power_of_two(exp_out);
    }
    // Subnormal result (or zero): round the exact integer to a multiple of
    // 2^-1074, the smallest quantum, and scale by it.
    let shift = exp2.saturating_add(1074);
    let q = if shift >= 0 {
        // The value is an exact multiple of the quantum. It is below the
        // smallest normal, so the shifted integer fits in 52 bits.
        significand << (shift as u32)
    } else {
        // Anything below half a quantum rounds to zero; the clamp keeps a
        // saturated exponent from overflowing the shift width.
        let k = shift.saturating_neg().min(129);
        if k >= 128 {
            // The significand is smaller than half a quantum unless the
            // discarded part is exactly 2^127 (an even tie, which stays 0)
            // or a sticky bit puts it above that tie.
            if k == 128
                && (significand > (1u128 << 127) || (significand == (1u128 << 127) && sticky))
            {
                1
            } else {
                0
            }
        } else {
            let k = k as u32;
            let kept = significand >> k;
            let rem = significand & ((1u128 << k) - 1);
            let half = 1u128 << (k - 1);
            let up = rem > half || (rem == half && (sticky || kept & 1 == 1));
            kept + up as u128
        }
    };
    q as f64 * f64::from_bits(1)
}

/// `2^exp` for `-1074 <= exp <= 1023`, built from the bit pattern so it is
/// exact even at the subnormal boundary.
fn power_of_two(exp: i64) -> f64 {
    debug_assert!((-1074..=1023).contains(&exp));
    if exp >= -1022 {
        f64::from_bits(((exp + 1023) as u64) << 52)
    } else {
        f64::from_bits(1u64 << (exp + 1074))
    }
}

/// Split the optional `p`/`P` binary exponent off a hexadecimal numeral.
/// Returns the mantissa text and the exponent; `None` if the exponent is
/// present but malformed.
fn split_hex_exponent(text: &str) -> Option<(&str, i64)> {
    let Some(i) = text.find(['p', 'P']) else {
        return Some((text, 0));
    };
    let (mantissa, exp_text) = (&text[..i], &text[i + 1..]);
    let (neg, digits) = match exp_text.as_bytes().first() {
        Some(&b'-') => (true, &exp_text[1..]),
        Some(&b'+') => (false, &exp_text[1..]),
        _ => (false, exp_text),
    };
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value: i64 = 0;
    for b in digits.bytes() {
        value = value.saturating_mul(10).saturating_add((b - b'0') as i64);
    }
    Some((mantissa, if neg { -value } else { value }))
}

/// The value Lua 5.4 assigns to a hexadecimal float.
///
/// `text` is the numeral after `0x`: hexadecimal digits with at most one dot
/// and an optional `p` exponent. This reproduces `lua_strx2number`, including
/// its 30-significant-digit limit and the single final `ldexp`.
pub fn lua_hex_float(text: &str) -> Option<f64> {
    let (mantissa, exp2) = split_hex_exponent(text)?;
    let mut r = 0f64;
    // Number of significant digits (a digit is significant from the first
    // non-zero one, wherever it appears).
    let mut sigdig = 0u32;
    // Binary exponent correction: +1 per ignored significant digit, -1 per
    // digit after the dot. Multiplied by four at the end.
    let mut e: i64 = 0;
    let mut has_dot = false;
    let mut digits = 0usize;
    for c in mantissa.chars() {
        if c == '.' {
            // A second dot is a malformed numeral; the caller sees the
            // number end there, exactly like `lua_strx2number`.
            if has_dot {
                return None;
            }
            has_dot = true;
            continue;
        }
        let d = c.to_digit(16)?;
        digits += 1;
        if sigdig == 0 && d == 0 {
            // A leading zero is not significant: it adds nothing to the
            // accumulator and no exponent correction of its own.
        } else {
            sigdig += 1;
            if sigdig <= 30 {
                r = r * 16.0 + d as f64;
            } else {
                e += 1;
            }
        }
        if has_dot {
            e -= 1;
        }
    }
    if digits == 0 {
        return None;
    }
    let scale = e.saturating_mul(4).saturating_add(exp2);
    Some(scale_by_power_of_two(r, scale))
}

/// The correctly rounded value of a hexadecimal float.
///
/// `text` is the numeral after `0x`. A significand wider than 128 bits only
/// contributes a sticky bit and a positional shift, so the result is still
/// rounded exactly once. Luau's `tonumber` delegates to the C library, which
/// rounds correctly, so this is its model.
pub fn exact_hex_float(text: &str) -> Option<f64> {
    let (mantissa, exp) = split_hex_exponent(text)?;
    let (int_part, frac_part) = match mantissa.split_once('.') {
        Some((a, b)) => (a, b),
        None => (mantissa, ""),
    };
    if frac_part.contains('.') {
        return None;
    }
    let mut significand: u128 = 0;
    let mut kept_digits = 0usize;
    let mut dropped_digits = 0i64;
    let mut sticky = false;
    let mut push = |d: u32| {
        // Leading zeros have no value and no position of their own.
        if significand == 0 && d == 0 {
            return;
        }
        if kept_digits < 32 {
            significand = (significand << 4) | d as u128;
            kept_digits += 1;
        } else {
            dropped_digits += 1;
            sticky |= d != 0;
        }
    };
    let mut digits = 0usize;
    for c in int_part.chars() {
        push(c.to_digit(16)?);
        digits += 1;
    }
    let mut frac_digits = 0i64;
    for c in frac_part.chars() {
        push(c.to_digit(16)?);
        frac_digits += 1;
        digits += 1;
    }
    if digits == 0 {
        return None;
    }
    // The dropped digits sit four bits below each kept digit, so they move
    // the scale instead of the significand's precision.
    let scale = exp
        .saturating_sub(4 * frac_digits)
        .saturating_add(4 * dropped_digits);
    Some(scaled_to_f64(significand, sticky, scale))
}

/// `value * 2^exp` rounded once, for a non-negative finite `value`.
///
/// Decoding the significand of `value` and handing it to `scaled_to_f64`
/// avoids the two roundings of multiplying by an intermediate power of two,
/// which is what makes subnormal results come out wrong.
fn scale_by_power_of_two(value: f64, exp: i64) -> f64 {
    if value == 0.0 || !value.is_finite() {
        return value;
    }
    let bits = value.to_bits();
    let biased = ((bits >> 52) & 0x7ff) as i64;
    let frac = bits & ((1u64 << 52) - 1);
    let (significand, base_exp) = if biased == 0 {
        (frac as u128, -1074)
    } else {
        ((frac | (1u64 << 52)) as u128, biased - 1075)
    };
    let scaled = scaled_to_f64(significand, false, base_exp.saturating_add(exp));
    if bits >> 63 == 1 {
        -scaled
    } else {
        scaled
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subnormal_significands_round_once() {
        // 2 * 2^-1075 is exactly the minimum subnormal.
        assert_eq!(scaled_to_f64(2, false, -1075), f64::from_bits(1));
        // 1 * 2^-1075 is exactly half a quantum and rounds to even zero.
        assert_eq!(scaled_to_f64(1, false, -1075), 0.0);
        // 3 * 2^-1075 is 1.5 quanta and rounds to the even 2.
        assert_eq!(scaled_to_f64(3, false, -1075), f64::from_bits(2));
        // A sticky bit breaks the exact half-quantum tie upward.
        assert_eq!(scaled_to_f64(1, true, -1075), f64::from_bits(1));
        // Just above half a quantum rounds up.
        assert_eq!(
            scaled_to_f64((1u128 << 52) + 1, false, -1127),
            f64::from_bits(1)
        );
    }

    #[test]
    fn normal_rounding_is_nearest_even() {
        assert_eq!(scaled_to_f64(0x1f, false, -4), 1.9375);
        // Exactly halfway between 1.0 and the next double: the even
        // significand wins.
        assert_eq!(scaled_to_f64((1u128 << 53) + 1, false, -53), 1.0);
        // The same tie with a nonzero tail rounds up.
        assert_eq!(
            scaled_to_f64((1u128 << 53) + 1, true, -53),
            f64::from_bits(0x3ff0_0000_0000_0001)
        );
        // The tie below 2.0 rounds to the even 2.0.
        assert_eq!(scaled_to_f64((1u128 << 54) - 1, false, -53), 2.0);
    }

    #[test]
    fn overflow_saturates_to_infinity() {
        assert!(scaled_to_f64(1, false, 2000).is_infinite());
        assert_eq!(scaled_to_f64(1, false, -5000), 0.0);
        // A saturated exponent must not overflow the shift arithmetic.
        assert_eq!(scaled_to_f64(1, false, i64::MIN), 0.0);
        assert!(scaled_to_f64(u128::MAX, true, i64::MAX).is_infinite());
        assert_eq!(scaled_to_f64(u128::MAX, true, i64::MIN), 0.0);
        assert_eq!(scaled_to_f64((1u128 << 53) + 1, true, i64::MAX - 1), f64::INFINITY);
    }

    #[test]
    fn lua_conversion_matches_the_reference_at_the_thirty_digit_limit() {
        // Values checked against the reference `lua` 5.4.6 binary; `%a` was
        // converted to the exact bit pattern.
        // 30 digits are kept, the remaining tail is folded into the exponent.
        assert_eq!(
            lua_hex_float("1000000000000080000000000000000001p0"),
            Some(f64::from_bits(0x4830_0000_0000_0000))
        );
        // 30 significant f digits round to 2.0 on the way in.
        assert_eq!(lua_hex_float("1.ffffffffffffffffffffffffffffp0"), Some(2.0));
        // Four ignored digits shift the kept prefix and lose their value.
        assert_eq!(
            lua_hex_float("ffffffffffffffffffffffffffffffffp0"),
            Some(f64::from_bits(0x47f0_0000_0000_0000))
        );
        // Trailing digits below the quantum flush to zero.
        assert_eq!(
            lua_hex_float("0.0000000000000000000000000000000001p0"),
            Some(f64::from_bits(0x3770_0000_0000_0000))
        );
        // Subnormal boundary.
        assert_eq!(lua_hex_float("2p-1075"), Some(f64::from_bits(1)));
        assert_eq!(lua_hex_float("1p-1075"), Some(0.0));
        assert_eq!(lua_hex_float("1.8p-1075"), Some(f64::from_bits(1)));
    }

    #[test]
    fn exact_conversion_is_correctly_rounded() {
        // The correctly rounded value of the 34-digit literal keeps the
        // trailing factor, unlike the reference conversion above.
        assert_eq!(
            exact_hex_float("1000000000000080000000000000000001p0"),
            Some(f64::from_bits(0x4830_0000_0000_0001))
        );
        assert_eq!(exact_hex_float("2p-1075"), Some(f64::from_bits(1)));
        assert_eq!(exact_hex_float("1p-1075"), Some(0.0));
        assert_eq!(exact_hex_float("A.8p0"), Some(10.5));
    }

    #[test]
    fn malformed_numerals_are_rejected() {
        assert_eq!(lua_hex_float(""), None);
        assert_eq!(lua_hex_float("p4"), None);
        assert_eq!(lua_hex_float("1p"), None);
        assert_eq!(lua_hex_float("1.2.3p0"), None);
        assert_eq!(lua_hex_float("g"), None);
        assert_eq!(exact_hex_float("1p"), None);
        assert_eq!(exact_hex_float("1.2.3"), None);
    }

    #[test]
    fn saturated_exponents_saturate_instead_of_wrapping() {
        // The exponent digits saturate to i64::MAX; the value must be
        // infinity, not a wrapped shift that silently returns zero.
        assert!(lua_hex_float("1p9223372036854775807").unwrap().is_infinite());
        assert!(exact_hex_float("1p9223372036854775807").unwrap().is_infinite());
        assert_eq!(lua_hex_float("1p-9223372036854775808"), Some(0.0));
        assert_eq!(exact_hex_float("1p-9223372036854775808"), Some(0.0));
    }
}

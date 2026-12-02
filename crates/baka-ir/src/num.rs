//! Exact numeric semantics.
//!
//! Lua 5.4 compares an integer with a float without converting the integer to
//! `f64`: values above 2^53 have no exact float representation, and converting
//! them would make `9007199254740993 > 9007199254740992.0` false. The compiler
//! and the sandbox runtime share these helpers so that both sides agree with the
//! reference interpreter.

/// 2^63. Every `f64` at or above this magnitude is outside the integer range.
pub const MAX_INT_BOUND: f64 = 9_223_372_036_854_775_808.0;

/// Convert a float to an integer exactly when Lua would treat it as an integer
/// key or operand: the value is integral and lies in `[-2^63, 2^63)`.
pub fn float_to_int(f: f64) -> Option<i64> {
    if f.is_finite() && f.fract() == 0.0 && f >= -MAX_INT_BOUND && f < MAX_INT_BOUND {
        Some(f as i64)
    } else {
        None
    }
}

/// Lua `==` between an integer and a float.
pub fn int_eq_float(i: i64, f: f64) -> bool {
    float_to_int(f).is_some_and(|fi| fi == i)
}

/// Lua `<` between an integer and a float.
pub fn int_lt_float(i: i64, f: f64) -> bool {
    if f.is_nan() {
        return false;
    }
    if f >= MAX_INT_BOUND {
        return true;
    }
    if f < -MAX_INT_BOUND {
        return false;
    }
    let floor = f.floor();
    if f.fract() == 0.0 {
        i < floor as i64
    } else {
        i <= floor as i64
    }
}

/// Lua `<` between a float and an integer.
pub fn float_lt_int(f: f64, i: i64) -> bool {
    if f.is_nan() {
        return false;
    }
    if f >= MAX_INT_BOUND {
        return false;
    }
    if f < -MAX_INT_BOUND {
        return true;
    }
    (f.floor() as i64) < i
}

/// Lua `>` between an integer and a float.
pub fn int_gt_float(i: i64, f: f64) -> bool {
    float_lt_int(f, i)
}

/// Lua `>` between a float and an integer.
pub fn float_gt_int(f: f64, i: i64) -> bool {
    int_lt_float(i, f)
}

/// Lua's float modulus. This is Lua's `luai_nummod` macro exactly: `fmod`
/// followed by a sign fix-up against the divisor. Using `floor` arithmetic
/// instead turns `5 % math.huge` into NaN.
pub fn float_mod(a: f64, b: f64) -> f64 {
    let mut m = a % b;
    if (m > 0.0 && b < 0.0) || (m < 0.0 && b > 0.0) {
        m += b;
    }
    m
}

/// Luau's float modulus: `a - floor(a / b) * b`, which is what
/// `luai_nummod` expands to in Luau. It differs from Lua 5.4 at signed zero
/// (`-4 % 1` is `0` rather than `-0`) and for an infinite divisor (`5 %
/// math.huge` is NaN rather than 5), so the dialect must choose.
pub fn luau_float_mod(a: f64, b: f64) -> f64 {
    a - (a / b).floor() * b
}

/// Luau's floor division is `floor(a / b)`, so `-5 // math.huge` is `-0`.
pub fn luau_float_idiv(a: f64, b: f64) -> f64 {
    (a / b).floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn equality_above_two_pow_53_is_exact() {
        assert!(!int_eq_float(9_007_199_254_740_993, 9_007_199_254_740_992.0));
        assert!(int_eq_float(9_007_199_254_740_992, 9_007_199_254_740_992.0));
        assert!(!int_eq_float(i64::MAX, 9_223_372_036_854_775_808.0));
        assert!(int_eq_float(i64::MIN, -9_223_372_036_854_775_808.0));
    }

    #[test]
    fn ordering_above_two_pow_53_is_exact() {
        assert!(int_gt_float(9_007_199_254_740_993, 9_007_199_254_740_992.0));
        assert!(!int_lt_float(9_007_199_254_740_993, 9_007_199_254_740_992.0));
        assert!(float_lt_int(9_007_199_254_740_992.0, 9_007_199_254_740_993));
        assert!(int_lt_float(i64::MAX, 9_223_372_036_854_775_808.0));
        assert!(float_gt_int(9_223_372_036_854_775_808.0, i64::MAX));
        assert!(!int_lt_float(i64::MIN, -9_223_372_036_854_775_808.0));
        assert!(int_lt_float(2, 2.5));
        assert!(!int_lt_float(3, 2.5));
    }

    #[test]
    fn modulus_matches_lua_for_infinity_and_signs() {
        assert_eq!(float_mod(5.0, f64::INFINITY), 5.0);
        assert_eq!(float_mod(-5.0, f64::INFINITY), f64::INFINITY);
        assert_eq!(float_mod(5.0, f64::NEG_INFINITY), f64::NEG_INFINITY);
        assert_eq!(float_mod(-5.0, f64::NEG_INFINITY), -5.0);
        assert_eq!(float_mod(5.0, -2.0), -1.0);
        assert_eq!(float_mod(-5.0, 2.0), 1.0);
        assert!(float_mod(5.0, 0.0).is_nan());
    }
}

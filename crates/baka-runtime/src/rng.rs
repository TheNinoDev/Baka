//! The random generators of the reference dialects.
//!
//! Both algorithms are reproduced exactly, so a program that seeds the
//! generator and then prints draws can be compared with the host interpreter
//! value for value. A sandbox-only generator would be deterministic as well,
//! but the verifier would no longer observe the sequence the reference does.
//!
//! - PUC Lua 5.4 keeps a xoshiro256** state (four 64-bit words) and seeds it
//!   with `setseed`: the two seed halves, the constant `0xff` and zero, then
//!   sixteen discarded draws.
//! - Luau keeps one PCG32 state word and seeds it with the reference's
//!   `pcg32_seed` (state zero, one draw, add the seed, one draw).

/// Fixed initial seed. The reference seeds from the clock and a stack address,
/// which cannot be reproduced; the sandbox substitutes a deterministic seed.
pub(crate) fn default_lua() -> Rng {
    Rng::lua(0, 0)
}

/// Fixed initial seed for the Luau generator.
pub(crate) fn default_luau() -> Rng {
    Rng::luau(0)
}

pub(crate) enum Rng {
    /// xoshiro256** state, in the reference's word order.
    Lua([u64; 4]),
    /// PCG32 state word.
    Luau(u64),
}

impl Rng {
    /// Lua 5.4 `setseed`.
    pub(crate) fn lua(n1: i64, n2: i64) -> Self {
        let mut rng = Rng::Lua([n1 as u64, 0xff, n2 as u64, 0]);
        for _ in 0..16 {
            rng.next_u64();
        }
        rng
    }

    /// Luau `pcg32_seed`.
    pub(crate) fn luau(seed: i64) -> Self {
        let mut state = 0u64;
        pcg32(&mut state);
        state = state.wrapping_add(seed as u64);
        pcg32(&mut state);
        Rng::Luau(state)
    }

    /// One 64-bit draw: xoshiro256** for Lua, one PCG32 word for Luau (the
    /// dialect only exposes 32-bit draws, so the upper half is zero). Roblox
    /// simulation helpers and the Lua pre-draw use it.
    pub(crate) fn next_u64(&mut self) -> u64 {
        match self {
            Rng::Lua(state) => {
                let s0 = state[0];
                let s1 = state[1];
                let s2 = state[2] ^ s0;
                let s3 = state[3] ^ s1;
                let result = s1.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
                state[0] = s0 ^ s3;
                state[1] = s1 ^ s2;
                state[2] = s2 ^ s1.wrapping_shl(17);
                state[3] = s3.rotate_left(45);
                result
            }
            Rng::Luau(state) => pcg32(state) as u64,
        }
    }

    /// The Lua 5.4 float for an already drawn value: the top 53 bits scaled
    /// by 2^-53.
    pub(crate) fn lua_float(ran: u64) -> f64 {
        (ran >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
    }

    /// The Luau float: two 32-bit draws fill all 64 bits, scaled once.
    pub(crate) fn luau_float(&mut self) -> f64 {
        let low = self.next_u64() as u32;
        let high = self.next_u64() as u32;
        ((low as u64 | ((high as u64) << 32)) as f64) * 2f64.powi(-64)
    }

    /// A Lua 5.4 integer in `[low, up]` from an already drawn value, with the
    /// reference's rejection projection. `low <= up` is the caller's
    /// precondition.
    pub(crate) fn lua_int_from(&mut self, ran: u64, low: i64, up: i64) -> i64 {
        let n = (up as u64).wrapping_sub(low as u64);
        let Rng::Lua(state) = self else {
            unreachable!("lua_int_from is only called for the Lua dialect");
        };
        project(ran, n, state).wrapping_add(low as u64) as i64
    }

    /// A Luau integer in `[low, up]` with the reference's multiply-shift
    /// projection. `low <= up` is the caller's precondition.
    pub(crate) fn luau_int(&mut self, low: i64, up: i64) -> i64 {
        let ul = (up as u32).wrapping_sub(low as u32);
        let draw = self.next_u64();
        let scaled = ((ul as u64) + 1).wrapping_mul(draw);
        (low as i64).wrapping_add((scaled >> 32) as i64)
    }
}

/// True when the Luau interval is too wide for its 32-bit `int` bounds.
pub(crate) fn luau_interval_too_large(low: i64, up: i64) -> bool {
    (up as u32).wrapping_sub(low as u32) == u32::MAX
}

/// Project `ran` into `[0, n]` without bias (Lua 5.4 `project`).
fn project(mut ran: u64, n: u64, state: &mut [u64; 4]) -> u64 {
    if n & n.wrapping_add(1) == 0 {
        // The interval size is a power of two, so masking is unbiased.
        return ran & n;
    }
    let mut limit = n;
    limit |= limit >> 1;
    limit |= limit >> 2;
    limit |= limit >> 4;
    limit |= limit >> 8;
    limit |= limit >> 16;
    limit |= limit >> 32;
    ran &= limit;
    while ran > n {
        ran = lua_next(state) & limit;
    }
    ran
}

/// One xoshiro256** draw; used by the rejection loop without re-dispatching.
fn lua_next(state: &mut [u64; 4]) -> u64 {
    let s0 = state[0];
    let s1 = state[1];
    let s2 = state[2] ^ s0;
    let s3 = state[3] ^ s1;
    let result = s1.wrapping_mul(5).rotate_left(7).wrapping_mul(9);
    state[0] = s0 ^ s3;
    state[1] = s1 ^ s2;
    state[2] = s2 ^ s1.wrapping_shl(17);
    state[3] = s3.rotate_left(45);
    result
}

/// One PCG32 draw (Luau `pcg32_random`).
fn pcg32(state: &mut u64) -> u32 {
    let old = *state;
    *state = old
        .wrapping_mul(6_364_136_223_846_793_005)
        .wrapping_add(105);
    let xorshifted = (((old >> 18) ^ old) >> 27) as u32;
    let rot = (old >> 59) as u32;
    xorshifted.rotate_right(rot)
}

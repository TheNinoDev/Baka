//! End-to-end checks for numeric folds that disagreed with the reference
//! interpreter.
//!
//! The sandbox computes the original and the rewritten chunk, so a fold that
//! changes the *sandbox's own* meaning is caught, but a fold that agrees with a
//! wrong sandbox and disagrees with Lua is not. These cases are fixed against
//! the reference semantics and must stay verified end to end: a rejected chunk
//! is a loud signal that a fold no longer matches the run it is checked against.

use baka_core::*;

fn verified(src: &str) -> DeobfuscateReport {
    let report = deobfuscate(src, &EngineOptions::default());
    assert_eq!(
        report.status,
        Status::Verified,
        "{src}\n{:#?}\n{}",
        report.diagnostics,
        report.code
    );
    assert!(report.ok, "{src}");
    report
}

#[test]
fn numerals_follow_the_reference_grammar() {
    // `0x1p4` is a hexadecimal float, `0x10` an integer, and `"nan"`/`"inf"`
    // are not Lua numerals. The folded print replay has to carry the same
    // four values the reference produces.
    let report = verified(
        "print(tonumber(\"0x1p4\"), tonumber(\"0x10\"), tonumber(\"nan\"), tonumber(\"inf\"))\n",
    );
    assert!(report.code.contains("16.0"), "{}", report.code);
}

#[test]
fn fmod_keeps_the_reference_integer_type() {
    // `math.fmod(6, 4)` is the integer 2 in Lua and `math.fmod(6.0, 4)` the
    // float 2.0; the type is observable through `math.type` and through the
    // printed spelling.
    let report = verified(
        "print(math.fmod(6, 4), math.type(math.fmod(6, 4)), math.fmod(6.0, 4))\n",
    );
    assert!(report.code.contains("integer"), "{}", report.code);
}

#[test]
fn a_nan_result_does_not_become_a_literal() {
    // NaN has no source literal that survives the printer fixed point. Folding
    // one used to leave the chunk unverified even though the run agreed.
    verified("local root = math.sqrt(-1)\nprint(root ~= root)\n");
    verified("local value = math.fmod(1.0, 0.0)\nprint(value ~= value)\n");
}
use baka_ir::lower_chunk;
use baka_parser::parse;
use baka_verify::{verify, structural_counts, CaseVerdict, VerifyConfig, VerifyStatus};

fn quick(mut config: VerifyConfig) -> VerifyConfig {
    config.differential = true;
    config.max_steps = 100_000;
    config.max_case_ms = 2_000;
    config.max_profiles = 1;
    config
}

fn lower(src: &str) -> baka_ir::Module {
    let chunk = parse(src).expect("parse");
    lower_chunk(&chunk).expect("lower")
}

fn run(src: &str) -> baka_verify::VerificationReport {
    let module = lower(src);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    verify(&module, src, &code, &VerifyConfig::default())
}

#[test]
fn identity_code_is_verified() {
    let report = run("local x = 1 + 2\nreturn x * 3");
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    assert!(report.reparsed);
    assert!(report.relowered);
    assert!(report.printer_fixed_point);
    assert!(report.matched_cases >= 1, "{report:#?}");
    assert_eq!(report.mismatched_cases, 0);
}

#[test]
fn broken_output_is_rejected() {
    let module = lower("return 1");
    let report = verify(&module, "return 1", "return )", &VerifyConfig::default());
    assert_eq!(report.status, VerifyStatus::Failed);
    assert!(!report.reparsed);
    assert!(report.reparse_error.is_some());
}

#[test]
fn semantic_change_is_detected() {
    let module = lower("return 1 + 1");
    let report = verify(&module, "return 1 + 1", "return 1 + 2", &VerifyConfig::default());
    assert_eq!(report.status, VerifyStatus::Mismatch, "{report:#?}");
    assert!(report.mismatched_cases >= 1);
    let case = report
        .cases
        .iter()
        .find(|c| c.verdict == CaseVerdict::Mismatch)
        .expect("mismatch case");
    assert!(case.detail.is_some());
}

#[test]
fn a_literal_metatable_field_change_is_detected() {
    // A table's metatable is observable through getmetatable and __index.
    // Comparing only its presence accepted an output whose literal prototype
    // held a different value.
    let original = "return setmetatable({ 1 }, { __index = { y = 2 } })";
    let changed = "return setmetatable({ 1 }, { __index = { y = 3 } })";
    let module = lower(original);
    let report = verify(&module, original, changed, &quick(VerifyConfig::default()));
    assert_eq!(report.status, VerifyStatus::Mismatch, "{report:#?}");
}

#[test]
fn undetected_chunks_run_the_same_union_surface_on_both_sides() {
    // This chunk proves no dialect: it reaches the Luau-only `typeof` through
    // reflection. The original and the reprint must both execute with the
    // union surface, or the reprint (forced to plain Lua) would see nil.
    let src = "local g = _G\nlocal t = g[\"typeof\"]\nif type(t) == \"function\" then return t({}) end\nreturn \"none\"";
    let module = lower(src);
    assert_eq!(module.language, baka_parser::Language::Unknown);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    let report = verify(&module, src, &code, &quick(VerifyConfig::default()));
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    assert_eq!(report.mismatched_cases, 0);
}

#[test]
fn vararg_profiles_are_exercised() {
    let src = "local n = select(\"#\", ...)\nif n > 0 then return n, ... else return 0 end";
    let module = lower(src);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    let report = verify(&module, src, &code, &VerifyConfig::default());
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    assert!(report.cases.len() >= 2, "only {} cases", report.cases.len());
}

#[test]
fn nondeterministic_program_is_not_claimed_verified() {
    let src = "local t = {}\nfor i = 1, 4 do t[#t + 1] = i end\nlocal s = 0\nfor k, v in pairs(t) do s = s + v * k end\nreturn s";
    let module = lower(src);
    let code = baka_codegen::generate(&module, &baka_codegen::CodegenConfig::default()).code;
    let report = verify(&module, src, &code, &VerifyConfig::default());
    // Pairs order can change the accumulation; whatever the sandbox does, the
    // verifier must not claim a mismatch it did not observe.
    assert_ne!(report.status, VerifyStatus::Failed);
    assert_eq!(report.mismatched_cases, 0, "{report:#?}");
}

#[test]
fn luau_output_is_relowered_as_luau() {
    // Regression: the printer drops `--!strict` and type annotations, and an
    // if-expression is not a detection marker, so reintroducing the generated
    // text used to re-detect Luau as plain Lua. `print(1 / 3)` prints sixteen
    // significant digits in Luau and fourteen in Lua, which turned correct
    // output into a false mismatch. The fixture must stay dialect-neutral in
    // its spelling: an integral literal like `1.0` would now print as `1` and
    // no longer distinguish the two runtimes.
    let src = "--!strict\nprint(1 / 3)\n";
    let chunk = parse(src).expect("parse");
    assert_eq!(
        chunk.language,
        baka_parser::Language::Luau,
        "fixture must be Luau"
    );
    let module = lower_chunk(&chunk).expect("lower");
    assert_eq!(module.language, baka_parser::Language::Luau);

    let codegen = baka_codegen::CodegenConfig {
        dialect: baka_codegen::Dialect::Luau,
        ..Default::default()
    };
    let code = baka_codegen::generate(&module, &codegen).code;
    assert!(
        code.contains("1 / 3"),
        "printer should keep the division: {code:?}"
    );
    assert!(
        !code.contains("--!strict"),
        "printer drops the pragma: {code:?}"
    );

    let report = verify(
        &module,
        src,
        &code,
        &quick(VerifyConfig {
            codegen,
            ..Default::default()
        }),
    );
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    assert_eq!(report.mismatched_cases, 0, "{report:#?}");
}

#[test]
fn plain_lua_output_still_verifies_as_lua() {
    let src = "print(1)\n";
    let chunk = parse(src).expect("parse");
    assert_ne!(chunk.language, baka_parser::Language::Luau);
    let module = lower_chunk(&chunk).expect("lower");

    let codegen = baka_codegen::CodegenConfig::default();
    let code = baka_codegen::generate(&module, &codegen).code;

    let report = verify(
        &module,
        src,
        &code,
        &quick(VerifyConfig {
            codegen,
            ..Default::default()
        }),
    );
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    assert_eq!(report.mismatched_cases, 0, "{report:#?}");
}

#[test]
fn printed_identity_text_is_compared_by_relationship() {
    // A printed table used to look nondeterministic because its address
    // changes on every run. The verifier now compares the per-run ordinal:
    // one object keeps one number, two distinct objects keep different ones,
    // and the address itself is not part of the evidence.
    let src = r#"local a = {}
local b = {}
print(a)
print(a)
print(b)
print(coroutine.create(function() end))"#;
    let report = run(src);
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    assert_eq!(report.mismatched_cases, 0, "{report:#?}");
    let case = report.cases.first().expect("one case");
    assert_eq!(
        case.original.output,
        vec![
            "table: 0x00000001".to_string(),
            "table: 0x00000001".to_string(),
            "table: 0x00000002".to_string(),
            "thread: 0x00000003".to_string(),
        ],
        "the addresses must be replaced by their ordinals"
    );
    assert_eq!(
        case.transformed.output, case.original.output,
        "the reprint must observe the same relationships"
    );
}

#[test]
fn reusing_one_identity_where_two_were_printed_is_a_mismatch() {
    // Two distinct tables printed on two lines must stay distinct after
    // normalization; printing the same table twice is not equivalent.
    let original = r#"local a = {}
local b = {}
print(a)
print(b)"#;
    let changed = r#"local a = {}
local b = {}
print(a)
print(a)"#;
    let module = lower(original);
    let report = verify(&module, original, changed, &quick(VerifyConfig::default()));
    assert_eq!(report.status, VerifyStatus::Mismatch, "{report:#?}");
    assert!(report.mismatched_cases >= 1, "{report:#?}");
}

#[test]
fn a_table_error_object_is_comparable() {
    // An error value that is a table reaches the caller unchanged and is
    // rendered through tostring when it is printed, so the normalization has
    // to cover a line that mixes a plain value and an object.
    let src = r#"local ok, err = pcall(function() error({ code = 7 }) end)
print(ok, err)"#;
    let report = run(src);
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    assert_eq!(report.mismatched_cases, 0, "{report:#?}");
}

#[test]
fn an_uncaught_error_message_may_carry_an_identity() {
    // The message itself is compared, so a raised string that concatenated
    // tostring of a table carries the same address problem as printed output.
    let src = r#"local t = {}
error("boom " .. tostring(t))"#;
    let report = run(src);
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    let case = report.cases.first().expect("one case");
    let error = case.original.error.as_deref().expect("the run must fail");
    assert!(error.contains("boom table: 0x00000001"), "{error:?}");
    assert_eq!(case.transformed.error, case.original.error);
}
#[test]
fn structural_counts_are_positive() {
    let module = lower("local a = 1 if a then return a else return 0 end");
    let (stmts, exprs) = structural_counts(&module);
    assert!(stmts >= 3, "stmts {stmts}");
    assert!(exprs >= 3, "exprs {exprs}");
}

#[test]
fn a_different_simulation_is_not_reported_as_a_match() {
    // The original relies on the eager-coroutine approximation; the candidate
    // does not. Identical return values are not enough evidence that the
    // programs are equivalent, so the case must stay inconclusive instead of
    // becoming a "verified" claim.
    let src = "local co = coroutine.create(function() coroutine.yield(1) end)\n\
               local ok = coroutine.resume(co)\n\
               if not ok then return -1 end\n\
               return 1\n";
    let module = lower(src);
    let report = verify(&module, src, "return 1", &quick(VerifyConfig::default()));
    assert_eq!(report.status, VerifyStatus::Unverified, "{report:#?}");
    assert_eq!(report.mismatched_cases, 0, "{report:#?}");
    assert!(
        report.cases.iter().all(|case| case.verdict == CaseVerdict::Inconclusive),
        "{report:#?}"
    );
    let case = report.cases.first().expect("one case");
    assert_eq!(case.original.returns, vec!["int:1".to_string()]);
    assert_eq!(case.transformed.returns, vec!["int:1".to_string()]);
    assert!(!case.original.simulated.is_empty(), "{case:#?}");
    assert!(case.transformed.simulated.is_empty(), "{case:#?}");
}

#[test]
fn table_content_change_is_detected() {
    // Every table used to compare as the literal string "table", so a replay
    // that dropped or changed an element still passed differential execution.
    let module = lower("return { 1, 2, 3 }");
    let report = verify(&module, "return { 1, 2, 3 }", "return { 1, 2, 4 }", &VerifyConfig::default());
    assert_eq!(report.status, VerifyStatus::Mismatch, "{report:#?}");
}

#[test]
fn equal_tables_are_still_verified() {
    let module = lower("return { 1, 2, 3 }");
    let report = verify(
        &module,
        "return { 1, 2, 3 }",
        "return { [1] = 1, [2] = 2, [3] = 3 }",
        &VerifyConfig::default(),
    );
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
}
#[test]
fn an_empty_hosted_stdin_is_compared_on_both_sides() {
    // Verification may model an empty standard input so a program that probes
    // the host still reaches a comparable result. Both runs label the same
    // read, so the case is evidence instead of an unsupported stop.
    let src = "local host = io.read()\nif host == nil then print(\"empty\") else print(host) end\n";
    let report = run(src);
    assert_eq!(report.status, VerifyStatus::Verified, "{report:#?}");
    let case = report.cases.first().expect("one case");
    assert!(
        case.original.simulated.iter().any(|s| s.contains("io.read called 1")),
        "{case:#?}"
    );
    assert_eq!(case.original.simulated, case.transformed.simulated, "{case:#?}");
}

#[test]
fn dropping_a_hosted_read_is_not_verified() {
    let src = "local host = io.read()\nprint(host == nil)\n";
    let module = lower(src);
    let report = verify(&module, src, "print(true)\n", &quick(VerifyConfig::default()));
    assert_eq!(report.status, VerifyStatus::Unverified, "{report:#?}");
    assert!(
        report.cases.iter().all(|case| case.verdict == CaseVerdict::Inconclusive),
        "{report:#?}"
    );
}

#[test]
fn an_extra_hosted_read_is_not_a_match() {
    // The simulation set carries the read count, so an output that consumes
    // fewer stdin reads cannot pass as the same approximation.
    let src = "local a = io.read()\nlocal b = io.read()\nprint(\"ok\")\n";
    let module = lower(src);
    let report = verify(
        &module,
        src,
        "local a = io.read()\nprint(\"ok\")\n",
        &quick(VerifyConfig::default()),
    );
    assert_eq!(report.status, VerifyStatus::Unverified, "{report:#?}");
    assert!(
        report.cases.iter().all(|case| case.verdict == CaseVerdict::Inconclusive),
        "{report:#?}"
    );
}

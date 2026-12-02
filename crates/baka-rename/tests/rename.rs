use std::collections::BTreeMap;

use baka_ir::lower_chunk;
use baka_parser::parse;

use baka_rename::{evidence_lines, is_obfuscated, rename, valid_name, Evidence, Namer};

fn lower(src: &str) -> baka_ir::Module {
    lower_chunk(&parse(src).expect("parse")).expect("lower")
}

/// Print a module with the regular code generator, the same path the engine
/// uses after the naming step.
fn render(m: &baka_ir::Module) -> String {
    baka_codegen::generate(
        m,
        &baka_codegen::CodegenConfig {
            indent: 2,
            mode: baka_codegen::OutputMode::Clean,
            dialect: baka_codegen::Dialect::MatchInput,
            emit_types: false,
            blank_lines: false,
        },
    )
    .code
}

/// A namer that returns a fixed answer, to test acceptance and refusal.
struct Fixed(Option<&'static str>);
impl Namer for Fixed {
    fn suggest(&mut self, _: &Evidence) -> Option<String> {
        self.0.map(str::to_string)
    }
    fn describe(&self) -> &'static str {
        "fixed"
    }
}

#[test]
fn obfuscated_spellings_are_detected() {
    assert!(is_obfuscated("_0x17"));
    assert!(is_obfuscated("0xAB"));
    assert!(is_obfuscated("lllIl1O0"));
    assert!(!is_obfuscated("player"));
    assert!(!is_obfuscated("health"));
}

#[test]
fn valid_name_rejects_keywords_globals_and_taken_names() {
    let m = lower("local a = 1\n");
    let taken: std::collections::BTreeSet<String> = ["b".to_string()].into_iter().collect();
    assert!(valid_name(&m, &taken, "a", "player"));
    assert!(!valid_name(&m, &taken, "a", "a"));
    assert!(!valid_name(&m, &taken, "a", "end"));
    assert!(!valid_name(&m, &taken, "a", "b"));
    assert!(!valid_name(&m, &taken, "a", "1abc"));
    assert!(!valid_name(&m, &taken, "a", "game"));
}

#[test]
fn evidence_describes_init_calls_and_members() {
    let m = lower(
        "local _0x17 = game:GetService(\"Players\")\nlocal _0x42 = _0x17.LocalPlayer\n_0x42:Kick()\n",
    );
    let ev = baka_rename::collect_evidence(&m);
    let first = ev.values().next().expect("evidence for first local");
    let lines = evidence_lines(first);
    assert!(lines[0].contains("GetService(\"Players\")"), "{lines:?}");
    let second = ev.values().nth(1).expect("second local");
    let lines = evidence_lines(second);
    assert!(lines.iter().any(|l| l.contains("LocalPlayer")), "{lines:?}");
    assert!(lines.iter().any(|l| l.contains(":Kick")), "{lines:?}");
}

#[test]
fn renames_obfuscated_local_and_keeps_readable_ones() {
    let mut m = lower("local _0x17 = 1\nlocal player = _0x17\n");
    let report = rename(&mut m, &mut Fixed(Some("players_service")));
    assert_eq!(report.renamed.len(), 1, "{report:?}");
    let (id, name) = report.renamed.iter().next().unwrap();
    assert_eq!(name, "players_service");
    assert_eq!(m.var(*id).hint.as_deref(), Some("players_service"));
    for v in &m.vars {
        if v.name == "player" {
            assert!(v.hint.is_none(), "readable name must not be touched");
        }
    }
}

#[test]
fn explicit_rename_may_improve_printer_fallbacks() {
    // After reconstruction the printer may have replaced an obfuscated spelling
    // with `value`/`value2`; an explicit rename must still be able to improve
    // those, while a genuinely meaningful name stays untouched.
    let mut m = lower("local value = 1\nlocal value2 = value\nlocal count = 2\n");
    let report = rename(&mut m, &mut Fixed(Some("player")));
    assert_eq!(report.renamed.len(), 1, "{report:?}");
    let (id, name) = report.renamed.iter().next().unwrap();
    assert_eq!(name, "player");
    assert!(m.var(*id).name.starts_with("value"));
    assert_eq!(m.var(*id).hint.as_deref(), Some("player"));
    assert!(m
        .vars
        .iter()
        .filter(|v| v.name == "count")
        .all(|v| v.hint.is_none()));
}

#[test]
fn refuses_without_a_suggestion() {
    let mut m = lower("local _0x17 = 1\n");
    let report = rename(&mut m, &mut Fixed(None));
    assert!(report.renamed.is_empty());
    assert_eq!(report.skipped.len(), 1);
    assert!(m.vars.iter().all(|v| v.hint.is_none()));
}

#[test]
fn refuses_invalid_or_duplicate_suggestions() {
    let mut m = lower("local _0x17 = 1\nlocal _0x29 = 2\n");
    let report = rename(&mut m, &mut Fixed(Some("end")));
    assert!(report.renamed.is_empty());
    assert_eq!(report.skipped.len(), 2);

    // same suggestion for two locals: only the first is taken
    let mut m = lower("local _0x17 = 1\nlocal _0x29 = 2\n");
    let report = rename(&mut m, &mut Fixed(Some("value")));
    assert_eq!(report.renamed.len(), 1, "{report:?}");
    assert_eq!(report.skipped.len(), 1);
}

#[test]
fn deterministic_namer_changes_nothing() {
    let mut m = lower("local _0x17 = 1\n");
    let report = rename(&mut m, &mut baka_rename::DeterministicNamer);
    assert!(report.renamed.is_empty());
    assert!(m.vars.iter().all(|v| v.hint.is_none()));
}

#[test]
fn no_model_means_no_change() {
    let mut m = lower("local _0x17 = 1\n");
    let summary = baka_rename::run(&Default::default(), &mut m);
    assert_eq!(summary.namer, "deterministic");
    assert!(m.vars.iter().all(|v| v.hint.is_none()));
}

#[test]
#[cfg(not(feature = "slm"))]
fn requested_model_without_backend_is_reported_not_ignored() {
    let mut m = lower("local _0x17 = 1\n");
    let summary = baka_rename::run(
        &baka_rename::RenameOptions {
            model: Some("missing.gguf".into()),
            ..Default::default()
        },
        &mut m,
    );
    assert!(summary.unavailable.is_some(), "{summary:?}");
    assert_eq!(summary.detail(), format!("unavailable ({})", summary.unavailable.unwrap()));
    assert!(summary.renamed.is_empty());
    assert!(m.vars.iter().all(|v| v.hint.is_none()));
}

#[test]
#[cfg(feature = "slm")]
fn missing_model_file_is_reported_as_unavailable() {
    let mut m = lower("local _0x17 = 1\n");
    let summary = baka_rename::run(
        &baka_rename::RenameOptions {
            model: Some(
                std::env::temp_dir().join("baka-model-that-does-not-exist.gguf"),
            ),
            device: "cpu".to_string(),
            threads: Some(1),
        },
        &mut m,
    );
    assert!(summary.unavailable.is_some(), "{summary:?}");
    assert!(summary.renamed.is_empty());
    assert!(m.vars.iter().all(|v| v.hint.is_none()));
}

#[test]
fn synthetic_and_env_are_never_offered() {
    let mut m = lower("local _ENV = {}\n");
    let ev: BTreeMap<_, _> = baka_rename::collect_evidence(&m);
    assert!(ev.values().all(|e| e.is_param || !e.is_empty()));
    let report = rename(&mut m, &mut Fixed(Some("x")));
    assert!(report.renamed.is_empty(), "{report:?}");
}

#[test]
fn accepted_hint_reaches_the_printed_source() {
    let mut m = lower("local _0x17 = 1\nreturn _0x17\n");
    let report = rename(&mut m, &mut Fixed(Some("player_count")));
    assert_eq!(report.renamed.len(), 1, "{report:?}");
    let code = render(&m);
    assert!(code.contains("local player_count = 1"), "{code}");
    assert!(code.contains("return player_count"), "{code}");
}

#[test]
fn printer_sanitizes_a_raw_hint_before_printing() {
    let mut m = lower("local _0x17 = 1\nreturn _0x17\n");
    let id = m.vars.iter().find(|v| v.name == "_0x17").expect("local").id;
    m.var_mut(id).hint = Some("1 player!".into());
    let code = render(&m);
    assert!(code.contains("local _1_player_ = 1"), "{code}");
    assert!(code.contains("return _1_player_"), "{code}");
}

#[test]
fn printer_reserves_globals_and_suffixes_a_colliding_hint() {
    let mut m = lower("local _0x17 = 1\nreturn _0x17\n");
    let id = m.vars.iter().find(|v| v.name == "_0x17").expect("local").id;
    // A hint that names a builtin must not capture it.
    m.var_mut(id).hint = Some("print".into());
    let code = render(&m);
    assert!(code.contains("local print2 = 1"), "{code}");
    assert!(code.contains("return print2"), "{code}");

    // Two obfuscated locals, one hinted and one named by the printer: the
    // printer resolves the collision instead of emitting two identical names.
    let mut m = lower("local _0x17 = 1\nlocal _0x29 = 2\nreturn _0x17 + _0x29\n");
    let report = rename(&mut m, &mut Fixed(Some("value")));
    assert_eq!(report.renamed.len(), 1, "{report:?}");
    assert_eq!(report.skipped.len(), 1, "{report:?}");
    let code = render(&m);
    assert!(code.contains("local value = 1"), "{code}");
    assert!(code.contains("local value2 = 2"), "{code}");
    assert!(code.contains("return value + value2"), "{code}");
}

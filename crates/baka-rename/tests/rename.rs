use std::collections::BTreeMap;

use baka_ir::lower_chunk;
use baka_parser::parse;

use baka_rename::{evidence_lines, is_obfuscated, rename, valid_name, Evidence, Namer};

fn lower(src: &str) -> baka_ir::Module {
    lower_chunk(&parse(src).expect("parse")).expect("lower")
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
fn synthetic_and_env_are_never_offered() {
    let mut m = lower("local _ENV = {}\n");
    let ev: BTreeMap<_, _> = baka_rename::collect_evidence(&m);
    assert!(ev.values().all(|e| e.is_param || !e.is_empty()));
    let report = rename(&mut m, &mut Fixed(Some("x")));
    assert!(report.renamed.is_empty(), "{report:?}");
}

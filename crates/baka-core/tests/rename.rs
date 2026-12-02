//! Naming is a separate, explicit action.
//!
//! Reconstruction must never wait for a model or a hosted provider: the report
//! carries no naming result and the output keeps its original spellings until
//! the caller asks for a rename.

use baka_core::{deobfuscate, rename_source, EngineOptions};
use baka_rename::{Evidence, Namer};

struct Fixed(Option<&'static str>);

impl Namer for Fixed {
    fn suggest(&mut self, _: &Evidence) -> Option<String> {
        self.0.map(str::to_string)
    }

    fn describe(&self) -> &'static str {
        "fixed"
    }

    fn model(&self) -> Option<String> {
        Some("fixed-model".to_string())
    }
}

// A vararg keeps the chunk open, so whole-program evaluation refuses it and
// the original spellings survive for the naming assertions.
const SOURCE: &str = "local _0x1 = ...\nlocal function _0x2()\n  return _0x1\nend\nreturn _0x2()\n";

#[test]
fn deobfuscation_never_runs_a_namer() {
    let report = deobfuscate(SOURCE, &EngineOptions::default());
    assert!(report.rename.is_none());
    // The printer may replace an obfuscated spelling with its own deterministic
    // fallback, but no model suggestion may appear without an explicit request.
    assert!(!report.code.contains("counter"), "{}", report.code);
}

#[test]
fn explicit_rename_prints_the_accepted_hint() {
    let outcome = rename_source(SOURCE, &mut Fixed(Some("counter"))).expect("rename");
    assert_eq!(outcome.namer, "fixed");
    assert_eq!(outcome.model.as_deref(), Some("fixed-model"));
    assert!(!outcome.renamed.is_empty());
    assert!(outcome.renamed.iter().any(|hint| hint.from == "_0x1"));
    assert!(outcome.code.contains("counter"), "{}", outcome.code);
}

#[test]
fn refusing_namer_keeps_the_deterministic_fallback() {
    let outcome = rename_source(SOURCE, &mut Fixed(None)).expect("rename");
    assert!(outcome.renamed.is_empty());
    assert!(!outcome.code.contains("counter"), "{}", outcome.code);
    assert!(outcome.code.contains("value"), "{}", outcome.code);
}


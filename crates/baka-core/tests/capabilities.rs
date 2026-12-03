//! Guard the capability document against drift.
//!
//! AGENTS.md makes `crates/baka-core/src/capabilities.rs` the single source of
//! truth for what the engine can and cannot do, and
//! `ENGINE_CAPABILITIES.md` claims to be generated from those same constants.
//! Nothing enforced that claim, so a renamed or added capability could reach
//! the product and the API while the document kept describing the old shape.
//!
//! The check is deliberately literal: every `### <title> - <support>` heading
//! in the document must name a capability the engine declares, in declaration
//! order, with the same support level. Prose is free; the matrix is not.

use baka_core::capabilities::{matrix, Support};

fn support_name(support: Support) -> &'static str {
    match support {
        Support::Supported => "supported",
        Support::Partial => "partial",
        Support::Detected => "detected",
        Support::Planned => "planned",
        Support::Unsupported => "unsupported",
    }
}

#[test]
fn document_matrix_matches_the_engine_constants() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("ENGINE_CAPABILITIES.md");
    let text = std::fs::read_to_string(&path)
        .unwrap_or_else(|e| panic!("read {}: {e}", path.display()));

    let mut sections: Vec<(String, String)> = Vec::new();
    for line in text.lines() {
        let Some(rest) = line.strip_prefix("### ") else {
            continue;
        };
        let Some((title, support)) = rest.rsplit_once(" - ") else {
            continue;
        };
        if matches!(support, "supported" | "partial" | "detected" | "planned" | "unsupported") {
            sections.push((title.trim().to_string(), support.to_string()));
        }
    }

    let expected: Vec<(String, String)> = matrix()
        .into_iter()
        .map(|c| (c.title, support_name(c.support).to_string()))
        .collect();

    assert_eq!(
        sections.len(),
        expected.len(),
        "the document describes {} capabilities, the engine declares {}\ndocument: {sections:#?}\nengine: {expected:#?}",
        sections.len(),
        expected.len()
    );
    for (index, (found, declared)) in sections.iter().zip(&expected).enumerate() {
        assert_eq!(
            found, declared,
            "capability {index} drifted: the document says {found:?}, the engine says {declared:?}"
        );
    }
}

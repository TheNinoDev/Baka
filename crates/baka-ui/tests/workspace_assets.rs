//! The workspace ships as embedded text, so these tests can only guard the
//! asset source. They pin the fields the Runtime tab must render; the API test
//! in `baka-api` proves the same fields are serialized.

#[test]
fn runtime_tab_renders_failure_location_and_traceback() {
    let js = baka_ui::JS.body;
    assert!(
        js.contains("trace.error_line"),
        "the Runtime tab does not render the 1-based error line"
    );
    assert!(
        js.contains("trace.error_column"),
        "the Runtime tab does not render the error column"
    );
    assert!(
        js.contains("trace.traceback"),
        "the Runtime tab does not render the call stack"
    );
    assert!(
        js.contains("\"at \" + frame"),
        "traceback frames are not prefixed with 'at '"
    );
    assert!(
        js.contains("p.textContent = trace.error"),
        "the error message must stay text, not markup"
    );
}

#[test]
fn workspace_can_share_pastes_and_report_obfuscation() {
    let js = baka_ui::JS.body;
    let html = baka_ui::INDEX.body;
    assert!(
        js.contains("\"/share\""),
        "the workspace no longer uploads a paste through the local engine"
    );
    assert!(
        js.contains("\"/window/open\""),
        "the desktop shell no longer opens a link externally"
    );
    assert!(
        js.contains("template=obfuscation.yml"),
        "the report action no longer opens the obfuscation form"
    );
    assert!(html.contains("id=\"btn-share-input\""));
    assert!(html.contains("id=\"btn-share-output\""));
    assert!(html.contains("id=\"btn-report\""));
    assert!(html.contains("id=\"report-dialog\""));

    // The prefill must name fields and options the issue form actually has.
    let template = include_str!("../../../.github/ISSUE_TEMPLATE/obfuscation.yml");
    for field in [
        "version",
        "obfuscator",
        "obfuscator_version",
        "dialect",
        "symptom",
        "details",
        "attachments",
    ] {
        assert!(
            template.contains(&format!("id: {field}")),
            "the issue form no longer has the {field} field"
        );
    }
    for option in [
        "Deobfuscation reports a failure or a fallback",
        "The output is readable but behaves differently",
    ] {
        assert!(
            template.contains(option),
            "the issue form no longer offers: {option}"
        );
        assert!(
            js.contains(option),
            "the report dialog sends an option the issue form does not offer: {option}"
        );
    }
    // A dropdown is prefilled with the exact option label, not with a private
    // value, so the select values must be the labels the form lists.
    for dialect in [
        "Luau", "Lua 5.1", "Lua 5.2", "Lua 5.3", "Lua 5.4", "Unknown",
    ] {
        assert!(
            template.contains(dialect),
            "the issue form no longer offers the {dialect} dialect"
        );
        let option = format!("<option value=\"{dialect}\">");
        assert!(
            html.contains(option.as_str()),
            "the report dialog sends a dialect value the form does not list: {dialect}"
        );
    }
}

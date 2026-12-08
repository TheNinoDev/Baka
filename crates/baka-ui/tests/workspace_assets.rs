//! The workspace ships as embedded text, so these tests can only guard the
//! asset source. They pin the fields the Runtime tab must render; the API test
//! in `baka-api` proves the same fields are serialized.

#[test]
fn runtime_tab_renders_failure_location_and_traceback() {
    let js = baka_ui::JS.text();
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
    let js = baka_ui::JS.text();
    let html = baka_ui::INDEX.text();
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

#[test]
fn the_brand_font_and_logo_ship_inside_the_binary() {
    // TrueType outlines start with the sfnt version 1.0.
    assert!(
        baka_ui::FONT.body.starts_with(&[0x00, 0x01, 0x00, 0x00]),
        "the embedded brand font is not a TrueType file"
    );
    assert_eq!(baka_ui::FONT.mime, "font/ttf");
    assert_eq!(
        baka_ui::find("baka-sans.ttf").map(|a| a.path),
        Some("baka-sans.ttf"),
        "the workspace font is not routed from the embedded assets"
    );
    let logo = baka_ui::LOGO.text();
    assert!(logo.starts_with("<svg"), "the brand logo must be an SVG");
    assert!(logo.contains("#ec6a10"), "the brand logo lost its orange arrow");
    assert_eq!(
        baka_ui::find("favicon.ico").map(|a| a.path),
        Some("logo.svg"),
        "favicon.ico no longer resolves to the brand mark"
    );
    let css = baka_ui::CSS.text();
    assert!(
        css.contains("@font-face") && css.contains("baka-sans.ttf"),
        "the workspace no longer loads Baka Sans"
    );
    assert!(
        css.contains(".brand-logo"),
        "the title bar no longer renders the brand logo"
    );
    let html = baka_ui::INDEX.text();
    assert!(
        html.contains("src=\"/logo.svg\""),
        "the title bar does not show the brand mark"
    );
    assert!(
        html.contains("rel=\"icon\" href=\"/logo.svg\""),
        "the page does not use the brand mark as its icon"
    );
}

#[test]
fn loaded_code_depth_and_environment_identity_are_exposed() {
    let html = baka_ui::INDEX.text();
    let js = baka_ui::JS.text();
    for id in ["opt-depth", "opt-place-id", "opt-game-id"] {
        assert!(
            html.contains(&format!("id=\"{id}\"")),
            "the workspace no longer exposes {id}"
        );
    }
    assert!(
        js.contains("dynamic_depth: Math.max(0, Math.min(4"),
        "the workspace no longer sends the loaded-code depth"
    );
    assert!(
        js.contains("chunk.recovered"),
        "the Runtime tab does not render a reconstructed captured chunk"
    );
    assert!(
        js.contains("chunk.recovery_error"),
        "the Runtime tab hides a failed chunk reconstruction"
    );
}

#[test]
fn the_sandbox_step_budget_is_a_logarithmic_slider() {
    let html = baka_ui::INDEX.text();
    let js = baka_ui::JS.text();
    assert!(
        html.contains("type=\"range\" class=\"step-slider\" id=\"opt-steps\""),
        "the sandbox step budget is not a slider"
    );
    assert!(
        html.contains("id=\"opt-steps-value\""),
        "the slider does not expose its formatted value"
    );
    for helper in ["stepsFromSlider", "sliderFromSteps", "formatSteps"] {
        assert!(
            js.contains(helper),
            "the step slider lost its {helper} helper"
        );
    }
    assert!(
        js.contains("500000000"),
        "the step slider does not reach the engine's documented cap"
    );
    assert!(
        js.contains("max_steps"),
        "the step slider no longer feeds the engine option"
    );
}

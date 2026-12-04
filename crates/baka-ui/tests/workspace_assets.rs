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

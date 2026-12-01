use baka_diagnostics::*;
use baka_parser::{parse, SourceMap, Span};

#[test]
fn parse_error_becomes_located_diagnostic() {
    let src = "local x = 1\nlocal y = )\n";
    let err = parse(src).expect_err("must fail");
    let d = from_parse_error(&err);
    assert_eq!(d.code, "parse/invalid-syntax");
    assert!(d.is_error());
    assert_eq!(d.line, Some(2));
    assert!(d.column.unwrap() >= 1);
    let text = render(&d, src, &SourceMap::new(src));
    assert!(text.contains("error[parse/invalid-syntax] at 2:"), "{text}");
    assert!(text.contains("local y = )"), "{text}");
    assert!(text.contains('^'), "{text}");
}

#[test]
fn bag_deduplicates_and_orders_by_severity() {
    let mut bag = DiagnosticBag::new();
    bag.push(Diagnostic::warning("w/one", "first").span(Span::new(0, 1)));
    bag.push(Diagnostic::error("e/two", "second").span(Span::new(10, 11)));
    bag.push(Diagnostic::warning("w/one", "first").span(Span::new(0, 1)));
    bag.push(Diagnostic::info("i/three", "third"));
    assert_eq!(bag.len(), 3);
    assert_eq!(bag.errors(), 1);
    assert_eq!(bag.warnings(), 1);
    let ordered: Vec<&str> = bag.sorted().iter().map(|d| d.code.as_str()).collect();
    assert_eq!(ordered, vec!["e/two", "w/one", "i/three"]);
    assert_eq!(bag.summary(), "1 error, 1 warning, 1 note");
}

#[test]
fn summary_without_diagnostics() {
    let bag = DiagnosticBag::new();
    assert!(bag.is_empty());
    assert_eq!(bag.summary(), "no diagnostics");
    assert_eq!(render_all(&bag, ""), "");
}

#[test]
fn points_at_exact_offset() {
    let src = "alpha\nbeta\ngamma";
    let offset = src.find("beta").unwrap() as u32 + 1;
    let d = point_error("test/point", "here", src, offset);
    assert_eq!(d.line, Some(2));
    assert_eq!(d.column, Some(2));
    let text = render(&d, src, &SourceMap::new(src));
    assert!(text.contains("at 2:2"), "{text}");
    assert!(text.contains("beta"), "{text}");
}

#[test]
fn long_line_is_summarised_not_dumped() {
    let src = format!("x = {}", "1 + ".repeat(200));
    let span = Span::new(0, src.len());
    let d = Diagnostic::error("test/long", "long").span(span);
    let text = render(&d, &src, &SourceMap::new(&src));
    assert!(text.contains("line too long"), "{text}");
}

#[test]
fn diagnostic_serialises_to_stable_json() {
    let d = Diagnostic::warning("w/x", "msg").note("extra").span(Span::new(3, 4));
    let json = serde_json::to_value(&d).unwrap();
    assert_eq!(json["severity"], "warning");
    assert_eq!(json["code"], "w/x");
    assert_eq!(json["span"]["start"], 3);
    assert_eq!(json["notes"][0], "extra");
    assert_eq!(json["stage"], "engine");
}

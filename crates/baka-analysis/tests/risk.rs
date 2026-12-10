use baka_analysis::{
    assess, assess_with_source, CapabilityUse, Category, RiskLevel, RiskReport, Severity,
};
use baka_ir::{lower_chunk, Module};
use baka_parser::parse;

fn lower(src: &str) -> Module {
    let chunk = parse(src).expect("parse");
    lower_chunk(&chunk).expect("lower")
}

fn report(src: &str) -> RiskReport {
    assess_with_source(&lower(src), src)
}

fn capability<'a>(report: &'a RiskReport, api: &str) -> Option<&'a CapabilityUse> {
    report.capabilities.iter().find(|c| c.api == api)
}

#[test]
fn a_deferred_store_resolves_the_alias() {
    // The binding is declared bare and given its target on the next statement,
    // the shape an obfuscator uses so the dangerous name never appears next to
    // `local`. It is still one unconditional store before every read.
    let r = report("local run\nrun = os.execute\nrun(\"x\")\n");
    let use_ = capability(&r, "os.execute").expect("deferred alias");
    assert_eq!(use_.category, Category::Process);
    assert_eq!(use_.line, 3);
    assert_eq!(use_.count, 1);
    assert_eq!(r.level, RiskLevel::Medium);
}

#[test]
fn a_deferred_store_after_a_read_is_not_an_alias() {
    // The read before the store sees nil, so the binding is not an alias for
    // every use. Reporting nothing is the conservative half of the choice.
    let r = report("local run\nprint(run)\nrun = os.execute\nrun(\"x\")\n");
    assert!(capability(&r, "os.execute").is_none(), "{:#?}", r.capabilities);
}

#[test]
fn a_conditional_deferred_store_is_not_an_alias() {
    let r = report("local run\nif x then run = os.execute end\nrun(\"x\")\n");
    assert!(capability(&r, "os.execute").is_none(), "{:#?}", r.capabilities);
}

#[test]
fn a_deferred_store_is_not_an_alias_when_it_is_written_again() {
    let r = report("local run\nrun = os.execute\nrun = print\nrun(\"x\")\n");
    assert!(capability(&r, "os.execute").is_none(), "{:#?}", r.capabilities);
}

#[test]
fn no_op_script_has_no_capabilities() {
    let r = report("local x = 1\nreturn x\n");
    assert_eq!(r.score, 0);
    assert_eq!(r.level, RiskLevel::None);
    assert!(r.capabilities.is_empty(), "{:#?}", r.capabilities);
    assert!(r.endpoints.is_empty());
    assert!(r.summary.is_empty(), "{:#?}", r.summary);
}

#[test]
fn direct_os_execute_is_process() {
    let r = report("os.execute(\"x\")\n");
    let use_ = capability(&r, "os.execute").expect("os.execute");
    assert_eq!(use_.category, Category::Process);
    assert_eq!(use_.severity, Severity::High);
    assert_eq!(use_.line, 1);
    assert_eq!(use_.count, 1);
    assert!(r.level >= RiskLevel::Medium, "{:?}", r.level);
    assert_eq!(r.score, 30);
}

#[test]
fn single_assignment_alias_resolves() {
    let src = "local e = os.execute\ne(\"x\")\n";
    let r = report(src);
    let use_ = capability(&r, "os.execute").expect("resolved alias");
    assert_eq!(use_.category, Category::Process);
    assert_eq!(use_.line, 2);
    assert_eq!(use_.count, 1);
    assert_eq!(r.level, RiskLevel::Medium);
}

#[test]
fn a_capability_passed_to_another_function_is_still_reported() {
    // pcall(os.execute, ...) runs the shell through a higher-order call, so the
    // capability must not disappear just because the call site names pcall.
    let r = report("pcall(os.execute, \"calc\")\n");
    let use_ = capability(&r, "os.execute").expect("os.execute through pcall");
    assert_eq!(use_.category, Category::Process);
    assert_eq!(r.score, 30);
}

#[test]
fn a_capability_referenced_only_in_a_test_is_not_a_use() {
    // Feature detection reads the field but never calls it. The argument rule
    // deliberately does not turn every reference into a capability.
    let r = report("if os.execute then\n  local x = 1\nend\n");
    assert!(capability(&r, "os.execute").is_none(), "{:#?}", r.capabilities);
    assert_eq!(r.score, 0);
}

#[test]
fn capabilities_stored_in_a_dispatch_table_are_reported() {
    // A VM keeps its host surface in the table it dispatches through. The
    // functions are never named at the call site, so a store must count.
    let r = report("local t = { [1] = os.execute, open = io.open }\nreturn t\n");
    let exec = capability(&r, "os.execute").expect("os.execute stored in a table");
    assert_eq!(exec.category, Category::Process);
    assert_eq!(exec.line, 1);
    let open = capability(&r, "io.open").expect("io.open stored in a table");
    assert_eq!(open.category, Category::Filesystem);
    assert_eq!(open.line, 1);
    assert_eq!(r.score, 45);
    assert_eq!(r.level, RiskLevel::Medium);
}

#[test]
fn reassigned_alias_is_not_resolved() {
    let src = "local e = io.open\ne = print\ne(\"x\")\n";
    let r = report(src);
    assert!(!r
        .capabilities
        .iter()
        .any(|c| c.category == Category::Filesystem));
    assert!(capability(&r, "io.open").is_none());
    assert_eq!(r.score, 0);
}

#[test]
fn roblox_http_post_is_network_and_webhook_endpoint() {
    let src = "local h = game:GetService(\"HttpService\")\nh:PostAsync(\"https://discord.com/api/webhooks/1/x\", \"{}\")\n";
    let r = report(src);
    let use_ = capability(&r, "HttpService:PostAsync").expect("network path");
    assert_eq!(use_.category, Category::Network);
    assert_eq!(use_.line, 2);
    assert!(r
        .capabilities
        .iter()
        .any(|c| c.category == Category::Roblox));
    let endpoint = r
        .endpoints
        .iter()
        .find(|e| e.kind == "webhook")
        .expect("webhook");
    assert_eq!(endpoint.value, "https://discord.com/api/webhooks/1/x");
    assert_eq!(endpoint.line, 2);
    assert!(r.score >= 50, "{}", r.score);
    assert!(r.level >= RiskLevel::High, "{:?}", r.level);
    assert!(r
        .summary
        .iter()
        .any(|s| s == "References 1 external endpoint(s)."));
}

#[test]
fn load_is_dynamic_code() {
    let r = report("local f = load(\"return 1\")\nf()\n");
    let use_ = capability(&r, "load").expect("load");
    assert_eq!(use_.category, Category::DynamicCode);
    assert_eq!(r.level, RiskLevel::Low);
    assert!(r.notes.iter().any(|n| n.contains("load or loadstring")));
}

#[test]
fn literal_load_chunk_is_assessed() {
    let r = report("load(\"os.execute('x')\")\n");
    assert_eq!(r.loaded.len(), 1);
    assert_eq!(r.loaded[0].line, 1);
    assert_eq!(r.loaded[0].bytes, "os.execute('x')".len());
    assert!(
        r.loaded[0].capabilities.iter().any(|c| c.api == "os.execute"),
        "{:#?}",
        r.loaded[0].capabilities
    );
    assert!(r.loaded[0].level >= RiskLevel::Medium);
    assert!(r
        .notes
        .iter()
        .any(|n| n.contains("assessed separately")));
}

#[test]
fn aliased_loadstring_chunk_is_assessed() {
    let src = "local f = loadstring\nf(\"io.open('x')\")\n";
    let r = report(src);
    assert_eq!(r.loaded.len(), 1);
    assert!(
        r.loaded[0].capabilities.iter().any(|c| c.api == "io.open"),
        "{:#?}",
        r.loaded[0].capabilities
    );
}

#[test]
fn stable_string_local_is_followed() {
    let r = report("local payload = \"os.execute('x')\"\nload(payload)\n");
    assert_eq!(r.loaded.len(), 1);
    assert_eq!(r.loaded[0].line, 2);
    assert!(r.loaded[0]
        .capabilities
        .iter()
        .any(|c| c.api == "os.execute"));
}

#[test]
fn reassigned_string_local_is_not_followed() {
    let r = report("local payload = \"return 1\"\npayload = \"os.execute('x')\"\nload(payload)\n");
    assert!(r.loaded.is_empty());
    assert!(r.notes.iter().any(|n| n.contains("literal chunk text")));
}

#[test]
fn non_literal_load_is_not_followed() {
    let r = report("local s = \"return \" .. 1\nload(s)\n");
    assert!(r.loaded.is_empty());
    assert!(r.notes.iter().any(|n| n.contains("literal chunk text")));
}

#[test]
fn malformed_literal_chunk_is_ignored() {
    let r = report("load(\"not lua(\")\n");
    assert!(r.loaded.is_empty());
    assert_eq!(r.level, RiskLevel::Low);
}

#[test]
fn nested_literal_chunks_are_followed() {
    let r = report("load([=[load([[os.execute('x')]])]=])\n");
    assert_eq!(r.loaded.len(), 1);
    assert_eq!(r.loaded[0].loaded.len(), 1);
    assert!(r.loaded[0].loaded[0]
        .capabilities
        .iter()
        .any(|c| c.api == "os.execute"));
}

#[test]
fn duplicate_literal_chunks_are_assessed_once() {
    let r = report("load(\"return 1\")\nload(\"return 1\")\n");
    assert_eq!(r.loaded.len(), 1);
}

#[test]
fn debug_getinfo_is_anti_analysis() {
    let r = report("debug.getinfo(1)\n");
    let use_ = capability(&r, "debug.getinfo").expect("debug.getinfo");
    assert_eq!(use_.category, Category::AntiAnalysis);
    assert_eq!(use_.severity, Severity::Medium);
    assert_eq!(r.level, RiskLevel::Low);
}

#[test]
fn unrelated_execute_field_is_not_process() {
    let r = report("local t = {}\nt.execute()\n");
    assert!(!r
        .capabilities
        .iter()
        .any(|c| c.category == Category::Process));
    assert!(capability(&r, "os.execute").is_none());
    assert_eq!(r.score, 0);
}

#[test]
fn capabilities_and_summary_are_deterministic() {
    let src = "os.execute(\"x\")\nio.open(\"f\")\nload(\"return 1\")\nsetfenv(1, {})\ndebug.getinfo(1)\ngame:GetService(\"DataStoreService\"):GetAsync(\"k\")\nlocal h = game:GetService(\"HttpService\")\nh:PostAsync(\"https://example.com/x\", \"{}\")\n";
    let first = report(src);
    let second = report(src);

    let keys = |r: &RiskReport| -> Vec<(Category, String, Severity, u32, u32)> {
        r.capabilities
            .iter()
            .map(|c| (c.category, c.api.clone(), c.severity, c.line, c.count))
            .collect()
    };
    assert_eq!(keys(&first), keys(&second));
    assert_eq!(first.summary, second.summary);
    let endpoint_keys = |r: &RiskReport| -> Vec<(String, String, u32)> {
        r.endpoints
            .iter()
            .map(|e| (e.kind.clone(), e.value.clone(), e.line))
            .collect()
    };
    assert_eq!(endpoint_keys(&first), endpoint_keys(&second));
    assert_eq!(first.score, second.score);
    assert_eq!(first.level, second.level);

    for pair in first.capabilities.windows(2) {
        let (a, b) = (&pair[0], &pair[1]);
        assert!(
            a.severity > b.severity || (a.severity == b.severity && a.api <= b.api),
            "capabilities are not sorted: {a:?} then {b:?}"
        );
    }

    // Verify the category order through the representative sentences.
    let expected = [
        "Can execute shell commands (os.execute).",
        "Can contact the network (HttpService:PostAsync).",
        "Can read or write files (io.open).",
        "Can load and execute code at runtime (load).",
        "Can inspect or modify its environment (setfenv).",
        "Uses Roblox persistence services (DataStoreService).",
        "Probes the debug interface (debug.getinfo).",
    ];
    let mut cursor = 0usize;
    for sentence in &expected {
        let at = first.summary[cursor..]
            .iter()
            .position(|s| s == sentence)
            .unwrap_or_else(|| {
                panic!(
                    "missing summary sentence {sentence:?} in {:#?}",
                    first.summary
                )
            });
        cursor += at + 1;
    }
}

#[test]
fn assess_without_source_reports_zero_lines() {
    let m = lower("os.execute(\"x\")\n");
    let r = assess(&m);
    assert_eq!(r.score, 30);
    assert_eq!(r.capabilities[0].line, 0);
    assert!(r.notes.iter().any(|n| n.contains("line numbers are 0")));
}

#[test]
fn url_without_network_call_keeps_score_zero() {
    let r = report("local u = \"https://example.com/x\"\nreturn u\n");
    assert_eq!(r.score, 0);
    assert_eq!(r.level, RiskLevel::None);
    assert_eq!(r.endpoints.len(), 1);
    assert_eq!(r.endpoints[0].kind, "url");
    assert!(r
        .summary
        .iter()
        .any(|s| s == "References 1 external endpoint(s)."));
}

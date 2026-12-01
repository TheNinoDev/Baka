//! BAKA command line interface and desktop launcher.

mod bench;

use baka_codegen::{Dialect, OutputMode};
use baka_core::{EngineOptions, Status};
use clap::{Args, Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const EXIT_OK: u8 = 0;
const EXIT_FAIL: u8 = 1;
const EXIT_UNVERIFIED: u8 = 2;
const EXIT_USAGE: u8 = 3;

#[derive(Parser, Debug)]
#[command(
    name = "BAKA",
    version,
    about = "BAKA - semantic Lua/Luau deobfuscation engine",
    long_about = "BAKA reconstructs obfuscated Lua and Luau by proving semantics on a \
structured IR. Everything runs locally; analyzed scripts are only ever executed inside \
a resource-limited sandbox.",
    disable_help_subcommand = true
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Input file to deobfuscate (shorthand for "deobfuscate FILE").
    #[arg(value_name = "FILE")]
    file: Option<PathBuf>,

    #[command(flatten)]
    engine: EngineArgs,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Reconstruct a script.
    Deobfuscate(SourceArgs),
    /// Report structure, findings and metrics without rewriting.
    Analyze(SourceArgs),
    /// Compare an original script with generated output.
    Verify(VerifyArgs),
    /// Execute a script inside the sandbox.
    Run(SourceArgs),
    /// Download source text with size and SSRF protections.
    Fetch(FetchArgs),
    /// Run the headless HTTP API.
    Serve(ServeArgs),
    /// Start the API and open the desktop workspace in a browser.
    Ui(ServeArgs),
    /// Print the capability matrix.
    Capabilities {
        #[arg(long)]
        json: bool,
    },
    /// Run the built-in benchmark suite.
    Bench(bench::BenchArgs),
}

#[derive(Args, Debug, Clone)]
struct SourceArgs {
    /// Input file, or "-" for standard input.
    #[arg(value_name = "FILE")]
    file: Option<PathBuf>,
    /// Fetch source from an HTTP(S) URL.
    #[arg(long, value_name = "URL", conflicts_with_all = ["file", "text"])]
    url: Option<String>,
    /// Inline source text.
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["file", "url"])]
    text: Option<String>,
    #[command(flatten)]
    engine: EngineArgs,
}

#[derive(Args, Debug, Clone)]
struct VerifyArgs {
    /// Original script.
    #[arg(value_name = "ORIGINAL")]
    original: PathBuf,
    /// Generated script to compare against it.
    #[arg(long, value_name = "FILE")]
    generated: PathBuf,
    #[arg(long)]
    json: bool,
    #[arg(long)]
    no_differential: bool,
}

#[derive(Args, Debug, Clone)]
struct FetchArgs {
    /// HTTP(S) URL to fetch.
    url: String,
    /// Write the fetched text here instead of standard output.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Print the full fetch metadata as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug, Clone)]
struct ServeArgs {
    /// Address to bind.
    #[arg(long, default_value = baka_api::DEFAULT_BIND, value_name = "HOST:PORT")]
    bind: String,
    /// Do not open a browser (headless).
    #[arg(long)]
    no_open: bool,
}

#[derive(Args, Debug, Clone)]
struct EngineArgs {
    /// Output formatting mode.
    #[arg(long, value_enum, default_value_t = Mode::Clean)]
    mode: Mode,
    /// Output dialect.
    #[arg(long, value_enum, default_value_t = DialectArg::MatchInput)]
    dialect: DialectArg,
    /// Skip sandboxed differential verification.
    #[arg(long)]
    no_verify: bool,
    /// Skip pre-transform analysis.
    #[arg(long)]
    no_analysis: bool,
    /// Indentation width in spaces.
    #[arg(long, default_value_t = 2)]
    indent: usize,
    /// Maximum fixpoint rounds.
    #[arg(long, default_value_t = 16)]
    max_rounds: u32,
    /// Keep a closed pure main chunk intact instead of folding it to its result.
    #[arg(long)]
    no_whole_program: bool,
    /// Keep a deterministic prefix of the main chunk instead of folding it.
    #[arg(long)]
    no_prefix: bool,
    /// Keep short numeric loops instead of unrolling them.
    #[arg(long)]
    no_unroll: bool,
    /// Print the full engine report as JSON.
    #[arg(long)]
    json: bool,
    /// Write output here instead of standard output.
    #[arg(short, long, value_name = "FILE")]
    output: Option<PathBuf>,
    /// Print stage timings and pass counts to standard error.
    #[arg(long)]
    stats: bool,
}

impl EngineArgs {
    fn to_engine(&self) -> EngineOptions {
        let mut options = EngineOptions {
            output_mode: self.mode.into(),
            dialect: self.dialect.into(),
            indent: self.indent,
            verify: !self.no_verify,
            analysis: !self.no_analysis,
            ..EngineOptions::default()
        };
        options.transform.max_rounds = self.max_rounds.clamp(1, 64);
        options.transform.whole_program = !self.no_whole_program;
        options.transform.closed_prefix = !self.no_prefix;
        options.transform.unroll = !self.no_unroll;
        options
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum Mode {
    Faithful,
    Clean,
    Aggressive,
    Analysis,
}

impl From<Mode> for OutputMode {
    fn from(m: Mode) -> Self {
        match m {
            Mode::Faithful => OutputMode::Faithful,
            Mode::Clean => OutputMode::Clean,
            Mode::Aggressive => OutputMode::Aggressive,
            Mode::Analysis => OutputMode::Analysis,
        }
    }
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum DialectArg {
    MatchInput,
    Lua,
    Luau,
}

impl From<DialectArg> for Dialect {
    fn from(d: DialectArg) -> Self {
        match d {
            DialectArg::MatchInput => Dialect::MatchInput,
            DialectArg::Lua => Dialect::Lua,
            DialectArg::Luau => Dialect::Luau,
        }
    }
}

fn main() -> ExitCode {
    let cli = Cli::parse();

    let code = match cli.command {
        None => match cli.file {
            Some(file) => run_deobfuscate(SourceArgs {
                file: Some(file),
                url: None,
                text: None,
                engine: cli.engine,
            }),
            None => {
                eprintln!("BAKA {}: semantic recovery for Lua and Luau", env!("CARGO_PKG_VERSION"));
                eprintln!("Run 'BAKA --help' for usage.");
                EXIT_USAGE
            }
        },
        Some(Command::Deobfuscate(args)) => run_deobfuscate(args),
        Some(Command::Analyze(args)) => run_analyze(args),
        Some(Command::Verify(args)) => run_verify(args),
        Some(Command::Run(args)) => run_script(args),
        Some(Command::Fetch(args)) => run_fetch(args),
        Some(Command::Serve(args)) => run_server(args, false),
        Some(Command::Ui(args)) => run_server(args, true),
        Some(Command::Capabilities { json }) => run_capabilities(json),
        Some(Command::Bench(args)) => bench::run(args),
    };
    ExitCode::from(code)
}

// -- input -------------------------------------------------------------------

fn resolve_source(args: &SourceArgs) -> Result<String, String> {
    if let Some(text) = &args.text {
        return Ok(text.clone());
    }
    if let Some(url) = &args.url {
        let doc = baka_fetch::fetch(url, &baka_fetch::FetchConfig::default())
            .map_err(|e| format!("fetch failed: {e}"))?;
        if doc.encoding == baka_fetch::TextEncoding::Latin1 {
            eprintln!("note: {} was decoded as Latin-1", doc.final_url);
        }
        return Ok(doc.source);
    }
    match &args.file {
        Some(path) if path.as_os_str() == "-" => read_stdin(),
        Some(path) => std::fs::read_to_string(path)
            .map_err(|e| format!("could not read {}: {e}", path.display())),
        None => {
            if std::io::stdin().is_terminal() {
                Err("no input: pass a file, --url, --text, or pipe source on stdin".into())
            } else {
                read_stdin()
            }
        }
    }
}

fn read_stdin() -> Result<String, String> {
    let mut text = String::new();
    std::io::stdin()
        .read_to_string(&mut text)
        .map_err(|e| format!("could not read standard input: {e}"))?;
    Ok(text)
}

fn write_output(code: &str, output: &Option<PathBuf>) -> Result<(), String> {
    match output {
        Some(path) => std::fs::write(path, code)
            .map_err(|e| format!("could not write {}: {e}", path.display())),
        None => {
            let stdout = std::io::stdout();
            let mut lock = stdout.lock();
            lock.write_all(code.as_bytes())
                .map_err(|e| format!("could not write output: {e}"))?;
            if !code.ends_with('\n') {
                let _ = lock.write_all(b"\n");
            }
            Ok(())
        }
    }
}

// -- commands ----------------------------------------------------------------

fn run_deobfuscate(args: SourceArgs) -> u8 {
    let source = match resolve_source(&args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_USAGE;
        }
    };
    let options = args.engine.to_engine();
    let report = baka_core::deobfuscate(&source, &options);

    if args.engine.json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => {
                if let Err(e) = write_output(&json, &args.engine.output) {
                    eprintln!("error: {e}");
                    return EXIT_FAIL;
                }
            }
            Err(e) => {
                eprintln!("error: could not serialize the report: {e}");
                return EXIT_FAIL;
            }
        }
    } else {
        if let Err(e) = write_output(&report.code, &args.engine.output) {
            eprintln!("error: {e}");
            return EXIT_FAIL;
        }
        print_report_stderr(&report, args.engine.stats);
    }

    match report.status {
        Status::Verified | Status::Unverified => EXIT_OK,
        _ => EXIT_FAIL,
    }
}

fn print_report_stderr(report: &baka_core::DeobfuscateReport, stats: bool) {
    let mut err = std::io::stderr().lock();
    let _ = writeln!(
        err,
        "{} {} | {} -> {} bytes | {} changes | {} ms",
        match report.status {
            Status::Verified => "verified",
            Status::Unverified => "unverified",
            Status::Rejected => "rejected",
            Status::Error => "error",
        },
        report.output_dialect,
        report.input_bytes,
        report.output_bytes,
        report.transform.total_changes,
        report.timings.total_ms.round() as u64
    );
    if report.fallback_used {
        let _ = writeln!(err, "note: the rewrite failed verification; the faithful reprint is shown");
    }
    let bag = &report.diagnostics;
    if !bag.is_empty() {
        let _ = writeln!(err, "{}", bag.summary());
        for d in bag.sorted().iter().take(20) {
            let pos = match (d.line, d.column) {
                (Some(l), Some(c)) => format!("{l}:{c} "),
                (Some(l), None) => format!("{l} "),
                _ => String::new(),
            };
            let _ = writeln!(err, "  {}{} {}: {}", pos, d.severity.as_str(), d.code, d.message);
        }
        if bag.len() > 20 {
            let _ = writeln!(err, "  ... {} more", bag.len() - 20);
        }
    }
    for note in &report.notes {
        let _ = writeln!(err, "note: {note}");
    }
    if stats {
        let t = &report.timings;
        let _ = writeln!(
            err,
            "stages: parse {:.2} ms, analyze {:.2} ms, transform {:.2} ms, codegen {:.2} ms, verify {:.2} ms",
            t.parse_ms, t.analyze_ms, t.transform_ms, t.codegen_ms, t.verify_ms
        );
        for (kind, changes) in &report.transform.passes {
            let _ = writeln!(err, "  {kind}: {changes}");
        }
        if let Some(v) = &report.verification {
            let _ = writeln!(
                err,
                "verification: {:?} ({} matched, {} mismatched, {} inconclusive)",
                v.status, v.matched_cases, v.mismatched_cases, v.inconclusive_cases
            );
        }
    }
}

fn run_analyze(args: SourceArgs) -> u8 {
    let source = match resolve_source(&args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_USAGE;
        }
    };
    let options = args.engine.to_engine();
    let outcome = baka_core::analyze_source(&source, &options);

    if args.engine.json {
        let json = match serde_json::to_string_pretty(&outcome) {
            Ok(j) => j,
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_FAIL;
            }
        };
        if let Err(e) = write_output(&json, &args.engine.output) {
            eprintln!("error: {e}");
            return EXIT_FAIL;
        }
        return if outcome.ok { EXIT_OK } else { EXIT_FAIL };
    }

    let mut out = std::io::stdout().lock();
    if !outcome.ok {
        for d in outcome.diagnostics.sorted() {
            let pos = match (d.line, d.column) {
                (Some(l), Some(c)) => format!("{l}:{c}: "),
                _ => String::new(),
            };
            let _ = writeln!(out, "{pos}{}: {}", d.severity.as_str(), d.message);
        }
        return EXIT_FAIL;
    }
    let report = outcome.report.expect("ok implies a report");
    let m = &report.metrics;
    let _ = writeln!(out, "language      {}", report.language);
    let _ = writeln!(out, "size          {} bytes, {} lines", report.bytes, report.lines);
    let _ = writeln!(out, "functions     {}", report.functions.len());
    let _ = writeln!(out, "statements    {}", m.statements);
    let _ = writeln!(out, "expressions   {}", m.expressions);
    let _ = writeln!(out, "branches      {}", m.branches);
    let _ = writeln!(out, "loops         {}", m.loops);
    let _ = writeln!(out, "cyclomatic    {}", m.cyclomatic);
    let _ = writeln!(out, "strings       {} distinct, {} bytes", report.literals.distinct_strings, report.literals.string_bytes);
    let _ = writeln!(out, "score         {}/100", m.obfuscation_score);
    if !report.findings.is_empty() {
        let _ = writeln!(out, "\nfindings");
        for f in &report.findings {
            let _ = writeln!(out, "  [{:?}] {}: {}", f.severity, f.title, f.detail);
        }
    }
    let risk = &report.risk;
    let _ = writeln!(out, "behavior      {} / 100 ({:?})", risk.score, risk.level);
    if !risk.capabilities.is_empty() {
        let _ = writeln!(out, "\ncapabilities");
        for cap in &risk.capabilities {
            let line = if cap.line > 0 { format!(" line {}", cap.line) } else { String::new() };
            let _ = writeln!(
                out,
                "  [{:?}] {}{} ×{} — {}",
                cap.category, cap.api, line, cap.count, cap.detail
            );
        }
    }
    if !risk.endpoints.is_empty() {
        let _ = writeln!(out, "\nendpoints");
        for ep in &risk.endpoints {
            let line = if ep.line > 0 { format!(" line {}", ep.line) } else { String::new() };
            let _ = writeln!(out, "  {} {}{}", ep.kind, ep.value, line);
        }
    }
    if !report.globals.is_empty() {
        let _ = writeln!(out, "\nglobals       {}", report.globals.join(", "));
    }
    if !report.functions.is_empty() {
        let _ = writeln!(out, "\nfunctions");
        for f in report.functions.iter().take(40) {
            let _ = writeln!(
                out,
                "  {:<28} params {}  stmts {}  branches {}  cyclomatic {}",
                f.name, f.params, f.statements, f.branches, f.cyclomatic
            );
        }
    }
    EXIT_OK
}

fn run_verify(args: VerifyArgs) -> u8 {
    let original = match std::fs::read_to_string(&args.original) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: could not read {}: {e}", args.original.display());
            return EXIT_USAGE;
        }
    };
    let generated = match std::fs::read_to_string(&args.generated) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: could not read {}: {e}", args.generated.display());
            return EXIT_USAGE;
        }
    };
    let mut options = EngineOptions::default();
    options.differential = !args.no_differential;
    let report = match baka_core::verify_sources(&original, &generated, &options) {
        Ok(r) => r,
        Err(bag) => {
            eprintln!("error: {}", bag.summary());
            for d in bag.sorted() {
                eprintln!("  {}: {}", d.code, d.message);
            }
            return EXIT_FAIL;
        }
    };
    if args.json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => {
                println!("{json}");
            }
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_FAIL;
            }
        }
    } else {
        println!("status        {:?}", report.status);
        println!("method        {}", report.method);
        println!("scope         {}", report.scope);
        println!("reparsed      {}", report.reparsed);
        println!("fixed point   {}", report.printer_fixed_point);
        println!(
            "cases         {} matched, {} mismatched, {} inconclusive",
            report.matched_cases, report.mismatched_cases, report.inconclusive_cases
        );
        for case in &report.cases {
            let detail = match &case.detail {
                Some(d) => format!(" - {d}"),
                None => String::new(),
            };
            println!("  {:<12} {:?}{}", case.profile, case.verdict, detail);
        }
        for finding in &report.findings {
            println!("  {} [{}]: {}", finding.kind, finding.severity, finding.message);
        }
    }
    match report.status {
        baka_verify::VerifyStatus::Verified => EXIT_OK,
        baka_verify::VerifyStatus::Unverified => EXIT_UNVERIFIED,
        _ => EXIT_FAIL,
    }
}

fn run_script(args: SourceArgs) -> u8 {
    let source = match resolve_source(&args) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_USAGE;
        }
    };
    let options = args.engine.to_engine();
    match baka_core::run_sandboxed(&source, &options) {
        Ok(report) => {
            if args.engine.json {
                println!("{}", serde_json::to_string_pretty(&report).unwrap_or_default());
            } else {
                println!("status   {}", report.status);
                println!("steps    {}", report.steps);
                println!("elapsed  {:.2} ms", report.elapsed_ms);
                if !report.output.is_empty() {
                    println!("output");
                    for line in &report.output {
                        println!("  {line}");
                    }
                }
                if !report.returns.is_empty() {
                    println!("returns  {}", report.returns.join(", "));
                }
                if let Some(error) = &report.error {
                    println!("error    {error}");
                }
                for note in &report.simulated {
                    println!("note     simulated: {note}");
                }
            }
            if report.status == "completed" { EXIT_OK } else { EXIT_FAIL }
        }
        Err(bag) => {
            eprintln!("error: {}", bag.summary());
            EXIT_FAIL
        }
    }
}

fn run_fetch(args: FetchArgs) -> u8 {
    match baka_fetch::fetch(&args.url, &baka_fetch::FetchConfig::default()) {
        Ok(doc) => {
            if args.json {
                match serde_json::to_string_pretty(&doc) {
                    Ok(json) => {
                        if let Err(e) = write_output(&json, &args.output) {
                            eprintln!("error: {e}");
                            return EXIT_FAIL;
                        }
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        return EXIT_FAIL;
                    }
                }
            } else if let Err(e) = write_output(&doc.source, &args.output) {
                eprintln!("error: {e}");
                return EXIT_FAIL;
            }
            eprintln!(
                "{} | {} bytes | {}",
                doc.final_url,
                doc.bytes,
                doc.sha256
            );
            EXIT_OK
        }
        Err(e) => {
            eprintln!("error: {e}");
            EXIT_FAIL
        }
    }
}

fn run_server(args: ServeArgs, open: bool) -> u8 {
    let bind = args.bind.clone();
    let port = bind.rsplit(':').next().unwrap_or("8787");
    let url = if bind.starts_with("0.0.0.0:") || bind.starts_with("[::]:") {
        format!("http://127.0.0.1:{port}")
    } else {
        format!("http://{bind}")
    };

    if open && !args.no_open {
        eprintln!("BAKA workspace: {url}");
        open_browser(&url);
    } else {
        eprintln!("BAKA listening on {url}");
    }

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: could not start the runtime: {e}");
            return EXIT_FAIL;
        }
    };
    match runtime.block_on(baka_api::serve(&bind)) {
        Ok(()) => EXIT_OK,
        Err(e) => {
            eprintln!("error: {e}");
            EXIT_FAIL
        }
    }
}

fn open_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/C", "start", "", url])
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open").arg(url).spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open").arg(url).spawn();
    }
}

fn run_capabilities(json: bool) -> u8 {
    if json {
        let payload = serde_json::json!({
            "version": env!("CARGO_PKG_VERSION"),
            "formats": baka_core::capabilities::FORMATS,
            "capabilities": baka_core::capabilities::matrix(),
            "notes": baka_core::capabilities::honesty_notes(),
        });
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_FAIL;
            }
        }
        return EXIT_OK;
    }
    println!("BAKA {} - semantic recovery", env!("CARGO_PKG_VERSION"));
    for cap in baka_core::capabilities::matrix() {
        let support = match cap.support {
            baka_core::Support::Supported => "supported",
            baka_core::Support::Partial => "partial",
            baka_core::Support::Detected => "detected",
            baka_core::Support::Unsupported => "unsupported",
        };
        println!("\n{:<12} {}", support, cap.title);
        println!("  {}", cap.detail);
        if let Some(limit) = &cap.limit {
            println!("  limit: {limit}");
        }
    }
    EXIT_OK
}

//! BAKA command line interface and desktop launcher.

#[cfg(feature = "dev")]
mod bench;

use baka_codegen::{Dialect, OutputMode};
use baka_core::{EngineOptions, Status};
use clap::{Args, CommandFactory, FromArgMatches, Parser, Subcommand, ValueEnum};
use std::io::{IsTerminal, Read, Write};
use std::path::PathBuf;
use std::process::ExitCode;

const EXIT_OK: u8 = 0;
const EXIT_FAIL: u8 = 1;
const EXIT_UNVERIFIED: u8 = 2;
const EXIT_USAGE: u8 = 3;

#[cfg(feature = "dev")]
const BUILD_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev");
#[cfg(not(feature = "dev"))]
const BUILD_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser, Debug)]
#[command(
    name = "BAKA",
    version,
    about = "Reconstruct readable Lua and Luau from obfuscated scripts.",
    long_about = "BAKA reconstructs obfuscated Lua and Luau by proving semantics on a structured \
IR. Everything runs locally; analyzed scripts are only ever executed inside a resource-limited \
sandbox. Run BAKA without arguments to open the desktop workspace.",
    after_help = "QUICK START\n  BAKA script.lua              Write script.deobf.lua\n  BAKA script.lua --stdout     Print the result instead\n  BAKA script.lua -o clean.lua Pick the output path\n  BAKA ui                      Open the desktop workspace in its own window\n  BAKA deobf script.lua        Shorter alias for `deobfuscate`\n  BAKA analyze script.lua      Explain structure, metrics and risk\n  BAKA run script.lua          Execute the script in the sandbox\n  BAKA guide                   Show a guided tour of every command\n\nINPUT\n  Use \"-\" to read from standard input, --url to fetch a remote script, or\n  --text to pass source directly. Exit codes: 0 success, 1 engine error,\n  2 unverified, 3 usage error.\n\nDEVELOPER BUILD\n  BAKA-dev.exe adds `verify`, `serve`, `capabilities` and `bench`.",
    help_template = "{before-help}{name} {version}\n{about}\n\n{usage-heading} {usage}\n\n{all-args}{after-help}"
)]
struct Cli {
    #[command(subcommand)]
    command: Option<Command>,

    /// Script to reconstruct (shorthand for "BAKA deobfuscate FILE").
    #[arg(value_name = "FILE")]
    file: Option<PathBuf>,

    #[command(flatten)]
    engine: EngineArgs,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Reconstruct a script into readable source.
    #[command(visible_aliases = ["deobf", "deob", "d"])]
    Deobfuscate(SourceArgs),
    /// Open the desktop workspace in its own native window.
    #[command(visible_aliases = ["app", "desktop"])]
    Ui,
    /// Report structure, metrics and risk without rewriting.
    #[command(visible_aliases = ["info", "scan"])]
    Analyze(SourceArgs),
    /// Execute a script inside the resource-limited sandbox.
    #[command(visible_aliases = ["exec", "x"])]
    Run(SourceArgs),
    /// Check a generated script against the original. Developer build only.
    #[cfg(feature = "dev")]
    #[command(visible_alias = "ver")]
    Verify(VerifyArgs),
    /// Show a guided tour with examples for every command.
    Guide,
    /// Download a remote script with size and SSRF protections.
    #[command(visible_alias = "get")]
    Fetch(FetchArgs),
    /// Run the headless HTTP API (no window). Developer build only.
    #[cfg(feature = "dev")]
    #[command(visible_alias = "server")]
    Serve(ServeArgs),
    /// Show what BAKA can and cannot do. Developer build only.
    #[cfg(feature = "dev")]
    #[command(visible_alias = "caps")]
    Capabilities {
        /// Print the matrix as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Run the built-in benchmark suite. Developer build only.
    #[cfg(feature = "dev")]
    #[command(visible_alias = "benchmark")]
    Bench(bench::BenchArgs),
}

#[derive(Args, Debug, Clone)]
struct SourceArgs {
    /// Lua or Luau file to read ("-" reads standard input).
    #[arg(value_name = "FILE")]
    file: Option<PathBuf>,
    /// Fetch the script from an HTTP(S) URL instead of a file.
    #[arg(long, value_name = "URL", conflicts_with_all = ["file", "text"])]
    url: Option<String>,
    /// Pass the script text directly on the command line.
    #[arg(long, value_name = "TEXT", conflicts_with_all = ["file", "url"])]
    text: Option<String>,
    #[command(flatten)]
    engine: EngineArgs,
}

#[cfg(feature = "dev")]
#[derive(Args, Debug, Clone)]
struct VerifyArgs {
    /// Original script.
    #[arg(value_name = "ORIGINAL")]
    original: PathBuf,
    /// Generated script that should match the original.
    #[arg(long, value_name = "FILE")]
    generated: PathBuf,
    /// Print the comparison as JSON.
    #[arg(long)]
    json: bool,
    /// Skip executing both scripts side by side.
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

#[cfg(feature = "dev")]
#[derive(Args, Debug, Clone)]
struct ServeArgs {
    /// Address to bind (default 127.0.0.1:8787).
    #[arg(long, default_value = baka_api::DEFAULT_BIND, value_name = "HOST:PORT")]
    bind: String,
}

#[derive(Args, Debug, Clone)]
struct EngineArgs {
    /// Output style: faithful, clean, aggressive or analysis.
    #[arg(long, short = 'm', value_enum, default_value_t = Mode::Clean, help_heading = "Output")]
    mode: Mode,
    /// Output dialect: match-input keeps the detected one.
    #[arg(long, short = 't', value_enum, default_value_t = DialectArg::MatchInput, help_heading = "Output")]
    dialect: DialectArg,
    /// Indentation width in spaces.
    #[arg(long, default_value_t = 2, help_heading = "Output")]
    indent: usize,
    /// Write the result here instead of the default file.
    #[arg(short, long, value_name = "FILE", help_heading = "Output")]
    output: Option<PathBuf>,
    /// Print the result to standard output instead of writing a file.
    #[arg(long, help_heading = "Output")]
    stdout: bool,
    /// Print the full engine report as JSON.
    #[arg(long, short = 'j', help_heading = "Output")]
    json: bool,

    /// Skip sandboxed differential verification of the result.
    #[arg(long, help_heading = "Verification")]
    no_verify: bool,
    /// Print stage timings and pass counts to standard error.
    #[arg(long, help_heading = "Verification")]
    stats: bool,

    /// Skip pre-transform analysis.
    #[arg(long, help_heading = "Rewrite")]
    no_analysis: bool,
    /// Maximum fixpoint rounds.
    #[arg(long, default_value_t = 16, help_heading = "Rewrite")]
    max_rounds: u32,
    /// Keep a closed pure main chunk instead of folding it to its result.
    #[arg(long, help_heading = "Rewrite")]
    no_whole_program: bool,
    /// Keep a deterministic prefix of the main chunk instead of folding it.
    #[arg(long, help_heading = "Rewrite")]
    no_prefix: bool,
    /// Keep short numeric loops instead of unrolling them.
    #[arg(long, help_heading = "Rewrite")]
    no_unroll: bool,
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
    let matches = match Cli::command().version(BUILD_VERSION).try_get_matches() {
        Ok(matches) => matches,
        Err(error) => {
            // clap exits with 2 for usage errors, which is reserved here for an
            // unverified rewrite. Print the message and use the documented code.
            let code = match error.kind() {
                clap::error::ErrorKind::DisplayHelp | clap::error::ErrorKind::DisplayVersion => {
                    EXIT_OK
                }
                _ => EXIT_USAGE,
            };
            let _ = error.print();
            return ExitCode::from(code);
        }
    };
    let cli = match Cli::from_arg_matches(&matches) {
        Ok(cli) => cli,
        Err(e) => {
            let _ = e.print();
            return ExitCode::from(EXIT_USAGE);
        }
    };
    let launched_from_shell = cli.file.is_none() && launched_by_explorer();

    let code = match cli.command {
        None => match cli.file {
            Some(file) => run_deobfuscate(SourceArgs {
                file: Some(file),
                url: None,
                text: None,
                engine: cli.engine,
            }),
            None => run_desktop(launched_from_shell),
        },
        Some(Command::Deobfuscate(args)) => run_deobfuscate(args),
        Some(Command::Ui) => run_desktop(false),
        Some(Command::Analyze(args)) => run_analyze(args),
        Some(Command::Run(args)) => run_script(args),
        #[cfg(feature = "dev")]
        Some(Command::Verify(args)) => run_verify(args),
        Some(Command::Guide) => run_guide(),
        #[cfg(feature = "dev")]
        Some(Command::Serve(args)) => run_server(args),
        #[cfg(feature = "dev")]
        Some(Command::Capabilities { json }) => run_capabilities(json),
        Some(Command::Fetch(args)) => run_fetch(args),
        #[cfg(feature = "dev")]
        Some(Command::Bench(args)) => bench::run(args),
    };
    ExitCode::from(code)
}

// -- desktop ----------------------------------------------------------------

/// Open the native desktop window.
///
/// `from_shell` is true when the executable was started by a double click, in
/// which case Windows created a console that belongs only to this process. The
/// window is the real user interface there, so the console is hidden. Starting
/// BAKA from a terminal keeps the console and prints a short hint instead.
fn run_desktop(from_shell: bool) -> u8 {
    if from_shell {
        console::hide();
    } else {
        eprintln!("Opening the BAKA desktop window...");
    }

    match baka_desktop::launch() {
        Ok(()) => EXIT_OK,
        Err(e) => {
            if from_shell {
                console::show();
            }
            eprintln!("error: could not open the desktop window: {e}");
            eprintln!("hint: install the Microsoft Edge WebView2 runtime, or run");
            eprintln!("      `BAKA serve` and open the printed address in a browser.");
            if from_shell {
                eprintln!();
                eprintln!("Press Enter to close this window.");
                let mut line = String::new();
                let _ = std::io::stdin().read_line(&mut line);
            }
            EXIT_FAIL
        }
    }
}

/// True when a double click created a console owned by this process alone.
///
/// A terminal launch shares its console with the shell, so the process list
/// contains more than one entry. This distinction lets `BAKA.exe` open the
/// desktop window silently when double clicked while `BAKA` in a terminal
/// keeps its console and its command-line behaviour.
#[cfg(target_os = "windows")]
fn launched_by_explorer() -> bool {
    let mut processes = [0u32; 4];
    let count = unsafe { console::GetConsoleProcessList(processes.as_mut_ptr(), 4) };
    count == 1
}

#[cfg(not(target_os = "windows"))]
fn launched_by_explorer() -> bool {
    false
}

#[cfg(target_os = "windows")]
mod console {
    #[link(name = "kernel32")]
    extern "system" {
        pub fn GetConsoleProcessList(processes: *mut u32, count: u32) -> u32;
        fn GetConsoleWindow() -> isize;
    }

    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(window: isize, command: i32) -> i32;
    }

    const SW_HIDE: i32 = 0;
    const SW_SHOW: i32 = 5;

    pub fn hide() {
        let window = unsafe { GetConsoleWindow() };
        if window != 0 {
            unsafe {
                ShowWindow(window, SW_HIDE);
            }
        }
    }

    pub fn show() {
        let window = unsafe { GetConsoleWindow() };
        if window != 0 {
            unsafe {
                ShowWindow(window, SW_SHOW);
            }
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod console {
    pub fn hide() {}
    pub fn show() {}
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
        Some(path) if path.is_dir() => Err(format!(
            "{} is a directory; pass a Lua or Luau file",
            path.display()
        )),
        Some(path) => std::fs::read_to_string(path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                format!(
                    "could not find {}; pass a Lua/Luau file, or run `BAKA ui`",
                    path.display()
                )
            } else {
                format!("could not read {}: {e}", path.display())
            }
        }),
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

fn write_output(code: &str, output: Option<&std::path::Path>) -> Result<(), String> {
    match output {
        Some(path) if path.as_os_str() != "-" => std::fs::write(path, code)
            .map_err(|e| format!("could not write {}: {e}", path.display())),
        _ => {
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

/// Where a reconstruction goes when the user did not pass `--output`.
///
/// A real input file gets a sibling `NAME.deobf.EXT` file, because printing
/// reconstructed source into a terminal is not how anyone reads or runs it.
/// Standard input, `--text` and `--url` have no natural file name, so they keep
/// the traditional standard-output behaviour and remain easy to pipe.
fn output_destination(args: &SourceArgs) -> Option<PathBuf> {
    if args.engine.stdout {
        return Some(PathBuf::from("-"));
    }
    if let Some(path) = &args.engine.output {
        return Some(path.clone());
    }
    if args.engine.json {
        return None;
    }
    let file = args.file.as_ref()?;
    if file.as_os_str() == "-" {
        return None;
    }
    Some(default_output_path(file))
}

fn default_output_path(input: &std::path::Path) -> PathBuf {
    let stem = input
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| "script".to_string());
    let extension = input
        .extension()
        .and_then(|e| e.to_str())
        .filter(|e| e.eq_ignore_ascii_case("lua") || e.eq_ignore_ascii_case("luau"))
        .unwrap_or("lua");
    input.with_file_name(format!("{stem}.deobf.{extension}"))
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
    let destination = output_destination(&args);

    if args.engine.json {
        match serde_json::to_string_pretty(&report) {
            Ok(json) => {
                if let Err(e) = write_output(&json, destination.as_deref()) {
                    eprintln!("error: {e}");
                    return EXIT_FAIL;
                }
            }
            Err(e) => {
                eprintln!("error: could not serialize the report: {e}");
                return EXIT_FAIL;
            }
        }
    } else if report.status == Status::Error {
        // Nothing was produced. Writing here would replace a previous output
        // file with an empty string or an unchanged copy of the broken input.
        print_report_stderr(&report, args.engine.stats);
    } else {
        if let Err(e) = write_output(&report.code, destination.as_deref()) {
            eprintln!("error: {e}");
            return EXIT_FAIL;
        }
        print_report_stderr(&report, args.engine.stats);
    }

    if args.engine.json || report.status != Status::Error {
        if let Some(path) = destination.as_deref().filter(|p| p.as_os_str() != "-") {
            eprintln!("wrote {}", path.display());
        }
    }

    match report.status {
        Status::Verified => EXIT_OK,
        Status::Unverified => EXIT_UNVERIFIED,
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
        if let Err(e) = write_output(&json, args.engine.output.as_deref()) {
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

#[cfg(feature = "dev")]
#[cfg(feature = "dev")]
#[cfg(feature = "dev")]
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
                        if let Err(e) = write_output(&json, args.output.as_deref()) {
                            eprintln!("error: {e}");
                            return EXIT_FAIL;
                        }
                    }
                    Err(e) => {
                        eprintln!("error: {e}");
                        return EXIT_FAIL;
                    }
                }
            } else if let Err(e) = write_output(&doc.source, args.output.as_deref()) {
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

#[cfg(feature = "dev")]
fn run_server(args: ServeArgs) -> u8 {
    let bind = args.bind.clone();
    let port = bind.rsplit(':').next().unwrap_or("8787");
    let url = if bind.starts_with("0.0.0.0:") || bind.starts_with("[::]:") {
        format!("http://127.0.0.1:{port}")
    } else {
        format!("http://{bind}")
    };

    eprintln!("BAKA listening on {url}");
    eprintln!("The headless API is ready. Press Ctrl+C to stop.");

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
            if e.to_string().contains("address already in use") {
                eprintln!("error: {url} is already in use");
                eprintln!("hint: pass --bind 127.0.0.1:PORT to choose another port.");
            } else {
                eprintln!("error: {e}");
            }
            EXIT_FAIL
        }
    }
}

fn run_guide() -> u8 {
    let mut out = std::io::stdout().lock();
    let _ = writeln!(
        out,
        "BAKA {} - guided tour\n",
        BUILD_VERSION
    );
    let _ = writeln!(
        out,
        "1. Reconstruct a script\n   \
         BAKA script.lua              writes script.deobf.lua\n   \
         BAKA script.lua --stdout     prints the result instead\n   \
         BAKA script.lua -o clean.lua picks the output path\n   \
         BAKA deobf script.lua        shorter alias\n\n   \
         Modes:\n     \
         faithful    keep the original structure, rewrite only what is proven\n     \
         clean       default: readable names, formatting and folded constants\n     \
         aggressive  fold as much as the sandbox can prove\n     \
         analysis    prefer explanatory structure over compactness\n"
    );
    let _ = writeln!(
        out,
        "2. Understand a script without changing it\n   \
         BAKA analyze script.lua\n   \
         BAKA analyze script.lua --json\n\n   \
         Reports language, metrics, literals, findings, capabilities and risk.\n"
    );
    let _ = writeln!(
        out,
        "3. Run a script safely\n   \
         BAKA run script.lua\n\n   \
         The sandbox has step, memory and output limits and no filesystem,\n   \
         process or network access.\n"
    );
    let _ = writeln!(
        out,
        "4. Trust the output\n   \
         Every reconstruction is reparsed and executed beside the original\n   \
         inside the sandbox. Exit code 2 means it could not be verified.\n"
    );
    let _ = writeln!(
        out,
        "5. Work without the terminal\n   \
         BAKA ui\n\n   \
         Opens the desktop workspace in its own window. The window is a native\n   \
         Tauri shell, not a browser tab.\n"
    );
    #[cfg(feature = "dev")]
    let _ = writeln!(
        out,
        "6. Developer and CI commands\n   \
         BAKA verify orig.lua --generated clean.lua  differential re-check\n   \
         BAKA serve                    headless HTTP API for integrations\n   \
         BAKA capabilities             full support matrix\n   \
         BAKA bench --runs 5           reproducible benchmark suite\n"
    );
    let _ = writeln!(
        out,
        "Input can be a file, \"-\" for standard input, --url for a remote script,\n\
         or --text for source passed directly. Add --json for machine-readable\n\
         reports. A file input writes a sibling NAME.deobf.EXT file.\n"
    );
    let _ = writeln!(
        out,
        "Exit codes: 0 success, 1 engine error, 2 unverified, 3 usage error."
    );
    EXIT_OK
}

#[cfg(feature = "dev")]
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

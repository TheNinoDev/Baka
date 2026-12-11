//! BAKA command line interface and desktop launcher.

// Release builds are window-subsystem binaries so a double click never opens a
// console. When the executable is started from a terminal the parent console is
// attached at startup, which restores stdout/stderr and the usual CLI UX.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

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

#[cfg(all(feature = "slm-embedded", feature = "dev"))]
const BUILD_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev-ai");
#[cfg(all(feature = "slm-embedded", not(feature = "dev")))]
const BUILD_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-ai");
#[cfg(all(not(feature = "slm-embedded"), feature = "dev"))]
const BUILD_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "-dev");
#[cfg(all(not(feature = "slm-embedded"), not(feature = "dev")))]
const BUILD_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser, Debug)]
#[command(
    name = "BAKA",
    version,
    about = "Reconstruct readable Lua and Luau from obfuscated scripts.",
    long_about = "BAKA reconstructs obfuscated Lua and Luau by proving semantics on a structured \
IR. Everything runs locally; analyzed scripts are only ever executed inside a resource-limited \
sandbox. Run BAKA without arguments to open the desktop workspace.",
    after_help = "QUICK START\n  BAKA script.lua              Write script.deobf.lua\n  BAKA script.lua --stdout     Print the result instead\n  BAKA script.lua -o clean.lua Pick the output path\n  BAKA ui                      Open the desktop workspace in its own window\n  BAKA version                 Show the version and check for updates\n  BAKA update                  Install the latest release\n  BAKA deobf script.lua        Shorter alias for `deobfuscate`\n  BAKA analyze script.lua      Explain structure, metrics and risk\n  BAKA run script.lua          Execute the script in the sandbox\n  BAKA guide                   Show a guided tour of every command\n\nINPUT\n  Use \"-\" to read from standard input, --url to fetch a remote script, or\n  --text to pass source directly. Exit codes: 0 success, 1 engine error,\n  2 unverified, 3 usage error.\n\nDEVELOPER BUILD\n  BAKA-dev.exe adds `verify`, `serve`, `capabilities` and `bench`.",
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
    Run(RunArgs),
    /// Check a generated script against the original. Developer build only.
    #[cfg(feature = "dev")]
    #[command(visible_alias = "ver")]
    Verify(VerifyArgs),
    /// Show the version and check for a newer release.
    Version(VersionArgs),
    /// Download and install the latest release.
    Update(UpdateArgs),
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

#[derive(Args, Debug, Clone)]
struct RunArgs {
    #[command(flatten)]
    source: SourceArgs,
    /// Record the sandbox environment log: calls, globals, output and every
    /// text chunk the script builds and passes to load/loadstring.
    #[arg(long, value_name = "LEVEL", num_args = 0..=1, default_missing_value = "full", value_enum)]
    trace: Option<TraceArg>,
    /// Maximum number of trace events kept.
    #[arg(long, default_value_t = 20_000, value_name = "N")]
    trace_cap: usize,
}

#[derive(Clone, Copy, Debug, ValueEnum)]
enum TraceArg {
    Summary,
    Full,
}

impl From<TraceArg> for baka_runtime::TraceLevel {
    fn from(t: TraceArg) -> Self {
        match t {
            TraceArg::Summary => baka_runtime::TraceLevel::Summary,
            TraceArg::Full => baka_runtime::TraceLevel::Full,
        }
    }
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
struct VersionArgs {
    /// Print the version and update check as JSON.
    #[arg(long)]
    json: bool,
}

#[derive(Args, Debug, Clone)]
struct UpdateArgs {
    /// Only report whether a newer release exists.
    #[arg(long)]
    check: bool,
    /// Install without asking for confirmation.
    #[arg(long, short = 'y')]
    yes: bool,
    /// Print the check result as JSON and do not install.
    #[arg(long)]
    json: bool,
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
    /// Require "Authorization: Bearer <TOKEN>" on every API route except
    /// /health. Defaults to BAKA_API_TOKEN when the environment sets it.
    #[arg(long, value_name = "TOKEN")]
    token: Option<String>,
    /// Wall-clock limit for one engine request in seconds (0 waits forever).
    #[arg(long = "timeout-seconds", default_value_t = 600, value_name = "SECONDS")]
    timeout_seconds: u64,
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
    /// Maximum interpreted steps per sandbox run, including the closed-program
    /// evaluation and every differential verification profile.
    #[arg(long, value_name = "N", help_heading = "Verification")]
    max_steps: Option<u64>,
    /// Wall-clock limit in milliseconds for each sandboxed verification run
    /// (default 4000).
    #[arg(long, value_name = "MS", help_heading = "Verification")]
    verify_case_ms: Option<u64>,
    /// Maximum fixpoint rounds.
    #[arg(long, default_value_t = 16, help_heading = "Rewrite")]
    max_rounds: u32,
    /// Keep a closed pure main chunk instead of folding it to its result.
    #[arg(long, help_heading = "Rewrite")]
    no_whole_program: bool,
    /// Keep deterministic regions of the main chunk instead of folding them.
    #[arg(long, help_heading = "Rewrite")]
    no_region: bool,
    /// Keep short numeric loops instead of unrolling them.
    #[arg(long, help_heading = "Rewrite")]
    no_unroll: bool,
    /// Keep dispatch-table handler calls instead of copying their bodies.
    #[arg(long, help_heading = "Rewrite")]
    no_handler_summary: bool,
    /// Reconstruct code the script loads at runtime, this many levels deep
    /// (0 keeps the captured text only; at most 4).
    #[arg(long, value_name = "N", help_heading = "Rewrite")]
    dynamic_depth: Option<u32>,
    /// game.PlaceId in the probe and verification sandbox (default 0).
    #[arg(long, value_name = "ID", help_heading = "Verification")]
    place_id: Option<i64>,
    /// game.GameId in the probe and verification sandbox (default 0).
    #[arg(long, value_name = "ID", help_heading = "Verification")]
    game_id: Option<i64>,
}

/// The raw chunk name a reference host would attach to this input. A file is
/// named with its path, piped input as `=stdin`, inline text as `=(text)` and a
/// fetched document by its URL; the sandbox renders each through
/// `luaO_chunkid` exactly like the reference.
fn source_chunk_name(args: &SourceArgs) -> String {
    if args.text.is_some() {
        return "=(text)".into();
    }
    if let Some(url) = &args.url {
        return format!("@{url}");
    }
    match &args.file {
        Some(path) if path.as_os_str() != "-" => format!("@{}", path.display()),
        _ => "=stdin".into(),
    }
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
        if let Some(steps) = self.max_steps {
            options.max_steps = steps.clamp(1_000, 500_000_000);
        }
        if let Some(ms) = self.verify_case_ms {
            options.verify_case_ms = ms.clamp(100, 60_000);
        }
        options.transform.max_rounds = self.max_rounds.clamp(1, 64);
        options.transform.whole_program = !self.no_whole_program;
        options.transform.closed_region = !self.no_region;
        options.transform.unroll = !self.no_unroll;
        options.transform.handler_summary = !self.no_handler_summary;
        if let Some(depth) = self.dynamic_depth {
            options.dynamic_depth = depth.min(baka_core::MAX_DYNAMIC_RECOVERY_DEPTH);
        }
        if let Some(id) = self.place_id {
            options.place_id = id.max(0);
        }
        if let Some(id) = self.game_id {
            options.game_id = id.max(0);
        }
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
    #[cfg(all(target_os = "windows", not(debug_assertions)))]
    console::attach_parent();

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
            if error.kind() == clap::error::ErrorKind::DisplayVersion
                && std::io::stderr().is_terminal()
                && std::env::var_os("BAKA_NO_UPDATE_CHECK").is_none()
            {
                if let Some(note) = baka_update::update_notice(BUILD_VERSION) {
                    eprintln!("\n{note}");
                }
            }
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

    // Tell an update's parent that this image accepts its command line before
    // waiting for the parent to exit. This keeps a bad restart from leaving
    // both processes stuck.
    baka_update::signal_relaunch_ready();

    // An update restart hands the previous process id to the new image. Wait
    // for it to exit so a server can bind the same port and the old executable
    // is no longer mapped.
    wait_for_relaunch();

    // A previous update renamed the running image aside. For one-shot commands
    // a parsed command line is enough, but the long-running front ends confirm
    // only after their window exists or their listener is bound, so an image
    // that cannot start keeps the backup.
    let deferred_confirm = match &cli.command {
        Some(Command::Ui) => true,
        #[cfg(feature = "dev")]
        Some(Command::Serve(_)) => true,
        None => cli.file.is_none(),
        _ => false,
    };
    if !deferred_confirm {
        baka_update::confirm_started();
    }

    let launched_from_shell = cli.file.is_none() && launched_by_explorer();

    // Suggest an available update after interactive commands. Long-running
    // front ends (desktop, server) check from their own user interface, and
    // the version/update commands already report the result themselves.
    let auto_check = std::io::stderr().is_terminal()
        && std::env::var_os("BAKA_NO_UPDATE_CHECK").is_none()
        && match &cli.command {
            Some(Command::Ui | Command::Version(_) | Command::Update(_)) => false,
            #[cfg(feature = "dev")]
            Some(Command::Serve(_)) => false,
            None => cli.file.is_some(),
            _ => true,
        };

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
        Some(Command::Ui) => run_desktop(launched_by_explorer()),
        Some(Command::Analyze(args)) => run_analyze(args),
        Some(Command::Run(args)) => run_script(args),
        Some(Command::Version(args)) => run_version(args),
        Some(Command::Update(args)) => run_update(args),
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
    if auto_check {
        if let Some(note) = baka_update::update_notice(BUILD_VERSION) {
            eprintln!();
            eprintln!("{note}");
        }
    }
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

    match baka_desktop::launch(baka_update::confirm_started) {
        Ok(()) => EXIT_OK,
        Err(e) => {
            let message = format!(
                "Could not open the desktop window: {e}\n\nBAKA draws its window with the GPU. Check that a graphics driver and a desktop session are available; every terminal command works without the window (`BAKA guide` lists them)."
            );
            if from_shell {
                console::alert("BAKA could not start", &message);
            } else {
                console::show();
                eprintln!("error: could not open the desktop window: {e}");
                eprintln!("hint: BAKA draws its window with the GPU; check the graphics driver and");
                eprintln!("      the desktop session. Every terminal command works without it.");
            }
            EXIT_FAIL
        }
    }
}

fn wait_for_relaunch() {
    let Some(pid) = std::env::var_os("BAKA_RELAUNCH_WAIT_PID") else {
        return;
    };
    std::env::remove_var("BAKA_RELAUNCH_WAIT_PID");
    if let Some(pid) = pid.to_str().and_then(|value| value.parse::<u32>().ok()) {
        console::wait_for_process(pid);
    }
}

/// True when a double click created a console owned by this process alone.
///
/// A terminal launch shares its console with the shell, so the process list
/// contains more than one entry. Release builds are window-subsystem binaries:
/// they attach the parent console at startup, and the absence of a console
/// means the window was opened from Explorer.
#[cfg(all(target_os = "windows", debug_assertions))]
fn launched_by_explorer() -> bool {
    let mut processes = [0u32; 4];
    let count = unsafe { console::GetConsoleProcessList(processes.as_mut_ptr(), 4) };
    count == 1
}

#[cfg(all(target_os = "windows", not(debug_assertions)))]
fn launched_by_explorer() -> bool {
    !console::attached()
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
        fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
        fn WaitForSingleObject(handle: isize, millis: u32) -> u32;
        fn CloseHandle(handle: isize) -> i32;
    }

    #[link(name = "user32")]
    extern "system" {
        fn ShowWindow(window: isize, command: i32) -> i32;
        fn MessageBoxW(owner: isize, text: *const u16, caption: *const u16, kind: u32) -> i32;
    }

    const SW_HIDE: i32 = 0;
    const SW_SHOW: i32 = 5;

    #[cfg(not(debug_assertions))]
    pub use release::{attach_parent, attached};

    /// Console attachment used by the window-subsystem release build.
    #[cfg(not(debug_assertions))]
    mod release {
        use super::GetConsoleWindow;
        use std::sync::atomic::{AtomicBool, Ordering};

        #[link(name = "kernel32")]
        extern "system" {
            fn AttachConsole(pid: u32) -> i32;
            fn CreateFileW(
                name: *const u16,
                access: u32,
                share: u32,
                security: *mut core::ffi::c_void,
                disposition: u32,
                flags: u32,
                template: isize,
            ) -> isize;
            fn GetStdHandle(which: u32) -> isize;
            fn GetFileType(handle: isize) -> u32;
            fn SetStdHandle(which: u32, handle: isize) -> i32;
        }

        const ATTACH_PARENT_PROCESS: u32 = 0xFFFF_FFFF;
        const STD_INPUT_HANDLE: u32 = (-10i32) as u32;
        const STD_OUTPUT_HANDLE: u32 = (-11i32) as u32;
        const STD_ERROR_HANDLE: u32 = (-12i32) as u32;
        const GENERIC_READ: u32 = 0x8000_0000;
        const GENERIC_WRITE: u32 = 0x4000_0000;
        const FILE_SHARE_READ: u32 = 0x0000_0001;
        const FILE_SHARE_WRITE: u32 = 0x0000_0002;
        const OPEN_EXISTING: u32 = 3;
        const INVALID_HANDLE_VALUE: isize = -1;

        static ATTACHED: AtomicBool = AtomicBool::new(false);

        /// True when this process has a console to write to.
        pub fn attached() -> bool {
            ATTACHED.load(Ordering::Relaxed)
        }

        /// Attach the console of the terminal that started this window-subsystem
        /// binary and reopen the standard handles.
        ///
        /// The loader does not connect a GUI-subsystem process to its parent's
        /// console, so stdout/stderr would otherwise be invalid handles and
        /// every CLI command would be silent. A double click has no parent
        /// console and leaves [`attached`] false.
        pub fn attach_parent() {
            // A parent that redirected stdout (a pipe to another program, a file
            // or a test harness) already gave this process a working handle.
            // Attaching the parent console would replace it with CONOUT$ and the
            // redirected output would be lost. Only a launch without a valid
            // inherited stdout needs the console.
            if inherited_stdout() {
                ATTACHED.store(true, Ordering::Relaxed);
                return;
            }
            if unsafe { GetConsoleWindow() } != 0 {
                ATTACHED.store(true, Ordering::Relaxed);
                return;
            }
            if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
                return;
            }
            ATTACHED.store(true, Ordering::Relaxed);
            unsafe {
                let output = open_console("CONOUT$");
                if output != 0 && output != INVALID_HANDLE_VALUE {
                    SetStdHandle(STD_OUTPUT_HANDLE, output);
                    SetStdHandle(STD_ERROR_HANDLE, output);
                }
                let input = open_console("CONIN$");
                if input != 0 && input != INVALID_HANDLE_VALUE {
                    SetStdHandle(STD_INPUT_HANDLE, input);
                }
            }
        }

        /// True when stdout is an inherited pipe, file or console handle.
        fn inherited_stdout() -> bool {
            unsafe {
                let handle = GetStdHandle(STD_OUTPUT_HANDLE);
                handle != 0 && handle != INVALID_HANDLE_VALUE && GetFileType(handle) != 0
            }
        }

        unsafe fn open_console(name: &str) -> isize {
            let mut wide: Vec<u16> = name.encode_utf16().collect();
            wide.push(0);
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                0,
                0,
            )
        }
    }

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

    /// Show a native error box when there is no console to print to.
    pub fn alert(title: &str, message: &str) {
        let mut caption: Vec<u16> = title.encode_utf16().collect();
        caption.push(0);
        let mut text: Vec<u16> = message.encode_utf16().collect();
        text.push(0);
        // MB_OK | MB_ICONERROR | MB_SETFOREGROUND
        unsafe {
            MessageBoxW(0, text.as_ptr(), caption.as_ptr(), 0x10 | 0x10000);
        }
    }

    /// Wait for another process to exit, with a bounded timeout so a stuck
    /// predecessor never blocks the update forever.
    pub fn wait_for_process(pid: u32) {
        const SYNCHRONIZE: u32 = 0x0010_0000;
        let handle = unsafe { OpenProcess(SYNCHRONIZE, 0, pid) };
        if handle == 0 {
            return;
        }
        unsafe {
            let _ = WaitForSingleObject(handle, 15_000);
            CloseHandle(handle);
        }
    }
}

#[cfg(not(target_os = "windows"))]
mod console {
    pub fn hide() {}
    pub fn show() {}

    pub fn alert(title: &str, message: &str) {
        eprintln!("{title}: {message}");
    }

    pub fn wait_for_process(_pid: u32) {
        // The portable release targets Windows. On other systems a short pause
        // is enough for the predecessor to release its listening socket.
        std::thread::sleep(std::time::Duration::from_millis(800));
    }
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
    let mut options = args.engine.to_engine();
    options.chunk_name = Some(source_chunk_name(&args));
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
    let mut options = args.engine.to_engine();
    options.chunk_name = Some(source_chunk_name(&args));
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
    if !risk.loaded.is_empty() {
        let _ = writeln!(out, "\nloaded chunks");
        print_loaded_chunks(&mut out, &risk.loaded, 1);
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

/// Print a literal chunk tree. Indentation encodes nesting depth, so a chunk
/// loaded by a chunk is visibly subordinate to its parent.
fn print_loaded_chunks(
    out: &mut impl std::io::Write,
    chunks: &[baka_analysis::LoadedChunk],
    depth: usize,
) {
    for chunk in chunks {
        let line = if chunk.line > 0 {
            format!(" line {}", chunk.line)
        } else {
            String::new()
        };
        let _ = writeln!(
            out,
            "{}chunk {} bytes{} — {} / 100 ({:?})",
            "  ".repeat(depth),
            chunk.bytes,
            line,
            chunk.score,
            chunk.level
        );
        for cap in &chunk.capabilities {
            let _ = writeln!(
                out,
                "{}  [{:?}] {}{}",
                "  ".repeat(depth),
                cap.category,
                cap.api,
                if cap.line > 0 {
                    format!(" line {}", cap.line)
                } else {
                    String::new()
                }
            );
        }
        for ep in &chunk.endpoints {
            let _ = writeln!(
                out,
                "{}  {} {}{}",
                "  ".repeat(depth),
                ep.kind,
                ep.value,
                if ep.line > 0 {
                    format!(" line {}", ep.line)
                } else {
                    String::new()
                }
            );
        }
        print_loaded_chunks(out, &chunk.loaded, depth + 1);
    }
}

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

fn run_script(args: RunArgs) -> u8 {
    let source = match resolve_source(&args.source) {
        Ok(s) => s,
        Err(e) => {
            eprintln!("error: {e}");
            return EXIT_USAGE;
        }
    };
    let mut options = args.source.engine.to_engine();
    options.chunk_name = Some(source_chunk_name(&args.source));
    if let Some(level) = args.trace {
        options.trace = level.into();
        options.trace_cap = args.trace_cap.clamp(64, 2_000_000);
    }
    match baka_core::run_sandboxed(&source, &options) {
        Ok(report) => {
            if args.source.engine.json {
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
                    match (report.error_line, report.error_column) {
                        (Some(line), Some(column)) => {
                            println!("error    {error} (line {line}, column {column})")
                        }
                        (Some(line), None) => println!("error    {error} (line {line})"),
                        _ => println!("error    {error}"),
                    }
                    for frame in &report.traceback {
                        println!("         at {frame}");
                    }
                }
                for note in &report.simulated {
                    println!("note     simulated: {note}");
                }
                if let Some(trace) = &report.trace {
                    println!(
                        "trace    {:?} · {} events · {} chunks",
                        trace.level,
                        trace.events.len(),
                        trace.chunks.len()
                    );
                    if trace.truncated {
                        println!("trace    event cap reached");
                    }
                    if trace.chunks_truncated {
                        println!("trace    chunk cap reached");
                    }
                    let c = &trace.counters;
                    println!(
                        "counts   calls={} returns={} stdlib={} global_r={} global_w={} table_w={} table_r={} errors={}",
                        c.calls, c.returns, c.stdlib_calls, c.global_reads,
                        c.global_writes, c.table_writes, c.table_reads, c.errors
                    );
                    let shown = 40.min(trace.events.len());
                    let skipped = trace.events.len() - shown;
                    if skipped > 0 {
                        println!("  ... {skipped} earlier events not shown");
                    }
                    for event in trace.events.iter().skip(skipped) {
                        println!("  {:<10} {:>5}  {}", format!("{:?}", event.kind), event.line, event.detail);
                    }
                    for (index, chunk) in trace.chunks.iter().enumerate() {
                        println!(
                            "\nchunk {}  {} B · {} lines · via {} · {}{}",
                            index + 1,
                            chunk.bytes,
                            chunk.lines,
                            if chunk.via_load { "load" } else { "loadstring" },
                            if chunk.compiled { "compiled" } else { "refused" },
                            if chunk.truncated { " · truncated" } else { "" }
                        );
                        for line in chunk.text.lines().take(400) {
                            println!("  | {line}");
                        }
                    }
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
    let token = args
        .token
        .clone()
        .or_else(|| std::env::var("BAKA_API_TOKEN").ok())
        .filter(|token| !token.trim().is_empty());
    let timeout = if args.timeout_seconds == 0 {
        None
    } else {
        Some(std::time::Duration::from_secs(args.timeout_seconds))
    };
    let auth_required = token.is_some();
    let state = baka_api::AppState::new().with_request_timeout(timeout);
    let port = bind.rsplit(':').next().unwrap_or("8787");
    let url = if bind.starts_with("0.0.0.0:") || bind.starts_with("[::]:") {
        format!("http://127.0.0.1:{port}")
    } else {
        format!("http://{bind}")
    };

    let runtime = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: could not start the runtime: {e}");
            return EXIT_FAIL;
        }
    };
    let ready = move || {
        eprintln!("The headless API is ready. Press Ctrl+C to stop.");
        if auth_required {
            eprintln!("A bearer token is required on every API route except /health.");
        }
        baka_update::confirm_started();
    };
    let state = state.with_token(token);
    match runtime.block_on(baka_api::serve_with_state(&bind, state, ready)) {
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

fn run_version(args: VersionArgs) -> u8 {
    if std::env::var_os("BAKA_NO_UPDATE_CHECK").is_some() {
        if args.json {
            let payload = serde_json::json!({
                "version": BUILD_VERSION,
                "update": serde_json::Value::Null,
                "check": "disabled",
            });
            match serde_json::to_string_pretty(&payload) {
                Ok(text) => println!("{text}"),
                Err(e) => {
                    eprintln!("error: {e}");
                    return EXIT_FAIL;
                }
            }
        } else {
            println!("BAKA {BUILD_VERSION}");
            println!("Update check disabled by BAKA_NO_UPDATE_CHECK.");
        }
        return EXIT_OK;
    }
    let check = baka_update::check_cached_success(
        BUILD_VERSION,
        baka_update::CACHE_TTL,
        std::time::Duration::from_secs(10),
    );
    if args.json {
        let payload = match check {
            Ok(status) => serde_json::json!({
                "version": BUILD_VERSION,
                "update": status,
            }),
            Err(e) => serde_json::json!({
                "version": BUILD_VERSION,
                "error": e.to_string(),
            }),
        };
        match serde_json::to_string_pretty(&payload) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_FAIL;
            }
        }
        return EXIT_OK;
    }

    println!("BAKA {BUILD_VERSION}");
    match check {
        Ok(status) if status.available => {
            println!(
                "Update available: {} -> {}. Run `BAKA update` to install it.",
                status.current, status.latest
            );
            if let Some(release) = &status.release {
                if !release.url.is_empty() {
                    println!("Release: {}", release.url);
                }
            }
        }
        Ok(status) => println!("Up to date (latest release {}).", status.latest),
        Err(e) => eprintln!("note: could not check for updates: {e}"),
    }
    EXIT_OK
}

fn run_update(args: UpdateArgs) -> u8 {
    let status = match baka_update::check(BUILD_VERSION) {
        Ok(status) => status,
        Err(e) => {
            eprintln!("error: could not check for updates: {e}");
            return EXIT_FAIL;
        }
    };

    if args.json {
        // JSON is a check result, never interleaved with install progress.
        match serde_json::to_string_pretty(&status) {
            Ok(text) => println!("{text}"),
            Err(e) => {
                eprintln!("error: {e}");
                return EXIT_FAIL;
            }
        }
        return EXIT_OK;
    }

    if !status.available {
        println!(
            "BAKA {} is up to date (latest release {}).",
            status.current, status.latest
        );
        return EXIT_OK;
    }

    println!(
        "BAKA {} is available (current {}).",
        status.latest, status.current
    );
    if let Some(release) = &status.release {
        if !release.name.is_empty() {
            println!("Release: {}", release.name);
        }
        if !release.url.is_empty() {
            println!("Details: {}", release.url);
        }
        println!(
            "Archive: {} ({})",
            release.asset_name,
            format_bytes(release.asset_size)
        );
    }
    if args.check {
        println!("Run `BAKA update` to download and install it.");
        return EXIT_OK;
    }

    if !args.yes {
        if !std::io::stdin().is_terminal() {
            eprintln!("error: refusing to install without confirmation in a non-interactive session");
            eprintln!("hint: pass --yes to install the update.");
            return EXIT_USAGE;
        }
        print!("Install BAKA {} now? [y/N] ", status.latest);
        let _ = std::io::stdout().flush();
        let mut answer = String::new();
        if std::io::stdin().read_line(&mut answer).is_err() {
            eprintln!("error: could not read the confirmation");
            return EXIT_FAIL;
        }
        let confirmed = matches!(
            answer.trim().to_ascii_lowercase().as_str(),
            "y" | "yes"
        );
        if !confirmed {
            println!("Cancelled.");
            return EXIT_OK;
        }
    }

    match baka_update::install(&status) {
        Ok(version) => {
            println!("BAKA {version} installed. The new version starts next time.");
            EXIT_OK
        }
        Err(e) => {
            eprintln!("error: update failed: {e}");
            EXIT_FAIL
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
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
        "Stay current\n   \
         BAKA version                 version and update check\n   \
         BAKA update --check          report without installing\n   \
         BAKA update                  install the newest release\n"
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
            baka_core::Support::Planned => "planned",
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


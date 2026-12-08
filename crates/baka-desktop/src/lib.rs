//! Native desktop and Android front ends for the BAKA workspace.
//!
//! On Windows (and every other non-Android desktop) the workspace is a native
//! [Rune](https://github.com/anomalyco/rune) application: the engine runs in
//! process on worker threads, so there is no webview, no loopback server and no
//! browser engine between the user and the engine.
//!
//! On Android the crate keeps the Tauri shell: the same HTML/CSS/JS workspace
//! bundle that `BAKA serve` exposes runs in the system Android WebView against
//! the loopback API. Android has no Rune front end.
//!
//! Both front ends share the engine: the CLI, the headless API and the desktop
//! app all call the same `baka-core` entry points.

#[cfg(target_os = "android")]
mod android;
#[cfg(not(target_os = "android"))]
mod desktop;

#[cfg(target_os = "android")]
pub use android::run;

#[cfg(not(target_os = "android"))]
pub use desktop::launch;

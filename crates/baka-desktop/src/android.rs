//! Android front end: the workspace bundle in the system Android WebView.
//!
//! The activity is edge-to-edge, so the Kotlin launcher applies the system-bar
//! insets and the workspace hides the desktop-only title bar (see `baka-ui`).
//! The loopback server is bound to `127.0.0.1` and the page loads it as
//! `http://127.0.0.1:{port}/`; the manifest only permits cleartext to the two
//! loopback names.
//!
//! The desktop window is not this: on Windows the front end is a native Rune
//! application (see the `desktop` module).

use std::net::SocketAddr;
use std::time::Duration;

use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// Android entry point called by the generated JNI launcher.
///
/// The loopback server has to start inside `setup`, after Tauri has resolved
/// the application cache directory: on Android the process temporary directory
/// is not writable, so the naming model is extracted under the app cache and
/// `BAKA_MODEL_CACHE` tells the rename backend where that is.
#[tauri::mobile_entry_point]
pub fn run() {
    if let Err(error) = launch_mobile() {
        eprintln!("error: the BAKA window could not start: {error}");
    }
}

fn launch_mobile() -> Result<(), String> {
    use tauri::Manager;

    tauri::Builder::default()
        .setup(|app| {
            let cache = app
                .path()
                .app_cache_dir()
                .map_err(|e| format!("no application cache directory: {e}"))?;
            std::fs::create_dir_all(&cache)
                .map_err(|e| format!("create {}: {e}", cache.display()))?;
            // `llama.cpp` loads the embedded GGUF from a file, and the model
            // cache is the only writable location an Android app may use.
            std::env::set_var("BAKA_MODEL_CACHE", &cache);

            let addr = start_server()?;
            let url = format!("http://127.0.0.1:{}/", addr.port());
            create_window(app, &url)?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| format!("{e}"))
}

/// Create the single BAKA webview window.
///
/// The mobile window always fills the activity, is decorated by the system and
/// has no window controls of its own.
fn create_window(
    app: &mut tauri::App,
    url: &str,
) -> Result<WebviewWindow, Box<dyn std::error::Error>> {
    let parsed = url
        .parse()
        .map_err(|e| format!("invalid workspace URL {url}: {e}"))?;
    Ok(WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
        .title("BAKA - semantic Lua/Luau recovery")
        .theme(Some(tauri::Theme::Dark))
        // The workspace implements its own drop target with FileReader.
        // Tauri's drag-drop handler would swallow those events.
        .disable_drag_drop_handler()
        .build()?)
}

/// Start the workspace API on an ephemeral loopback port.
///
/// The port is chosen by the operating system, so two BAKA instances never
/// collide and no fixed port has to be reserved. The server thread lives for
/// the rest of the process; closing the window ends the process.
fn start_server() -> Result<SocketAddr, String> {
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new()
        .name("baka-workspace".into())
        .spawn(move || {
            let runtime = match tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
            {
                Ok(runtime) => runtime,
                Err(e) => {
                    let _ = tx.send(Err(format!("could not start the runtime: {e}")));
                    return;
                }
            };
            let state = baka_api::AppState::new();
            let result = runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let addr = listener.local_addr()?;
                let _ = tx.send(Ok(addr));
                baka_api::serve_listener_with_state(listener, state, || {}).await
            });
            if let Err(e) = result {
                eprintln!("error: the Android workspace API stopped: {e}");
            }
        })
        .map_err(|e| format!("could not start the workspace thread: {e}"))?;

    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(addr)) => Ok(addr),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("the workspace server did not start within 10 seconds".into()),
    }
}

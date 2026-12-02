//! Native desktop window for the BAKA workspace.
//!
//! The window is a [Tauri](https://tauri.app) webview hosted by the operating
//! system. The workspace itself is the same HTML/CSS/JS bundle that `BAKA
//! serve` exposes, so the desktop and headless front ends can never drift
//! apart. The engine API is started on an ephemeral loopback port and the
//! webview is pointed at it; nothing is written to disk except through the
//! explicit export actions in the workspace.

use std::net::SocketAddr;
use std::time::Duration;

use tauri::{WebviewUrl, WebviewWindowBuilder};

/// Open the BAKA desktop window and block until it is closed.
///
/// `on_ready` runs after the webview window has been created, which is the
/// first point at which a self-update may discard the previous image: a build
/// that cannot open its front end must leave the backup in place.
///
/// Returns an error when the platform webview cannot be created, for example
/// when the Microsoft Edge WebView2 runtime is missing on Windows.
pub fn launch(on_ready: impl FnOnce() + Send + 'static) -> Result<(), String> {
    let addr = start_server()?;
    let url = format!("http://{addr}/");

    tauri::Builder::default()
        .setup(move |app| {
            let parsed = url
                .parse()
                .map_err(|e| format!("invalid desktop URL {url}: {e}"))?;
            WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
                .title("BAKA - semantic Lua/Luau recovery")
                .inner_size(1440.0, 920.0)
                .min_inner_size(960.0, 640.0)
                .theme(Some(tauri::Theme::Dark))
                .center()
                .build()?;
            on_ready();
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| format!("{e}"))
}

/// Start the workspace API on an ephemeral loopback port.
///
/// The port is chosen by the operating system, so two BAKA windows never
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
            let result = runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let addr = listener.local_addr()?;
                let _ = tx.send(Ok(addr));
                baka_api::serve_listener(listener).await
            });
            if let Err(e) = result {
                eprintln!("error: the desktop API stopped: {e}");
            }
        })
        .map_err(|e| format!("could not start the workspace thread: {e}"))?;

    match rx.recv_timeout(Duration::from_secs(10)) {
        Ok(Ok(addr)) => Ok(addr),
        Ok(Err(e)) => Err(e),
        Err(_) => Err("the workspace server did not start within 10 seconds".into()),
    }
}

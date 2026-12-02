//! Native desktop window for the BAKA workspace.
//!
//! The window is a [Tauri](https://tauri.app) webview hosted by the operating
//! system. The workspace itself is the same HTML/CSS/JS bundle that `BAKA
//! serve` exposes, so the desktop and headless front ends can never drift
//! apart. The engine API is started on an ephemeral loopback port and the
//! webview is pointed at it; nothing is written to disk except through the
//! explicit export actions in the workspace.
//!
//! The window has no native decorations. The workspace draws its own title bar
//! and asks the loopback API for minimize, maximize, drag and close, so the
//! chrome is identical on every Windows version and the page cannot reach the
//! Tauri IPC surface.

use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};

/// The native window, attached after the webview has been created.
///
/// The loopback server starts before the window exists, so both sides share
/// this slot. Every method tolerates the window not being attached yet; the
/// workspace only asks for window actions after the page has loaded.
#[derive(Default)]
struct DesktopWindow {
    window: Mutex<Option<WebviewWindow>>,
}

impl DesktopWindow {
    fn attach(&self, window: WebviewWindow) {
        *self.window.lock().expect("window slot") = Some(window);
    }

    fn with<R>(&self, action: impl FnOnce(&WebviewWindow) -> R) -> Option<R> {
        let window = self.window.lock().expect("window slot").clone();
        window.as_ref().map(action)
    }
}

impl baka_api::WindowHost for DesktopWindow {
    fn minimize(&self) {
        self.with(|window| {
            let _ = window.minimize();
        });
    }

    fn toggle_maximize(&self) {
        self.with(|window| {
            let maximized = window.is_maximized().unwrap_or(false);
            let _ = if maximized {
                window.unmaximize()
            } else {
                window.maximize()
            };
        });
    }

    fn is_maximized(&self) -> bool {
        self.with(|window| window.is_maximized().unwrap_or(false))
            .unwrap_or(false)
    }

    fn close(&self) {
        self.with(|window| {
            let _ = window.close();
        });
    }

    fn start_drag(&self) {
        self.with(|window| {
            let _ = window.start_dragging();
        });
    }

    fn pick_gguf(&self) -> Option<String> {
        #[cfg(windows)]
        {
            let owner = self
                .with(|window| window.hwnd().ok().map(|handle| handle.0))
                .flatten();
            pick_gguf(owner)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

#[cfg(windows)]
fn pick_gguf(owner: Option<windows_sys::Win32::Foundation::HWND>) -> Option<String> {
    use std::os::windows::ffi::OsStringExt;
    use windows_sys::Win32::UI::Controls::Dialogs::{
        GetOpenFileNameW, OPENFILENAMEW, OFN_EXPLORER, OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR,
        OFN_PATHMUSTEXIST,
    };

    let owner = owner.unwrap_or(std::ptr::null_mut());
    let filter: Vec<u16> = "GGUF models\0*.gguf\0All files\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Choose a GGUF naming model\0".encode_utf16().collect();
    let default_ext: Vec<u16> = "gguf\0".encode_utf16().collect();
    let mut file = vec![0u16; 32_768];
    let mut dialog: OPENFILENAMEW = unsafe { std::mem::zeroed() };
    dialog.lStructSize = std::mem::size_of::<OPENFILENAMEW>() as u32;
    dialog.hwndOwner = owner;
    dialog.lpstrFilter = filter.as_ptr();
    dialog.nFilterIndex = 1;
    dialog.lpstrFile = file.as_mut_ptr();
    dialog.nMaxFile = file.len() as u32;
    dialog.lpstrTitle = title.as_ptr();
    dialog.lpstrDefExt = default_ext.as_ptr();
    dialog.Flags = OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR | OFN_EXPLORER;
    let accepted = unsafe { GetOpenFileNameW(&mut dialog) };
    if accepted == 0 {
        return None;
    }
    let length = file.iter().position(|&unit| unit == 0).unwrap_or(file.len());
    let path = std::ffi::OsString::from_wide(&file[..length]);
    Some(path.to_string_lossy().into_owned())
}

/// Open the BAKA desktop window and block until it is closed.
///
/// `on_ready` runs after the webview window has been created, which is the
/// first point at which a self-update may discard the previous image: a build
/// that cannot open its front end must leave the backup in place.
///
/// Returns an error when the platform webview cannot be created, for example
/// when the Microsoft Edge WebView2 runtime is missing on Windows.
pub fn launch(on_ready: impl FnOnce() + Send + 'static) -> Result<(), String> {
    let window = Arc::new(DesktopWindow::default());
    let addr = start_server(window.clone())?;
    let url = format!("http://{addr}/");

    tauri::Builder::default()
        .setup(move |app| {
            let parsed = url
                .parse()
                .map_err(|e| format!("invalid desktop URL {url}: {e}"))?;
            let webview = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
                .title("BAKA - semantic Lua/Luau recovery")
                .inner_size(1440.0, 920.0)
                .min_inner_size(960.0, 640.0)
                .decorations(false)
                .theme(Some(tauri::Theme::Dark))
                .center()
                // The workspace implements its own drop target with FileReader.
                // Tauri's drag-drop handler would swallow those events.
                .disable_drag_drop_handler()
                .build()?;
            window.attach(webview);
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
fn start_server(window: Arc<DesktopWindow>) -> Result<SocketAddr, String> {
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
            let state = baka_api::AppState::new().with_window(window);
            let result = runtime.block_on(async move {
                let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
                let addr = listener.local_addr()?;
                let _ = tx.send(Ok(addr));
                baka_api::serve_listener_with_state(listener, state, || {}).await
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

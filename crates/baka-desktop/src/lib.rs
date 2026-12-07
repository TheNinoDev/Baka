//! Native desktop and mobile window for the BAKA workspace.
//!
//! The window is a [Tauri](https://tauri.app) webview hosted by the operating
//! system. The workspace itself is the same HTML/CSS/JS bundle that `BAKA
//! serve` exposes, so the desktop, Android and headless front ends can never
//! drift apart. The engine API is started on an ephemeral loopback port and the
//! webview is pointed at it; nothing is written to disk except through the
//! explicit export actions in the workspace and the extracted naming model.
//! Only two explicit actions leave the machine: "Upload" sends the visible text
//! to pastefy.app, and "Create issue" opens a prefilled GitHub form in the
//! system browser. Neither runs during reconstruction.
//!
//! The desktop window has no native decorations. The workspace draws its own
//! title bar and asks the loopback API for minimize, maximize, drag and close,
//! so the chrome is identical on every Windows version and the page cannot
//! reach the Tauri IPC surface.
//!
//! On Android the same bundle runs in the system Android WebView. The activity
//! is edge-to-edge, so the Kotlin launcher applies the system-bar insets and the
//! workspace hides the desktop-only title bar (see `baka-ui`). The loopback
//! server is bound to `127.0.0.1` and the page loads it as
//! `http://127.0.0.1:{port}/`; the manifest only permits cleartext to the two
//! loopback names.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tauri::{WebviewUrl, WebviewWindow, WebviewWindowBuilder};

#[cfg(desktop)]
use std::sync::Mutex;

/// The native window, attached after the webview has been created.
///
/// The loopback server starts before the window exists, so both sides share
/// this slot. Every method tolerates the window not being attached yet; the
/// workspace only asks for window actions after the page has loaded.
#[cfg(desktop)]
#[derive(Default)]
struct DesktopWindow {
    window: Mutex<Option<WebviewWindow>>,
}

#[cfg(desktop)]
impl DesktopWindow {
    fn attach(&self, window: WebviewWindow) {
        *self.window.lock().expect("window slot") = Some(window);
    }

    fn with<R>(&self, action: impl FnOnce(&WebviewWindow) -> R) -> Option<R> {
        let window = self.window.lock().expect("window slot").clone();
        window.as_ref().map(action)
    }
}

#[cfg(desktop)]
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

    fn open_external(&self, url: &str) -> bool {
        #[cfg(windows)]
        {
            use std::os::windows::ffi::OsStrExt;
            use windows_sys::Win32::UI::Shell::ShellExecuteW;

            const SW_SHOWNORMAL: i32 = 1;
            fn wide(value: &str) -> Vec<u16> {
                std::ffi::OsStr::new(value)
                    .encode_wide()
                    .chain(std::iter::once(0))
                    .collect()
            }
            let operation = wide("open");
            let file = wide(url);
            // ShellExecuteW returns a value greater than 32 on success. The URL
            // was validated by the API route before it reached this method.
            let result = unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    operation.as_ptr(),
                    file.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    SW_SHOWNORMAL,
                )
            };
            result as isize > 32
        }
        #[cfg(not(windows))]
        {
            let _ = url;
            false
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
#[cfg(desktop)]
pub fn launch(on_ready: impl FnOnce() + Send + 'static) -> Result<(), String> {
    let window = Arc::new(DesktopWindow::default());
    let addr = start_server(Some(window.clone()))?;
    let url = format!("http://{addr}/");

    tauri::Builder::default()
        .setup(move |app| {
            let webview = create_window(app, &url)?;
            window.attach(webview);
            on_ready();
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| format!("{e}"))
}

/// Android entry point called by the generated JNI launcher.
///
/// The loopback server has to start inside `setup`, after Tauri has resolved
/// the application cache directory: on Android the process temporary directory
/// is not writable, so the naming model is extracted under the app cache and
/// `BAKA_MODEL_CACHE` tells the rename backend where that is.
#[cfg(mobile)]
#[tauri::mobile_entry_point]
pub fn run() {
    if let Err(error) = launch_mobile() {
        eprintln!("error: the BAKA window could not start: {error}");
    }
}

#[cfg(mobile)]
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

            let addr = start_server(None)?;
            let url = format!("http://127.0.0.1:{}/", addr.port());
            create_window(app, &url)?;
            Ok(())
        })
        .run(tauri::generate_context!())
        .map_err(|e| format!("{e}"))
}

/// Create the single BAKA webview window.
///
/// Only the desktop shell passes size, decoration and centering options: the
/// mobile window always fills the activity, is decorated by the system and has
/// no window controls of its own.
fn create_window(
    app: &mut tauri::App,
    url: &str,
) -> Result<WebviewWindow, Box<dyn std::error::Error>> {
    let parsed = url
        .parse()
        .map_err(|e| format!("invalid workspace URL {url}: {e}"))?;
    let builder = WebviewWindowBuilder::new(app, "main", WebviewUrl::External(parsed))
        .title("BAKA - semantic Lua/Luau recovery")
        .theme(Some(tauri::Theme::Dark))
        // The workspace implements its own drop target with FileReader.
        // Tauri's drag-drop handler would swallow those events.
        .disable_drag_drop_handler();
    #[cfg(desktop)]
    let builder = builder
        .inner_size(1440.0, 920.0)
        .min_inner_size(960.0, 640.0)
        .decorations(false)
        .center();
    Ok(builder.build()?)
}

/// Start the workspace API on an ephemeral loopback port.
///
/// The port is chosen by the operating system, so two BAKA windows never
/// collide and no fixed port has to be reserved. The server thread lives for
/// the rest of the process; closing the window ends the process.
fn start_server(window: Option<Arc<dyn baka_api::WindowHost>>) -> Result<SocketAddr, String> {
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
            let state = match window {
                Some(window) => state.with_window(window),
                None => state,
            };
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

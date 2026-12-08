//! Native Rune desktop front end for the BAKA workspace.
//!
//! The window is drawn by Rune and the engine runs in this process: a request
//! is a plain `baka-core` call on a worker thread, so there is no webview, no
//! loopback server and no browser engine between the UI and the engine. The
//! Android package keeps the Tauri webview (see the crate root).

mod dialogs;
mod engine;
mod format;
mod highlight;
mod report;
mod state;
mod theme;
mod view;

use rune::{AppSpec, Key, KeyEvent, Tx};

use state::{Dialog, State};

fn init() -> State {
    State::load()
}

/// The workspace's running-logo breathe: 1 -> .3 -> 1 over 1.1s.
const BREATHE: &[rune::Beat] = &[
    rune::Beat::new(0.0).opacity(1.0),
    rune::Beat::new(0.55)
        .opacity(0.3)
        .easing(rune::Easing::EASE_IN_OUT),
    rune::Beat::new(1.1)
        .opacity(1.0)
        .easing(rune::Easing::EASE_IN_OUT),
];

fn poll(s: &mut State, _now: f64, tx: &mut Tx) -> bool {
    if !s.brand_ready {
        s.brand_ready = true;
        theme::install_brand(tx);
        s.logo = Some(theme::brand_logo());
        return true;
    }
    if s.poll() {
        // A toast that timed out is removed in a poll, which the runtime would
        // apply at once; ask for its exit so the notice leaves as it arrived.
        tx.animated();
        return true;
    }
    false
}

fn on_key(s: &mut State, key: &KeyEvent, _tx: &mut Tx) -> bool {
    if key.mods.ctrl && key.key == Key::Enter {
        if key.mods.shift {
            engine::analyze(s);
        } else {
            engine::reconstruct(s);
        }
        return true;
    }
    if key.key == Key::Escape && s.dialog != Dialog::None {
        s.dialog = Dialog::None;
        return true;
    }
    false
}

/// Open the BAKA desktop window and block until it is closed.
///
/// `on_ready` runs once the window exists, which is the first point at which a
/// self-update may discard the previous image.
pub fn launch(on_ready: impl FnOnce() + Send + 'static) -> Result<(), String> {
    let mut ready = Some(on_ready);
    let spec = AppSpec::<State> {
        min_size: Some((960.0, 640.0)),
        on_key: Some(on_key),
        poll: Some(poll),
        ..AppSpec::new(
            "BAKA - semantic Lua/Luau recovery",
            (1440.0, 920.0),
            init,
            view::view,
        )
    };
    let app = rune::App::new(spec)
        .titlebar(rune::Titlebar::new(36.0).controls(false))
        .chrome(rune::Chrome {
            drag_regions: true,
            ..rune::Chrome::default()
        });
    let handle = app.handle();
    let startup = handle.clone();
    app.init(move || {
        let mut state = init();
        state.handle = Some(handle.clone());
        state
    })
    .on_ready(move |_window: &rune::WindowHandle| {
        if let Some(callback) = ready.take() {
            callback();
        }
        startup.update(|s, _tx| engine::check_update(s));
    })
    .try_run()
}

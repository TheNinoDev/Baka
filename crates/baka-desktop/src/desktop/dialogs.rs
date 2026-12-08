//! Modal surfaces: settings, the URL fetch, the paste link, the issue report
//! form and the capability matrix.
//!
//! Every dialog is one full-window backdrop with a centred panel. The panel is
//! declared modal, so Escape closes it and the workspace behind it is inert.

use baka_core::capabilities;
use rune::{
    col, el, row, text, text_input, Align, Color, El, FileDialogOptions, TextEdit, TextStyle,
};

use super::format;
use super::state::{AiProvider, DialectSel, Dialog, Mode, SettingsTab, State};
use super::theme::{self, styles, Icon, Palette};

/// The open modal, if any.
pub fn dialog(s: &State, p: &Palette) -> El {
    let panel = match s.dialog {
        Dialog::None => return el(),
        Dialog::Settings(tab) => settings(s, p, tab),
        Dialog::Url => url_dialog(s, p),
        Dialog::Share => share_dialog(s, p),
        Dialog::Report => report_dialog(s, p),
        Dialog::Capabilities => capabilities_dialog(p),
    };
    el().key("dialog-backdrop")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .center()
        .fill(Color::BLACK.alpha(0.62))
        .backdrop_blur(14.0)
        .modal(true, |s: &mut State| s.dialog = Dialog::None)
        .child(
            panel.motion(theme::motion::ENTER).transition(
                rune::Transition::scale(0.97)
                    .combined(rune::Transition::blur(2.0))
                    .springs(rune::SpringPair::new(
                        theme::motion::ENTER,
                        theme::motion::HOVER,
                    )),
            ),
        )
}

/// A dialog shell: title row, scrolling body, footer.
fn shell(p: &Palette, key: &str, title: &str, width: f32, height: f32, body: El, footer: El) -> El {
    col()
        .key(key)
        .role("dialog")
        .label(title)
        .w(width)
        .h_frac(0.92)
        .max_h(height)
        .radius(16.0)
        .border(1.0, p.hair2)
        .fill(p.s1)
        .shadow(20.0, 60.0, p.shadow)
        .child(dialog_head(p, title, None))
        .child(el().w_full().h(1.0).fill(p.hair))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .scroll(rune::ScrollSpec::default())
                .scroll_edge_fade(16.0)
                .padding(26.0)
                .gap(20.0)
                .child(body),
        )
        .child(el().w_full().h(1.0).fill(p.hair))
        .child(
            row()
                .w_full()
                .padding(15.0)
                .px(24.0)
                .items_center()
                .justify_between()
                .child(text("Esc closes").font(styles::mono(9.5)).color(p.ink3))
                .child(footer),
        )
}

/// The modal head: a brand rule, a tracked eyebrow and the title, with the
/// close affordance on the right. The rule is the only crimson in the chrome.
fn dialog_head(p: &Palette, title: &str, eyebrow: Option<&str>) -> El {
    row()
        .w_full()
        .padding(24.0)
        .pb(16.0)
        .items_start()
        .justify_between()
        .child(
            col()
                .gap(6.0)
                .child(el().w(28.0).h(2.0).radius(1.0).fill(p.red))
                .child(
                    text(eyebrow.unwrap_or("BAKA").to_uppercase())
                        .font(styles::micro())
                        .color(p.ink3),
                )
                .child(text(title).font(styles::heading()).color(p.ink)),
        )
        .child(
            el().key("dialog-close")
                .role("button")
                .label("Close")
                .focusable(true)
                .w(30.0)
                .h(30.0)
                .center()
                .radius(8.0)
                .focus_ring(2.0, 1.0, p.red.alpha(0.4))
                .motion(theme::motion::HOVER)
                .hover(p.s2)
                .press(p.s3)
                .on_press(|s: &mut State| s.dialog = Dialog::None)
                .child(theme::icon(Icon::Close, 12.0, p.ink2)),
        )
}

// ---------------------------------------------------------------- settings

fn settings(s: &State, p: &Palette, tab: SettingsTab) -> El {
    let tabs = row()
        .key("settings-tabs")
        .role("tablist")
        .w_full()
        .h(44.0)
        .px(22.0)
        .gap(2.0)
        .items_end()
        .border_sides([0.0, 0.0, 1.0, 0.0], p.hair)
        .children(
            [SettingsTab::General, SettingsTab::Ai, SettingsTab::About]
                .into_iter()
                .map(|item| {
                    let active = item == tab;
                    col()
                        .key(format!("settings-tab-{}", item.label()))
                        .role("tab")
                        .label(item.label())
                        .checked(active)
                        .focusable(true)
                        .h_full()
                        .justify_end()
                        .px(12.0)
                        .motion(theme::motion::SETTLE)
                        .hover(if active { Color::TRANSPARENT } else { p.hover })
                        .on_press(move |s: &mut State| {
                            s.settings_tab = item;
                            s.dialog = Dialog::Settings(item);
                        })
                        .child(
                            row().grow(1.0).items_center().child(
                                text(item.label())
                                    .font(TextStyle::new(12.5, if active { 600.0 } else { 450.0 }))
                                    .color(if active { p.ink } else { p.ink3 }),
                            ),
                        )
                        .child(if active {
                            el().w_full()
                                .h(2.0)
                                .radius(2.0)
                                .fill(p.red)
                                .matched("settings-tab-underline")
                                .matched_motion(rune::Curve::tween(0.2, rune::Easing::EASE_OUT))
                        } else {
                            el().w_full().h(2.0)
                        })
                }),
        );
    let body = match tab {
        SettingsTab::General => general_settings(s, p),
        SettingsTab::Ai => ai_settings(s, p),
        SettingsTab::About => about_settings(s, p),
    };
    col()
        .key("settings-dialog")
        .role("dialog")
        .label("Settings")
        .w(780.0)
        .h_frac(0.92)
        .max_h(640.0)
        .radius(16.0)
        .border(1.0, p.hair2)
        .fill(p.s1)
        .shadow(20.0, 60.0, p.shadow)
        .child(dialog_head(p, "Settings", None))
        .child(tabs)
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .scroll(rune::ScrollSpec::default())
                .scroll_edge_fade(16.0)
                .padding(24.0)
                .gap(28.0)
                .child(body),
        )
        .child(el().w_full().h(1.0).fill(p.hair))
        .child(
            row()
                .w_full()
                .padding(15.0)
                .px(24.0)
                .items_center()
                .justify_between()
                .child(
                    text("Changes apply to the next run")
                        .font(styles::small())
                        .color(p.ink3),
                )
                .child(
                    row().gap(8.0).items_center().child(
                        theme::button("settings-close", "Close", false, p)
                            .on_press(|s: &mut State| s.dialog = Dialog::None),
                    ),
                ),
        )
}

fn general_settings(s: &State, p: &Palette) -> El {
    let o = &s.options;
    col()
        .w_full()
        .gap(28.0)
        .child(theme::section(
            p,
            "Thinking",
            vec![theme::thinking_budget(p, o.max_steps, |s, value| {
                s.options.max_steps = value
            })],
        ))
        .child(theme::section(
            p,
            "Output",
            vec![
                row()
                    .w_full()
                    .gap(18.0)
                    .items_start()
                    .child(
                        col()
                            .gap(7.0)
                            .grow(1.0)
                            .min_w(0.0)
                            .child(text("STYLE").font(styles::micro()).color(p.ink3))
                            .child(theme::segmented(
                                "opt-mode",
                                vec![
                                    ("Clean", Mode::Clean),
                                    ("Faithful", Mode::Faithful),
                                    ("Aggressive", Mode::Aggressive),
                                    ("Analysis", Mode::Analysis),
                                ],
                                o.mode,
                                p,
                                |s, value| s.options.mode = value,
                            )),
                    )
                    .child(
                        col()
                            .gap(7.0)
                            .child(text("DIALECT").font(styles::micro()).color(p.ink3))
                            .child(theme::segmented(
                                "opt-dialect",
                                vec![
                                    ("Match input", DialectSel::Match),
                                    ("Lua", DialectSel::Lua),
                                    ("Luau", DialectSel::Luau),
                                ],
                                o.dialect,
                                p,
                                |s, value| s.options.dialect = value,
                            )),
                    ),
                theme::labelled(
                    p,
                    "Indent width",
                    theme::segmented(
                        "opt-indent",
                        vec![("2", 2u32), ("3", 3u32), ("4", 4u32)],
                        o.indent,
                        p,
                        |s, value| s.options.indent = value,
                    ),
                ),
                paint_row(
                    p,
                    "opt-blank",
                    "Keep blank lines",
                    "Preserve the input's blank-line grouping",
                    o.blank_lines,
                    |s| s.options.blank_lines = !s.options.blank_lines,
                ),
                paint_row(
                    p,
                    "opt-types",
                    "Emit Luau types",
                    "Keep type annotations in Luau output",
                    o.emit_types,
                    |s| s.options.emit_types = !s.options.emit_types,
                ),
            ],
        ))
        .child(theme::section(
            p,
            "Pipeline",
            vec![
                paint_row(
                    p,
                    "opt-verify",
                    "Verify",
                    "Run original and output, compare",
                    o.verify,
                    |s| s.options.verify = !s.options.verify,
                ),
                paint_row(
                    p,
                    "opt-differential",
                    "Differential run",
                    "Several deterministic profiles",
                    o.differential && o.verify,
                    |s| s.options.differential = !s.options.differential,
                ),
                paint_row(
                    p,
                    "opt-evaluate",
                    "Evaluate decoders",
                    "Execute proven string decoders",
                    o.evaluate_calls,
                    |s| s.options.evaluate_calls = !s.options.evaluate_calls,
                ),
                paint_row(
                    p,
                    "opt-region",
                    "Fold closed regions",
                    "Collapse closed setup code",
                    o.closed_region,
                    |s| s.options.closed_region = !s.options.closed_region,
                ),
                paint_row(
                    p,
                    "opt-inline",
                    "Inline helpers",
                    "Inline single-use wrappers",
                    o.inline,
                    |s| s.options.inline = !s.options.inline,
                ),
                paint_row(
                    p,
                    "opt-handlers",
                    "Summarize handlers",
                    "Copy stable dispatch-table handler bodies",
                    o.handler_summary,
                    |s| s.options.handler_summary = !s.options.handler_summary,
                ),
                paint_row(
                    p,
                    "opt-unroll",
                    "Unroll short loops",
                    "Literal bounds only",
                    o.unroll,
                    |s| s.options.unroll = !s.options.unroll,
                ),
                paint_row(
                    p,
                    "opt-whole",
                    "Fold whole program",
                    "Closed, pure chunks only",
                    o.whole_program,
                    |s| s.options.whole_program = !s.options.whole_program,
                ),
                paint_row(
                    p,
                    "opt-analysis",
                    "Initial analysis",
                    "Facts and risk findings before rewriting",
                    o.analysis,
                    |s| s.options.analysis = !s.options.analysis,
                ),
                paint_row(
                    p,
                    "opt-dynamic",
                    "Probe dynamic loaders",
                    "Capture chunks the script builds at runtime",
                    o.dynamic,
                    |s| s.options.dynamic = !s.options.dynamic,
                ),
                stepper(
                    p,
                    "opt-depth",
                    "Loaded-code depth",
                    o.dynamic_depth.to_string(),
                    "Reconstruct captured chunks this many levels deep (0-4)",
                    |s| s.options.dynamic_depth = s.options.dynamic_depth.saturating_sub(1),
                    |s| {
                        s.options.dynamic_depth = (s.options.dynamic_depth + 1)
                            .min(baka_core::MAX_DYNAMIC_RECOVERY_DEPTH)
                    },
                ),
                paint_row(
                    p,
                    "opt-fallback",
                    "Faithful fallback",
                    "Keep the input when verification fails",
                    o.fallback_on_mismatch,
                    |s| s.options.fallback_on_mismatch = !s.options.fallback_on_mismatch,
                ),
            ],
        ))
        .child(theme::section(
            p,
            "Environment",
            vec![
                row()
                    .w_full()
                    .gap(18.0)
                    .items_start()
                    .child(
                        theme::labelled(
                            p,
                            "Place ID",
                            theme::field(
                                "opt-place-id",
                                &s.place_id_text,
                                "0",
                                styles::mono(11.5),
                                true,
                                p,
                                |s: &mut State| {
                                    s.sync_identity();
                                    s.save(false);
                                    &mut s.place_id_text
                                },
                            )
                            .w(180.0),
                        )
                        .grow(1.0),
                    )
                    .child(
                        theme::labelled(
                            p,
                            "Game ID",
                            theme::field(
                                "opt-game-id",
                                &s.game_id_text,
                                "0",
                                styles::mono(11.5),
                                true,
                                p,
                                |s: &mut State| {
                                    s.sync_identity();
                                    s.save(false);
                                    &mut s.game_id_text
                                },
                            )
                            .w(180.0),
                        )
                        .grow(1.0),
                    ),
                text("The probe and verification sandbox report these values as game.PlaceId and game.GameId. A loader that branches on its place then reaches the code it would build in that game. Leave a field empty for zero.")
                    .font(styles::small())
                    .color(p.ink3)
                    .wrap(),
            ],
        ))
        .child(theme::section(
            p,
            "Limits",
            vec![
                stepper(
                    p,
                    "opt-rounds",
                    "Max rounds",
                    o.max_rounds.to_string(),
                    "Fixpoint passes per run (1-64)",
                    |s| s.options.max_rounds = s.options.max_rounds.saturating_sub(1).max(1),
                    |s| s.options.max_rounds = (s.options.max_rounds + 1).min(64),
                ),
                stepper(
                    p,
                    "opt-profiles",
                    "Compare profiles",
                    o.compare_profiles.to_string(),
                    "Deterministic inputs per differential run (1-16)",
                    |s| {
                        s.options.compare_profiles =
                            s.options.compare_profiles.saturating_sub(1).max(1)
                    },
                    |s| s.options.compare_profiles = (s.options.compare_profiles + 1).min(16),
                ),
                stepper(
                    p,
                    "opt-verify-ms",
                    "Verification time",
                    format!("{} ms", o.verify_case_ms),
                    "Wall-clock limit per differential case (100-60000 ms)",
                    |s| {
                        s.options.verify_case_ms =
                            s.options.verify_case_ms.saturating_sub(1000).max(100)
                    },
                    |s| s.options.verify_case_ms = (s.options.verify_case_ms + 1000).min(60_000),
                ),
            ],
        ))
}

/// A settings row that flips one paint switch, aligned with the labelled
/// controls above it.
fn paint_row(
    p: &Palette,
    key: &str,
    label: &str,
    help: &str,
    on: bool,
    flip: fn(&mut State),
) -> El {
    row()
        .key(key)
        .w_full()
        .padding(9.0)
        .px(10.0)
        .gap(16.0)
        .items_center()
        .justify_between()
        .radius(9.0)
        .border(1.0, Color::TRANSPARENT)
        .hover(p.s2.alpha(0.7))
        .on_press(move |s: &mut State| {
            flip(s);
            s.save(true);
        })
        .child(
            col()
                .gap(2.0)
                .grow(1.0)
                .min_w(0.0)
                .child(
                    text(label.to_string())
                        .font(TextStyle::new(12.5, 500.0))
                        .color(p.ink),
                )
                .child(
                    text(help.to_string())
                        .font(styles::small())
                        .color(p.ink3)
                        .wrap(),
                ),
        )
        .child(theme::switch(on, p))
}

fn stepper(
    p: &Palette,
    key: &str,
    label: &str,
    value: String,
    help: &str,
    minus: fn(&mut State),
    plus: fn(&mut State),
) -> El {
    row()
        .key(key)
        .w_full()
        .padding(9.0)
        .px(10.0)
        .gap(14.0)
        .items_center()
        .radius(9.0)
        .hover(p.s2.alpha(0.5))
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(2.0)
                .child(
                    text(label.to_string())
                        .font(TextStyle::new(12.5, 500.0))
                        .color(p.ink),
                )
                .child(
                    text(help.to_string())
                        .font(styles::small())
                        .color(p.ink3)
                        .wrap(),
                ),
        )
        .child(
            row()
                .gap(2.0)
                .items_center()
                .child(step_button(p, format!("{key}-minus"), "-", minus))
                .child(
                    text(value)
                        .w(116.0)
                        .center()
                        .font(styles::mono(12.5))
                        .color(p.ink),
                )
                .child(step_button(p, format!("{key}-plus"), "+", plus)),
        )
}

fn step_button(p: &Palette, key: String, glyph: &str, action: fn(&mut State)) -> El {
    el().key(key)
        .w(27.0)
        .h(27.0)
        .center()
        .radius(7.0)
        .fill(p.s2)
        .border(1.0, p.hair2)
        .shadow(1.0, 5.0, Color::BLACK.alpha(0.25))
        .hover(p.s3)
        .press(p.s2)
        .on_press(move |s: &mut State| {
            action(s);
            s.save(true);
        })
        .child(
            text(glyph.to_string())
                .font(styles::mono(13.0))
                .color(p.ink),
        )
}

fn ai_settings(s: &State, p: &Palette) -> El {
    col()
        .w_full()
        .gap(28.0)
        .child(theme::section(
            p,
            "Naming provider",
            vec![
                col()
                    .gap(8.0)
                    .child(theme::segmented(
                        "ai-provider",
                        vec![
                            ("Local - embedded model", AiProvider::Embedded),
                            ("Local - GGUF file", AiProvider::Gguf),
                        ],
                        s.ai_provider,
                        p,
                        |s, value| s.ai_provider = value,
                    ))
                    .child(
                        text(match s.ai_provider {
                            AiProvider::Embedded => "The embedded model runs on this machine. Source text never leaves it.",
                            AiProvider::Gguf => "Your .gguf file runs on this machine. Source text never leaves it.",
                        })
                        .font(styles::small())
                        .color(p.ink3)
                        .wrap(),
                    ),
            ],
        ))
        .child(theme::section(
            p,
            "Local model",
            vec![
                theme::labelled(
                    p,
                    "Device",
                    theme::segmented(
                        "ai-device",
                        vec![("Auto", 0u8), ("CPU", 1), ("GPU", 2)],
                        s.ai_device,
                        p,
                        |s, value| s.ai_device = value,
                    ),
                ),
                stepper(
                    p,
                    "ai-threads",
                    "Threads",
                    if s.ai_threads == 0 {
                        "Automatic".into()
                    } else {
                        s.ai_threads.to_string()
                    },
                    "Worker threads of the model (0 = automatic)",
                    |s| s.ai_threads = s.ai_threads.saturating_sub(1),
                    |s| s.ai_threads = (s.ai_threads + 1).min(256),
                ),
            ],
        ))
        .child(theme::section(
            p,
            "GGUF model file",
            vec![
                row()
                    .w_full()
                    .gap(8.0)
                    .items_center()
                    .child(
                        theme::field(
                            "ai-model-path",
                            &s.model_path,
                            "C:\\models\\model.gguf",
                            styles::mono(12.0),
                            true,
                            p,
                            |s: &mut State| &mut s.model_path,
                        )
                        .grow(1.0)
                        .min_w(0.0),
                    )
                    .child(
                        theme::button_icon("ai-browse", Icon::Folder, "Browse", false, p)
                            .on_press_tx(|_s: &mut State, tx: &mut rune::Tx| {
                                tx.open_file(
                                    FileDialogOptions {
                                        title: "Choose a GGUF naming model".into(),
                                        filters: vec![(
                                            "GGUF models".into(),
                                            vec!["gguf".into()],
                                        )],
                                        ..FileDialogOptions::default()
                                    },
                                    |s: &mut State, result, _tx| {
                                        if let Ok(Some(path)) = result {
                                            s.model_path.replace_text(
                                                path.to_string_lossy().into_owned(),
                                            );
                                        }
                                    },
                                );
                            }),
                    ),
                text("Only .gguf files are accepted. The file is loaded locally for the explicit rename action.")
                    .font(styles::small())
                    .color(p.ink3)
                    .wrap(),
            ],
        ))
        .child(
            row()
                .w_full()
                .gap(10.0)
                .padding(12.0)
                .px(14.0)
                .radius(10.0)
                .border(1.0, p.hair)
                .fill(p.s0)
                .items_start()
                .child(theme::icon(Icon::Shield, 14.0, p.ink3))
                .child(
                    text("Keys are never stored by the native app; remote providers stay in the web workspace.")
                        .grow(1.0)
                        .wrap()
                        .font(styles::small())
                        .color(p.ink2),
                ),
        )
}

fn about_settings(s: &State, p: &Palette) -> El {
    let version = env!("CARGO_PKG_VERSION");
    col()
        .w_full()
        .gap(28.0)
        .child(
            row()
                .w_full()
                .gap(16.0)
                .items_start()
                .child(
                    col()
                        .gap(6.0)
                        .grow(1.0)
                        .min_w(0.0)
                        .child(
                            row()
                                .gap(10.0)
                                .items_end()
                                .child(
                                    text("BAKA")
                                        .font(styles::brand(22.0))
                                        .color(p.ink),
                                )
                                .child(
                                    text(format!("v{version}"))
                                        .font(styles::mono(10.5))
                                        .color(p.ink3)
                                        .pb(2.0),
                                ),
                        )
                        .child(
                            text("Semantic reconstruction for Lua and Luau. Input stays on this machine: it is parsed into an IR, rewritten only when the proof holds, and checked beside the original in the sandbox.")
                                .font(styles::small())
                                .color(p.ink2)
                                .wrap(),
                        ),
                )
                .child(theme::tag(p, "standard build")),
        )
        .child(
            row()
                .w_full()
                .gap(1.0)
                .radius(11.0)
                .border(1.0, p.hair)
                .fill(p.s1)
                .child(about_stat(p, "ENGINE", format!("v{version}")))
                .child(el().w(1.0).h(52.0).fill(p.hair))
                .child(about_stat(p, "CHANNEL", "standard".into()))
                .child(el().w(1.0).h(52.0).fill(p.hair))
                .child(about_stat(p, "RUNTIME", "native".into())),
        )
        .child(
            text(s.update_line.clone())
                .font(styles::small())
                .color(if s.update.is_some() { p.ok } else { p.ink2 })
                .wrap(),
        )
        .child(theme::section(
            p,
            "Engine",
            vec![
                row()
                    .gap(8.0)
                    .items_center()
                    .child(
                        theme::button_icon(
                            "about-capabilities",
                            Icon::Graph,
                            "Capability matrix",
                            false,
                            p,
                        )
                        .on_press(|s: &mut State| s.dialog = Dialog::Capabilities),
                    )
                    .child(
                        theme::ghost_icon_button(
                            "about-check",
                            Icon::Download,
                            "Check for updates",
                            p,
                        )
                        .on_press(|s: &mut State| super::engine::check_update(s)),
                    )
                    .children(if s.update.as_ref().is_some_and(|u| u.available) {
                        vec![theme::button_icon(
                            "about-install",
                            Icon::Upload,
                            "Update now",
                            true,
                            p,
                        )
                        .on_press(|s: &mut State| super::engine::install_update(s))]
                    } else {
                        Vec::new()
                    }),
                text("Generated from the engine's own constants. Nothing there is a marketing claim.")
                    .font(styles::small())
                    .color(p.ink3)
                    .wrap(),
            ],
        ))
}

fn about_stat(p: &Palette, label: &str, value: String) -> El {
    col()
        .grow(1.0)
        .padding(13.0)
        .px(16.0)
        .gap(4.0)
        .child(
            text(label.to_uppercase())
                .font(styles::micro())
                .color(p.ink3),
        )
        .child(text(value).font(styles::mono(13.0)).color(p.ink))
}

// ---------------------------------------------------------------- url fetch

fn url_dialog(s: &State, p: &Palette) -> El {
    shell(
        p,
        "url-dialog",
        "Fetch a script",
        500.0,
        320.0,
        col()
            .w_full()
            .gap(14.0)
            .child(
                text("Public HTTP(S) only. Private and loopback addresses are refused. The body is never executed during fetch.")
                    .font(styles::small())
                    .color(p.ink2)
                    .wrap(),
            )
            .child(
                theme::field(
                    "url-input",
                    &s.url_input,
                    "Paste a URL or any text that contains one",
                    styles::mono(12.0),
                    true,
                    p,
                    |s: &mut State| &mut s.url_input,
                )
                .w_full()
                .on_submit(|s: &mut State, _tx| super::engine::fetch_url(s)),
            )
            .child(
                row()
                    .gap(8.0)
                    .items_center()
                    .child(theme::icon(Icon::Shield, 12.0, p.ink3))
                    .child(
                        text("The server validates the host before any request.")
                            .font(styles::small())
                            .color(p.ink3),
                    ),
            ),
        row()
            .gap(8.0)
            .child(
                theme::ghost_button("url-cancel", "Cancel", p).on_press(|s: &mut State| {
                    s.url_input.replace_text("");
                    s.dialog = Dialog::None;
                }),
            )
            .child(
                theme::button_icon("url-confirm", Icon::Globe, "Fetch", true, p)
                    .on_press(|s: &mut State| super::engine::fetch_url(s)),
            ),
    )
}

// ---------------------------------------------------------------- share

fn share_dialog(s: &State, p: &Palette) -> El {
    shell(
        p,
        "share-dialog",
        "Paste uploaded",
        500.0,
        320.0,
        col()
            .w_full()
            .gap(14.0)
            .child(
                text("Anyone with this link can read the text. Unlisted pastes are not shown in public listings.")
                    .font(styles::small())
                    .color(p.ink2)
                    .wrap(),
            )
            .child(
                text_input(&s.share_url, styles::mono(12.0))
                    .key("share-url")
                    .label("Paste link")
                    .read_only(true)
                    .w_full()
                    .h(34.0)
                    .align_y(Align::Center)
                    .px(10.0)
                    .radius(8.0)
                    .fill(p.bg)
                    .border(1.0, p.hair2)
                    .on_edit(|s: &mut State| &mut s.share_url),
            ),
        row()
            .gap(8.0)
            .child(
                theme::ghost_icon_button("share-copy", Icon::Copy, "Copy link", p).on_press_tx(
                    |s: &mut State, tx: &mut rune::Tx| {
                        tx.copy(s.share_url.text.clone());
                        s.toast("Link copied.", false);
                    },
                ),
            )
            .child(
                theme::ghost_icon_button("share-open", Icon::Globe, "Open", p).on_press_tx(
                    |s: &mut State, tx: &mut rune::Tx| {
                        let _ = tx.open_url(&s.share_url.text);
                    },
                ),
            )
            .child(
                theme::button("share-done", "Done", true, p)
                    .on_press(|s: &mut State| s.dialog = Dialog::None),
            ),
    )
}

// ---------------------------------------------------------------- report

fn report_dialog(s: &State, p: &Palette) -> El {
    let input = s.report_input.as_str();
    let output = s.report.as_ref().map(|r| r.code.as_str()).unwrap_or("");
    let dialects = [
        "Luau", "Lua 5.1", "Lua 5.2", "Lua 5.3", "Lua 5.4", "Unknown",
    ];
    shell(
        p,
        "report-dialog",
        "Report an obfuscation issue",
        620.0,
        640.0,
        col()
            .w_full()
            .gap(16.0)
            .child(
                text("BAKA fills the repository's issue form with this run and opens it in your browser. You review it and press Submit there.")
                    .font(styles::small())
                    .color(p.ink2)
                    .wrap(),
            )
            .child(
                theme::labelled(
                    p,
                    "Title",
                    theme::field(
                        "report-title",
                        &s.report_title,
                        "Issue title",
                        styles::body(),
                        true,
                        p,
                        |s: &mut State| &mut s.report_title,
                    )
                    .w_full(),
                ),
            )
            .child(
                row()
                    .w_full()
                    .gap(12.0)
                    .items_start()
                    .child(
                        theme::labelled(
                            p,
                            "Obfuscator (optional)",
                            theme::field(
                                "report-obfuscator",
                                &s.report_obfuscator,
                                "Luraph, MoonSec, private",
                                styles::body(),
                                true,
                                p,
                                |s: &mut State| &mut s.report_obfuscator,
                            )
                            .grow(1.0)
                            .min_w(0.0),
                        )
                        .grow(1.0)
                        .min_w(0.0),
                    )
                    .child(
                        theme::labelled(
                            p,
                            "Version (optional)",
                            theme::field(
                                "report-obf-version",
                                &s.report_obf_version,
                                "14.6.2",
                                styles::body(),
                                true,
                                p,
                                |s: &mut State| &mut s.report_obf_version,
                            )
                            .grow(1.0)
                            .min_w(0.0),
                        )
                        .grow(1.0)
                        .min_w(0.0),
                    ),
            )
            .child(theme::labelled(
                p,
                "Problem type",
                theme::segmented(
                    "report-type",
                    vec![("Wrong output", false), ("Error or fallback", true)],
                    s.report_type_error,
                    p,
                    |s, value| s.report_type_error = value,
                ),
            ))
            .child(theme::labelled(
                p,
                "Dialect",
                theme::segmented(
                    "report-dialect",
                    dialects
                        .iter()
                        .enumerate()
                        .map(|(index, name)| (*name, index))
                        .collect(),
                    s.report_dialect,
                    p,
                    |s, value| s.report_dialect = value,
                ),
            ))
            .child(theme::labelled(
                p,
                "What is wrong? (optional)",
                theme::field(
                    "report-notes",
                    &s.report_notes,
                    "What did you expect, and what did BAKA do?",
                    styles::body(),
                    false,
                    p,
                    |s: &mut State| &mut s.report_notes,
                )
                .w_full()
                .h(84.0),
            ))
            .child(
                col()
                    .w_full()
                    .gap(6.0)
                    .child(
                        text("ATTACHMENTS")
                            .font(styles::micro())
                            .color(p.ink3),
                    )
                    .child(theme::toggle_row(
                        "report-attach-input",
                        "Input file",
                        &if input.is_empty() {
                            "No input yet".to_string()
                        } else {
                            format!(
                                "{} - {} lines",
                                format::bytes(input.len() as u64),
                                format::line_count(input)
                            )
                        },
                        s.report_attach_input,
                        p,
                        |s| s.report_attach_input = !s.report_attach_input,
                    ))
                    .child(theme::toggle_row(
                        "report-attach-output",
                        "Output file",
                        &if output.is_empty() {
                            "No output yet".to_string()
                        } else {
                            format!(
                                "{} - {} lines",
                                format::bytes(output.len() as u64),
                                format::line_count(output)
                            )
                        },
                        s.report_attach_output,
                        p,
                        |s| s.report_attach_output = !s.report_attach_output,
                    ))
                    .child(
                        text("Checked files are uploaded to pastefy.app as unlisted pastes and linked in the issue. Anyone with the link can read them. Never upload credentials or private data.")
                            .font(styles::small())
                            .color(p.ink3)
                            .wrap(),
                    ),
            ),
        row()
            .gap(8.0)
            .child(
                theme::ghost_button("report-cancel", "Cancel", p)
                    .on_press(|s: &mut State| s.dialog = Dialog::None),
            )
            .child(
                theme::button_icon(
                    "report-create",
                    Icon::Flag,
                    if s.issue_busy {
                        "Uploading..."
                    } else {
                        "Create on GitHub"
                    },
                    true,
                    p,
                )
                .on_press(create_issue),
            ),
    )
}

impl State {
    /// Fill the report form from the current run and open it.
    pub fn open_report_dialog(&mut self) {
        let title = format!(
            "[Obfuscation] {} - {}",
            self.filename_text(),
            self.report
                .as_ref()
                .map(|r| r.status.as_str())
                .unwrap_or("reconstruction report")
        );
        self.report_title = TextEdit::new(title);
        self.report_type_error = self
            .report
            .as_ref()
            .is_some_and(|r| matches!(r.status.as_str(), "error" | "rejected"));
        self.report_dialect = if self
            .report
            .as_ref()
            .is_some_and(|r| r.language.eq_ignore_ascii_case("luau"))
        {
            0
        } else {
            5
        };
        self.report_attach_input = !self.report_input.is_empty();
        self.report_attach_output = self.report.as_ref().is_some_and(|r| !r.code.is_empty());
        self.report_notes = TextEdit::new("");
        self.dialog = Dialog::Report;
    }
}

/// Everything the issue form needs, read on the UI thread.
struct IssueDraft {
    title: String,
    obfuscator: String,
    version: String,
    dialect: String,
    symptom: String,
    details: String,
    input: String,
    output: String,
    attach_input: bool,
    attach_output: bool,
}

fn create_issue(s: &mut State) {
    if s.issue_busy {
        return;
    }
    let input = s.report_input.clone();
    let output = s
        .report
        .as_ref()
        .map(|r| r.code.clone())
        .unwrap_or_default();
    let draft = IssueDraft {
        title: s.report_title.text.trim().to_string(),
        obfuscator: s.report_obfuscator.text.trim().to_string(),
        version: s.report_obf_version.text.trim().to_string(),
        dialect: [
            "Luau", "Lua 5.1", "Lua 5.2", "Lua 5.3", "Lua 5.4", "Unknown",
        ][s.report_dialect.min(5)]
        .to_string(),
        symptom: if s.report_type_error {
            "Deobfuscation reports a failure or a fallback".into()
        } else {
            "The output is readable but behaves differently".into()
        },
        details: report_details(s),
        input,
        output,
        attach_input: s.report_attach_input,
        attach_output: s.report_attach_output,
    };
    let handle = s.handle();
    let done = handle.clone();
    s.issue_busy = true;
    if let Err(error) = rune::task::spawn("baka issue", move || {
        let mut attachments = Vec::new();
        let mut failures = Vec::new();
        if draft.attach_input && !draft.input.is_empty() {
            match super::engine::upload("BAKA input", &draft.input) {
                Ok(paste) => attachments.push(format!("- Input: {}", paste.raw_url)),
                Err(error) => failures.push(format!("- Input upload failed: {error}")),
            }
        }
        if draft.attach_output && !draft.output.is_empty() {
            match super::engine::upload("BAKA output", &draft.output) {
                Ok(paste) => attachments.push(format!("- Output: {}", paste.raw_url)),
                Err(error) => failures.push(format!("- Output upload failed: {error}")),
            }
        }
        let url = issue_url(&draft, &attachments, &failures);
        done.update(move |s, tx| {
            s.issue_busy = false;
            s.dialog = Dialog::None;
            match tx.open_url(&url) {
                Ok(()) => s.toast("The prefilled GitHub issue is open in your browser.", false),
                Err(_) => {
                    s.share_url = TextEdit::new(url.clone());
                    s.dialog = Dialog::Share;
                    s.toast("The browser did not open; copy the link instead.", true);
                }
            }
        });
    }) {
        s.issue_busy = false;
        s.toast(format!("Could not start the issue upload: {error}"), true);
    }
}

fn report_details(s: &State) -> String {
    let mut lines = Vec::new();
    let version = env!("CARGO_PKG_VERSION");
    lines.push(format!("BAKA {version} (native desktop build)"));
    if let Some(report) = &s.report {
        lines.push(format!(
            "Status: {}{}",
            report.status.as_str(),
            if report.ok { "" } else { " (not verified)" }
        ));
        lines.push(format!(
            "Language: {} -> output {}",
            report.language, report.output_dialect
        ));
        lines.push(format!(
            "Input: {} bytes, {} lines",
            report.input_bytes, report.input_lines
        ));
        lines.push(format!(
            "Output: {} bytes, {} lines",
            report.output_bytes, report.output_lines
        ));
        lines.push(format!("Time: {} ms", report.timings.total_ms.round()));
        lines.push(format!("Changes: {}", report.transform.total_changes));
        lines.push(format!(
            "Verification: {}",
            report
                .verification
                .as_ref()
                .map(|v| format!("{:?}", v.status).to_lowercase())
                .unwrap_or_else(|| "not run".into())
        ));
        let diagnostics = &report.diagnostics.items;
        if !diagnostics.is_empty() {
            lines.push("Diagnostics:".into());
            for diagnostic in diagnostics.iter().take(10) {
                lines.push(format!(
                    "- {} ({}): {}",
                    diagnostic.code,
                    diagnostic.severity.as_str(),
                    diagnostic.message
                ));
            }
            if diagnostics.len() > 10 {
                lines.push(format!("- ... and {} more", diagnostics.len() - 10));
            }
        }
        let notes = &report.notes;
        if !notes.is_empty() {
            lines.push("Engine notes:".into());
            for note in notes.iter().take(6) {
                lines.push(format!("- {note}"));
            }
            if notes.len() > 6 {
                lines.push(format!("- ... and {} more", notes.len() - 6));
            }
        }
    } else {
        lines.push("Status: no reconstruction report".into());
    }
    let user_notes = s.report_notes.text.trim();
    if !user_notes.is_empty() {
        lines.push(String::new());
        lines.push("Expected / actual:".into());
        lines.push(user_notes.to_string());
    }
    let joined = lines.join("\n");
    if joined.chars().count() > 3500 {
        format!("{}\n...", joined.chars().take(3500).collect::<String>())
    } else {
        joined
    }
}

fn issue_url(draft: &IssueDraft, attachments: &[String], failures: &[String]) -> String {
    let attachment_text = match (attachments.is_empty(), failures.is_empty()) {
        (true, true) => {
            "No files were attached by the workspace; describe the sample in Details.".to_string()
        }
        (false, true) => format!("Unlisted paste links:\n{}", attachments.join("\n")),
        (true, false) => format!(
            "The workspace could not attach the requested files:\n{}",
            failures.join("\n")
        ),
        (false, false) => format!(
            "Unlisted paste links:\n{}\n\nThe following uploads failed:\n{}",
            attachments.join("\n"),
            failures.join("\n")
        ),
    };
    let fields = [
        ("title", draft.title.as_str()),
        ("version", env!("CARGO_PKG_VERSION")),
        ("obfuscator", draft.obfuscator.as_str()),
        ("obfuscator_version", draft.version.as_str()),
        ("dialect", draft.dialect.as_str()),
        ("symptom", draft.symptom.as_str()),
        ("details", draft.details.as_str()),
        ("attachments", attachment_text.as_str()),
    ];
    let query: Vec<String> = fields
        .iter()
        .filter(|(_, value)| !value.is_empty())
        .map(|(key, value)| format!("{}={}", percent(key), percent(value)))
        .collect();
    format!(
        "https://github.com/TheNinoDev/Baka/issues/new?template=obfuscation.yml&{}",
        query.join("&")
    )
}

/// Percent-encode everything outside RFC 3986's unreserved set.
fn percent(value: &str) -> String {
    let mut out = String::new();
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            b' ' => out.push_str("%20"),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------- capabilities

fn capabilities_dialog(p: &Palette) -> El {
    col()
        .key("cap-dialog")
        .role("dialog")
        .label("Capability matrix")
        .w(800.0)
        .h_frac(0.92)
        .max_h(620.0)
        .radius(16.0)
        .border(1.0, p.hair2)
        .fill(p.s1)
        .shadow(20.0, 60.0, p.shadow)
        .child(dialog_head(
            p,
            "What the engine does",
            Some("Capability matrix"),
        ))
        .child(
            row()
                .w_full()
                .px(24.0)
                .pb(14.0)
                .gap(8.0)
                .items_center()
                .child(text("INPUT FORMATS").font(styles::micro()).color(p.ink3))
                .child(
                    theme::chips(
                        p,
                        capabilities::FORMATS
                            .iter()
                            .map(|f| f.to_string())
                            .collect(),
                    )
                    .grow(1.0)
                    .min_w(0.0),
                ),
        )
        .child(el().w_full().h(1.0).fill(p.hair))
        .child(
            col()
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .scroll(rune::ScrollSpec::default())
                .scroll_edge_fade(16.0)
                .padding(24.0)
                .gap(8.0)
                .children(capabilities::matrix().into_iter().map(|capability| {
                    let support = super::report::support_name(capability.support);
                    let tone = p.severity(support);
                    row()
                        .w_full()
                        .gap(14.0)
                        .padding(11.0)
                        .px(13.0)
                        .items_start()
                        .border(1.0, p.hair)
                        .fill(p.s1)
                        .radius(10.0)
                        .child(
                            el().w(92.0)
                                .h(20.0)
                                .center()
                                .radius(5.0)
                                .border(1.0, tone.alpha(0.22))
                                .fill(tone.alpha(0.1))
                                .child(
                                    text(support.to_uppercase())
                                        .font(styles::mono(9.0))
                                        .color(tone),
                                ),
                        )
                        .child(
                            col()
                                .grow(1.0)
                                .min_w(0.0)
                                .gap(3.0)
                                .child(
                                    text(capability.title.clone())
                                        .font(TextStyle::new(13.0, 550.0))
                                        .color(p.ink),
                                )
                                .child(
                                    text(capability.detail.clone())
                                        .font(styles::small())
                                        .color(p.ink2)
                                        .wrap(),
                                )
                                .children(
                                    capability
                                        .limit
                                        .clone()
                                        .map(|limit| {
                                            vec![text(format!("Limit: {limit}"))
                                                .font(styles::small())
                                                .color(p.ink3)
                                                .wrap()]
                                        })
                                        .unwrap_or_default(),
                                ),
                        )
                })),
        )
        .child(el().w_full().h(1.0).fill(p.hair))
        .child(
            row()
                .w_full()
                .padding(15.0)
                .px(24.0)
                .items_center()
                .justify_between()
                .child(
                    text("Every row comes from capabilities.rs")
                        .font(styles::mono(9.5))
                        .color(p.ink3),
                )
                .child(
                    theme::button("cap-close", "Close", false, p)
                        .on_press(|s: &mut State| s.dialog = Dialog::None),
                ),
        )
}

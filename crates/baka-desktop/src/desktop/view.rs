//! The window: title bar, toolbar, workspace split, result strip and status bar.

use rune::{col, el, row, text, Color, Cx, El};

use super::format;
use super::state::{Dialog, SettingsTab, State, Tab, Tone};
use super::theme::{self, styles, Palette};

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let p = Palette::dark();
    let maximized = cx.is_maximized();
    let mut root = col()
        .key("window")
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(titlebar(s, &p, maximized))
        .child(theme::divider(&p, true))
        .child(toolbar(s, &p))
        .child(progress(s, &p))
        .child(work(s, &p))
        .child(statusbar(s, &p))
        .on_drop_files(
            |s: &mut State, paths: &[std::path::PathBuf], _tx: &mut rune::Tx| {
                super::engine::dropped(s, paths.to_vec());
            },
        );
    if s.dialog != Dialog::None {
        root = root.child(super::dialogs::dialog(s, &p));
    }
    if let Some(toast) = &s.toast {
        root = root.child(toast_view(toast, &p));
    }
    root
}

fn titlebar(s: &State, p: &Palette, maximized: bool) -> El {
    let logo = s.logo.as_ref().map(|logo| {
        let image = el()
            .key("brand-logo")
            .w(20.0)
            .h(20.0)
            .pixels(logo)
            .a11y_hidden();
        if s.running {
            image.sequence(rune::Sequence::new(super::BREATHE).repeating())
        } else {
            image
        }
    });
    row()
        .key("titlebar")
        .w_full()
        .h(36.0)
        .pl(12.0)
        .items_center()
        .fill(p.bg)
        .window_drag()
        .child(
            row()
                .gap(9.0)
                .items_center()
                .child(match logo {
                    Some(logo) => logo,
                    None => el()
                        .w(18.0)
                        .h(18.0)
                        .radius(5.0)
                        .fill(p.s2)
                        .border(1.0, p.hair2)
                        .center()
                        .child(text("B").font(styles::mono(11.0)).color(p.ink)),
                })
                .child(
                    text("BAKA")
                        .font(styles::brand(10.0).tracking(2.0))
                        .color(p.ink2),
                )
                .child(theme::divider(p, false).h(12.0))
                .child(
                    text("Semantic Lua/Luau recovery")
                        .font(styles::small())
                        .color(p.ink3),
                ),
        )
        .child(el().grow(1.0))
        .child(window_button(
            "win-min",
            "\u{2013}",
            "Minimize",
            p,
            |_, tx| tx.minimize(),
        ))
        .child(window_button(
            "win-max",
            if maximized { "\u{2750}" } else { "\u{25a1}" },
            if maximized { "Restore" } else { "Maximize" },
            p,
            |_, tx| tx.toggle_maximized(),
        ))
        .child(window_button(
            "win-close",
            "\u{2715}",
            "Close",
            p,
            |_, tx| tx.close_window(),
        ))
}

fn window_button(
    key: &str,
    glyph: &str,
    label: &str,
    p: &Palette,
    action: fn(&mut State, &mut rune::Tx),
) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .w(46.0)
        .h_full()
        .center()
        .hover(if key == "win-close" {
            p.red.alpha(0.9)
        } else {
            p.hover
        })
        .press(p.press)
        .on_press_tx(action)
        .child(
            text(glyph)
                .font(styles::mono(13.0))
                .color(p.ink2)
                .a11y_hidden(),
        )
}

fn toolbar(s: &State, p: &Palette) -> El {
    let dialect = s
        .report
        .as_ref()
        .map(|r| r.output_dialect.clone())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "lua".into());
    let busy = s.running;
    row()
        .key("toolbar")
        .w_full()
        .h(54.0)
        .px(14.0)
        .gap(8.0)
        .items_center()
        .fill(p.s1)
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    theme::field(
                        "filename",
                        &s.filename,
                        "untitled.lua",
                        styles::body(),
                        true,
                        p,
                        |s: &mut State| &mut s.filename,
                    )
                    .w(250.0),
                )
                .child(
                    el().h(20.0)
                        .px(8.0)
                        .center()
                        .radius(5.0)
                        .fill(p.s3)
                        .border(1.0, p.hair)
                        .child(
                            text(dialect.to_uppercase())
                                .font(styles::mono(9.5))
                                .color(p.ink2),
                        ),
                ),
        )
        .child(el().grow(1.0))
        .child(theme::ghost_button("open", "Open", p).on_press_tx(super::engine::open_file))
        .child(
            theme::ghost_button("load-url", "Load URL", p)
                .on_press(|s: &mut State| s.dialog = Dialog::Url),
        )
        .child(
            theme::ghost_button("report", "Report", p)
                .on_press(|s: &mut State| s.open_report_dialog()),
        )
        .child(
            theme::button("analyze", "Analyze", false, p)
                .disabled(busy)
                .on_press(super::engine::analyze),
        )
        .child(
            theme::button("run", "Reconstruct", true, p)
                .disabled(busy)
                .on_press(super::engine::reconstruct),
        )
        .child(
            theme::ghost_button("settings", "Settings", p)
                .on_press(|s: &mut State| s.dialog = Dialog::Settings(SettingsTab::General)),
        )
}

fn progress(s: &State, p: &Palette) -> El {
    let fraction = s
        .progress
        .as_ref()
        .map(|progress| progress.fraction.clamp(0.0, 1.0))
        .unwrap_or(0.0);
    el().w_full()
        .h(2.0)
        .fill(Color::TRANSPARENT)
        .child(el().h(2.0).w_frac(fraction).fill(p.red2))
}

fn work(s: &State, p: &Palette) -> El {
    row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(input_pane(s, p))
        .child(theme::divider(p, false))
        .child(output_pane(s, p))
}

fn input_pane(s: &State, p: &Palette) -> El {
    let lines = format::line_count(&s.source.text);
    let meta = format!(
        "{} - {} lines",
        format::bytes(s.source.text.len() as u64),
        lines
    );
    col()
        .key("input-pane")
        .w_frac(0.465)
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(p.s1)
        .child(
            row()
                .w_full()
                .h(42.0)
                .px(12.0)
                .pl(16.0)
                .items_center()
                .justify_between()
                .child(text("Input").font(styles::label()).color(p.ink3))
                .child(
                    row()
                        .gap(10.0)
                        .items_center()
                        .child(text(meta).font(styles::mono(11.0)).color(p.ink3))
                        .child(
                            theme::icon_button(
                                "share-input",
                                "\u{2191}",
                                "Upload the input to pastefy.app",
                                p,
                            )
                            .on_press(super::engine::share_input),
                        ),
                ),
        )
        .child(theme::divider(p, true))
        .child(
            col().grow(1.0).min_h(0.0).scroll_xy().child(
                rune::text_input(&s.source, styles::code())
                    .key("source")
                    .label("Lua or Luau source")
                    .placeholder("Paste Lua or Luau here, open a file, or drop one.", p.ink3)
                    .color(p.ink)
                    .caret(p.red2, p.red.alpha(0.3))
                    .nowrap()
                    .w_full()
                    .min_h(400.0)
                    .padding(14.0)
                    .on_edit(|s: &mut State| {
                        s.save(false);
                        &mut s.source
                    }),
            ),
        )
}

fn output_pane(s: &State, p: &Palette) -> El {
    col()
        .key("output-pane")
        .grow(1.0)
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(p.bg)
        .child(tab_strip(s, p))
        .child(theme::divider(p, true))
        .child(result_strip(s, p))
        .child(theme::divider(p, true))
        .child(
            col()
                .grow(1.0)
                .min_h(0.0)
                .scroll_xy()
                .child(active_tab(s, p)),
        )
}

fn tab_strip(s: &State, p: &Palette) -> El {
    let diagnostics = s
        .report
        .as_ref()
        .map(|r| r.diagnostics.items.len())
        .unwrap_or(0);
    let _ = diagnostics;
    row()
        .w_full()
        .h(42.0)
        .px(6.0)
        .fill(p.bg)
        .child(
            row().grow(1.0).h_full().min_w(0.0).children(
                Tab::all().map(|tab| theme::tab(tab.label(), tab.label(), s.tab == tab, p)),
            ),
        )
        .child(theme::divider(p, false))
        .child(
            row()
                .gap(2.0)
                .px(8.0)
                .items_center()
                .child(
                    theme::icon_button(
                        "share-output",
                        "\u{2191}",
                        "Upload the output to pastefy.app",
                        p,
                    )
                    .on_press(super::engine::share_output),
                )
                .child(
                    theme::icon_button("copy", "Copy", "Copy the output", p).on_press_tx(
                        |s: &mut State, tx: &mut rune::Tx| {
                            if let Some(report) = &s.report {
                                tx.copy(report.code.clone());
                                s.toast("Output copied.", false);
                            } else {
                                s.toast("Nothing to copy yet.", true);
                            }
                        },
                    ),
                )
                .child(
                    theme::icon_button("json", "JSON", "Save the raw JSON report", p)
                        .on_press_tx(super::engine::save_json),
                )
                .child(
                    theme::icon_button("save", "Save", "Save the output", p)
                        .on_press_tx(super::engine::save_output),
                ),
        )
}

fn active_tab(s: &State, p: &Palette) -> El {
    match s.tab {
        Tab::Code => super::report::code_tab(s, p),
        Tab::Diff => super::report::diff_tab(s, p),
        Tab::Diagnostics => super::report::diagnostics_tab(s, p),
        Tab::Analysis => super::report::analysis_tab(s, p),
        Tab::Verify => super::report::verify_tab(s, p),
        Tab::Rename => super::report::rename_tab(s, p),
        Tab::Runtime => super::report::runtime_tab(s, p),
    }
}

fn result_strip(s: &State, p: &Palette) -> El {
    let (state, title, sub) = verdict(s);
    let (dot, title_color) = match state {
        "verified" => (p.ok, p.ok),
        "rejected" | "error" => (p.red2, p.red2),
        "unverified" | "analysis" => (p.amber, p.amber),
        "running" => (p.red2, p.ink),
        _ => (p.ink3, p.ink),
    };
    let report = s.report.as_ref();
    let input_bytes = report.map(|r| r.input_bytes).unwrap_or(0);
    let output_bytes = report.map(|r| r.output_bytes).unwrap_or(0);
    let delta = if input_bytes > 0 && output_bytes > 0 {
        let pct = ((1.0 - output_bytes as f64 / input_bytes as f64) * 100.0).round() as i64;
        format!("{}{}%", if pct >= 0 { "\u{2212}" } else { "+" }, pct.abs())
    } else {
        String::new()
    };
    let saved = if input_bytes > 0 {
        (output_bytes as f64 / input_bytes as f64).clamp(0.02, 1.0) as f32
    } else {
        0.0
    };
    row()
        .w_full()
        .h(66.0)
        .px(18.0)
        .gap(28.0)
        .items_center()
        .fill(p.s1)
        .child(
            row()
                .gap(12.0)
                .items_center()
                .min_w(0.0)
                .w(280.0)
                .child(el().w(10.0).h(10.0).radius(5.0).fill(dot))
                .child(
                    col()
                        .gap(1.0)
                        .min_w(0.0)
                        .grow(1.0)
                        .child(
                            text(title)
                                .font(styles::title())
                                .color(title_color)
                                .truncate(),
                        )
                        .child(text(sub).font(styles::small()).color(p.ink3).truncate()),
                ),
        )
        .child(
            col()
                .grow(1.0)
                .min_w(0.0)
                .gap(7.0)
                .child(
                    row()
                        .gap(8.0)
                        .items_center()
                        .child(
                            text(format::bytes(input_bytes))
                                .font(styles::mono(12.0))
                                .color(p.ink),
                        )
                        .child(text("\u{2192}").font(styles::mono(12.0)).color(p.ink3))
                        .child(
                            text(format::bytes(output_bytes))
                                .font(styles::mono(12.0))
                                .color(p.ink),
                        )
                        .child(el().grow(1.0))
                        .child(text(delta).font(styles::mono(12.0)).color(p.ok)),
                )
                .child(
                    el().w_full()
                        .h(5.0)
                        .radius(3.0)
                        .fill(p.s3)
                        .child(el().h(5.0).w_frac(saved).radius(3.0).fill(p.ok)),
                ),
        )
        .child(kpi(
            p,
            "Changes",
            report
                .map(|r| format::num(r.transform.total_changes))
                .unwrap_or_else(|| "\u{2014}".into()),
        ))
        .child(kpi(
            p,
            "Time",
            report
                .map(|r| format::ms(r.timings.total_ms))
                .unwrap_or_else(|| "\u{2014}".into()),
        ))
}

fn kpi(p: &Palette, label: &str, value: String) -> El {
    col()
        .gap(5.0)
        .min_w(70.0)
        .child(text(label).font(styles::label()).color(p.ink3))
        .child(text(value).font(styles::metric()).color(p.ink))
}

fn verdict(s: &State) -> (&'static str, &'static str, &'static str) {
    if s.running {
        return ("running", "Working...", "Running the engine.");
    }
    let Some(report) = &s.report else {
        return ("idle", "Ready", "Reconstruct a script to see the outcome.");
    };
    match report.status.as_str() {
        "verified" => (
            "verified",
            "Verified",
            "Output reproduces the original's behaviour.",
        ),
        "rejected" => (
            "rejected",
            "Rejected",
            "Rewrite failed verification. Faithful reprint shown.",
        ),
        "error" => ("error", "Error", "The script could not be processed."),
        _ => (
            "unverified",
            "Unverified",
            "Verification was off or inconclusive.",
        ),
    }
}

fn statusbar(s: &State, p: &Palette) -> El {
    let dot = match s.tone {
        Tone::Live => p.red2,
        Tone::Ok => p.ok,
        Tone::Warn => p.red2,
        Tone::Idle => p.ink3,
    };
    let progress_text = s.progress.as_ref().map(|progress| {
        let mut value = format!(
            "{}% - {}",
            (progress.fraction * 100.0).round() as u64,
            progress.stage
        );
        if !progress.detail.is_empty() {
            value.push_str(" - ");
            value.push_str(&progress.detail);
        }
        value
    });
    row()
        .w_full()
        .h(30.0)
        .px(16.0)
        .gap(10.0)
        .items_center()
        .fill(p.bg)
        .child(el().w(7.0).h(7.0).radius(4.0).fill(dot))
        .child(
            text(s.status.clone())
                .font(styles::small())
                .color(p.ink2)
                .truncate(),
        )
        .children(
            progress_text
                .map(|value| {
                    vec![el()
                        .h(20.0)
                        .px(8.0)
                        .center()
                        .radius(99.0)
                        .border(1.0, p.hair)
                        .fill(p.s2)
                        .child(text(value).font(styles::mono(10.5)).color(p.ink))]
                })
                .unwrap_or_default(),
        )
        .children(if s.running {
            vec![el()
                .h(22.0)
                .px(9.0)
                .center()
                .radius(6.0)
                .hover(p.hover)
                .on_press(|s: &mut State| s.stop())
                .child(text("Stop waiting").font(styles::small()).color(p.ink2))]
        } else {
            Vec::new()
        })
        .child(el().grow(1.0))
        .child(text("Local - offline").font(styles::small()).color(p.ink3))
        .child(theme::divider(p, false).h(14.0))
        .child(
            text(format!("Engine {}", env!("CARGO_PKG_VERSION")))
                .font(styles::small())
                .color(p.ink3),
        )
}

fn toast_view(toast: &super::state::Toast, p: &Palette) -> El {
    el().key("toast-overlay")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .inert()
        .items_end()
        .justify_end()
        .padding(20.0)
        .child(
            row()
                .max_w(420.0)
                .padding(12.0)
                .px(14.0)
                .gap(10.0)
                .radius(10.0)
                .fill(p.s3)
                .border(1.0, p.hair2)
                .shadow(10.0, 32.0, p.shadow)
                .child(el().w(3.0).h_full().radius(3.0).fill(if toast.error {
                    p.red2
                } else {
                    p.ok
                }))
                .child(
                    text(toast.message.clone())
                        .font(styles::small())
                        .color(p.ink)
                        .wrap(),
                ),
        )
}

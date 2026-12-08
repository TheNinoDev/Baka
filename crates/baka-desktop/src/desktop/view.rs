//! The window: title bar, toolbar, workspace split, result strip and status bar.

use rune::{col, el, row, text, Color, Cx, El, TextStyle};

use super::format;
use super::state::{Dialog, SettingsTab, State, Tab, Tone};
use super::theme::{self, styles, Icon, Palette};

pub fn view(s: &State, cx: &mut Cx<State>) -> El {
    let p = Palette::dark();
    let maximized = cx.is_maximized();
    // The splitter denominator follows the window; the drag closure is rebuilt
    // every frame, so a resize needs no extra state.
    let window_width = cx.window_size().0;
    let mut root = col()
        .key("window")
        .w_full()
        .h_full()
        .fill(p.bg)
        .child(titlebar(s, &p, maximized))
        .child(toolbar(s, &p))
        .child(progress(s, &p))
        .child(work(s, &p, window_width))
        .child(statusbar(s, &p))
        .on_drop_files(
            |s: &mut State, paths: &[std::path::PathBuf], _tx: &mut rune::Tx| {
                super::engine::dropped(s, paths.to_vec());
            },
        );
    if s.dialog != Dialog::None {
        root = root.child(super::dialogs::dialog(s, &p));
    }
    // A modal owns the window: its toast waits until the dialog closes.
    if s.dialog == Dialog::None {
        if let Some(toast) = &s.toast {
            root = root.child(toast_view(toast, &p));
        }
    }
    root
}

fn titlebar(s: &State, p: &Palette, maximized: bool) -> El {
    let mut mark = el().key("brand-mark").w(22.0).h(22.0).radius(6.0);
    if let Some(logo) = &s.logo {
        mark = mark.pixels(logo);
    }
    if s.running {
        mark = mark.sequence(rune::Sequence::new(super::BREATHE).repeating());
    }
    row()
        .key("titlebar")
        .w_full()
        .h(44.0)
        .pl(14.0)
        .items_center()
        .fill(p.s0)
        .gradient(p.s1, p.s0)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.hair)
        .window_drag()
        .child(
            row()
                .gap(9.0)
                .items_center()
                .child(mark)
                .child(
                    text("BAKA")
                        .font(styles::brand(11.0).tracking(2.0))
                        .color(p.ink2),
                )
                .child(theme::divider(p, false).h(12.0).mx(2.0))
                .child(
                    text("SEMANTIC RECOVERY")
                        .font(styles::micro())
                        .color(p.ink3),
                ),
        )
        .child(el().grow(1.0))
        .child(window_button(
            "win-min",
            Icon::Min,
            "Minimize",
            false,
            p,
            |_, tx| tx.minimize(),
        ))
        .child(window_button(
            "win-max",
            if maximized { Icon::Restore } else { Icon::Max },
            if maximized { "Restore" } else { "Maximize" },
            false,
            p,
            |_, tx| tx.toggle_maximized(),
        ))
        .child(window_button(
            "win-close",
            Icon::Close,
            "Close",
            true,
            p,
            |_, tx| tx.close_window(),
        ))
}

fn window_button(
    key: &str,
    glyph: Icon,
    label: &str,
    danger: bool,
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
        .motion(theme::motion::HOVER)
        .hover(if danger { p.red.alpha(0.9) } else { p.hover })
        .press(if danger { p.red } else { p.press })
        .on_press_tx(action)
        .child(theme::icon(glyph, 14.0, p.ink2))
}

fn toolbar(s: &State, p: &Palette) -> El {
    let dialect = s
        .report
        .as_ref()
        .map(|r| r.output_dialect.clone())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "lua".into());
    let busy = s.running;
    let ready = !busy && !s.source.text.trim().is_empty();
    row()
        .key("toolbar")
        .w_full()
        .h(52.0)
        .px(14.0)
        .gap(8.0)
        .items_center()
        .fill(p.s1)
        .gradient(p.s2, p.s1)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.hair)
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    theme::field(
                        "filename",
                        &s.filename,
                        "untitled.lua",
                        styles::ui(),
                        true,
                        p,
                        |s: &mut State| &mut s.filename,
                    )
                    .w(212.0),
                )
                .child(theme::tag(p, &dialect)),
        )
        .child(theme::divider(p, false).h(22.0).mx(4.0))
        .child(
            theme::ghost_icon_button("open", Icon::Folder, "Open", p)
                .on_press_tx(super::engine::open_file),
        )
        .child(
            theme::ghost_icon_button("load-url", Icon::Globe, "Load URL", p).on_press_tx(
                |s: &mut State, tx: &mut rune::Tx| {
                    s.dialog = Dialog::Url;
                    tx.focus_when_shown("url-input", true);
                },
            ),
        )
        .child(
            theme::ghost_icon_button("report", Icon::Flag, "Report", p)
                .on_press(|s: &mut State| s.open_report_dialog()),
        )
        .child(el().grow(1.0))
        .child(
            theme::button_icon("analyze", Icon::Graph, "Analyze", false, p)
                .opacity(if ready { 1.0 } else { 0.5 })
                .disabled(!ready)
                .on_press(super::engine::analyze),
        )
        .child(
            theme::button_icon("run", Icon::Bolt, "Reconstruct", true, p)
                .opacity(if ready { 1.0 } else { 0.5 })
                .disabled(!ready)
                .on_press(super::engine::reconstruct),
        )
        .child(
            theme::icon_button("settings", Icon::Sliders, "Settings", p)
                .on_press(|s: &mut State| s.dialog = Dialog::Settings(SettingsTab::General)),
        )
}

fn progress(s: &State, p: &Palette) -> El {
    let fraction = s
        .progress
        .as_ref()
        .map(|progress| progress.fraction.clamp(0.0, 1.0))
        .unwrap_or(0.0)
        .max(if s.running { 0.02 } else { 0.0 });
    let mut fill = el()
        .h(2.0)
        .w_frac(fraction)
        .gradient(p.red, p.red2)
        .shadow(0.0, 4.0, p.red.alpha(0.45))
        .frame_motion(theme::motion::SETTLE)
        .child(
            el().absolute(-1.0, 0.0)
                .w(2.0)
                .h(2.0)
                .fill(Color::WHITE.alpha(0.9)),
        );
    if s.running {
        fill = fill.child(
            el().w(180.0)
                .h(2.0)
                .linear_gradient(
                    90.0,
                    [
                        (0.0, Color::TRANSPARENT),
                        (0.5, Color::WHITE.alpha(0.55)),
                        (1.0, Color::TRANSPARENT),
                    ],
                )
                .sequence(rune::Sequence::new(theme::SWEEP).repeating()),
        );
    }
    el().w_full().h(2.0).fill(p.s0).child(fill)
}

fn work(s: &State, p: &Palette, window_width: f32) -> El {
    row()
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .child(input_pane(s, p))
        .child(splitter(s, p, window_width))
        .child(output_pane(s, p))
}

/// The draggable divider between the input and the result pane. Its 7 pt hit
/// area centers the same hairline the fixed divider drew.
fn splitter(s: &State, p: &Palette, window_width: f32) -> El {
    let _ = s;
    let width = window_width.max(1.0);
    el().key("pane-split")
        .role("separator")
        .label("Resize the input and result panes")
        .w(7.0)
        .h_full()
        .min_h(0.0)
        .fill(p.bg)
        .cursor(rune::Cursor::ResizeColumn)
        .motion(theme::motion::HOVER)
        .hover(p.hover)
        .on_drag(
            move |s: &mut State, d: &mut rune::Drag, tx: &mut rune::Tx| match d.phase {
                rune::Phase::Down => d.data = s.split,
                rune::Phase::Move => {
                    s.split = (d.data + d.dx / width).clamp(0.2, 0.8);
                    tx.instant();
                }
                rune::Phase::Up => {
                    if !d.cancelled() {
                        s.save(true);
                    }
                }
            },
        )
        .child(el().w(1.0).h_full().fill(p.hair2))
}

fn pane_head(p: &Palette, title: &str, tag: &str, actions: El) -> El {
    row()
        .w_full()
        .h(40.0)
        .px(14.0)
        .items_center()
        .justify_between()
        .fill(p.s1)
        .child(
            row()
                .gap(8.0)
                .items_center()
                .child(
                    text(title.to_uppercase())
                        .font(styles::micro())
                        .color(p.ink2),
                )
                .child(theme::tag(p, tag)),
        )
        .child(actions)
}

fn input_pane(s: &State, p: &Palette) -> El {
    let lines = format::line_count(&s.source.text);
    let meta = format!(
        "{}  ·  {} lines",
        format::bytes(s.source.text.len() as u64),
        lines
    );
    let empty = s.source.text.is_empty();
    let hero = empty.then(|| input_hero(s, p));
    col()
        .key("input-pane")
        .w_frac(s.split.clamp(0.2, 0.8))
        .h_full()
        .min_h(0.0)
        .min_w(0.0)
        .fill(p.bg)
        .child(pane_head(
            p,
            "Input",
            "source",
            row()
                .gap(12.0)
                .items_center()
                .child(text(meta).font(styles::mono(10.5)).color(p.ink3))
                .child(
                    theme::icon_button(
                        "share-input",
                        Icon::Upload,
                        "Upload the input to pastefy.app",
                        p,
                    )
                    .on_press(super::engine::share_input),
                ),
        ))
        .child(theme::divider(p, true))
        .child(
            col()
                .grow(1.0)
                .min_h(0.0)
                .w_full()
                .child(
                    col().w_full().h_full().min_h(0.0).scroll_xy().child(
                        rune::text_input(&s.source, styles::code())
                            .key("source")
                            .label("Lua or Luau source")
                            .placeholder(" ", p.ink3)
                            .color(p.ink)
                            .caret(p.red2, p.red.alpha(0.28))
                            .nowrap()
                            .w_full()
                            .min_h(400.0)
                            .padding(18.0)
                            .fill(Color::TRANSPARENT)
                            .on_edit(|s: &mut State| {
                                s.save(false);
                                &mut s.source
                            }),
                    ),
                )
                .children(hero),
        )
}

fn input_hero(s: &State, p: &Palette) -> El {
    let _ = s;
    el().key("input-hero")
        .absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .items_start()
        .justify_start()
        .padding(24.0)
        .pt(30.0)
        .on_press_tx(|_s: &mut State, tx: &mut rune::Tx| tx.focus("source", true))
        .child(
            col()
                .gap(9.0)
                .max_w(370.0)
                .child(theme::glyph_tile(p, Icon::File, 34.0))
                .child(
                    text("Paste or drop a script")
                        .font(TextStyle::new(15.0, 600.0))
                        .color(p.ink),
                )
                .child(
                    text("Lua or Luau. Open a file, load a URL, or paste it here.")
                        .font(styles::small())
                        .color(p.ink3)
                        .wrap(),
                )
                .child(
                    row()
                        .gap(4.0)
                        .pt(6.0)
                        .child(
                            theme::ghost_icon_button("hero-open", Icon::Folder, "Open file", p)
                                .on_press_tx(super::engine::open_file),
                        )
                        .child(
                            theme::ghost_icon_button("hero-url", Icon::Globe, "Load URL", p)
                                .on_press_tx(|s: &mut State, tx: &mut rune::Tx| {
                                    s.dialog = Dialog::Url;
                                    tx.focus_when_shown("url-input", true);
                                }),
                        ),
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
                .w_full()
                .grow(1.0)
                .min_h(0.0)
                .min_w(0.0)
                .scroll(rune::ScrollSpec::default())
                .scroll_edge_fade(24.0)
                .child(active_tab(s, p)),
        )
}

fn tab_strip(s: &State, p: &Palette) -> El {
    let diagnostics = s
        .report
        .as_ref()
        .map(|r| r.diagnostics.items.len())
        .unwrap_or(0);
    let runtime = s.report.as_ref().map(|r| r.dynamic.len()).unwrap_or(0)
        + s.trace
            .as_ref()
            .and_then(|t| t.trace.as_ref())
            .map(|t| t.chunks.len())
            .unwrap_or(0);
    row()
        .w_full()
        .h(38.0)
        .px(16.0)
        .fill(p.s0)
        .child(
            row()
                .grow(1.0)
                .h_full()
                .min_w(0.0)
                .role("tablist")
                .scroll_x()
                .scroll_edge_fade(18.0)
                .children(Tab::all().map(|tab| {
                    let count = match tab {
                        Tab::Diagnostics => Some(diagnostics),
                        Tab::Runtime => Some(runtime),
                        _ => None,
                    };
                    theme::tab(tab.label(), tab.label(), count, s.tab == tab, p)
                })),
        )
        .child(theme::divider(p, false).h(20.0))
        .child(
            row()
                .gap(1.0)
                .px(4.0)
                .items_center()
                .child(
                    theme::icon_button(
                        "share-output",
                        Icon::Upload,
                        "Upload the output to pastefy.app",
                        p,
                    )
                    .on_press(super::engine::share_output),
                )
                .child(
                    theme::icon_button("copy", Icon::Copy, "Copy the output", p).on_press_tx(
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
                    theme::icon_button("json", Icon::Code, "Save the raw JSON report", p)
                        .on_press_tx(super::engine::save_json),
                )
                .child(
                    theme::icon_button("save", Icon::Download, "Save the output", p)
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
    let (state, title) = verdict(s);
    let tone = match state {
        "verified" => p.ok,
        "rejected" | "error" => p.red2,
        "unverified" | "analysis" => p.amber,
        "running" => p.red2,
        _ => p.ink3,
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
    let delta_tone = if output_bytes > input_bytes {
        p.amber
    } else {
        p.ok
    };
    let payload = if report.is_none() {
        "\u{2014}".to_string()
    } else {
        format!(
            "{}  \u{2192}  {}",
            format::bytes(input_bytes),
            format::bytes(output_bytes)
        )
    };
    let percent = s
        .progress
        .as_ref()
        .map(|progress| (progress.fraction.clamp(0.0, 1.0) * 100.0).round() as u64)
        .unwrap_or(0);
    let running_extra = if s.running {
        vec![
            el().h(18.0)
                .px(6.0)
                .center()
                .radius(4.0)
                .border(1.0, p.hair)
                .fill(p.s0)
                .child(
                    text(format!("{percent}%"))
                        .font(styles::mono(9.0))
                        .color(p.ink2),
                ),
            el().key("stop")
                .role("button")
                .label("Stop the run")
                .focusable(true)
                .h(22.0)
                .px(7.0)
                .center()
                .radius(5.0)
                .motion(theme::motion::HOVER)
                .hover(p.s2)
                .press(p.s3)
                .on_press(|s: &mut State| s.stop())
                .child(text("Stop").font(TextStyle::new(10.0, 550.0)).color(p.ink2)),
        ]
    } else {
        Vec::new()
    };
    col().w_full().child(
        row()
            .w_full()
            .h(52.0)
            .px(14.0)
            .items_center()
            .fill(p.s1)
            .child(
                row()
                    .grow(1.0)
                    .min_w(0.0)
                    .gap(9.0)
                    .items_center()
                    .child({
                        let lamp = el().w(8.0).h(8.0).radius(4.0).fill(tone);
                        if s.running {
                            lamp.sequence(rune::Sequence::new(theme::LAMP).repeating())
                        } else {
                            lamp
                        }
                    })
                    .child(
                        col()
                            .gap(1.0)
                            .grow(1.0)
                            .min_w(0.0)
                            .child(text("STATUS").font(styles::micro()).color(p.ink3))
                            .child(text(title).font(styles::title()).color(tone).truncate()),
                    )
                    .children(running_extra),
            )
            .child(theme::divider(p, false).h(24.0))
            .child(
                col()
                    .w(162.0)
                    .min_w(0.0)
                    .gap(4.0)
                    .px(12.0)
                    .child(text("PAYLOAD").font(styles::micro()).color(p.ink3))
                    .child(
                        row()
                            .w_full()
                            .gap(7.0)
                            .items_center()
                            .child(
                                text(payload)
                                    .font(TextStyle::new(11.5, 400.0).mono())
                                    .color(if report.is_none() { p.ink3 } else { p.ink })
                                    .min_w(0.0)
                                    .truncate(),
                            )
                            .children(if delta.is_empty() {
                                Vec::new()
                            } else {
                                vec![text(delta)
                                    .font(TextStyle::new(9.5, 500.0).mono())
                                    .color(delta_tone)]
                            }),
                    ),
            )
            .child(theme::divider(p, false).h(24.0))
            .child(kpi(
                p,
                "Changes",
                report
                    .map(|r| format::num(r.transform.total_changes))
                    .unwrap_or_else(|| "\u{2014}".into()),
                60.0,
            ))
            .child(theme::divider(p, false).h(24.0))
            .child(kpi(
                p,
                "Time",
                report
                    .map(|r| format::ms(r.timings.total_ms))
                    .unwrap_or_else(|| "\u{2014}".into()),
                68.0,
            )),
    )
}

fn kpi(p: &Palette, label: &str, value: String, width: f32) -> El {
    col()
        .gap(4.0)
        .w(width)
        .min_w(0.0)
        .pl(12.0)
        .child(
            text(label.to_uppercase())
                .font(styles::micro())
                .color(p.ink3),
        )
        .child(
            text(value)
                .font(TextStyle::new(14.0, 600.0).mono())
                .color(p.ink)
                .truncate(),
        )
}

fn verdict(s: &State) -> (&'static str, &'static str) {
    if s.running {
        return ("running", "Working...");
    }
    let Some(report) = &s.report else {
        return ("idle", "Ready");
    };
    match report.status.as_str() {
        "verified" => ("verified", "Verified"),
        "rejected" => ("rejected", "Rejected"),
        "error" => ("error", "Error"),
        _ => ("unverified", "Unverified"),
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
        let mut value = format!("{}%", (progress.fraction * 100.0).round() as u64);
        if !progress.detail.is_empty() {
            value.push_str("  ·  ");
            value.push_str(&progress.detail);
        }
        value
    });
    // The engine reports stage names in lower case; the status line is a
    // sentence, so give it a capital.
    let status = {
        let mut chars = s.status.chars();
        match chars.next() {
            Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
            None => String::new(),
        }
    };
    row()
        .w_full()
        .h(26.0)
        .px(14.0)
        .gap(8.0)
        .items_center()
        .fill(p.s0)
        .border_sides([1.0, 0.0, 0.0, 0.0], p.hair)
        .child({
            let lamp = el().w(6.0).h(6.0).radius(3.0).fill(dot);
            if s.running {
                lamp.sequence(rune::Sequence::new(theme::LAMP).repeating())
            } else {
                lamp
            }
        })
        .child(text(status).font(styles::small()).color(p.ink2).truncate())
        .children(progress_text.into_iter().flat_map(|value| {
            vec![el()
                .h(18.0)
                .px(7.0)
                .center()
                .radius(99.0)
                .border(1.0, p.hair)
                .fill(p.s2)
                .child(text(value).font(styles::mono(9.5)).color(p.ink2))]
        }))
        .child(el().grow(1.0))
        .child(el().w(5.0).h(5.0).radius(2.5).fill(p.ok.alpha(0.7)))
        .child(text("LOCAL").font(styles::micro()).color(p.ink3))
        .child(theme::divider(p, false).h(12.0).mx(2.0))
        .child(
            text(format!("v{}", env!("CARGO_PKG_VERSION")))
                .font(styles::mono(9.5))
                .color(p.ink3),
        )
}

fn toast_view(toast: &super::state::Toast, p: &Palette) -> El {
    let tone = if toast.error { p.red2 } else { p.ok };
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
                .max_w(440.0)
                .padding(13.0)
                .px(14.0)
                .gap(11.0)
                .radius(12.0)
                .border_sides([0.0, 0.0, 0.0, 2.0], tone.alpha(0.6))
                .fill(p.s2)
                .border(1.0, p.hair2)
                .shadow(12.0, 40.0, p.shadow)
                .motion(theme::motion::ENTER)
                .transition(
                    rune::Transition::offset(0.0, 14.0)
                        .combined(rune::Transition::opacity())
                        .springs(rune::SpringPair::new(
                            theme::motion::ENTER,
                            theme::motion::HOVER,
                        )),
                )
                .child(
                    el().w(26.0)
                        .h(26.0)
                        .center()
                        .radius(13.0)
                        .fill(tone.alpha(0.1))
                        .border(1.0, tone.alpha(0.25))
                        .child(theme::icon(
                            if toast.error { Icon::Close } else { Icon::Info },
                            13.0,
                            tone,
                        )),
                )
                .child(
                    text(toast.message.clone())
                        .grow(1.0)
                        .wrap()
                        .font(styles::small())
                        .color(p.ink),
                ),
        )
}

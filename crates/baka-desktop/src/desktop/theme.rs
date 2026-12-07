//! The BAKA look in Rune: palette, type styles and the small widget kit every
//! view shares.
//!
//! The colours are the workspace's own tokens (crimson accent, near-black
//! surfaces, hairlines instead of cards), so the native window reads like the
//! web workspace without embedding it.

use rune::tok::TextStyle;
use rune::{col, el, row, text, text_input, Color, El, TextEdit};

use super::format;
use crate::desktop::state::State;

fn hex(value: &str) -> Color {
    rune::color::hex(value).unwrap_or(Color::WHITE)
}

/// One appearance's colours.
#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    pub s1: Color,
    pub s2: Color,
    pub s3: Color,
    pub hair: Color,
    pub hair2: Color,
    pub ink: Color,
    pub ink2: Color,
    pub ink3: Color,
    pub red: Color,
    pub red2: Color,
    pub ok: Color,
    pub amber: Color,
    pub orange: Color,
    pub hover: Color,
    pub press: Color,
    pub shadow: Color,
}

impl Palette {
    pub fn dark() -> Self {
        Palette {
            bg: hex("#09090b"),
            s1: hex("#0e0e11"),
            s2: hex("#141417"),
            s3: hex("#1b1b20"),
            hair: hex("#ffffff").alpha(0.07),
            hair2: hex("#ffffff").alpha(0.14),
            ink: hex("#ececef"),
            ink2: hex("#9a9aa4"),
            ink3: hex("#62626c"),
            red: hex("#e5334b"),
            red2: hex("#ff6176"),
            ok: hex("#34d399"),
            amber: hex("#f5b942"),
            orange: hex("#ec6a10"),
            hover: hex("#ffffff").alpha(0.06),
            press: hex("#ffffff").alpha(0.1),
            shadow: hex("#000000").alpha(0.55),
        }
    }

    /// A severity colour: error/high is crimson, warning/medium amber, the
    /// rest neutral.
    pub fn severity(&self, name: &str) -> Color {
        match name {
            "error" | "high" | "critical" => self.red2,
            "warning" | "medium" | "low" => self.amber,
            "verified" | "match" | "supported" => self.ok,
            _ => self.ink2,
        }
    }
}

/// Type styles used across the app.
pub mod styles {
    use rune::tok::{type_, TextStyle};

    pub fn body() -> TextStyle {
        type_::BODY
    }
    pub fn small() -> TextStyle {
        TextStyle::new(11.5, 400.0)
    }
    pub fn label() -> TextStyle {
        TextStyle::new(10.0, 600.0).tracking(0.08)
    }
    pub fn section() -> TextStyle {
        TextStyle::new(10.5, 600.0).tracking(0.1)
    }
    pub fn title() -> TextStyle {
        TextStyle::new(16.0, 600.0)
    }
    pub fn heading() -> TextStyle {
        TextStyle::new(18.0, 600.0)
    }
    pub fn button() -> TextStyle {
        TextStyle::new(12.5, 500.0)
    }
    pub fn mono(size: f32) -> TextStyle {
        TextStyle::new(size, 400.0).mono()
    }
    pub fn mono_small() -> TextStyle {
        TextStyle::new(11.5, 400.0).mono()
    }
    pub fn code() -> TextStyle {
        TextStyle::new(12.5, 400.0).mono().lh(20.0)
    }
    pub fn metric() -> TextStyle {
        TextStyle::new(20.0, 600.0).mono()
    }

    /// The Baka Sans wordmark, tracked as the workspace tracks it.
    pub fn brand(size: f32) -> TextStyle {
        TextStyle::new(size, 400.0)
            .family(rune::Family::Named("Baka Sans"))
            .tracking(size * 0.18)
    }
}

/// A text button.
pub fn button(key: &str, label: &str, primary: bool, p: &Palette) -> El {
    let base = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(32.0)
        .px(12.0)
        .center()
        .radius(8.0)
        .fill(if primary { p.red } else { p.s2 })
        .border(1.0, if primary { p.red2.alpha(0.6) } else { p.hair2 })
        .hover(if primary { p.red2 } else { p.s3 })
        .press(if primary { p.red } else { p.s2 });
    base.child(
        text(label)
            .font(styles::button())
            .color(if primary { Color::WHITE } else { p.ink })
            .a11y_hidden(),
    )
}

/// A borderless button for secondary actions.
pub fn ghost_button(key: &str, label: &str, p: &Palette) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(28.0)
        .px(9.0)
        .center()
        .radius(7.0)
        .hover(p.hover)
        .press(p.press)
        .child(
            text(label)
                .font(styles::button())
                .color(p.ink2)
                .a11y_hidden(),
        )
}

/// A small square-ish icon button, drawn with a text glyph.
pub fn icon_button(key: &str, glyph: &str, label: &str, p: &Palette) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(26.0)
        .px(8.0)
        .center()
        .radius(7.0)
        .hover(p.hover)
        .press(p.press)
        .child(
            text(glyph)
                .font(styles::mono(13.0))
                .color(p.ink2)
                .a11y_hidden(),
        )
}

/// One tab of the output tab strip: a label with the crimson underline.
pub fn tab(key: &str, label: &str, active: bool, p: &Palette) -> El {
    let tab_name = label.to_string();
    col()
        .key(key)
        .role("tab")
        .label(label)
        .focusable(true)
        .h_full()
        .px(13.0)
        .justify_end()
        .hover(p.hover)
        .on_press(move |s: &mut State| s.show_tab(crate::desktop::state::Tab::from_name(&tab_name)))
        .child(
            row().grow(1.0).min_h(0.0).items_center().child(
                text(label)
                    .font(styles::button())
                    .color(if active { Color::WHITE } else { p.ink3 })
                    .a11y_hidden(),
            ),
        )
        .child(el().w_full().h(2.0).radius(2.0).fill(if active {
            p.red
        } else {
            Color::TRANSPARENT
        }))
}

/// The on/off knob used by settings rows.
pub fn switch(on: bool, p: &Palette) -> El {
    el().w(30.0)
        .h(18.0)
        .radius(9.0)
        .fill(if on { p.red } else { p.s3 })
        .border(1.0, if on { p.red2 } else { p.hair2 })
        .child(
            el().w(12.0)
                .h(12.0)
                .radius(6.0)
                .fill(if on { Color::WHITE } else { p.ink3 })
                .absolute(if on { 15.0 } else { 3.0 }, 2.0),
        )
}

/// A full-width settings row that flips one boolean.
pub fn toggle_row(
    key: &str,
    label: &str,
    help: &str,
    on: bool,
    p: &Palette,
    flip: fn(&mut State),
) -> El {
    row()
        .key(key)
        .w_full()
        .padding(8.0)
        .gap(14.0)
        .items_center()
        .justify_between()
        .radius(8.0)
        .hover(p.hover)
        .on_press(move |s: &mut State| {
            flip(s);
            s.save(true);
        })
        .child(
            col()
                .gap(1.0)
                .grow(1.0)
                .min_w(0.0)
                .child(text(label).font(styles::small()).color(p.ink))
                .child(text(help).font(styles::small()).color(p.ink3).wrap()),
        )
        .child(switch(on, p))
}

/// A labelled segmented control: one value out of a small list.
pub fn segmented<V: Copy + PartialEq + 'static>(
    key: &str,
    values: Vec<(&'static str, V)>,
    current: V,
    p: &Palette,
    set: fn(&mut State, V),
) -> El {
    row()
        .key(key)
        .flex_wrap()
        .gap(2.0)
        .padding(2.0)
        .radius(9.0)
        .fill(p.s2)
        .border(1.0, p.hair2)
        .children(values.into_iter().map(move |(label, value)| {
            let on = value == current;
            el().key(format!("{key}-{label}"))
                .role("button")
                .label(label)
                .h(26.0)
                .px(10.0)
                .center()
                .radius(7.0)
                .fill(if on { p.s3 } else { Color::TRANSPARENT })
                .hover(p.hover)
                .on_press(move |s: &mut State| {
                    set(s, value);
                    s.save(true);
                })
                .child(
                    text(label)
                        .font(styles::small())
                        .color(if on { p.ink } else { p.ink2 })
                        .a11y_hidden(),
                )
        }))
}

/// A labelled text field.
pub fn field(
    key: &str,
    edit: &TextEdit,
    placeholder: &str,
    style: TextStyle,
    single_line: bool,
    p: &Palette,
    get: impl for<'a> Fn(&'a mut State) -> &'a mut TextEdit + 'static,
) -> El {
    let mut input = text_input(edit, style)
        .key(key)
        .placeholder(placeholder, p.ink3)
        .color(p.ink)
        .caret(p.red2, p.red.alpha(0.3))
        .h(32.0)
        .px(9.0)
        .radius(7.0)
        .fill(p.s2)
        .border(1.0, p.hair2)
        .on_edit(get);
    if single_line {
        input = input.single_line();
    }
    input
}

/// A form field: a small caption above its control.
pub fn labelled(p: &Palette, caption: &str, control: El) -> El {
    col()
        .gap(6.0)
        .child(text(caption).font(styles::small()).color(p.ink2))
        .child(control)
}

/// A section heading with its children.
pub fn section(p: &Palette, title: &str, children: Vec<El>) -> El {
    col()
        .w_full()
        .gap(10.0)
        .child(
            text(title.to_uppercase())
                .font(styles::section())
                .color(p.ink2),
        )
        .children(children)
}

/// A bordered box listing key/value pairs.
pub fn kv(p: &Palette, pairs: Vec<(&str, String)>) -> El {
    col()
        .w_full()
        .padding(14.0)
        .gap(6.0)
        .radius(10.0)
        .border(1.0, p.hair)
        .fill(p.s1)
        .children(pairs.into_iter().map(move |(k, v)| {
            row()
                .w_full()
                .gap(14.0)
                .child(text(k).w(140.0).font(styles::small()).color(p.ink3))
                .child(
                    text(v)
                        .grow(1.0)
                        .wrap_anywhere()
                        .font(styles::mono_small())
                        .color(p.ink),
                )
        }))
}

/// A wrapped row of monospace chips.
pub fn chips(p: &Palette, values: Vec<String>) -> El {
    row()
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .children(values.into_iter().map(move |value| {
            el().radius(6.0)
                .padding(3.0)
                .px(9.0)
                .border(1.0, p.hair)
                .fill(p.s2)
                .child(text(value).font(styles::mono(11.0)).color(p.ink2))
        }))
}

/// A status pill, e.g. the verification verdict.
pub fn pill(p: &Palette, label: &str, tone: &str) -> El {
    let color = p.severity(tone);
    row()
        .h(24.0)
        .px(12.0)
        .gap(8.0)
        .center_y()
        .radius(99.0)
        .border(1.0, color.alpha(0.35))
        .fill(color.alpha(0.09))
        .child(el().w(7.0).h(7.0).radius(4.0).fill(color))
        .child(
            text(label.to_uppercase())
                .font(styles::mono(11.0))
                .color(color),
        )
}

/// A severity badge for diagnostics and findings.
pub fn severity_badge(p: &Palette, severity: &str) -> El {
    let color = p.severity(severity);
    el().h(18.0)
        .px(6.0)
        .center()
        .radius(5.0)
        .fill(color.alpha(0.13))
        .child(
            text(severity.to_uppercase())
                .font(styles::mono(9.5))
                .color(color),
        )
}

/// A table with a sticky-looking header row and zebra-free rows.
pub fn table(p: &Palette, headers: &[(&str, Option<f32>, bool)], rows: Vec<Vec<String>>) -> El {
    let header = row()
        .w_full()
        .h(30.0)
        .items_center()
        .fill(p.s2)
        .border(1.0, p.hair)
        .px(10.0)
        .gap(10.0)
        .children(headers.iter().map(|(title, width, numeric)| {
            let mut cell = row().items_center();
            cell = match width {
                Some(w) => cell.w(*w),
                None => cell.grow(1.0).min_w(0.0),
            };
            if *numeric {
                cell = cell.justify_end();
            }
            cell.child(text(*title).font(styles::label()).color(p.ink3))
        }));
    col()
        .w_full()
        .radius(10.0)
        .border(1.0, p.hair)
        .fill(p.s1)
        .child(header)
        .children(rows.into_iter().enumerate().map(move |(_index, cells)| {
            row()
                .w_full()
                .min_h(26.0)
                .items_center()
                .px(10.0)
                .py(3.0)
                .gap(10.0)
                .fill(Color::TRANSPARENT)
                .hover(p.hover)
                .children(cells.into_iter().zip(headers.iter()).map(
                    |(value, (_, width, numeric))| {
                        let mut cell = row().items_center();
                        cell = match width {
                            Some(w) => cell.w(*w),
                            None => cell.grow(1.0).min_w(0.0),
                        };
                        if *numeric {
                            cell = cell.justify_end();
                        }
                        cell.child(
                            text(value)
                                .font(styles::mono_small())
                                .color(p.ink2)
                                .truncate(),
                        )
                    },
                ))
        }))
}

/// A read-only, syntax-highlighted code field.
pub fn code_view(edit: &TextEdit, p: &Palette) -> El {
    let spans = crate::desktop::highlight::spans(&edit.text);
    text_input(edit, styles::code())
        .read_only(true)
        .nowrap()
        .w_full()
        .padding(14.0)
        .color(p.ink)
        .spans(spans)
}

/// A monospace paragraph with a subtle background.
pub fn code_block(p: &Palette, value: &str) -> El {
    text(value.to_string())
        .w_full()
        .wrap_anywhere()
        .font(styles::mono_small())
        .color(p.ink2)
        .padding(12.0)
        .radius(9.0)
        .fill(p.bg.alpha(0.4))
        .border(1.0, p.hair)
}

/// An empty-tab hint.
pub fn empty(p: &Palette, title: &str, hint: &str) -> El {
    col()
        .w_full()
        .h_full()
        .center()
        .gap(5.0)
        .padding(40.0)
        .child(text(title).font(styles::body()).color(p.ink2))
        .child(text(hint).font(styles::small()).color(p.ink3))
}

/// A bulleted note list.
pub fn note_list(p: &Palette, notes: Vec<String>) -> El {
    col()
        .w_full()
        .gap(4.0)
        .children(notes.into_iter().map(move |note| {
            row()
                .w_full()
                .gap(8.0)
                .items_start()
                .child(text("•").font(styles::small()).color(p.ink3))
                .child(
                    text(note)
                        .grow(1.0)
                        .wrap()
                        .font(styles::small())
                        .color(p.ink2),
                )
        }))
}

/// A vertical hairline.
pub fn divider(p: &Palette, horizontal: bool) -> El {
    if horizontal {
        el().w_full().h(1.0).fill(p.hair)
    } else {
        el().w(1.0).h_full().fill(p.hair)
    }
}

/// The bundled Baka Sans Regular and the colour logo extracted from its COLR
/// glyph. Both are the workspace's own assets; nothing is downloaded.
pub const BRAND_FONT: &[u8] = include_bytes!("../../../baka-ui/assets/baka-sans.ttf");
pub const BRAND_LOGO: &[u8] = include_bytes!("../../../baka-ui/assets/logo.svg");

/// Register the brand face without replacing the built-in Inter.
pub fn install_brand(tx: &mut rune::Tx) {
    let _ = tx.add_font(BRAND_FONT);
}

/// Rasterize the colour logo once; the Pixels keep their decoded image.
pub fn brand_logo() -> Option<rune::Pixels> {
    let cache = rune::ImageCache::new(std::sync::Arc::new(|| {}));
    let image = cache.load(BRAND_LOGO);
    let _ = image.wait();
    Some(image.pixels().clone())
}

// ------------------------------------------------------------ step budget

/// The engine's own floor and cap for the sandbox step budget.
pub const STEP_MIN: u64 = 1_000;
pub const STEP_MAX: u64 = 500_000_000;
const STEP_POS_MAX: f32 = 1_000.0;

/// A slider position (0..1000) as a step budget: equal travel multiplies the
/// budget by a constant, so the low end stays precise and the top is the cap.
pub fn steps_from_pos(pos: f32) -> u64 {
    let pos = if pos.is_finite() {
        pos.clamp(0.0, STEP_POS_MAX)
    } else {
        0.0
    };
    if pos >= STEP_POS_MAX {
        return STEP_MAX;
    }
    let raw = STEP_MIN as f64
        * (STEP_MAX as f64 / STEP_MIN as f64).powf(pos as f64 / STEP_POS_MAX as f64);
    let unit = if raw >= 1e8 {
        1e6
    } else if raw >= 1e6 {
        1e5
    } else if raw >= 1e4 {
        1e3
    } else {
        100.0
    };
    ((raw / unit).round() * unit).clamp(STEP_MIN as f64, STEP_MAX as f64) as u64
}

/// The slider position of a persisted or typed step budget.
pub fn pos_from_steps(steps: u64) -> f32 {
    let n = steps.clamp(STEP_MIN, STEP_MAX);
    if n >= STEP_MAX {
        return STEP_POS_MAX;
    }
    let pos = (n as f64 / STEP_MIN as f64).ln() / (STEP_MAX as f64 / STEP_MIN as f64).ln()
        * STEP_POS_MAX as f64;
    pos.clamp(0.0, STEP_POS_MAX as f64).round() as f32
}

/// `5M`, `12K`, or `∞` at the engine cap.
pub fn format_steps(steps: u64) -> String {
    if steps >= STEP_MAX {
        return "∞".into();
    }
    if steps >= 1_000_000 {
        let value = steps as f64 / 1_000_000.0;
        let text = if steps >= 10_000_000 {
            format!("{value:.0}")
        } else {
            format!("{value:.1}")
        };
        return format!("{text}M").replace(".0M", "M");
    }
    if steps >= 1_000 {
        let value = steps as f64 / 1_000.0;
        let text = if steps >= 10_000 {
            format!("{value:.0}")
        } else {
            format!("{value:.1}")
        };
        return format!("{text}K").replace(".0K", "K");
    }
    steps.to_string()
}

/// The budget as the settings field: a label, the value chip, the rail and the
/// explanation. A logarithmic range with a rail that fills to the thumb, a
/// thumb whose glow grows with the budget, and orange at the engine cap.
pub fn step_field(p: &Palette, steps: u64, set: fn(&mut State, u64)) -> El {
    let capped = steps >= STEP_MAX;
    col()
        .w_full()
        .gap(9.0)
        .padding(6.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .justify_between()
                .child(text("Sandbox step budget").font(styles::small()).color(p.ink))
                .child(
                    el()
                        .key("opt-steps-value")
                        .label(format!(
                            "{} interpreted steps per sandbox run",
                            format::num(steps)
                        ))
                        .h(21.0)
                        .min_w(46.0)
                        .px(8.0)
                        .center()
                        .radius(6.0)
                        .fill(Color::BLACK.alpha(0.28))
                        .border(1.0, if capped { p.orange.alpha(0.55) } else { p.hair })
                        .child(
                            text(format_steps(steps))
                                .font(TextStyle::new(11.0, 600.0).mono())
                                .color(if capped { hex("#ffb066") } else { p.ink }),
                        ),
                ),
        )
        .child(step_slider("opt-steps", steps, p, set))
        .child(
            text("Raises the per-run interpreter budget for every sandbox probe and verification profile. The top is the engine cap, shown as unbounded; a longer budget lets an expensive decoder finish instead of timing out.")
                .font(styles::small())
                .color(p.ink3)
                .wrap(),
        )
}

/// The logarithmic range itself.
pub fn step_slider(key: &str, steps: u64, p: &Palette, set: fn(&mut State, u64)) -> El {
    const KNOB: f32 = 18.0;
    let fraction = pos_from_steps(steps) / STEP_POS_MAX;
    let capped = steps >= STEP_MAX;
    let accent = if capped { p.orange } else { p.red };
    let heat = fraction;
    let rail = hex("#24242b");
    let knob = el()
        .w(KNOB)
        .h(KNOB)
        .radius(KNOB / 2.0)
        .fill(Color::WHITE)
        .border(0.5, Color::BLACK.alpha(0.3))
        .shadow(0.0, 8.0, p.red.alpha(0.16))
        .shadow(0.0, 6.0 + heat * 22.0, p.orange.alpha(0.15 + heat * 0.55))
        .offset(9.0, 0.0)
        .a11y_hidden();
    el().key(key)
        .role("slider")
        .label("Sandbox step budget")
        .focusable(true)
        .w_full()
        .h(24.0)
        .on_drag(
            move |s: &mut State, d: &mut rune::Drag, tx: &mut rune::Tx| {
                let travel = (d.w - KNOB).max(1.0);
                let to_pos = |x: f32| ((x - KNOB / 2.0) / travel).clamp(0.0, 1.0);
                match d.phase {
                    rune::Phase::Down => {
                        let current = pos_from_steps(s.options.max_steps) / STEP_POS_MAX;
                        d.data = current;
                        let knob_x = KNOB / 2.0 + current * travel;
                        if (d.x - knob_x).abs() > KNOB / 2.0 + 3.0 {
                            set(s, steps_from_pos(to_pos(d.x)));
                            s.save(true);
                            tx.instant();
                        }
                    }
                    rune::Phase::Move => {
                        let start = KNOB / 2.0 + d.data * travel;
                        let grab = if (d.start_x - start).abs() <= KNOB / 2.0 + 3.0 {
                            d.start_x - start
                        } else {
                            0.0
                        };
                        set(s, steps_from_pos(to_pos(d.x - grab)));
                        s.save(false);
                        tx.instant();
                    }
                    rune::Phase::Up => {
                        if d.cancelled() {
                            set(s, steps_from_pos(d.data * STEP_POS_MAX));
                            s.save(true);
                        }
                    }
                }
            },
        )
        .on_key(
            move |s: &mut State, key: &rune::KeyEvent, tx: &mut rune::Tx| {
                let pos = pos_from_steps(s.options.max_steps);
                let next = match key.key {
                    rune::Key::Left => pos - 10.0,
                    rune::Key::Right => pos + 10.0,
                    rune::Key::Home => 0.0,
                    rune::Key::End => STEP_POS_MAX,
                    _ => return false,
                };
                set(s, steps_from_pos(next));
                s.save(true);
                tx.instant();
                true
            },
        )
        .child(
            el().absolute(0.0, 8.0)
                .w_full()
                .h(8.0)
                .radius(4.0)
                .fill(rail),
        )
        .child(
            el().absolute(0.0, 8.0)
                .w_frac(fraction)
                .h(8.0)
                .radius(4.0)
                .fill(accent),
        )
        .child(
            row()
                .w_full()
                .h(24.0)
                .items_center()
                .child(el().w(9.0))
                .child(
                    row()
                        .grow(1.0)
                        .h(24.0)
                        .items_center()
                        .child(
                            row()
                                .w_frac(fraction)
                                .h(24.0)
                                .items_center()
                                .justify_end()
                                .child(knob),
                        )
                        .child(row().grow(1.0)),
                ),
        )
}

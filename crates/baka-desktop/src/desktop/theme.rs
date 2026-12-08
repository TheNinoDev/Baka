//! The BAKA look in Rune: palette, type styles and the small widget kit every
//! view shares.
//!
//! One accent (crimson) marks action and proof. Surfaces rise in a short ladder
//! from near-black to graphite, separated by hairlines and a lit top edge. The
//! type scale is deliberate: micro labels in tracked caps, 13 px UI text,
//! monospace for every number the engine produced.

use rune::tok::TextStyle;
use rune::{col, el, row, text, text_input, Align, Color, El, LineCap, Shape, Span, TextEdit};

use super::format;
use crate::desktop::state::State;

fn hex(value: &str) -> Color {
    rune::color::hex(value).unwrap_or(Color::WHITE)
}

/// One appearance's colours.
#[derive(Clone, Copy)]
pub struct Palette {
    pub bg: Color,
    /// The darkest rail: window chrome and recessed wells.
    pub s0: Color,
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
            bg: hex("#06070a"),
            s0: hex("#090a0d"),
            s1: hex("#0d0f13"),
            s2: hex("#12151a"),
            s3: hex("#191d24"),
            hair: hex("#ffffff").alpha(0.055),
            hair2: hex("#ffffff").alpha(0.105),
            ink: hex("#f1f3f7"),
            ink2: hex("#9aa1ad"),
            ink3: hex("#616875"),
            red: hex("#e5334b"),
            red2: hex("#ff5f73"),
            ok: hex("#37db9b"),
            amber: hex("#f2b64b"),
            orange: hex("#f0781f"),
            hover: hex("#ffffff").alpha(0.05),
            press: hex("#ffffff").alpha(0.09),
            shadow: hex("#000000").alpha(0.55),
        }
    }

    /// A severity colour: error/high is crimson, warning/medium amber, the
    /// rest neutral.
    pub fn severity(&self, name: &str) -> Color {
        match name {
            "verified" | "match" | "supported" | "ok" => self.ok,
            "error" | "high" | "critical" | "failed" | "mismatch" | "nondeterministic" => self.red2,
            "warning" | "medium" | "low" | "partial" | "detected" | "inconclusive"
            | "unverified" => self.amber,
            "planned" => hex("#8ab4ff"),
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
    /// The workhorse UI size.
    pub fn ui() -> TextStyle {
        TextStyle::new(12.5, 450.0)
    }
    pub fn small() -> TextStyle {
        TextStyle::new(11.0, 400.0).lh(16.0)
    }
    /// Tracked uppercase labels for pane heads, sections and KPI captions.
    pub fn micro() -> TextStyle {
        TextStyle::new(9.0, 650.0).tracking(0.13)
    }
    pub fn label() -> TextStyle {
        TextStyle::new(9.5, 650.0).tracking(0.12)
    }
    pub fn section() -> TextStyle {
        TextStyle::new(9.0, 700.0).tracking(0.16)
    }
    pub fn title() -> TextStyle {
        TextStyle::new(14.5, 600.0)
    }
    pub fn heading() -> TextStyle {
        TextStyle::new(18.0, 600.0)
    }
    pub fn button() -> TextStyle {
        TextStyle::new(12.0, 550.0)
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
        TextStyle::new(16.5, 600.0).mono()
    }

    /// The Baka Sans wordmark, tracked as the workspace tracks it.
    pub fn brand(size: f32) -> TextStyle {
        TextStyle::new(size, 400.0)
            .family(rune::Family::Named("Baka Sans"))
            .tracking(size * 0.18)
    }
}

/// The workspace's motion language: one settle spring for every surface,
/// a quicker one for pointer feedback, and an entry spring with the faintest
/// overshoot for panels that arrive.
pub mod motion {
    use rune::Spring;

    /// Pointer feedback: hover, press and focus fills.
    pub const HOVER: Spring = Spring::new(0.16, 0.0);
    /// The default state change: tabs, toggles, badges, dividers.
    pub const SETTLE: Spring = Spring::new(0.28, 0.0);
    /// A panel arriving or leaving.
    pub const ENTER: Spring = Spring::new(0.34, 0.06);
}

/// The status lamp's pulse while the engine runs: on, dim, on.
pub const LAMP: &[rune::Beat] = &[
    rune::Beat::new(0.0).opacity(1.0),
    rune::Beat::new(0.7)
        .opacity(0.32)
        .easing(rune::Easing::EASE_IN_OUT),
    rune::Beat::new(1.4)
        .opacity(1.0)
        .easing(rune::Easing::EASE_IN_OUT),
];

/// The light that travels the progress rail while a run is in flight.
pub const SWEEP: &[rune::Beat] = &[
    rune::Beat::new(0.0).opacity(0.0).translate(-260.0, 0.0),
    rune::Beat::new(0.12).opacity(1.0),
    rune::Beat::new(1.45)
        .opacity(1.0)
        .translate(1500.0, 0.0)
        .easing(rune::Easing::LINEAR),
    rune::Beat::new(1.55).opacity(0.0),
];

/// The quiet breathing of a placeholder surface while a pass runs.
pub const SKELETON: &[rune::Beat] = &[
    rune::Beat::new(0.0).opacity(0.4),
    rune::Beat::new(0.9)
        .opacity(0.75)
        .easing(rune::Easing::EASE_IN_OUT),
    rune::Beat::new(1.8)
        .opacity(0.4)
        .easing(rune::Easing::EASE_IN_OUT),
];

// ---------------------------------------------------------------- iconography

/// The 24-unit line icons the workspace uses. They are drawn as vectors, so
/// they stay crisp at any scale and never depend on an emoji font.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Icon {
    File,
    Folder,
    Globe,
    Flag,
    Bolt,
    Sliders,
    Upload,
    Download,
    Copy,
    Min,
    Max,
    Restore,
    Close,
    Code,
    Info,
    Shield,
    Graph,
    Play,
}

fn ring(shape: Shape, cx: f32, cy: f32, rx: f32, ry: f32, width: f32, color: Color) -> Shape {
    let mut points = Vec::with_capacity(41);
    for index in 0..=40 {
        let angle = index as f32 / 40.0 * std::f32::consts::TAU;
        points.push([cx + rx * angle.cos(), cy + ry * angle.sin()]);
    }
    shape.stroke(points, width, color)
}

impl Icon {
    fn shape(self, color: Color) -> Shape {
        let base = Shape::new().view_box(24.0, 24.0);
        let w = 1.6;
        match self {
            Icon::File => base
                .stroke(
                    vec![
                        [14.0, 3.0],
                        [7.0, 3.0],
                        [5.0, 5.0],
                        [5.0, 19.0],
                        [7.0, 21.0],
                        [17.0, 21.0],
                        [19.0, 19.0],
                        [19.0, 8.0],
                        [14.0, 3.0],
                    ],
                    w,
                    color,
                )
                .stroke(vec![[14.0, 3.0], [14.0, 8.0], [19.0, 8.0]], w, color),
            Icon::Folder => base.stroke(
                vec![
                    [3.0, 7.0],
                    [3.0, 5.0],
                    [9.0, 5.0],
                    [11.0, 7.0],
                    [21.0, 7.0],
                    [21.0, 19.0],
                    [3.0, 19.0],
                    [3.0, 7.0],
                ],
                w,
                color,
            ),
            Icon::Globe => ring(base, 12.0, 12.0, 8.5, 8.5, w, color)
                .stroke(vec![[3.5, 12.0], [20.5, 12.0]], w, color)
                .stroke(
                    vec![
                        [12.0, 3.5],
                        [9.6, 5.8],
                        [8.6, 8.8],
                        [8.8, 12.0],
                        [9.9, 15.4],
                        [12.0, 17.6],
                        [14.1, 15.4],
                        [15.2, 12.0],
                        [15.4, 8.8],
                        [14.4, 5.8],
                        [12.0, 3.5],
                    ],
                    w,
                    color,
                ),
            Icon::Flag => base.stroke(vec![[5.0, 21.0], [5.0, 4.0]], w, color).stroke(
                vec![
                    [5.0, 4.0],
                    [16.0, 4.0],
                    [14.0, 7.0],
                    [16.0, 10.0],
                    [5.0, 10.0],
                ],
                w,
                color,
            ),
            Icon::Bolt => base.fill(
                vec![
                    [13.0, 2.0],
                    [4.0, 14.0],
                    [11.0, 14.0],
                    [10.0, 22.0],
                    [19.0, 10.0],
                    [12.0, 10.0],
                ],
                color,
            ),
            Icon::Sliders => base
                .stroke(vec![[3.0, 7.0], [21.0, 7.0]], w, color)
                .stroke(vec![[3.0, 12.0], [21.0, 12.0]], w, color)
                .stroke(vec![[3.0, 17.0], [21.0, 17.0]], w, color)
                .rounded_rect([7.0, 5.0, 4.0, 4.0], 2.0, color)
                .rounded_rect([14.0, 10.0, 4.0, 4.0], 2.0, color)
                .rounded_rect([9.0, 15.0, 4.0, 4.0], 2.0, color),
            Icon::Upload => base
                .stroke(vec![[12.0, 16.0], [12.0, 4.0]], w, color)
                .stroke(vec![[7.0, 9.0], [12.0, 4.0], [17.0, 9.0]], w, color)
                .stroke(
                    vec![[4.0, 16.0], [4.0, 19.0], [20.0, 19.0], [20.0, 16.0]],
                    w,
                    color,
                ),
            Icon::Download => base
                .stroke(vec![[12.0, 3.0], [12.0, 15.0]], w, color)
                .stroke(vec![[7.0, 10.0], [12.0, 15.0], [17.0, 10.0]], w, color)
                .stroke(
                    vec![[4.0, 17.0], [4.0, 20.0], [20.0, 20.0], [20.0, 17.0]],
                    w,
                    color,
                ),
            Icon::Copy => base
                .stroke(
                    vec![
                        [9.0, 9.0],
                        [20.0, 9.0],
                        [20.0, 20.0],
                        [9.0, 20.0],
                        [9.0, 9.0],
                    ],
                    w,
                    color,
                )
                .stroke(vec![[5.0, 15.0], [5.0, 4.0], [16.0, 4.0]], w, color),
            Icon::Min => base.stroke(vec![[5.0, 12.0], [19.0, 12.0]], 1.4, color),
            Icon::Max => base.stroke(
                vec![
                    [6.0, 6.0],
                    [18.0, 6.0],
                    [18.0, 18.0],
                    [6.0, 18.0],
                    [6.0, 6.0],
                ],
                1.4,
                color,
            ),
            Icon::Restore => base
                .stroke(
                    vec![
                        [8.0, 18.0],
                        [18.0, 18.0],
                        [18.0, 8.0],
                        [8.0, 8.0],
                        [8.0, 18.0],
                    ],
                    1.4,
                    color,
                )
                .stroke(vec![[6.0, 16.0], [6.0, 6.0], [16.0, 6.0]], 1.4, color),
            Icon::Close => base
                .stroke(vec![[6.0, 6.0], [18.0, 18.0]], 1.5, color)
                .stroke(vec![[18.0, 6.0], [6.0, 18.0]], 1.5, color),
            Icon::Code => base
                .stroke(vec![[9.0, 7.0], [4.0, 12.0], [9.0, 17.0]], w, color)
                .stroke(vec![[15.0, 7.0], [20.0, 12.0], [15.0, 17.0]], w, color)
                .stroke(vec![[13.5, 5.0], [10.5, 19.0]], w, color),
            Icon::Info => ring(base, 12.0, 12.0, 9.0, 9.0, w, color)
                .stroke(vec![[12.0, 11.0], [12.0, 16.0]], w, color)
                .rounded_rect([11.4, 7.2, 1.2, 1.2], 0.6, color),
            Icon::Shield => base
                .stroke_with(
                    vec![
                        [12.0, 2.5],
                        [20.0, 5.5],
                        [20.0, 11.0],
                        [12.0, 21.5],
                        [4.0, 11.0],
                        [4.0, 5.5],
                        [12.0, 2.5],
                    ],
                    true,
                    w,
                    LineCap::Round,
                    color,
                )
                .stroke(vec![[8.5, 11.5], [11.2, 14.2], [15.8, 9.0]], w, color),
            Icon::Graph => base
                .rounded_rect([4.0, 12.0, 4.0, 8.0], 1.0, color)
                .rounded_rect([10.0, 7.0, 4.0, 13.0], 1.0, color)
                .rounded_rect([16.0, 3.0, 4.0, 17.0], 1.0, color),
            Icon::Play => base.fill(vec![[7.0, 4.5], [19.0, 12.0], [7.0, 19.5]], color),
        }
    }
}

/// A vector icon at a fixed size.
pub fn icon(kind: Icon, size: f32, color: Color) -> El {
    el().w(size).h(size).shape(kind.shape(color)).a11y_hidden()
}

/// A small square that holds one glyph: the empty-state mark and dialog icons.
pub fn glyph_tile(p: &Palette, kind: Icon, size: f32) -> El {
    el().w(size)
        .h(size)
        .center()
        .radius(size * 0.26)
        .fill(p.s2)
        .border(1.0, p.hair)
        .child(icon(kind, size * 0.5, p.ink2))
}

// ---------------------------------------------------------------- widgets

fn button_base(key: &str, label: &str, primary: bool, p: &Palette) -> El {
    let base = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(32.0)
        .px(12.0)
        .gap(6.0)
        .center()
        .radius(7.0)
        .focus_ring(2.0, 2.0, p.red.alpha(0.45))
        .motion(motion::HOVER)
        .hover(if primary {
            Color::WHITE.alpha(0.1)
        } else {
            p.hover
        })
        .press(if primary {
            Color::WHITE.alpha(0.04)
        } else {
            p.press
        });
    if primary {
        base.fill(p.red)
            .gradient(p.red2, p.red)
            .border(1.0, Color::WHITE.alpha(0.16))
            .shadow(1.0, 6.0, Color::BLACK.alpha(0.32))
    } else {
        base.fill(p.s2)
            .border(1.0, p.hair2)
            .shadow(1.0, 5.0, Color::BLACK.alpha(0.22))
    }
}

/// A text button.
pub fn button(key: &str, label: &str, primary: bool, p: &Palette) -> El {
    button_base(key, label, primary, p).child(
        text(label)
            .font(styles::button())
            .color(if primary { Color::WHITE } else { p.ink })
            .a11y_hidden(),
    )
}

/// A button with a leading icon and a label.
pub fn button_icon(key: &str, kind: Icon, label: &str, primary: bool, p: &Palette) -> El {
    button_base(key, label, primary, p)
        .child(icon(
            kind,
            14.0,
            if primary {
                Color::WHITE.alpha(0.92)
            } else {
                p.ink2
            },
        ))
        .child(
            text(label)
                .font(styles::button())
                .color(if primary { Color::WHITE } else { p.ink })
                .a11y_hidden(),
        )
}

fn ghost_base(key: &str, label: &str, p: &Palette) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(28.0)
        .px(8.0)
        .gap(6.0)
        .center()
        .radius(6.0)
        .focus_ring(2.0, 1.0, p.red.alpha(0.4))
        .motion(motion::HOVER)
        .hover(p.s2)
        .press(p.s3)
}

/// A borderless button for secondary actions.
pub fn ghost_button(key: &str, label: &str, p: &Palette) -> El {
    ghost_base(key, label, p).child(
        text(label)
            .font(styles::button())
            .color(p.ink2)
            .a11y_hidden(),
    )
}

/// A borderless button with a leading icon.
pub fn ghost_icon_button(key: &str, kind: Icon, label: &str, p: &Palette) -> El {
    ghost_base(key, label, p)
        .child(icon(kind, 13.5, p.ink3))
        .child(
            text(label)
                .font(styles::button())
                .color(p.ink2)
                .a11y_hidden(),
        )
}

/// A small square icon button.
pub fn icon_button(key: &str, kind: Icon, label: &str, p: &Palette) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .w(26.0)
        .h(26.0)
        .center()
        .radius(6.0)
        .focus_ring(2.0, 1.0, p.red.alpha(0.4))
        .motion(motion::HOVER)
        .hover(p.s2)
        .press(p.s3)
        .child(icon(kind, 13.0, p.ink3))
}

/// One tab of the output tab strip: a label with the crimson underline.
pub fn tab(key: &str, label: &str, count: Option<usize>, active: bool, p: &Palette) -> El {
    let tab_name = label.to_string();
    let mut label_row = row().grow(1.0).min_h(0.0).items_center().gap(5.0).child(
        text(label)
            .font(if active {
                TextStyle::new(11.0, 600.0)
            } else {
                TextStyle::new(11.0, 450.0)
            })
            .color(if active { p.ink } else { p.ink2 })
            .a11y_hidden(),
    );
    if let Some(count) = count.filter(|count| *count > 0) {
        // The count is part of the tab's accessible name, so screen readers
        // hear which tab carries diagnostics.
        label_row = label_row.child(badge(count, p));
    }
    col()
        .key(format!("result-tab-{key}"))
        .role("tab")
        .label(if let Some(count) = count.filter(|count| *count > 0) {
            format!("{label} ({count})")
        } else {
            label.to_string()
        })
        .checked(active)
        .focusable(true)
        .h_full()
        .px(5.0)
        .justify_end()
        .fill(Color::TRANSPARENT)
        .motion(motion::SETTLE)
        .hover(p.hover)
        .on_press(move |s: &mut State| s.show_tab(crate::desktop::state::Tab::from_name(&tab_name)))
        .child(label_row)
        .child(if active {
            el().w_full()
                .h(2.0)
                .radius(2.0)
                .fill(p.red)
                .matched("result-tab-underline")
                .matched_motion(rune::Curve::tween(0.22, rune::Easing::EASE_OUT))
        } else {
            el().w_full().h(2.0)
        })
}

/// A small count pill used by tabs and lists.
pub fn badge(count: usize, p: &Palette) -> El {
    el().h(14.0).px(4.0).center().radius(4.0).fill(p.s3).child(
        text(format::usz(count))
            .font(TextStyle::new(8.5, 600.0).mono())
            .color(p.ink2)
            .a11y_hidden(),
    )
}

/// The on/off knob used by settings rows.
pub fn switch(on: bool, p: &Palette) -> El {
    let track = el()
        .w(32.0)
        .h(18.0)
        .radius(9.0)
        .border(1.0, if on { p.red2.alpha(0.55) } else { p.hair2 })
        .shadow(0.0, 2.0, Color::BLACK.alpha(0.4));
    let track = if on {
        track.fill(p.red).gradient(p.red2, p.red)
    } else {
        track.fill(p.s3)
    };
    let track = track.motion(motion::SETTLE);
    track.child(
        el().w(12.0)
            .h(12.0)
            .radius(6.0)
            .fill(if on { Color::WHITE } else { p.ink3 })
            .shadow(1.0, 3.0, Color::BLACK.alpha(0.45))
            .motion(motion::SETTLE)
            .absolute(if on { 17.0 } else { 3.0 }, 2.0),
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
        .role("switch")
        .label(label)
        .checked(on)
        .focusable(true)
        .w_full()
        .padding(9.0)
        .px(10.0)
        .gap(16.0)
        .items_center()
        .justify_between()
        .radius(9.0)
        .motion(motion::HOVER)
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
                .child(text(label).font(TextStyle::new(12.5, 500.0)).color(p.ink))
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
        .self_start()
        .role("radiogroup")
        .flex_wrap()
        .gap(2.0)
        .padding(2.0)
        .radius(9.0)
        .fill(p.s0)
        .border(1.0, p.hair)
        .children(values.into_iter().map(move |(label, value)| {
            let on = value == current;
            let mut segment = el()
                .key(format!("{key}-{label}"))
                .role("radio")
                .label(label)
                .checked(on)
                .focusable(true)
                .h(26.0)
                .px(10.0)
                .center()
                .radius(7.0)
                .focus_ring(2.0, 1.0, p.red.alpha(0.35))
                .fill(if on { p.s3 } else { Color::TRANSPARENT })
                .border(1.0, if on { p.hair2 } else { Color::TRANSPARENT })
                .motion(motion::SETTLE)
                .hover(if on { p.s3 } else { p.hover })
                .on_press(move |s: &mut State| {
                    set(s, value);
                    s.save(true);
                })
                .child(
                    text(label)
                        .font(TextStyle::new(11.5, if on { 550.0 } else { 450.0 }))
                        .color(if on { p.ink } else { p.ink2 })
                        .a11y_hidden(),
                );
            if on {
                segment = segment.shadow(1.0, 4.0, Color::BLACK.alpha(0.28));
            }
            segment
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
        .label(placeholder)
        .placeholder(placeholder, p.ink3)
        .color(p.ink)
        .caret(p.red2, p.red.alpha(0.28))
        .h(30.0)
        .align_y(Align::Center)
        .px(8.0)
        .radius(6.0)
        .fill(p.bg)
        .border(1.0, p.hair2)
        .focus_ring(2.0, 1.0, p.red.alpha(0.28))
        .motion(motion::HOVER)
        .on_edit(get);
    if single_line {
        input = input.single_line();
    }
    input
}

/// A form field: a small caption above its control.
pub fn labelled(p: &Palette, caption: &str, control: El) -> El {
    col()
        .gap(7.0)
        .child(
            text(caption.to_uppercase())
                .font(styles::micro())
                .color(p.ink3),
        )
        .child(control)
}

/// A section heading with its children.
pub fn section(p: &Palette, title: &str, children: Vec<El>) -> El {
    col()
        .w_full()
        .gap(10.0)
        .child(
            row()
                .w_full()
                .gap(9.0)
                .items_center()
                .child(el().w(2.5).h(11.0).radius(1.5).fill(p.red))
                .child(
                    text(title.to_uppercase())
                        .font(styles::section())
                        .color(p.ink2),
                )
                .child(el().grow(1.0).h(1.0).fill(p.hair)),
        )
        .children(children)
}

/// A bordered box listing key/value pairs.
pub fn kv(p: &Palette, pairs: Vec<(&str, String)>) -> El {
    kv_with(p, pairs, false)
}

/// The same table with every value flush to the row's right edge, for short
/// numbers: reconstruction counters, timings.
pub fn kv_right(p: &Palette, pairs: Vec<(&str, String)>) -> El {
    kv_with(p, pairs, true)
}

fn kv_with(p: &Palette, pairs: Vec<(&str, String)>, right: bool) -> El {
    let count = pairs.len();
    col()
        .w_full()
        .min_w(0.0)
        .radius(11.0)
        .border(1.0, p.hair)
        .fill(p.s1)
        .children(pairs.into_iter().enumerate().map(move |(index, (k, v))| {
            let mut row = row()
                .w_full()
                .min_w(0.0)
                .padding(9.0)
                .px(13.0)
                .gap(16.0)
                .items_start();
            if index + 1 < count {
                row = row.border_sides([0.0, 0.0, 1.0, 0.0], p.hair);
            }
            let mut value = text(v)
                .grow(1.0)
                .min_w(0.0)
                .wrap_anywhere()
                .font(styles::mono_small())
                .color(p.ink);
            if right {
                value = value.align(rune::Align::End);
            }
            row.child(text(k).w(142.0).font(styles::small()).color(p.ink3))
                .child(value)
        }))
}

/// A wrapped row of monospace chips.
pub fn chips(p: &Palette, values: Vec<String>) -> El {
    row()
        .w_full()
        .flex_wrap()
        .gap(6.0)
        .children(values.into_iter().map(move |value| {
            el().h(22.0)
                .px(8.0)
                .center()
                .radius(6.0)
                .border(1.0, p.hair)
                .fill(p.s2)
                .child(text(value).font(styles::mono(10.5)).color(p.ink2))
        }))
}

/// A small single inline tag.
pub fn tag(p: &Palette, label: &str) -> El {
    el().h(18.0)
        .px(6.0)
        .center()
        .radius(4.0)
        .border(1.0, p.hair)
        .fill(p.s3.alpha(0.65))
        .child(
            text(label.to_uppercase())
                .font(styles::mono(8.5))
                .color(p.ink2),
        )
}

/// A status pill, e.g. the verification verdict.
pub fn pill(p: &Palette, label: &str, tone: &str) -> El {
    let color = p.severity(tone);
    row()
        .h(26.0)
        .px(10.0)
        .gap(7.0)
        .center_y()
        .radius(99.0)
        .border(1.0, color.alpha(0.3))
        .fill(color.alpha(0.08))
        .child(el().w(6.0).h(6.0).radius(3.0).fill(color))
        .child(
            text(label.to_uppercase())
                .font(styles::mono(10.0).tracking(0.06))
                .color(color),
        )
}

/// A severity badge for diagnostics and findings.
pub fn severity_badge(p: &Palette, severity: &str) -> El {
    let color = p.severity(severity);
    el().h(19.0)
        .px(6.0)
        .center()
        .radius(5.0)
        .border(1.0, color.alpha(0.22))
        .fill(color.alpha(0.1))
        .child(
            text(severity.to_uppercase())
                .font(styles::mono(9.0))
                .color(color),
        )
}

/// A table with a header row and hairline-separated rows.
pub fn table(p: &Palette, headers: &[(&str, Option<f32>, bool)], rows: Vec<Vec<String>>) -> El {
    let header = row()
        .w_full()
        .h(32.0)
        .items_center()
        .fill(p.s2)
        .border_sides([0.0, 0.0, 1.0, 0.0], p.hair2)
        .px(12.0)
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
            cell.child(
                text(title.to_uppercase())
                    .font(styles::micro())
                    .color(p.ink3),
            )
        }));
    let count = rows.len();
    col()
        .w_full()
        .radius(11.0)
        .border(1.0, p.hair)
        .fill(p.s1)
        .child(header)
        .children(rows.into_iter().enumerate().map(move |(index, cells)| {
            let mut body = row()
                .w_full()
                .min_h(30.0)
                .items_center()
                .px(12.0)
                .py(4.0)
                .gap(10.0)
                .fill(Color::TRANSPARENT)
                .hover(p.hover);
            if index + 1 < count {
                body = body.border_sides([0.0, 0.0, 1.0, 0.0], p.hair);
            }
            body.children(cells.into_iter().zip(headers.iter()).map(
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

// ---------------------------------------------------------------- content

/// A read-only, syntax-highlighted code field. `spans` are cached by the
/// caller so a view rebuild does not tokenize the whole document again.
pub fn code_view(edit: &TextEdit, spans: Vec<Span>, p: &Palette) -> El {
    text_input(edit, styles::code())
        .read_only(true)
        .nowrap()
        .w_full()
        .padding(18.0)
        .color(p.ink)
        .spans(spans)
        .fill(p.bg)
}

/// A monospace paragraph with a subtle background.
pub fn code_block(p: &Palette, value: &str) -> El {
    text(value.to_string())
        .w_full()
        .wrap_anywhere()
        .font(styles::mono_small())
        .color(p.ink2)
        .padding(14.0)
        .radius(10.0)
        .fill(p.s0)
        .border(1.0, p.hair)
}

/// A quiet empty-state surface: a small glyph tile, a title, one hint, and
/// optional actions, aligned to the pane's own top-left inset. Nothing is
/// centred and nothing is decorative.
pub fn empty_state(p: &Palette, kind: Icon, title: &str, hint: &str, extra: Vec<El>) -> El {
    row()
        .w_full()
        .max_w(620.0)
        .min_w(0.0)
        .gap(12.0)
        .padding(14.0)
        .items_start()
        .radius(10.0)
        .border(1.0, p.hair)
        .fill(p.s1)
        .child(glyph_tile(p, kind, 30.0))
        .child(
            col()
                .gap(3.0)
                .grow(1.0)
                .min_w(0.0)
                .child(text(title).font(TextStyle::new(13.5, 600.0)).color(p.ink))
                .child(text(hint).font(styles::small()).color(p.ink3).wrap()),
        )
        .children(extra)
}

/// A quiet empty-tab hint.
pub fn empty(p: &Palette, title: &str, hint: &str) -> El {
    empty_state(p, Icon::Code, title, hint, Vec::new())
}

/// A quiet empty-tab hint with its own glyph.
pub fn empty_icon(p: &Palette, kind: Icon, title: &str, hint: &str) -> El {
    empty_state(p, kind, title, hint, Vec::new())
}

/// A bulleted note list.
pub fn note_list(p: &Palette, notes: Vec<String>) -> El {
    col()
        .w_full()
        .gap(6.0)
        .children(notes.into_iter().map(move |note| {
            row()
                .w_full()
                .gap(10.0)
                .items_start()
                .child(
                    row()
                        .h(18.0)
                        .items_center()
                        .child(el().w(4.0).h(4.0).radius(2.0).fill(p.red.alpha(0.55))),
                )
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

/// The bundled Baka Sans Regular: the workspace's own asset, nothing is
/// downloaded.
pub const BRAND_FONT: &[u8] = include_bytes!("../../../baka-ui/assets/baka-sans.ttf");

/// The colour mark, pre-rasterised at 3x and stored as straight RGBA. The
/// window cannot decode the SVG and a PNG round trip added a codec for one
/// 22 px image, so the pixels ship as bytes.
const BRAND_LOGO: &[u8] = include_bytes!("../../assets/brand-66.rgba");
const BRAND_LOGO_SIZE: u32 = 66;

/// Register the brand face without replacing the built-in Inter.
pub fn install_brand(tx: &mut rune::Tx) {
    let _ = tx.add_font(BRAND_FONT);
}

/// The colour mark as a pixel buffer the titlebar draws directly.
pub fn brand_logo() -> rune::Pixels {
    rune::Pixels::from_rgba(BRAND_LOGO_SIZE, BRAND_LOGO_SIZE, BRAND_LOGO.to_vec())
}

// ------------------------------------------------------------ thinking budget

/// The engine's own cap for the sandbox step budget.
pub const STEP_MAX: u64 = 500_000_000;

/// The four budgets the thinking control offers: the UI names a level, the
/// engine receives an exact step budget.
pub const THINKING: [(&str, u64); 4] = [
    ("Quick", 1_000_000),
    ("Standard", 5_000_000),
    ("Extended", 25_000_000),
    ("Max", STEP_MAX),
];

/// The level whose budget is nearest to `steps` in log space, so a persisted
/// custom value lands on the level a user would pick.
pub fn thinking_level(steps: u64) -> usize {
    let n = steps.clamp(1_000, STEP_MAX) as f64;
    let mut best = 0;
    let mut distance = f64::INFINITY;
    for (index, (_, value)) in THINKING.iter().enumerate() {
        let d = (n.ln() - (*value as f64).ln()).abs();
        if d < distance {
            distance = d;
            best = index;
        }
    }
    best
}

/// `5M`, `12K`, or the engine cap.
pub fn format_steps(steps: u64) -> String {
    if steps >= STEP_MAX {
        return "\u{221e}".into();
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

/// The thinking budget: four named levels as one segmented choice, with the
/// exact engine budget always visible. The old slider asked the user to reason
/// about a logarithmic rail; this asks how long a run may think.
pub fn thinking_budget(p: &Palette, steps: u64, set: fn(&mut State, u64)) -> El {
    let level = thinking_level(steps);
    let capped = steps >= STEP_MAX;
    col()
        .w_full()
        .gap(9.0)
        .padding(10.0)
        .px(11.0)
        .child(
            row()
                .w_full()
                .items_center()
                .justify_between()
                .child(
                    text("Thinking budget")
                        .font(TextStyle::new(12.0, 500.0))
                        .color(p.ink),
                )
                .child(
                    el().key("opt-steps-value")
                        .label(format!(
                            "{} interpreted steps per sandbox run",
                            format::num(steps)
                        ))
                        .h(20.0)
                        .min_w(46.0)
                        .px(7.0)
                        .center()
                        .radius(5.0)
                        .fill(p.s0)
                        .border(1.0, if capped { p.orange.alpha(0.5) } else { p.hair })
                        .child(
                            text(format!("{} steps", format_steps(steps)))
                                .font(TextStyle::new(9.5, 600.0).mono())
                                .color(if capped { hex("#ffb066") } else { p.ink2 }),
                        ),
                ),
        )
        .child(
            row()
                .w_full()
                .h(38.0)
                .padding(3.0)
                .gap(3.0)
                .radius(10.0)
                .fill(p.s0)
                .border(1.0, p.hair)
                .role("radiogroup")
                .children(THINKING.iter().enumerate().map(move |(index, (name, value))| {
                    let on = index == level;
                    let mut cell = el()
                        .key(format!("thinking-level-{index}"))
                        .role("radio")
                        .label(format!("{name}, {} steps per run", format_steps(*value)))
                        .checked(on)
                        .focusable(true)
                        .grow(1.0)
                        .min_w(0.0)
                        .h_full()
                        .center()
                        .radius(7.0)
                        .focus_ring(2.0, 1.0, p.red.alpha(0.35))
                        .fill(if on { p.s3 } else { Color::TRANSPARENT })
                        .border(1.0, if on { p.hair2 } else { Color::TRANSPARENT })
                        .motion(motion::SETTLE)
                        .hover(if on { p.s3 } else { p.hover })
                        .on_press(move |s: &mut State| {
                            set(s, *value);
                            s.save(true);
                        })
                        .child(
                            text(*name)
                                .font(TextStyle::new(11.0, if on { 600.0 } else { 450.0 }))
                                .color(if on { p.ink } else { p.ink2 })
                                .a11y_hidden(),
                        );
                    if on {
                        cell = cell.shadow(1.0, 4.0, Color::BLACK.alpha(0.28));
                    }
                    cell
                })),
        )
        .child(
            text("How long a sandbox run may think before a probe times out. Higher levels let a heavy decoder finish, but each verification case waits longer.")
                .font(styles::small())
                .color(p.ink3)
                .wrap(),
        )
}

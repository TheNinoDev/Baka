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
        TextStyle::new(11.5, 400.0).lh(17.0)
    }
    /// Tracked uppercase labels for pane heads, sections and KPI captions.
    pub fn micro() -> TextStyle {
        TextStyle::new(9.5, 650.0).tracking(0.14)
    }
    pub fn label() -> TextStyle {
        TextStyle::new(10.0, 650.0).tracking(0.12)
    }
    pub fn section() -> TextStyle {
        TextStyle::new(9.5, 700.0).tracking(0.16)
    }
    pub fn title() -> TextStyle {
        TextStyle::new(15.5, 600.0)
    }
    pub fn heading() -> TextStyle {
        TextStyle::new(19.0, 600.0)
    }
    pub fn display() -> TextStyle {
        TextStyle::new(17.0, 600.0)
    }
    pub fn button() -> TextStyle {
        TextStyle::new(12.5, 550.0)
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
        TextStyle::new(19.0, 600.0).mono()
    }

    /// The Baka Sans wordmark, tracked as the workspace tracks it.
    pub fn brand(size: f32) -> TextStyle {
        TextStyle::new(size, 400.0)
            .family(rune::Family::Named("Baka Sans"))
            .tracking(size * 0.18)
    }

    /// The Baka Sans display face: the brand voice for headlines, untracked.
    pub fn display_brand(size: f32) -> TextStyle {
        TextStyle::new(size, 450.0)
            .family(rune::Family::Named("Baka Sans"))
            .tracking(size * 0.005)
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
    rune::Beat::new(0.7).opacity(0.32).easing(rune::Easing::EASE_IN_OUT),
    rune::Beat::new(1.4).opacity(1.0).easing(rune::Easing::EASE_IN_OUT),
];

/// One slow survey revolution of the brand reticle while a run is in flight.
pub const SCAN: &[rune::Beat] = &[
    rune::Beat::new(0.0).rotate(0.0),
    rune::Beat::new(14.0)
        .rotate(std::f32::consts::TAU)
        .easing(rune::Easing::LINEAR),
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
    Search,
    Bolt,
    Sliders,
    Upload,
    Download,
    Copy,
    Min,
    Max,
    Restore,
    Close,
    Chevron,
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
            Icon::Search => ring(base, 10.5, 10.5, 7.0, 7.0, w, color).stroke(
                vec![[16.0, 16.0], [20.0, 20.0]],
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
            Icon::Chevron => base.stroke(vec![[6.0, 9.0], [12.0, 15.0], [18.0, 9.0]], w, color),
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

// ---------------------------------------------------------------- widgets

fn button_base(key: &str, label: &str, primary: bool, p: &Palette) -> El {
    let base = el()
        .key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .h(34.0)
        .px(14.0)
        .gap(7.0)
        .center()
        .radius(9.0)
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
            .border(1.0, Color::WHITE.alpha(0.18))
            .shadow(1.0, 10.0, p.red.alpha(0.2))
    } else {
        base.fill(p.s2)
            .border(1.0, p.hair2)
            .shadow(1.0, 7.0, Color::BLACK.alpha(0.25))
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
        .h(30.0)
        .px(10.0)
        .gap(7.0)
        .center()
        .radius(8.0)
        .focus_ring(2.0, 1.0, p.red.alpha(0.4))
        .motion(motion::HOVER)
        .hover(p.s2)
        .press(p.s3)
}

/// A borderless button for secondary actions.
pub fn ghost_button(key: &str, label: &str, p: &Palette) -> El {
    ghost_base(key, label, p).child(text(label).font(styles::ui()).color(p.ink2).a11y_hidden())
}

/// A borderless button with a leading icon.
pub fn ghost_icon_button(key: &str, kind: Icon, label: &str, p: &Palette) -> El {
    ghost_base(key, label, p)
        .child(icon(kind, 14.0, p.ink3))
        .child(text(label).font(styles::ui()).color(p.ink2).a11y_hidden())
}

/// A small square icon button.
pub fn icon_button(key: &str, kind: Icon, label: &str, p: &Palette) -> El {
    el().key(key)
        .role("button")
        .label(label)
        .focusable(true)
        .w(30.0)
        .h(30.0)
        .center()
        .radius(8.0)
        .focus_ring(2.0, 1.0, p.red.alpha(0.4))
        .motion(motion::HOVER)
        .hover(p.s2)
        .press(p.s3)
        .child(icon(kind, 14.5, p.ink3))
}

/// One tab of the output tab strip: a label with the crimson underline.
pub fn tab(key: &str, label: &str, count: Option<usize>, active: bool, p: &Palette) -> El {
    let tab_name = label.to_string();
    let mut label_row = row().grow(1.0).min_h(0.0).items_center().gap(6.0).child(
        text(label)
            .font(if active {
                TextStyle::new(12.5, 600.0)
            } else {
                TextStyle::new(12.5, 450.0)
            })
            .color(if active { p.ink } else { p.ink3 })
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
        .px(12.0)
        .justify_end()
        .fill(if active { p.s1 } else { Color::TRANSPARENT })
        .motion(motion::SETTLE)
        .hover(if active { p.s1 } else { p.hover })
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
    el().h(15.0).px(5.0).center().radius(5.0).fill(p.s3).child(
        text(format::usz(count))
            .font(TextStyle::new(9.5, 600.0).mono())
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
        .h(34.0)
        .px(10.0)
        .radius(8.0)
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
            row.child(text(k).w(142.0).font(styles::small()).color(p.ink3))
                .child(
                    text(v)
                        .grow(1.0)
                        .min_w(0.0)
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
    el().h(20.0)
        .px(7.0)
        .center()
        .radius(5.0)
        .border(1.0, p.hair)
        .fill(p.s3.alpha(0.65))
        .child(
            text(label.to_uppercase())
                .font(styles::mono(9.0))
                .color(p.ink2),
        )
}

/// A keyboard key.
pub fn kbd(p: &Palette, label: &str) -> El {
    el().h(19.0)
        .px(6.0)
        .center()
        .radius(5.0)
        .border(1.0, p.hair2)
        .fill(Color::BLACK.alpha(0.35))
        .child(text(label).font(styles::mono(9.5)).color(p.ink3))
}

/// A shortcut chip drawn on a crimson fill.
pub fn kbd_on_primary(label: &str) -> El {
    el().h(19.0)
        .px(6.0)
        .center()
        .radius(5.0)
        .border(1.0, Color::WHITE.alpha(0.3))
        .fill(Color::WHITE.alpha(0.13))
        .child(
            text(label)
                .font(styles::mono(9.5))
                .color(Color::WHITE.alpha(0.95)),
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

// ---------------------------------------------------------------- stage craft

/// A faint survey field for the empty-state stages: concentric instrument
/// rings, a sparse lattice of survey dots and a soft crimson bloom over the
/// pane's own base. It is procedural and static, so it costs one draw and no
/// animation frames.
const FIELD_WGSL: &str = r#"
@fragment
fn fs_main(in: RuneShaderIn) -> @location(0) vec4<f32> {
    let src = rune_sample_srgb(in.uv);
    let size = max(u_rune.size, vec2<f32>(2.0));
    let px = in.uv * size;
    let p = (px - size * vec2<f32>(0.5, 0.44)) / size.y;
    let r = length(p);

    let rings = 1.0 - smoothstep(0.0, 0.055, abs(fract(r * 18.0) - 0.5));
    let halo = (1.0 - smoothstep(0.04, 0.66, r)) * smoothstep(0.01, 0.10, r);

    let cell = floor(px / 30.0);
    let cell_uv = fract(px / 30.0) - vec2<f32>(0.5);
    let speck = 1.0 - smoothstep(0.02, 0.09, length(cell_uv));
    let hashed = fract(sin(dot(cell, vec2<f32>(12.9898, 78.233))) * 43758.5453);
    let dots = speck * step(0.86, hashed) * (1.0 - smoothstep(0.15, 0.70, r));

    let bloom = exp(-dot(p, p) * 14.0);
    let beam = exp(-pow(abs(p.x * 0.65 + p.y * 0.75 + 0.06), 2.0) * 260.0);

    // While a run is in flight the field is swept by one soft horizontal
    // scan; idle stages leave the clock off and the sweep at zero.
    let scan = rune_param(0u);
    let delta = (in.uv.y - fract(u_rune.time * 0.10)) * size.y;
    let band = exp(-delta * delta / 900.0) * scan;
    let edge = (1.0 - smoothstep(0.0, 1.5, abs(delta))) * scan;

    var rgb = src.rgb;
    rgb += vec3<f32>(1.0, 0.28, 0.34) * bloom * 0.085;
    rgb += vec3<f32>(0.62, 0.68, 0.80) * rings * halo * 0.055;
    rgb += vec3<f32>(0.82, 0.87, 0.98) * dots * 0.11;
    rgb += vec3<f32>(0.55, 0.60, 0.70) * beam * 0.035;
    rgb += vec3<f32>(1.0, 0.60, 0.64) * band * 0.035;
    rgb += vec3<f32>(1.0, 0.74, 0.76) * edge * 0.06;
    rgb *= 1.0 - smoothstep(0.42, 1.05, length(p * vec2<f32>(0.90, 1.15))) * 0.28;
    return rune_from_srgb(vec4<f32>(rgb, src.a));
}
"#;

/// The stage backdrop behind an empty pane: the base wash plus the survey
/// field when the renderer can run element shaders. Draws nothing on its own
/// if shaders are unavailable beyond the base wash. A sweeping stage opts the
/// shader into the render clock; an idle one costs no frames.
pub fn stage_field(p: &Palette, sweeping: bool) -> El {
    let shader = rune::ElementShader::new(rune::ShaderSpec::new(FIELD_WGSL))
        .uniform_f32(if sweeping { 1.0 } else { 0.0 })
        .clock(sweeping);
    el().absolute(0.0, 0.0)
        .w_full()
        .h_full()
        .fill(p.bg)
        .radial_gradient(
            [0.5, 0.44],
            470.0,
            [
                (0.0, p.red.alpha(0.075)),
                (0.55, p.red.alpha(0.022)),
                (1.0, Color::TRANSPARENT),
            ],
        )
        .shader(shader)
        .a11y_hidden()
}

/// The brand reticle: a hairline ring with survey ticks and four crimson
/// arcs, drawn as vectors around a centred mark.
pub fn reticle(p: &Palette, size: f32, tone: Color) -> El {
    let units = 120.0;
    let c = units * 0.5;
    let mut ring = Vec::with_capacity(97);
    for index in 0..=96 {
        let angle = index as f32 / 96.0 * std::f32::consts::TAU;
        ring.push([c + 54.0 * angle.cos(), c + 54.0 * angle.sin()]);
    }
    let mut ticks = rune::Path::new();
    for index in 0..48 {
        let angle = index as f32 / 48.0 * std::f32::consts::TAU;
        let major = index % 12 == 0;
        let (outer, inner) = if major { (54.0, 45.0) } else { (54.0, 49.5) };
        ticks = ticks
            .move_to([c + outer * angle.cos(), c + outer * angle.sin()])
            .line_to([c + inner * angle.cos(), c + inner * angle.sin()]);
    }
    let mut shape = Shape::new()
        .view_box(units, units)
        .stroke(ring, 0.8, p.hair2)
        .stroke_path(&ticks, 0.8, LineCap::Round, p.hair2);
    for quadrant in 0..4 {
        let start = quadrant as f32 * std::f32::consts::FRAC_PI_2 + 0.10;
        let mut arc = Vec::with_capacity(9);
        for step in 0..=8 {
            let angle = start + step as f32 / 8.0 * 0.25;
            arc.push([c + 60.0 * angle.cos(), c + 60.0 * angle.sin()]);
        }
        shape = shape.stroke(arc, 1.2, tone.alpha(0.55));
    }
    el().w(size).h(size).shape(shape).a11y_hidden()
}

/// A reticle with the engine's crimson bloom and a centred mark: the stage
/// plaque both empty panes wear.
pub fn stage_reticle(p: &Palette, size: f32, mark: El, scanning: bool) -> El {
    let ember = el()
        .absolute(0.0, 0.0)
        .w(size)
        .h(size)
        .radial_gradient(
            [0.5, 0.5],
            size * 0.5,
            [(0.0, p.red.alpha(0.10)), (1.0, Color::TRANSPARENT)],
        );
    let ring = reticle(p, size, p.red).absolute(0.0, 0.0);
    let ring = if scanning {
        ring.sequence(rune::Sequence::new(SCAN).repeating())
    } else {
        ring
    };
    el().w(size).h(size).center().child(ember).child(ring).child(mark)
}

/// The three-step recovery rail shown under the result hero.
pub fn pipeline(p: &Palette) -> El {
    fn step(p: &Palette, label: &str, tone: Color) -> El {
        col()
            .items_center()
            .gap(6.0)
            .child(el().w(6.0).h(6.0).radius(3.0).fill(tone))
            .child(text(label).font(styles::micro()).color(p.ink3))
    }
    fn link(p: &Palette) -> El {
        row()
            .pb(13.0)
            .child(
                el().w(46.0)
                    .h(1.0)
                    .fill(p.hair2)
                    .radial_gradient(
                        [0.5, 0.5],
                        26.0,
                        [(0.0, p.hair2), (1.0, Color::TRANSPARENT)],
                    ),
            )
    }
    row()
        .items_end()
        .gap(10.0)
        .child(step(p, "PARSE", p.red.alpha(0.85)))
        .child(link(p))
        .child(step(p, "PROVE", p.red))
        .child(link(p))
        .child(step(p, "PRINT", p.red.alpha(0.85)))
}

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

/// An empty-tab hint.
pub fn empty(p: &Palette, title: &str, hint: &str) -> El {
    empty_icon(p, Icon::Code, title, hint)
}

/// An empty-tab hint with its own glyph, staged like the two first-run
/// panes so every empty surface speaks the same instrument language.
pub fn empty_icon(p: &Palette, kind: Icon, title: &str, hint: &str) -> El {
    let mark = el()
        .w(40.0)
        .h(40.0)
        .center()
        .radius(11.0)
        .linear_gradient(std::f32::consts::PI, [(0.0, p.s3), (1.0, p.s1)])
        .border(1.0, p.hair2)
        .shadow(0.0, 14.0, Color::BLACK.alpha(0.45))
        .child(icon(kind, 18.0, p.ink2));
    el().w_full()
        .h_full()
        .center()
        .child(stage_field(p, false))
        .child(
            col()
                .items_center()
                .gap(10.0)
                .padding(40.0)
                .max_w(470.0)
                .child(stage_reticle(p, 112.0, mark, false))
                .child(
                    text(title)
                        .font(styles::display_brand(20.0))
                        .color(p.ink2)
                        .text_gradient(rune::Gradient::linear_deg(
                            180.0,
                            [(0.0, p.ink), (1.0, p.ink3)],
                        ))
                        .pt(14.0),
                )
                .child(
                    text(hint)
                        .max_w(360.0)
                        .align(Align::Center)
                        .wrap()
                        .font(styles::small())
                        .color(p.ink3),
                ),
        )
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

/// The budget as the settings field: a label, the value chip, the rail and the
/// explanation. A logarithmic range with a rail that fills to the thumb, a
/// thumb whose glow grows with the budget, and orange at the engine cap.
pub fn step_field(p: &Palette, steps: u64, set: fn(&mut State, u64)) -> El {
    let capped = steps >= STEP_MAX;
    col()
        .w_full()
        .gap(10.0)
        .padding(7.0)
        .child(
            row()
                .w_full()
                .gap(12.0)
                .items_center()
                .justify_between()
                .child(
                    text("Sandbox step budget")
                        .font(TextStyle::new(12.5, 500.0))
                        .color(p.ink),
                )
                .child(
                    el().key("opt-steps-value")
                        .label(format!(
                            "{} interpreted steps per sandbox run",
                            format::num(steps)
                        ))
                        .h(22.0)
                        .min_w(48.0)
                        .px(8.0)
                        .center()
                        .radius(6.0)
                        .fill(p.s0)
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
    const KNOB: f32 = 16.0;
    let fraction = pos_from_steps(steps) / STEP_POS_MAX;
    let capped = steps >= STEP_MAX;
    let accent = if capped { p.orange } else { p.red };
    let heat = fraction;
    let knob = el()
        .w(KNOB)
        .h(KNOB)
        .radius(KNOB / 2.0)
        .fill(Color::WHITE)
        .border(0.5, Color::BLACK.alpha(0.3))
        .shadow(1.0, 6.0, Color::BLACK.alpha(0.5))
        .shadow(0.0, 8.0 + heat * 20.0, p.orange.alpha(0.12 + heat * 0.4))
        .offset(8.0, 0.0)
        .a11y_hidden();
    el().key(key)
        .role("slider")
        .label("Sandbox step budget")
        .range_value(fraction as f64, 0.0, 1.0)
        .range_step(0.001)
        .focusable(true)
        .focus_ring(2.0, 2.0, p.red.alpha(0.35))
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
            el().absolute(0.0, 9.0)
                .w_full()
                .h(6.0)
                .radius(3.0)
                .fill(p.s3),
        )
        .child(
            el().absolute(0.0, 9.0)
                .w_frac(fraction)
                .h(6.0)
                .radius(3.0)
                .gradient(p.red2, accent)
                .shadow(0.0, 4.0, p.red.alpha(0.25)),
        )
        .child(
            row()
                .w_full()
                .h(24.0)
                .items_center()
                .child(el().w(8.0))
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

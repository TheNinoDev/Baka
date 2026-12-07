//! Human formatting for the numbers the engine reports.

/// Byte size with the units the CLI prints.
pub fn bytes(n: u64) -> String {
    match n {
        n if n < 1024 => format!("{n} B"),
        n if n < 1024 * 1024 => {
            let k = n as f64 / 1024.0;
            if n < 10 * 1024 {
                format!("{k:.1} KB")
            } else {
                format!("{k:.0} KB")
            }
        }
        n => format!("{:.1} MB", n as f64 / (1024.0 * 1024.0)),
    }
}

/// Milliseconds as the workspace shows them.
pub fn ms(n: f64) -> String {
    if !n.is_finite() {
        return "\u{2014}".into();
    }
    if n < 1.0 {
        "<1 ms".into()
    } else if n < 1000.0 {
        format!("{} ms", n.round() as u64)
    } else {
        format!("{:.2} s", n / 1000.0)
    }
}

pub fn num(n: u64) -> String {
    n.to_string()
}

pub fn usz(n: usize) -> String {
    n.to_string()
}

/// First character upper case, the rest unchanged.
pub fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().collect::<String>() + chars.as_str(),
        None => String::new(),
    }
}

/// Keep at most `max` characters, marking what was dropped.
pub fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    let mut out: String = text.chars().take(max.saturating_sub(1)).collect();
    out.push('\u{2026}');
    out
}

/// Number of lines, counting an empty text as zero lines like the workspace.
pub fn line_count(text: &str) -> usize {
    if text.is_empty() {
        0
    } else {
        text.split('\n').count()
    }
}

/// Render invisible characters so a literal is one readable line.
pub fn visible(text: &str) -> String {
    text.replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t")
}

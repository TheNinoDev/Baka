//! The naming question and the answer filter, independent of any backend.
//!
//! A local model and a hosted chat endpoint receive the same short question:
//! what a local holds, expressed as one clause with the local replaced by `?`.
//! The script as a whole, the file path and previous answers are never part of
//! it. [`clean_name`] turns an arbitrary completion into a candidate identifier;
//! the caller still validates the candidate against the module before it can
//! become a printer hint.

use crate::Evidence;

/// System instruction. It fixes the answer shape: one lowercase snake_case
/// name, not a sentence and not a code snippet.
pub const SYSTEM: &str = "You name Lua variables. Reply with one lowercase snake_case name only.";

/// Worked examples. The answers teach the shape the caller expects: one
/// lowercase snake_case identifier, no quotes, no explanation.
pub const EXAMPLES: &[(&str, &str)] = &[
    (
        "A local holds the result of game:GetService(\"Players\").",
        "players_service",
    ),
    ("A local holds a character's Humanoid instance.", "humanoid"),
];

/// Longest description handed to a namer, in bytes.
const MAX_DESCRIPTION: usize = 240;

/// The conversation for one local: system instruction, worked examples, then
/// the question about the local.
pub fn conversation(description: &str) -> Vec<(&'static str, String)> {
    let mut messages: Vec<(&'static str, String)> = Vec::with_capacity(EXAMPLES.len() * 2 + 2);
    messages.push(("system", SYSTEM.to_string()));
    for (example, answer) in EXAMPLES {
        messages.push(("user", (*example).to_string()));
        messages.push(("assistant", (*answer).to_string()));
    }
    messages.push(("user", format!("A local {description}.")));
    messages
}

/// Collapse whitespace so an expression fits on one line of the question, and
/// drop NUL so a chat message cannot fail.
pub fn one_line(text: &str) -> String {
    text.split_whitespace()
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
        .replace('\0', " ")
}

/// Describe what a local holds and how it is read, as one clause fragment.
///
/// The fragment is what the namer is asked to name; it talks about the value
/// instead of pasting raw statements, because a code snippet makes a small
/// model continue the code instead of answering.
pub fn describe(evidence: &Evidence) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();
    if let Some(init) = evidence.initialised_from.first() {
        let init = one_line(init);
        if let Some(rest) = init.strip_prefix("in ") {
            parts.push(format!("iterates over {rest}"));
        } else {
            parts.push(format!("stores the result of {init}"));
        }
    }
    if let Some(value) = evidence.assigned_from.first() {
        parts.push(format!("is later assigned {}", one_line(value)));
    }
    if evidence.function.is_some() {
        parts.push("is a function".to_string());
    }
    for read in evidence.member_reads.iter().take(2) {
        parts.push(format!("reads {}", one_line(read)));
    }
    for call in evidence.method_calls.iter().take(1) {
        parts.push(format!("has {} called on it", one_line(call)));
    }
    if evidence.is_loop_var {
        parts.push("is a loop variable".to_string());
    }
    if evidence.is_param {
        parts.push("is a parameter".to_string());
    }
    if evidence.is_closure_capture {
        parts.push("is captured by a closure".to_string());
    }
    let mut text = parts.join(" and ");
    if text.is_empty() {
        let site = evidence.read_sites.first()?;
        text = format!("is used in {}", one_line(site));
    }
    if text.len() > MAX_DESCRIPTION {
        let mut cut = MAX_DESCRIPTION;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    Some(text)
}

/// Words that are never a useful name: template markers, English filler and
/// the vocabulary of the question itself.
const STOPWORDS: &[&str] = &[
    "a", "an", "and", "answer", "assistant", "called", "captured", "closure", "code", "empty",
    "end", "false", "function", "holds", "identifier", "im_end", "im_start", "local", "lua",
    "luau", "name", "new", "nil", "reads", "return", "snake", "snake_case", "stores", "system",
    "the", "then", "this", "true", "user", "value", "variable",
];

/// Reduce a completion to one snake_case identifier.
///
/// A small model sometimes answers with a code fragment (`local player`); the
/// declared name is taken from it. Otherwise the first word is taken,
/// punctuation is trimmed and CamelCase is folded into snake_case, so a
/// backticked or capitalised answer still yields a usable name. Anything that
/// is not a plausible identifier (question vocabulary, bare numbers, overlong
/// strings) is refused instead of being coerced: a refused suggestion keeps
/// the original spelling, which is always safe.
pub fn clean_name(answer: &str) -> Option<String> {
    let answer = match answer.split_once(char::is_whitespace) {
        Some((first, rest)) if first.eq_ignore_ascii_case("local") => rest,
        _ => answer,
    };
    let raw = answer
        .split_whitespace()
        .find(|t| t.chars().any(|c| c.is_ascii_alphabetic()))?;
    let raw = raw.trim_matches(|c: char| !c.is_ascii_alphanumeric() && c != '_');
    if raw.is_empty() {
        return None;
    }
    let mut name = String::with_capacity(raw.len() + 4);
    let mut prev_lower = false;
    for ch in raw.chars() {
        if ch.is_ascii_uppercase() {
            if prev_lower && !name.ends_with('_') {
                name.push('_');
            }
            name.push(ch.to_ascii_lowercase());
            prev_lower = false;
        } else if ch.is_ascii_lowercase() || ch.is_ascii_digit() {
            name.push(ch);
            prev_lower = true;
        } else if ch == '_' {
            if !name.is_empty() && !name.ends_with('_') {
                name.push('_');
            }
            prev_lower = false;
        } else {
            break;
        }
    }
    let name = name.trim_matches('_');
    if name.len() < 2 || name.len() > 40 {
        return None;
    }
    if !name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    {
        return None;
    }
    if name.starts_with(|c: char| c.is_ascii_digit()) || STOPWORDS.contains(&name) {
        return None;
    }
    Some(name.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_name_accepts_identifiers_and_folds_camel_case() {
        assert_eq!(
            clean_name("players_service").as_deref(),
            Some("players_service")
        );
        assert_eq!(
            clean_name("`get_players_result`").as_deref(),
            Some("get_players_result")
        );
        assert_eq!(clean_name("LocalPlayer").as_deref(), Some("local_player"));
        assert_eq!(clean_name("GetName()").as_deref(), Some("get_name"));
        assert_eq!(
            clean_name("local player = player.LocalPlayer").as_deref(),
            Some("player")
        );
    }

    #[test]
    fn clean_name_refuses_noise() {
        assert_eq!(clean_name("0.35"), None);
        assert_eq!(clean_name("A good name would be `player`"), None);
        assert_eq!(clean_name("the"), None);
        assert_eq!(clean_name("local"), None);
        assert_eq!(clean_name("closure"), None);
        assert_eq!(clean_name("reads"), None);
        assert_eq!(clean_name(""), None);
    }

    #[test]
    fn description_names_the_value_and_its_uses() {
        let evidence = Evidence {
            initialised_from: vec!["game:GetService(\"Players\")".to_string()],
            member_reads: vec![".LocalPlayer".to_string()],
            ..Default::default()
        };
        let text = describe(&evidence).expect("description");
        assert!(
            text.contains("stores the result of game:GetService(\"Players\")"),
            "{text}"
        );
        assert!(text.contains("reads .LocalPlayer"), "{text}");
    }

    #[test]
    fn conversation_ends_with_the_question() {
        let messages = conversation("stores the result of 0.35");
        assert_eq!(messages.first().map(|m| m.0), Some("system"));
        let (role, question) = messages.last().expect("last message");
        assert_eq!(*role, "user");
        assert_eq!(question, "A local stores the result of 0.35.");
        assert_eq!(messages.len(), EXAMPLES.len() * 2 + 2);
    }

    #[test]
    fn one_line_collapses_whitespace_and_drops_nul() {
        assert_eq!(one_line(" a\n\tb  c\0d "), "a b c d");
    }
}

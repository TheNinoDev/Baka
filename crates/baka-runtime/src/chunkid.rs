//! The printable identity of a chunk: Lua's `luaO_chunkid`.
//!
//! A chunk name is the raw string the host or `load` attached to a source.
//! The reference does not print it verbatim: a leading `@` marks a file name,
//! a leading `=` marks a literal name, and anything else is the chunk text
//! itself and is rendered inside `[string "..."]`. Long names are shortened so
//! that a diagnostic prefix stays bounded.
//!
//! PUC Lua reserves 60 bytes including the terminator, so a `short_src`
//! carries at most 59 bytes. Luau raises the same buffer to 256 bytes and
//! therefore keeps names up to 255 bytes. The two dialects are otherwise
//! identical and both are reproduced here exactly, including the boundary
//! difference: PUC Lua shortens a plain one-line source of exactly 45 bytes,
//! while Luau keeps one of exactly 241 bytes whole.

use baka_parser::Language;

/// `LUA_IDSIZE`, including the terminating byte.
const LUA_IDSIZE: usize = 60;
/// Luau's `LUA_IDSIZE`, including the terminating byte.
const LUAU_IDSIZE: usize = 256;

const PRE: &str = "[string \"";
const RETS: &str = "...";
const POS: &str = "\"]";

fn limit(language: Language) -> usize {
    match language {
        Language::Lua | Language::Unknown => LUA_IDSIZE,
        Language::Luau => LUAU_IDSIZE,
    }
}

/// Render the chunk name the way the reference's `short_src` spells it.
pub fn chunk_id(source: &[u8], language: Language) -> String {
    let size = limit(language);
    match source.first() {
        Some(b'=') => {
            // A literal name: keep the first `size - 1` bytes.
            let rest = &source[1..];
            let take = rest.len().min(size - 1);
            String::from_utf8_lossy(&rest[..take]).into_owned()
        }
        Some(b'@') => {
            // A file name: keep it whole when it fits, otherwise mark the
            // elision and keep the tail, which names the file.
            let rest = &source[1..];
            if rest.len() <= size - 1 {
                String::from_utf8_lossy(rest).into_owned()
            } else {
                let keep = size - 1 - RETS.len();
                format!(
                    "{RETS}{}",
                    String::from_utf8_lossy(&rest[rest.len() - keep..])
                )
            }
        }
        _ => {
            // The chunk text itself. Reserve the prefix, the optional ellipsis
            // and the suffix, then keep at most the first line.
            let bufflen = size - (PRE.len() + RETS.len() + POS.len()) - 1;
            let newline = source.iter().position(|byte| *byte == b'\n');
            // PUC Lua requires `srclen < bufflen`, but Luau keeps a plain
            // source of exactly `bufflen` bytes whole (its reference check is
            // effectively `<=`). The limit is still whichever is smaller.
            let short_enough = match language {
                Language::Lua | Language::Unknown => source.len() < bufflen,
                Language::Luau => source.len() <= bufflen,
            };
            if short_enough && newline.is_none() {
                format!("{PRE}{}{POS}", String::from_utf8_lossy(source))
            } else {
                let end = newline.unwrap_or(source.len()).min(bufflen);
                format!(
                    "{PRE}{}{RETS}{POS}",
                    String::from_utf8_lossy(&source[..end])
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_literal_name_keeps_at_most_fifty_nine_bytes() {
        let name = format!("={}", "a".repeat(80));
        let shown = chunk_id(name.as_bytes(), Language::Lua);
        assert_eq!(shown.len(), 59);
        assert_eq!(shown, "a".repeat(59));
    }

    #[test]
    fn a_long_file_name_keeps_its_tail() {
        let name = format!("@{}", "a".repeat(60));
        let shown = chunk_id(name.as_bytes(), Language::Lua);
        assert_eq!(shown, format!("...{}", "a".repeat(56)));
        assert!(chunk_id(format!("@{}", "a".repeat(59)).as_bytes(), Language::Lua).len() <= 59);
    }

    #[test]
    fn luau_keeps_a_longer_file_name() {
        let name = format!("@{}", "a".repeat(300));
        let shown = chunk_id(name.as_bytes(), Language::Luau);
        assert_eq!(shown, format!("...{}", "a".repeat(252)));
        assert_eq!(chunk_id(format!("@{}", "a".repeat(255)).as_bytes(), Language::Luau).len(), 255);
    }

    #[test]
    fn a_plain_chunk_text_is_bracketed_and_stops_at_the_first_line() {
        assert_eq!(chunk_id(b"error('x')", Language::Lua), "[string \"error('x')\"]");
        assert_eq!(chunk_id(b"a\nb", Language::Lua), "[string \"a...\"]");
    }

    #[test]
    fn a_plain_chunk_is_shortened_at_the_reserved_boundary() {
        let exact = "a".repeat(44);
        assert_eq!(chunk_id(exact.as_bytes(), Language::Lua), format!("[string \"{exact}\"]"));
        let over = "a".repeat(45);
        assert_eq!(
            chunk_id(over.as_bytes(), Language::Lua),
            format!("[string \"{over}...\"]")
        );
        let luau_exact = "a".repeat(241);
        assert_eq!(
            chunk_id(luau_exact.as_bytes(), Language::Luau),
            format!("[string \"{luau_exact}\"]")
        );
        let luau_over = "a".repeat(242);
        assert_eq!(
            chunk_id(luau_over.as_bytes(), Language::Luau),
            format!("[string \"{}...\"]", "a".repeat(241))
        );
    }
}

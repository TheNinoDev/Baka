//! User-initiated upload of a paste to pastefy.app.
//!
//! Nothing here runs during reconstruction, analysis or verification. The
//! workspace calls this only when the user presses an Upload button or confirms
//! an issue report, so the outbound request is always an explicit action.
//!
//! The destination is a fixed HTTPS endpoint and the request body is the text
//! the user already sees in the editor. The response is parsed strictly: a
//! paste is returned only when pastefy.app confirms it, and the human and raw
//! links are reconstructed from the returned identifier rather than from
//! arbitrary response text.

use std::io::Read;
use std::time::Duration;

use serde::{Deserialize, Serialize};

/// The only creation endpoint BAKA ever calls. There is no user-supplied host.
pub const ENDPOINT: &str = "https://pastefy.app/api/v2/paste";

/// Largest source BAKA will hand to pastefy.app. The engine accepts 32 MiB,
/// but an ordinary issue sample is far smaller; a larger file is refused here
/// with a clear message instead of being silently truncated.
pub const MAX_PASTE_BYTES: usize = 8 * 1024 * 1024;

/// A successful upload, as the workspace renders it.
#[derive(Debug, Serialize)]
pub struct SharedPaste {
    /// The paste identifier shown in the URL.
    pub id: String,
    /// The human-readable page link.
    pub url: String,
    /// The raw text link, suitable for an issue attachment.
    pub raw_url: String,
    /// The title pastefy.app stored.
    pub title: String,
}

#[derive(Debug, Serialize)]
struct CreateRequest<'a> {
    title: &'a str,
    content: &'a str,
    visibility: &'a str,
    #[serde(rename = "type")]
    kind: &'a str,
}

#[derive(Debug, Deserialize)]
struct CreateResponse {
    #[serde(default)]
    success: bool,
    #[serde(default)]
    paste: Option<Paste>,
    #[serde(default)]
    exception: Option<String>,
}

#[derive(Debug, Deserialize)]
struct Paste {
    #[serde(default)]
    id: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    encrypted: bool,
    #[serde(default)]
    visibility: String,
}

/// Upload `content` as an unlisted paste and return its links.
pub fn create(title: &str, content: &str) -> Result<SharedPaste, String> {
    if content.trim().is_empty() {
        return Err("there is nothing to upload".into());
    }
    if content.len() > MAX_PASTE_BYTES {
        return Err(format!(
            "the text is {} bytes; the upload limit is {} bytes",
            content.len(),
            MAX_PASTE_BYTES
        ));
    }
    let title = clean_title(title);
    let request = CreateRequest {
        title: &title,
        content,
        visibility: "UNLISTED",
        kind: "PASTE",
    };
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(30))
        .connect_timeout(Duration::from_secs(10))
        // The endpoint is fixed. A redirect could re-send the body to another
        // host, so the creation request never follows one.
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("BAKA/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|e| format!("could not start the upload: {e}"))?;
    let response = client
        .post(ENDPOINT)
        .header(reqwest::header::ACCEPT, "application/json")
        .json(&request)
        .send()
        .map_err(|e| format!("pastefy.app could not be reached: {e}"))?;
    let status = response.status().as_u16();
    let body = read_limited(response)?;
    parse_response(status, &body, &title)
}

/// Read a bounded response. An error page bigger than the cap is not parsed;
/// the status alone is reported.
fn read_limited(response: reqwest::blocking::Response) -> Result<Vec<u8>, String> {
    const MAX_RESPONSE_BYTES: u64 = 256 * 1024;
    let mut reader = response.take(MAX_RESPONSE_BYTES + 1);
    let mut body = Vec::new();
    reader
        .read_to_end(&mut body)
        .map_err(|e| format!("the pastefy.app response could not be read: {e}"))?;
    if body.len() as u64 > MAX_RESPONSE_BYTES {
        return Err("the pastefy.app response was unexpectedly large".into());
    }
    Ok(body)
}

fn parse_response(status: u16, body: &[u8], requested_title: &str) -> Result<SharedPaste, String> {
    let parsed: CreateResponse = serde_json::from_slice(body).unwrap_or(CreateResponse {
        success: false,
        paste: None,
        exception: None,
    });
    if status != 200 || !parsed.success {
        let detail = parsed
            .exception
            .filter(|value| !value.trim().is_empty())
            .unwrap_or_else(|| format!("HTTP {status}"));
        return Err(format!("pastefy.app refused the upload ({detail})"));
    }
    let paste = parsed
        .paste
        .ok_or_else(|| "pastefy.app returned no paste".to_string())?;
    if paste.id.trim().is_empty() || paste.id.len() > 64 {
        return Err("pastefy.app returned an invalid paste identifier".into());
    }
    if paste.encrypted {
        return Err("pastefy.app encrypted the paste unexpectedly".into());
    }
    if !paste.visibility.is_empty() && !paste.visibility.eq_ignore_ascii_case("UNLISTED") {
        return Err(format!(
            "pastefy.app stored the paste as {} instead of unlisted",
            paste.visibility
        ));
    }
    let id = paste.id.trim().to_string();
    if !id
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("pastefy.app returned an invalid paste identifier".into());
    }
    let title = if paste.title.trim().is_empty() {
        requested_title.to_string()
    } else {
        paste.title
    };
    Ok(SharedPaste {
        url: format!("https://pastefy.app/{id}"),
        raw_url: format!("https://pastefy.app/{id}/raw"),
        id,
        title,
    })
}

/// A title is metadata, not source: control characters are removed, the line is
/// flattened and a long name is cut at a character boundary.
fn clean_title(title: &str) -> String {
    let mut out = String::new();
    for ch in title.trim().chars().take(200) {
        if ch.is_control() {
            if ch == '\n' || ch == '\t' {
                out.push(' ');
            }
        } else {
            out.push(ch);
        }
    }
    let out = out.trim().to_string();
    if out.is_empty() {
        "BAKA paste".to_string()
    } else {
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_is_a_fixed_unlisted_paste() {
        let request = CreateRequest {
            title: "sample.lua (input)",
            content: "local x = 1",
            visibility: "UNLISTED",
            kind: "PASTE",
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["visibility"], "UNLISTED");
        assert_eq!(value["type"], "PASTE");
        assert_eq!(value["content"], "local x = 1");
    }

    #[test]
    fn response_links_are_built_from_the_returned_id() {
        let body = br#"{"success":true,"paste":{"id":"TV2oNfpq","title":"Pasted","encrypted":false,"raw_url":"https://evil.test/x","visibility":"UNLISTED"}}"#;
        let paste = parse_response(200, body, "fallback").unwrap();
        assert_eq!(paste.id, "TV2oNfpq");
        assert_eq!(paste.url, "https://pastefy.app/TV2oNfpq");
        assert_eq!(paste.raw_url, "https://pastefy.app/TV2oNfpq/raw");
        assert_eq!(paste.title, "Pasted");
    }

    #[test]
    fn a_refused_upload_keeps_the_service_message() {
        let body = br#"{"success":false,"exception":"ValidationException"}"#;
        let error = parse_response(500, body, "x").unwrap_err();
        assert!(error.contains("ValidationException"), "{error}");
        assert!(!error.contains("local"), "{error}");
    }

    #[test]
    fn an_encrypted_or_missing_paste_is_rejected() {
        let encrypted = br#"{"success":true,"paste":{"id":"abc","encrypted":true}}"#;
        assert!(parse_response(200, encrypted, "x").is_err());
        let empty = br#"{"success":true}"#;
        assert!(parse_response(200, empty, "x").is_err());
    }

    #[test]
    fn a_public_paste_is_rejected() {
        let body = br#"{"success":true,"paste":{"id":"abc","visibility":"PUBLIC"}}"#;
        let error = parse_response(200, body, "x").unwrap_err();
        assert!(error.contains("PUBLIC"), "{error}");
    }

    #[test]
    fn titles_are_flat_and_bounded() {
        assert_eq!(clean_title("  a\nb\tc  "), "a b c");
        assert_eq!(clean_title("   "), "BAKA paste");
        let long = "x".repeat(500);
        assert!(clean_title(&long).chars().count() <= 200);
    }
}

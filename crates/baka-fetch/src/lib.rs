//! Fetching remote Lua and Luau source text with hard safety limits.
//!
//! BAKA never executes a downloaded script. Fetching exists so the CLI and the
//! HTTP API can accept a URL instead of a pasted body, and every fetch is
//! treated as untrusted input from that point on.
//!
//! The client is deliberately small and defensive:
//!
//! * only plain HTTP and HTTPS are allowed, and never with credentials embedded
//!   in the URL,
//! * redirects are followed manually so each hop is re-validated,
//! * hosts that resolve to loopback, private, link-local, multicast or
//!   otherwise non-public addresses are rejected (SSRF protection), and the
//!   checked addresses are pinned for the connection so a DNS answer cannot
//!   change to a blocked address between the check and the dial,
//! * the body is capped before it is fully read,
//! * the response is returned as text only when it really is UTF-8 (or a
//!   documented single-byte fallback), never silently mangled.

use reqwest::blocking::{Client, Response};
use reqwest::header::{ACCEPT, CONTENT_TYPE, LOCATION};
use reqwest::redirect::Policy;
use reqwest::{StatusCode, Url};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::Read;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, ToSocketAddrs};
use std::time::Duration;

/// Limits applied to every fetch.
#[derive(Clone, Debug)]
pub struct FetchConfig {
    /// Maximum accepted body size in bytes.
    pub max_bytes: usize,
    /// Timeout for connecting and for reading the whole body.
    pub timeout: Duration,
    /// Maximum number of redirect hops.
    pub max_redirects: usize,
    /// Maximum URL length in bytes.
    pub max_url_len: usize,
    /// Allow requests to loopback and private networks. Only for local tests.
    pub allow_private_hosts: bool,
    pub user_agent: String,
    /// Whether a non-success status is an error. When false the body is still
    /// returned, with the status preserved.
    pub fail_on_http_error: bool,
}

impl Default for FetchConfig {
    fn default() -> Self {
        Self {
            max_bytes: 8 * 1024 * 1024,
            timeout: Duration::from_secs(20),
            max_redirects: 5,
            max_url_len: 4096,
            allow_private_hosts: false,
            user_agent: concat!("BAKA/", env!("CARGO_PKG_VERSION")).to_string(),
            fail_on_http_error: true,
        }
    }
}

/// Why a fetch did not produce usable text.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum FetchError {
    InvalidUrl { message: String },
    UnsupportedScheme { scheme: String },
    BlockedHost { host: String, reason: String },
    TooLarge { limit: usize },
    TooManyRedirects { limit: usize },
    Http { status: u16, url: String },
    Network { message: String },
    Decode { message: String },
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            FetchError::InvalidUrl { message } => write!(f, "invalid URL: {message}"),
            FetchError::UnsupportedScheme { scheme } => {
                write!(f, "unsupported URL scheme '{scheme}': only http and https are allowed")
            }
            FetchError::BlockedHost { host, reason } => write!(f, "refusing to fetch {host}: {reason}"),
            FetchError::TooLarge { limit } => write!(f, "response exceeds the {limit} byte limit"),
            FetchError::TooManyRedirects { limit } => write!(f, "more than {limit} redirects"),
            FetchError::Http { status, url } => write!(f, "HTTP {status} for {url}"),
            FetchError::Network { message } => write!(f, "network error: {message}"),
            FetchError::Decode { message } => write!(f, "could not decode the response: {message}"),
        }
    }
}

impl std::error::Error for FetchError {}

/// Text encoding that was used to decode the body.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TextEncoding {
    Utf8,
    /// UTF-8 after removing a leading byte order mark.
    Utf8Bom,
    /// Single-byte Latin-1 fallback for legacy Lua files.
    Latin1,
}

/// A successfully fetched document.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FetchedDocument {
    /// URL as requested.
    pub requested_url: String,
    /// URL after redirects.
    pub final_url: String,
    pub status: u16,
    pub content_type: Option<String>,
    pub encoding: TextEncoding,
    /// Decoded source text.
    pub source: String,
    /// Number of bytes actually read from the body.
    pub bytes: usize,
    /// Lowercase hex SHA-256 of the raw body.
    pub sha256: String,
    /// Every redirect hop, in order.
    pub redirects: Vec<String>,
}

/// Fetch a URL and return its textual body.
///
/// Blocking by design: call this from a worker thread, never from inside an
/// asynchronous runtime.
pub fn fetch(url: &str, config: &FetchConfig) -> Result<FetchedDocument, FetchError> {
    let (mut current, mut pinned) = validate_target(url, config)?;
    let mut redirects = Vec::new();
    loop {
        let client = build_client(config, &current, pinned.as_deref())?;
        let response = request(&client, &current)?;
        let status = response.status();
        if status.is_redirection() {
            if redirects.len() >= config.max_redirects {
                return Err(FetchError::TooManyRedirects { limit: config.max_redirects });
            }
            let location = response
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| FetchError::InvalidUrl {
                    message: format!("HTTP {} redirect without a usable Location header", status.as_u16()),
                })?;
            let next = current.join(location).map_err(|e| FetchError::InvalidUrl { message: e.to_string() })?;
            redirects.push(next.to_string());
            let (validated, next_pinned) = validate_target(next.as_str(), config)?;
            current = validated;
            pinned = next_pinned;
            continue;
        }

        let content_type = response
            .headers()
            .get(CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_string());

        if !status.is_success() && config.fail_on_http_error {
            return Err(FetchError::Http { status: status.as_u16(), url: current.to_string() });
        }

        let body = read_capped(response, config.max_bytes)?;
        let (source, encoding) = decode_text(&body)?;
        return Ok(FetchedDocument {
            requested_url: url.to_string(),
            final_url: current.to_string(),
            status: status.as_u16(),
            content_type,
            encoding,
            source,
            bytes: body.len(),
            sha256: hex(&Sha256::digest(&body)),
            redirects,
        });
    }
}

/// Build the client for one hop. The validated host is pinned to the
/// addresses that passed the private-range check, so the connection reuses the
/// checked answer instead of resolving the name a second time.
fn build_client(
    config: &FetchConfig,
    url: &Url,
    pinned: Option<&[SocketAddr]>,
) -> Result<Client, FetchError> {
    let mut builder = Client::builder()
        .redirect(Policy::none())
        .timeout(config.timeout)
        .user_agent(config.user_agent.clone());
    if let (Some(addrs), Some(host)) = (pinned, url.host_str()) {
        builder = builder.resolve_to_addrs(host, addrs);
    }
    builder
        .build()
        .map_err(|e| FetchError::Network { message: e.to_string() })
}

fn request(client: &Client, url: &Url) -> Result<Response, FetchError> {
    client
        .get(url.clone())
        .header(ACCEPT, "text/plain, application/lua, text/x-lua, */*;q=0.5")
        .send()
        .map_err(|e| FetchError::Network { message: describe_reqwest(&e) })
}

fn describe_reqwest(e: &reqwest::Error) -> String {
    if e.is_timeout() {
        "the request timed out".to_string()
    } else if e.is_connect() {
        format!("could not connect: {e}")
    } else if e.is_decode() {
        format!("could not decode the response body: {e}")
    } else {
        e.to_string()
    }
}

/// Reject anything that is not a plain public HTTP(S) resource.
pub fn validate_url(raw: &str, config: &FetchConfig) -> Result<Url, FetchError> {
    validate_target(raw, config).map(|(url, _)| url)
}

/// Validate one hop and return the addresses that passed the check. The caller
/// pins them for the connection, so a second DNS answer cannot redirect the
/// dial into a blocked network after validation.
fn validate_target(
    raw: &str,
    config: &FetchConfig,
) -> Result<(Url, Option<Vec<SocketAddr>>), FetchError> {
    if raw.len() > config.max_url_len {
        return Err(FetchError::InvalidUrl {
            message: format!("URL is longer than {} bytes", config.max_url_len),
        });
    }
    if raw.chars().any(|c| c.is_control() || c == '\u{0}') {
        return Err(FetchError::InvalidUrl { message: "URL contains control characters".into() });
    }
    let url = Url::parse(raw.trim()).map_err(|e| FetchError::InvalidUrl { message: e.to_string() })?;
    match url.scheme() {
        "http" | "https" => {}
        other => return Err(FetchError::UnsupportedScheme { scheme: other.to_string() }),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(FetchError::InvalidUrl {
            message: "credentials in URLs are not accepted".into(),
        });
    }
    let host = url.host_str().ok_or_else(|| FetchError::InvalidUrl { message: "URL has no host".into() })?;
    if host.eq_ignore_ascii_case("localhost") && !config.allow_private_hosts {
        return Err(FetchError::BlockedHost { host: host.to_string(), reason: "loopback host".into() });
    }
    // An IP literal is dialled exactly as written, so there is nothing to pin.
    let is_literal = host.starts_with('[') || host.parse::<IpAddr>().is_ok();
    let mut pinned = Vec::new();
    if !config.allow_private_hosts {
        let port = url.port_or_known_default().unwrap_or(80);
        let addresses: Vec<SocketAddr> = (host, port)
            .to_socket_addrs()
            .map_err(|e| FetchError::BlockedHost {
                host: host.to_string(),
                reason: format!("could not resolve the host: {e}"),
            })?
            .collect();
        if addresses.is_empty() {
            return Err(FetchError::BlockedHost {
                host: host.to_string(),
                reason: "the host did not resolve to any address".into(),
            });
        }
        for addr in &addresses {
            if let Some(reason) = blocked_reason(addr.ip()) {
                return Err(FetchError::BlockedHost { host: host.to_string(), reason });
            }
        }
        if !is_literal {
            pinned = addresses;
        }
    }
    Ok((url, if pinned.is_empty() { None } else { Some(pinned) }))
}

/// Non-public address classes that must never be reached by a fetch.
pub fn blocked_reason(ip: IpAddr) -> Option<String> {
    match ip {
        IpAddr::V4(v4) => blocked_v4(v4),
        IpAddr::V6(v6) => {
            if let Some(v4) = embedded_v4(v6) {
                return blocked_v4(v4);
            }
            let seg = v6.segments();
            if v6.is_loopback() {
                Some("loopback address".into())
            } else if v6.is_unspecified() {
                Some("unspecified address".into())
            } else if v6.is_multicast() {
                Some("multicast address".into())
            } else if seg[0] & 0xfe00 == 0xfc00 {
                Some("unique-local address".into())
            } else if seg[0] & 0xffc0 == 0xfe80 {
                Some("link-local address".into())
            } else if seg[0] == 0x2001 && seg[1] == 0x0db8 {
                Some("documentation address".into())
            } else {
                None
            }
        }
    }
}

fn blocked_v4(ip: Ipv4Addr) -> Option<String> {
    let o = ip.octets();
    let reason = if ip.is_loopback() {
        "loopback address"
    } else if ip.is_private() {
        "private address"
    } else if ip.is_link_local() {
        "link-local address"
    } else if ip.is_unspecified() {
        "unspecified address"
    } else if ip.is_broadcast() {
        "broadcast address"
    } else if ip.is_multicast() {
        "multicast address"
    } else if o[0] == 0 {
        "reserved 0.0.0.0/8 address"
    } else if o[0] == 100 && (64..128).contains(&o[1]) {
        "carrier-grade NAT address"
    } else if o[0] == 192 && o[1] == 0 && o[2] == 0 {
        "reserved 192.0.0.0/24 address"
    } else if o[0] == 198 && (o[1] == 18 || o[1] == 19) {
        "benchmarking address"
    } else if o[0] >= 240 {
        "reserved address"
    } else {
        return None;
    };
    Some(reason.to_string())
}

fn embedded_v4(v6: Ipv6Addr) -> Option<Ipv4Addr> {
    let seg = v6.segments();
    // ::ffff:a.b.c.d and ::a.b.c.d
    if seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 {
        if seg[5] == 0xffff || seg[5] == 0 {
            let o = [
                (seg[6] >> 8) as u8,
                (seg[6] & 0xff) as u8,
                (seg[7] >> 8) as u8,
                (seg[7] & 0xff) as u8,
            ];
            return Some(Ipv4Addr::new(o[0], o[1], o[2], o[3]));
        }
    }
    if seg[0] == 0x0064 && seg[1] == 0xff9b {
        // 64:ff9b::/96 NAT64
        let o = [
            (seg[6] >> 8) as u8,
            (seg[6] & 0xff) as u8,
            (seg[7] >> 8) as u8,
            (seg[7] & 0xff) as u8,
        ];
        return Some(Ipv4Addr::new(o[0], o[1], o[2], o[3]));
    }
    None
}

fn read_capped(mut response: Response, limit: usize) -> Result<Vec<u8>, FetchError> {
    if let Some(len) = response.content_length() {
        if len as usize > limit {
            return Err(FetchError::TooLarge { limit });
        }
    }
    let mut body = Vec::new();
    let read = response
        .by_ref()
        .take(limit as u64 + 1)
        .read_to_end(&mut body)
        .map_err(|e| FetchError::Network { message: e.to_string() })?;
    if read > limit || body.len() > limit {
        return Err(FetchError::TooLarge { limit });
    }
    Ok(body)
}

/// UTF-8 is required; a byte-order mark is stripped. Text that is not valid
/// UTF-8 is decoded as Latin-1 and reported as such, which is what legacy Lua
/// 5.1 files in the wild actually are.
pub fn decode_text(body: &[u8]) -> Result<(String, TextEncoding), FetchError> {
    let stripped = body.strip_prefix(&[0xEF, 0xBB, 0xBF]);
    let data = stripped.unwrap_or(body);
    if data.contains(&0) {
        return Err(FetchError::Decode { message: "the response contains NUL bytes and is not text".into() });
    }
    match std::str::from_utf8(data) {
        Ok(text) => Ok((text.to_string(), if stripped.is_some() { TextEncoding::Utf8Bom } else { TextEncoding::Utf8 })),
        Err(_) => {
            let text: String = data.iter().map(|b| *b as char).collect();
            Ok((text, TextEncoding::Latin1))
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// A short human label for a resolved document.
pub fn describe(doc: &FetchedDocument) -> String {
    format!(
        "{} -> {} (HTTP {}, {}, {} bytes)",
        doc.requested_url,
        doc.final_url,
        doc.status,
        match doc.encoding {
            TextEncoding::Utf8 => "utf-8",
            TextEncoding::Utf8Bom => "utf-8 with BOM",
            TextEncoding::Latin1 => "latin-1",
        },
        doc.bytes
    )
}

/// Convenience used by callers that treat a non-2xx response as a body to show.
pub fn status_is_error(status: u16) -> bool {
    !(200..300).contains(&status)
}

#[allow(dead_code)]
fn _status_type_check(s: StatusCode) -> u16 {
    s.as_u16()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::thread;

    /// A host that cannot resolve is still reachable through the pinned
    /// address, which proves the connection reuses the checked answer instead
    /// of asking DNS again (the DNS-rebinding window).
    #[test]
    fn a_pinned_host_bypasses_dns_rebinding() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
        let addr = listener.local_addr().expect("addr");
        let handle = thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let mut buf = [0u8; 1024];
                let _ = stream.read(&mut buf);
                let _ = stream.write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok",
                );
            }
        });
        let config = FetchConfig {
            allow_private_hosts: true,
            timeout: Duration::from_secs(5),
            ..FetchConfig::default()
        };
        // .invalid is guaranteed never to resolve; only the pin can route it.
        let url = Url::parse(&format!("http://baka-pinned.invalid:{}/x", addr.port()))
            .expect("url");
        let client = build_client(&config, &url, Some(&[addr])).expect("client");
        let response = request(&client, &url).expect("pinned request");
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.text().expect("body"), "ok");
        let _ = handle.join();
    }

    #[test]
    fn the_private_host_guard_still_resolves_and_rejects() {
        let config = FetchConfig::default();
        let err = validate_url("http://127.0.0.1/x", &config).expect_err("must fail");
        assert!(matches!(err, FetchError::BlockedHost { .. }));
    }
}

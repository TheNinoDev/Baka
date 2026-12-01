use baka_fetch::{decode_text, fetch, validate_url, FetchConfig, FetchError, TextEncoding};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::thread;
use std::time::Duration;

fn test_config() -> FetchConfig {
    FetchConfig {
        allow_private_hosts: true,
        timeout: Duration::from_secs(5),
        ..FetchConfig::default()
    }
}

/// Minimal deterministic HTTP/1.1 server. It answers a fixed set of paths and
/// stops once the listener is dropped.
fn serve(requests: usize) -> (String, thread::JoinHandle<()>) {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind");
    let addr = listener.local_addr().expect("addr");
    let handle = thread::spawn(move || {
        for stream in listener.incoming().take(requests) {
            if let Ok(mut stream) = stream {
                let _ = respond(&mut stream);
            }
        }
    });
    (format!("http://{addr}"), handle)
}

fn respond(stream: &mut TcpStream) -> std::io::Result<()> {
    let mut buf = [0u8; 4096];
    let read = stream.read(&mut buf)?;
    let request = String::from_utf8_lossy(&buf[..read]);
    let path = request.split_whitespace().nth(1).unwrap_or("/").to_string();
    let (status, headers, body): (&str, Vec<(&str, String)>, Vec<u8>) = match path.as_str() {
        "/plain" => ("200 OK", Vec::new(), b"return 1 + 1".to_vec()),
        "/redirect" => ("302 Found", vec![("Location", "/plain".to_string())], Vec::new()),
        "/redirect2" => ("301 Moved", vec![("Location", "/redirect".to_string())], Vec::new()),
        "/loop" => ("302 Found", vec![("Location", "/loop".to_string())], Vec::new()),
        "/big" => ("200 OK", Vec::new(), vec![b'x'; 4096]),
        "/latin1" => ("200 OK", Vec::new(), vec![b'c', 0xE4, b't']),
        "/nul" => ("200 OK", Vec::new(), vec![b'a', 0, b'b']),
        "/missing" => ("404 Not Found", Vec::new(), b"nope".to_vec()),
        _ => ("200 OK", Vec::new(), b"return 42".to_vec()),
    };
    let mut out = format!("HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n", body.len());
    for (k, v) in headers {
        out.push_str(&format!("{k}: {v}\r\n"));
    }
    out.push_str("\r\n");
    stream.write_all(out.as_bytes())?;
    stream.write_all(&body)?;
    stream.flush()
}

#[test]
fn fetches_plain_text() {
    let (base, server) = serve(1);
    let doc = fetch(&format!("{base}/plain"), &test_config()).expect("fetch");
    assert_eq!(doc.source, "return 1 + 1");
    assert_eq!(doc.status, 200);
    assert_eq!(doc.encoding, TextEncoding::Utf8);
    assert_eq!(doc.bytes, "return 1 + 1".len());
    assert_eq!(doc.sha256.len(), 64);
    assert!(doc.redirects.is_empty());
    server.join().unwrap();
}

#[test]
fn follows_and_records_redirects() {
    let (base, server) = serve(3);
    let doc = fetch(&format!("{base}/redirect2"), &test_config()).expect("fetch");
    assert_eq!(doc.source, "return 1 + 1");
    assert_eq!(doc.redirects.len(), 2, "{:?}", doc.redirects);
    assert!(doc.final_url.ends_with("/plain"));
    server.join().unwrap();
}

#[test]
fn redirect_loops_are_bounded() {
    // Initial request plus two followed hops; the third hop is refused.
    let (base, server) = serve(3);
    let mut config = test_config();
    config.max_redirects = 2;
    let err = fetch(&format!("{base}/loop"), &config).expect_err("must fail");
    assert!(matches!(err, FetchError::TooManyRedirects { limit: 2 }), "{err:?}");
    server.join().unwrap();
}

#[test]
fn body_size_is_capped() {
    let (base, server) = serve(1);
    let mut config = test_config();
    config.max_bytes = 64;
    let err = fetch(&format!("{base}/big"), &config).expect_err("must fail");
    assert!(matches!(err, FetchError::TooLarge { limit: 64 }), "{err:?}");
    server.join().unwrap();
}

#[test]
fn private_hosts_are_rejected_by_default() {
    let (base, _server) = serve(0);
    let err = fetch(&format!("{base}/plain"), &FetchConfig::default()).expect_err("must fail");
    assert!(matches!(err, FetchError::BlockedHost { .. }), "{err:?}");
}

#[test]
fn credentials_in_urls_are_rejected() {
    let err = validate_url("http://user:pass@example.com/x", &FetchConfig::default()).expect_err("must fail");
    assert!(matches!(err, FetchError::InvalidUrl { .. }), "{err:?}");
}

#[test]
fn non_http_schemes_are_rejected() {
    for url in ["file:///etc/passwd", "ftp://example.com/a", "data:text/plain,hi"] {
        let err = validate_url(url, &FetchConfig::default()).expect_err("must fail");
        assert!(matches!(err, FetchError::UnsupportedScheme { .. }), "{url}: {err:?}");
    }
}

#[test]
fn http_errors_are_reported() {
    let (base, server) = serve(1);
    let err = fetch(&format!("{base}/missing"), &test_config()).expect_err("must fail");
    assert!(matches!(err, FetchError::Http { status: 404, .. }), "{err:?}");
    server.join().unwrap();
}

#[test]
fn http_errors_can_be_returned_with_body() {
    let (base, server) = serve(1);
    let mut config = test_config();
    config.fail_on_http_error = false;
    let doc = fetch(&format!("{base}/missing"), &config).expect("fetch");
    assert_eq!(doc.status, 404);
    assert_eq!(doc.source, "nope");
    server.join().unwrap();
}

#[test]
fn latin1_fallback_is_reported() {
    let (base, server) = serve(1);
    let doc = fetch(&format!("{base}/latin1"), &test_config()).expect("fetch");
    assert_eq!(doc.encoding, TextEncoding::Latin1);
    assert_eq!(doc.source, "c\u{e4}t");
    server.join().unwrap();
}

#[test]
fn nul_bytes_are_rejected_as_binary() {
    let (base, server) = serve(1);
    let err = fetch(&format!("{base}/nul"), &test_config()).expect_err("must fail");
    assert!(matches!(err, FetchError::Decode { .. }), "{err:?}");
    server.join().unwrap();
}

#[test]
fn bom_is_stripped() {
    let (text, encoding) = decode_text(&[0xEF, 0xBB, 0xBF, b'r', b'e', b't']).unwrap();
    assert_eq!(text, "ret");
    assert_eq!(encoding, TextEncoding::Utf8Bom);
}

#[test]
fn blocked_address_classes() {
    use std::net::IpAddr;
    for ip in [
        "127.0.0.1", "10.1.2.3", "192.168.0.1", "169.254.1.1", "0.0.0.0", "100.64.0.1",
        "198.18.0.1", "224.0.0.1", "::1", "::", "fe80::1", "fd00::1", "::ffff:127.0.0.1",
    ] {
        let parsed: IpAddr = ip.parse().unwrap();
        assert!(baka_fetch::blocked_reason(parsed).is_some(), "{ip} should be blocked");
    }
    for ip in ["1.1.1.1", "8.8.8.8", "2606:4700:4700::1111"] {
        let parsed: IpAddr = ip.parse().unwrap();
        assert!(baka_fetch::blocked_reason(parsed).is_none(), "{ip} should be allowed");
    }
}

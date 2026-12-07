use serde_json::{json, Value};
use std::time::Duration;

async fn spawn() -> String {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(
            listener,
            baka_api::router().into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .expect("serve");
    });
    format!("http://{addr}")
}

async fn post(base: &str, path: &str, body: Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}/api/v1{path}"))
        .json(&body)
        .send()
        .await
        .expect("request");
    let status = response.status().as_u16();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

async fn get(base: &str, path: &str) -> (u16, Value) {
    let response = reqwest::get(format!("{base}/api/v1{path}")).await.expect("request");
    let status = response.status().as_u16();
    let value = response.json().await.unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn health_and_capabilities() {
    let base = spawn().await;
    let (status, body) = get(&base, "/health").await;
    assert_eq!(status, 200);
    assert_eq!(body["status"], "ok");
    assert_eq!(body["engine"], "baka");

    let (status, body) = get(&base, "/capabilities").await;
    assert_eq!(status, 200);
    let caps = body["capabilities"].as_array().expect("capabilities array");
    assert!(caps.iter().any(|c| c["id"] == "vm" && c["support"] == "partial"));
    assert!(caps
        .iter()
        .any(|c| c["id"] == "vm-lifting" && c["support"] == "partial"));
    assert!(caps.iter().any(|c| c["id"] == "verification" && c["support"] == "supported"));
    assert!(body["formats"].as_array().unwrap().iter().any(|f| f == "luau"));
}

#[tokio::test]
async fn update_apply_requires_json_content_type() {
    // The guard runs before any network access, so this test is offline-safe.
    let base = spawn().await;
    let response = reqwest::Client::new()
        .post(format!("{base}/api/v1/update/apply"))
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 415);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "update/unsupported-media-type");
}

#[tokio::test]
async fn update_apply_refuses_foreign_hosts_and_origins() {
    let base = spawn().await;
    let client = reqwest::Client::new();

    // A DNS-rebinding page keeps its own host name in the Host header even
    // after it resolves to 127.0.0.1.
    let response = client
        .post(format!("{base}/api/v1/update/apply"))
        .header("Host", "evil.test:8787")
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 403);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "update/forbidden-host");

    // A LAN-bound server must not accept an install from a remote caller that
    // copies a private address into Host.
    let response = client
        .post(format!("{base}/api/v1/update/apply"))
        .header("Host", "192.168.1.10:8787")
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 403);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "update/forbidden-host");

    // A cross-origin form or script cannot borrow the local host either.
    let response = client
        .post(format!("{base}/api/v1/update/apply"))
        .header("Origin", "http://evil.test")
        .header("Content-Type", "application/json")
        .body("{}")
        .send()
        .await
        .expect("request");
    assert_eq!(response.status().as_u16(), 403);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "update/forbidden-origin");
}

#[tokio::test]
async fn deobfuscates_and_verifies() {
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/deobfuscate",
        json!({ "source": "local a = 2 * 3 + 4\nreturn a\n" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "verified", "{body}");
    assert_eq!(body["ok"], true);
    assert!(body["code"].as_str().unwrap().contains("10"));
    assert_eq!(body["verification"]["status"], "verified");
}

#[tokio::test]
async fn invalid_input_is_reported_with_a_diagnostic() {
    let base = spawn().await;
    let (status, body) = post(&base, "/deobfuscate", json!({ "source": "return )" })).await;
    assert_eq!(status, 200);
    assert_eq!(body["status"], "error");
    assert_eq!(body["ok"], false);
    assert_eq!(body["diagnostics"]["items"][0]["code"], "parse/invalid-syntax");
}

#[tokio::test]
async fn rejects_invalid_options() {
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/deobfuscate",
        json!({ "source": "return 1", "options": { "mode": "turbo" } }),
    )
    .await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "options/mode");
}

#[tokio::test]
async fn analyzes_structure() {
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/analyze",
        json!({ "source": "local function f(x) return x + 1 end\nreturn f(1)" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["ok"], true);
    assert_eq!(body["report"]["functions"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn verify_endpoint_detects_a_change() {
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/verify",
        json!({ "original": "return 1 + 1", "generated": "return 1 + 2" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "mismatch");
    assert!(body["mismatched_cases"].as_u64().unwrap() >= 1, "{body}");
}

#[tokio::test]
async fn verify_endpoint_accepts_equivalent_code() {
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/verify",
        json!({ "original": "return 1 + 1", "generated": "return 2" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "verified");
}

#[tokio::test]
async fn sandbox_endpoint_runs_without_touching_the_host() {
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/run",
        json!({ "source": "print('hi') return 2 + 3" }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "completed");
    assert_eq!(body["returns"][0], "5");
}

#[tokio::test]
async fn sandbox_endpoint_reports_failure_location_and_traceback() {
    // The GUI renders these three fields; dropping them would make a failure
    // in a minified one-line script impossible to locate. The API has to keep
    // serializing them for that render to exist at all.
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/run",
        json!({
            "source": "local t\nreturn t.x\n",
            "options": { "trace": "summary" }
        }),
    )
    .await;
    assert_eq!(status, 200, "{body}");
    assert_eq!(body["status"], "error", "{body}");
    assert_eq!(body["error_line"], 2, "{body}");
    assert!(body["error_column"].as_u64().unwrap() > 0, "{body}");
    assert!(
        !body["traceback"].as_array().unwrap().is_empty(),
        "{body}"
    );
}

#[tokio::test]
async fn fetch_endpoint_blocks_local_files() {
    let base = spawn().await;
    let (status, body) = post(&base, "/fetch", json!({ "url": "file:///etc/passwd" })).await;
    assert_eq!(status, 400);
    assert_eq!(body["error"]["code"], "fetch/unsupported-scheme");
}

#[tokio::test]
async fn unknown_api_route_is_json_404() {
    let base = spawn().await;
    let response = reqwest::get(format!("{base}/api/v1/nope")).await.expect("request");
    assert_eq!(response.status().as_u16(), 404);
    let body: Value = response.json().await.expect("json");
    assert_eq!(body["error"]["code"], "api/unknown");
}

#[tokio::test]
async fn workspace_is_served_from_the_binary() {
    let base = spawn().await;
    let html = reqwest::get(format!("{base}/")).await.expect("index").text().await.unwrap();
    assert!(html.contains("BAKA"), "{html}");
    let css = reqwest::get(format!("{base}/app.css")).await.expect("css").text().await.unwrap();
    assert!(css.contains("--bg"), "{css}");
    let js = reqwest::get(format!("{base}/app.js")).await.expect("js").text().await.unwrap();
    assert!(js.contains("startJob"), "{js}");
}

#[tokio::test]
async fn workspace_brand_assets_are_served_from_the_binary() {
    let base = spawn().await;
    let logo = reqwest::get(format!("{base}/logo.svg")).await.expect("logo");
    assert_eq!(
        logo.headers()["content-type"].to_str().expect("logo type"),
        "image/svg+xml"
    );
    let logo = logo.text().await.expect("logo body");
    assert!(logo.starts_with("<svg"), "{logo}");
    assert!(logo.contains("#ec6a10"), "the brand arrow colour is missing");

    // favicon.ico is the same brand mark, so a browser that skips the SVG link
    // does not fall back to the single-page index.
    let favicon = reqwest::get(format!("{base}/favicon.ico")).await.expect("favicon");
    assert_eq!(
        favicon.headers()["content-type"].to_str().expect("favicon type"),
        "image/svg+xml"
    );

    let font = reqwest::get(format!("{base}/baka-sans.ttf")).await.expect("font");
    assert_eq!(
        font.headers()["content-type"].to_str().expect("font type"),
        "font/ttf"
    );
    let font = font.bytes().await.expect("font body");
    assert!(
        font.starts_with(&[0x00, 0x01, 0x00, 0x00]),
        "the served brand font is not a TrueType file"
    );
    assert!(font.len() > 10_000, "the served brand font is truncated");
}

#[tokio::test]
async fn job_reports_progress_and_result() {
    let base = spawn().await;
    let (status, created) = post(
        &base,
        "/jobs",
        json!({
            "kind": "deobfuscate",
            "source": "local x = 6 * 7\nreturn x\n",
            "filename": "sample.lua"
        }),
    )
    .await;
    assert_eq!(status, 202, "{created}");
    let id = created["id"].as_str().expect("job id").to_string();

    let mut done = false;
    let mut saw_progress = false;
    for _ in 0..200 {
        let (status, snapshot) = get(&base, &format!("/jobs/{id}")).await;
        assert_eq!(status, 200);
        if snapshot["events"].as_array().map(|a| a.len()).unwrap_or(0) > 1 {
            saw_progress = true;
        }
        if snapshot["state"] == "done" {
            assert_eq!(snapshot["result"]["status"], "verified");
            assert!(snapshot["result"]["code"].as_str().unwrap().contains("42"));
            done = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(done, "job did not finish");
    assert!(saw_progress, "no progress events were recorded");

    let (status, _) = get(&base, "/jobs/does-not-exist").await;
    assert_eq!(status, 404);
}

#[tokio::test]
async fn job_rejects_mismatched_kinds() {
    let base = spawn().await;
    let (status, body) = post(&base, "/jobs", json!({ "kind": "explode", "source": "return 1" })).await;
    assert_eq!(status, 422, "{body}");
}


async fn spawn_with(state: baka_api::AppState) -> String {
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    tokio::spawn(async move {
        axum::serve(listener, baka_api::router_with_state(state)).await.expect("serve");
    });
    format!("http://{addr}")
}

#[tokio::test]
async fn ambiguous_source_and_url_is_rejected() {
    let base = spawn().await;
    let (status, body) = post(
        &base,
        "/deobfuscate",
        json!({ "source": "return 1", "url": "https://example.com/a.lua" }),
    )
    .await;
    assert_eq!(status, 400, "{body}");
    assert_eq!(body["error"]["code"], "request/ambiguous");
}

#[tokio::test]
async fn engine_refuses_more_requests_than_it_can_run() {
    // A zero-permit state models a fully occupied engine. The API must refuse
    // instead of queueing unbounded blocking work.
    let base = spawn_with(baka_api::AppState::with_concurrency(0)).await;
    for path in ["/deobfuscate", "/analyze", "/run"] {
        let (status, body) = post(&base, path, json!({ "source": "return 1" })).await;
        assert_eq!(status, 429, "{path}: {body}");
        assert_eq!(body["error"]["code"], "server/busy", "{path}: {body}");
    }
    let (status, body) = post(
        &base,
        "/verify",
        json!({ "original": "return 1", "generated": "return 1" }),
    )
    .await;
    assert_eq!(status, 429, "{body}");
}

#[tokio::test]
async fn workspace_sets_defensive_headers() {
    let base = spawn().await;
    let response = reqwest::get(format!("{base}/")).await.expect("index");
    let headers = response.headers();
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(headers["x-frame-options"], "DENY");
    assert_eq!(headers["referrer-policy"], "no-referrer");
    let csp = headers["content-security-policy"].to_str().expect("csp");
    assert!(csp.contains("default-src 'self'"), "{csp}");
    assert!(csp.contains("frame-ancestors 'none'"), "{csp}");
    assert!(csp.contains("script-src 'self'"), "{csp}");
}

#[tokio::test]
async fn job_pool_runs_several_jobs() {
    let base = spawn().await;
    let mut ids = Vec::new();
    for _ in 0..3 {
        let (status, created) = post(
            &base,
            "/jobs",
            json!({
                "kind": "deobfuscate",
                "source": "local x = 6 * 7\nreturn x\n",
                "options": { "verify": false }
            }),
        )
        .await;
        assert_eq!(status, 202, "{created}");
        ids.push(created["id"].as_str().expect("job id").to_string());
    }
    for id in ids {
        let mut done = false;
        for _ in 0..400 {
            let (status, snapshot) = get(&base, &format!("/jobs/{id}")).await;
            assert_eq!(status, 200);
            if snapshot["state"] == "done" {
                assert_eq!(snapshot["result"]["status"], "unverified");
                assert!(snapshot["result"]["code"].as_str().unwrap().contains("42"));
                done = true;
                break;
            }
            if snapshot["state"] == "error" {
                panic!("job {id} failed: {snapshot}");
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(done, "job {id} did not finish");
    }
}

#[tokio::test]
async fn bearer_token_protects_every_api_route_but_health() {
    let base = spawn_with(
        baka_api::AppState::new().with_token(Some("s3cret-token".into())),
    )
    .await;
    let client = reqwest::Client::new();

    // Liveness stays open so a supervisor needs no secret.
    let health = client
        .get(format!("{base}/api/v1/health"))
        .send()
        .await
        .expect("health");
    assert_eq!(health.status().as_u16(), 200);
    let body: Value = health.json().await.expect("health json");
    assert_eq!(body["auth_required"], true);

    let missing = client
        .post(format!("{base}/api/v1/deobfuscate"))
        .json(&json!({ "source": "return 1" }))
        .send()
        .await
        .expect("request");
    assert_eq!(missing.status().as_u16(), 401);
    assert_eq!(missing.headers()["www-authenticate"], "Bearer");
    let body: Value = missing.json().await.expect("json");
    assert_eq!(body["error"]["code"], "auth/required");

    let wrong = client
        .post(format!("{base}/api/v1/deobfuscate"))
        .bearer_auth("not-the-token")
        .json(&json!({ "source": "return 1" }))
        .send()
        .await
        .expect("request");
    assert_eq!(wrong.status().as_u16(), 401);
    let body: Value = wrong.json().await.expect("json");
    assert_eq!(body["error"]["code"], "auth/invalid");

    let allowed = client
        .post(format!("{base}/api/v1/deobfuscate"))
        .bearer_auth("s3cret-token")
        .json(&json!({ "source": "return 1" }))
        .send()
        .await
        .expect("request");
    assert_eq!(allowed.status().as_u16(), 200);
    let body: Value = allowed.json().await.expect("json");
    assert_eq!(body["status"], "verified");
}

#[tokio::test]
async fn engine_request_timeout_is_reported() {
    let base = spawn_with(
        baka_api::AppState::new().with_request_timeout(Some(Duration::ZERO)),
    )
    .await;
    let (status, body) = post(
        &base,
        "/deobfuscate",
        json!({ "source": "local a = 2 * 3 + 4\nreturn a\n" }),
    )
    .await;
    assert_eq!(status, 504, "{body}");
    assert_eq!(body["error"]["code"], "server/timeout");
}

#[tokio::test]
async fn cancelling_an_unknown_or_finished_job_is_reported() {
    let base = spawn().await;
    let (status, body) = post(&base, "/jobs/nope/cancel", json!({})).await;
    assert_eq!(status, 404, "{body}");
    assert_eq!(body["error"]["code"], "job/unknown");

    let (status, created) = post(
        &base,
        "/jobs",
        json!({
            "kind": "deobfuscate",
            "source": "return 1",
            "options": { "verify": false }
        }),
    )
    .await;
    assert_eq!(status, 202, "{created}");
    let id = created["id"].as_str().expect("job id").to_string();
    let mut finished = false;
    for _ in 0..200 {
        let (_, snapshot) = get(&base, &format!("/jobs/{id}")).await;
        if snapshot["state"] == "done" {
            finished = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    assert!(finished, "job did not finish");

    let (status, body) = post(&base, &format!("/jobs/{id}/cancel"), json!({})).await;
    assert_eq!(status, 409, "{body}");
    assert_eq!(body["error"]["code"], "job/finished");
}

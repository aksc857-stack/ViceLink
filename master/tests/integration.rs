// SPDX-License-Identifier: GPL-3.0-or-later
//! Integration tests for `vicelink-master` HTTP API using `MockClock`.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use serde_json::{Value, json};
use tower::ServiceExt;

use vicelink_master::http::SERVER_SECRET_HEADER;
use vicelink_master::model::{HealthResponse, HeartbeatResponse, ServerListResponse};
use vicelink_master::{AppState, Config, MockClock, TrustedProxy, build_router};

fn make_app(config: Config) -> (Router, Arc<MockClock>, Arc<AppState>) {
    let clock = Arc::new(MockClock::new(1_700_000_000));
    let state = AppState::new(config, clock.clone());
    let router = build_router(state.clone());
    (router, clock, state)
}

fn server_id(n: u32) -> String {
    format!("{n:032x}")
}

fn sample_heartbeat(id: &str, secret: &str) -> Value {
    json!({
        "server_id": id,
        "secret": secret,
        "name": "Los Santos Free Roam",
        "host_name": "Franklin",
        "players": 4,
        "max_players": 16,
        "mp_version": "1.0.0",
        "proto_version": 3,
        "address": "https://bright-apple-1234.trycloudflare.com",
        "uses_tunnel": true,
        "region": "US-East"
    })
}

async fn send_req(
    router: &Router,
    method: Method,
    uri: &str,
    peer_ip: &str,
    headers: &[(&str, &str)],
    body: Option<Value>,
) -> (StatusCode, axum::http::HeaderMap, Vec<u8>) {
    let mut builder = Request::builder().method(method).uri(uri);
    for (k, v) in headers {
        builder = builder.header(*k, *v);
    }
    let req_body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut req = builder.body(req_body).unwrap();
    let peer: SocketAddr = SocketAddr::new(peer_ip.parse::<IpAddr>().unwrap(), 41234);
    req.extensions_mut().insert(ConnectInfo(peer));

    let resp = router.clone().oneshot(req).await.unwrap();
    let status = resp.status();
    let resp_headers = resp.headers().clone();
    let bytes = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
    (status, resp_headers, bytes.to_vec())
}

#[tokio::test]
async fn heartbeat_create_update_and_expire() {
    let (app, clock, _) = make_app(Config::default());
    let id = server_id(1);
    let secret = "supersecret-token-01";

    // Create
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.10",
        &[],
        Some(sample_heartbeat(&id, secret)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hb_resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert!(hb_resp.created);
    assert_eq!(hb_resp.server_id, id);
    assert_eq!(hb_resp.last_seen, 1_700_000_000);
    assert_eq!(hb_resp.expires_in_secs, 90);
    // Secret must never appear in response payload.
    assert!(!String::from_utf8_lossy(&body).contains(secret));

    // Still present at +89 s
    clock.advance_secs(89);
    let (status, headers, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        headers.get(header::CACHE_CONTROL).unwrap(),
        "no-store"
    );
    assert!(!String::from_utf8_lossy(&body).contains(secret));
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 1);
    assert_eq!(list.servers[0].players, 4);
    assert_eq!(list.servers[0].last_seen, 1_700_000_000);

    // Refresh at +89 s with updated player count & name
    let mut updated = sample_heartbeat(&id, secret);
    updated["players"] = json!(12);
    updated["name"] = json!("Updated Lobby");
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.10",
        &[],
        Some(updated),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let hb_resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert!(!hb_resp.created);
    assert_eq!(hb_resp.last_seen, 1_700_000_089);

    // Check list reflects update
    let (status, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 1);
    assert_eq!(list.servers[0].players, 12);
    assert_eq!(list.servers[0].name, "Updated Lobby");
    assert_eq!(list.servers[0].last_seen, 1_700_000_089);

    // Expire after 90 s of silence
    clock.advance_secs(90);
    let (status, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 0);

    // Healthz reports 0 active servers and accurate uptime
    let (status, _, body) =
        send_req(&app, Method::GET, "/healthz", "127.0.0.1", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let health: HealthResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(health.status, "ok");
    assert_eq!(health.active_servers, 0);
    assert_eq!(health.uptime_secs, 179);
}

#[tokio::test]
async fn secret_mismatch_and_delete() {
    let (app, clock, _) = make_app(Config::default());
    let id = server_id(2);
    let secret = "correct-secret-99";

    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.20",
        &[],
        Some(sample_heartbeat(&id, secret)),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    clock.advance_secs(30);

    // Heartbeat with wrong secret is rejected with 403 and does not mutate entry
    let mut wrong_hb = sample_heartbeat(&id, "wrong-secret-9999");
    wrong_hb["name"] = json!("Hijacked");
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.99",
        &[],
        Some(wrong_hb),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Delete without secret header -> 401
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    // Delete with wrong secret -> 403
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[(SERVER_SECRET_HEADER, "wrong-secret-9999")],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // Entry still intact with original name
    let (_, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 1);
    assert_eq!(list.servers[0].name, "Los Santos Free Roam");

    // Delete with correct secret -> 204
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[(SERVER_SECRET_HEADER, secret)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    // Immediately gone from /v1/servers
    let (_, _, body) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(list.count, 0);

    // Second delete -> 404
    let (status, _, _) = send_req(
        &app,
        Method::DELETE,
        &format!("/v1/heartbeat/{id}"),
        "203.0.113.20",
        &[(SERVER_SECRET_HEADER, secret)],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn direct_address_fallback_and_trusted_proxy() {
    // 1) Without TRUSTED_PROXY, X-Forwarded-For must be ignored.
    let (app, _, _) = make_app(Config::default());
    let mut hb = json!({
        "server_id": server_id(10),
        "secret": "direct-secret-10",
        "name": "Direct Host",
        "host_name": "Trevor",
        "players": 1,
        "max_players": 8,
        "mp_version": "1.0.0",
        "proto_version": 3,
        "port": 27015,
        "uses_tunnel": false
    });
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.42",
        &[("x-forwarded-for", "198.51.100.7")],
        Some(hb.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(resp.address, "203.0.113.42:27015");

    // 2) With TRUSTED_PROXY=127.0.0.1, honour rightmost untrusted X-Forwarded-For.
    let cfg = Config {
        trusted_proxy: TrustedProxy::parse("127.0.0.1").unwrap(),
        ..Config::default()
    };
    let (app, _, _) = make_app(cfg);
    hb["server_id"] = json!(server_id(11));
    let (status, _, body) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "127.0.0.1",
        &[("x-forwarded-for", "1.2.3.4, 198.51.100.7")],
        Some(hb),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let resp: HeartbeatResponse = serde_json::from_slice(&body).unwrap();
    assert_eq!(resp.address, "198.51.100.7:27015");
}

#[tokio::test]
async fn validation_rejects_bad_inputs() {
    let (app, _, _) = make_app(Config::default());
    let base = sample_heartbeat(&server_id(20), "valid-secret-20");

    let invalid_cases: Vec<(&str, Value)> = vec![
        ("name > 32 chars", {
            let mut v = base.clone();
            v["name"] = json!("A".repeat(65));
            v
        }),
        ("name control char", {
            let mut v = base.clone();
            v["name"] = json!("Bad\nName");
            v
        }),
        ("host_name empty", {
            let mut v = base.clone();
            v["host_name"] = json!("   ");
            v
        }),
        ("players > max_players", {
            let mut v = base.clone();
            v["players"] = json!(17);
            v["max_players"] = json!(16);
            v
        }),
        ("max_players > 200", {
            let mut v = base.clone();
            v["players"] = json!(1);
            v["max_players"] = json!(201);
            v
        }),
        ("max_players == 0", {
            let mut v = base.clone();
            v["players"] = json!(0);
            v["max_players"] = json!(0);
            v
        }),
        ("proto_version == 0", {
            let mut v = base.clone();
            v["proto_version"] = json!(0);
            v
        }),
        ("bad server_id", {
            let mut v = base.clone();
            v["server_id"] = json!("not-hex");
            v
        }),
        ("short secret", {
            let mut v = base.clone();
            v["secret"] = json!("tiny");
            v
        }),
        ("http tunnel URL", {
            let mut v = base.clone();
            v["address"] = json!("http://abc.trycloudflare.com");
            v
        }),
        ("non-trycloudflare URL", {
            let mut v = base.clone();
            v["address"] = json!("https://evil.example.com");
            v
        }),
        ("tunnel with ip:port", {
            let mut v = base.clone();
            v["uses_tunnel"] = json!(true);
            v["address"] = json!("203.0.113.5:27015");
            v
        }),
        ("direct with tunnel URL", {
            let mut v = base.clone();
            v["uses_tunnel"] = json!(false);
            v["address"] = json!("https://abc.trycloudflare.com");
            v
        }),
        ("direct missing address and port", {
            let mut v = base.clone();
            v["uses_tunnel"] = json!(false);
            v["address"] = Value::Null;
            v
        }),
    ];

    for (label, payload) in invalid_cases {
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            "203.0.113.50",
            &[],
            Some(payload),
        )
        .await;
        assert_eq!(
            status,
            StatusCode::BAD_REQUEST,
            "case '{label}' should return 400"
        );
    }

    // Oversized body (> 16 KiB) is rejected with 413 Payload Too Large.
    let mut huge = base;
    huge["region"] = json!("X".repeat(17_000));
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.51",
        &[],
        Some(huge),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
}

#[tokio::test]
async fn rate_limits_and_capacity_caps() {
    // 1) Per-server_id heartbeat interval (10 s)
    let (app, clock, _) = make_app(Config::default());
    let id = server_id(30);
    let hb = sample_heartbeat(&id, "secret-rate-30");

    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.60",
        &[],
        Some(hb.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    clock.advance_secs(5);
    let (status, headers, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.60",
        &[],
        Some(hb.clone()),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.get(header::RETRY_AFTER).is_some());

    clock.advance_secs(5);
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.60",
        &[],
        Some(hb),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 2) Max servers per IP (default 20)
    let (app, _, _) = make_app(Config::default());
    for i in 1..=20u32 {
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            "203.0.113.61",
            &[],
            Some(sample_heartbeat(&server_id(100 + i), "secret-per-ip-01")),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "server #{i} should succeed");
    }
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.61",
        &[],
        Some(sample_heartbeat(&server_id(121), "secret-per-ip-01")),
    )
    .await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);

    // Different IP still succeeds
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.62",
        &[],
        Some(sample_heartbeat(&server_id(121), "secret-per-ip-01")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 3) Global server cap (configure small cap = 2)
    let cfg = Config {
        max_servers: 2,
        ..Config::default()
    };
    let (app, clock, _) = make_app(cfg);
    for i in 1..=2u32 {
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            &format!("203.0.113.{}", 70 + i),
            &[],
            Some(sample_heartbeat(&server_id(200 + i), "secret-global-01")),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }
    // 3rd distinct server rejected with 503
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.73",
        &[],
        Some(sample_heartbeat(&server_id(203), "secret-global-01")),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // Refreshing an existing server still works even at capacity
    clock.advance_secs(15);
    let (status, _, _) = send_req(
        &app,
        Method::POST,
        "/v1/heartbeat",
        "203.0.113.71",
        &[],
        Some(sample_heartbeat(&server_id(201), "secret-global-01")),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // 4) GET /v1/servers rate limit per IP
    let cfg = Config {
        list_rate_per_min: 60,
        list_burst: 3,
        ..Config::default()
    };
    let (app, clock, _) = make_app(cfg);
    for _ in 0..3 {
        let (status, _, _) =
            send_req(&app, Method::GET, "/v1/servers", "198.51.100.80", &[], None).await;
        assert_eq!(status, StatusCode::OK);
    }
    let (status, headers, _) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.80", &[], None).await;
    assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
    assert!(headers.get(header::RETRY_AFTER).is_some());

    clock.advance_secs(1);
    let (status, _, _) =
        send_req(&app, Method::GET, "/v1/servers", "198.51.100.80", &[], None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn list_filtering_and_sorting() {
    let (app, _, _) = make_app(Config::default());

    let entries = [
        (server_id(301), "zeta drift", 5u16, 3u32),
        (server_id(302), "Alpha Cruise", 5, 3),
        (server_id(303), "Bravo Heists", 12, 3),
        (server_id(304), "Legacy v2 Room", 20, 2),
        (server_id(305), "Empty Sandbox", 0, 3),
    ];

    for (idx, (id, name, players, proto)) in entries.iter().enumerate() {
        let mut hb = sample_heartbeat(id, "sort-secret-001");
        hb["name"] = json!(name);
        hb["players"] = json!(players);
        hb["max_players"] = json!(32);
        hb["proto_version"] = json!(proto);
        let (status, _, _) = send_req(
            &app,
            Method::POST,
            "/v1/heartbeat",
            &format!("203.0.113.{}", 100 + idx),
            &[],
            Some(hb),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
    }

    // Filtered to proto=3: Bravo Heists (12), Alpha Cruise (5), zeta drift (5), Empty Sandbox (0)
    let (status, _, body) = send_req(
        &app,
        Method::GET,
        "/v1/servers?proto=3",
        "198.51.100.1",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    let names: Vec<&str> = list.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec!["Bravo Heists", "Alpha Cruise", "zeta drift", "Empty Sandbox"]
    );

    // Unfiltered includes Legacy v2 Room at the top (20 players)
    let (status, _, body) = send_req(
        &app,
        Method::GET,
        "/v1/servers",
        "198.51.100.1",
        &[],
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let list: ServerListResponse = serde_json::from_slice(&body).unwrap();
    let names: Vec<&str> = list.servers.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        vec![
            "Legacy v2 Room",
            "Bravo Heists",
            "Alpha Cruise",
            "zeta drift",
            "Empty Sandbox"
        ]
    );
}

#[tokio::test]
async fn live_tcp_healthz_smoke_test() {
    use std::io::{Read, Write};
    use tokio::net::TcpListener;

    // Respect HANGAR_PORT_BASE..+19 when set; otherwise use ephemeral port 0.
    let listener = if let Ok(base_str) = std::env::var("HANGAR_PORT_BASE") {
        let base: u16 = base_str.parse().unwrap_or(0);
        let mut bound = None;
        for offset in 0..20u16 {
            if let Ok(l) = TcpListener::bind(("127.0.0.1", base + offset)).await {
                bound = Some(l);
                break;
            }
        }
        bound.expect("failed to bind a port in HANGAR_PORT_BASE range")
    } else {
        TcpListener::bind("127.0.0.1:0").await.unwrap()
    };

    let addr = listener.local_addr().unwrap();
    let (app, _, _) = make_app(Config::default());

    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = rx.await;
        })
        .await
        .unwrap();
    });

    let response = tokio::task::spawn_blocking(move || {
        let mut stream = std::net::TcpStream::connect(addr).unwrap();
        stream
            .write_all(b"GET /healthz HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut buf = String::new();
        stream.read_to_string(&mut buf).unwrap();
        buf
    })
    .await
    .unwrap();

    assert!(
        response.starts_with("HTTP/1.1 200 OK"),
        "unexpected response: {response}"
    );
    assert!(response.contains("\"status\":\"ok\""));

    let _ = tx.send(());
    server.await.unwrap();
}

/// 0.20.0 listing fields: same rules and shape as the Cloudflare list service (cloud/test).
#[tokio::test]
async fn listing_fields_detail_and_show_address() {
    let (app, _, _) = make_app(Config::default());
    let sha = "ab".repeat(32);
    let mut rich = sample_heartbeat(&server_id(1), "supersecret-token-01");
    rich["max_players"] = json!(200);
    rich["players"] = json!(150);
    rich["coop"] = json!(true);
    rich["description"] = json!("  Real-life RP ");
    rich["tags"] = json!(["Roleplay", "events", "roleplay"]);
    rich["uptime_s"] = json!(3600);
    rich["website"] = json!("https://Example.org/rules");
    rich["password"] = json!(true);
    rich["caps"] = json!(u32::MAX);
    rich["direct_address"] = json!("198.51.100.4:27460");
    rich["mods"] = json!([{ "name": "Menu", "version": "1.2.0", "url": "https://github.com/someone/menu", "sha256": sha.to_uppercase() }]);
    let (status, _, body) = send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.10", &[], Some(rich.clone())).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    let mut hidden = rich.clone();
    hidden["server_id"] = json!(server_id(2));
    hidden["show_address"] = json!(false);
    send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.10", &[], Some(hidden)).await;
    let (_, _, body) = send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.10", &[], Some(sample_heartbeat(&server_id(3), "supersecret-token-03"))).await;
    assert!(!String::from_utf8_lossy(&body).is_empty());

    let (_, _, body) = send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    let list: Value = serde_json::from_slice(&body).unwrap();
    let a = &list["servers"][0];
    assert_eq!(a["description"], "Real-life RP");
    assert_eq!(a["tags"], json!(["roleplay", "events"]));
    assert_eq!((a["uptime_s"].clone(), a["mods_count"].clone(), a["caps"].clone()), (json!(3600), json!(1), json!(u32::MAX)));
    assert_eq!((a["website"].clone(), a["password"].clone(), a["coop"].clone()), (json!("https://example.org/rules"), json!(true), json!(true)));
    assert_eq!(a["direct_address"], "198.51.100.4:27460");
    assert!(a.get("mods").is_none() && a.get("encrypted").is_none() && a.get("requires_account").is_none());
    assert!(list["servers"][1].get("direct_address").is_none(), "show_address = false hides it");
    let old: Vec<&str> = list["servers"][2].as_object().unwrap().keys().map(String::as_str).collect();
    let mut want = ["server_id", "name", "host_name", "players", "max_players", "mp_version", "proto_version", "address", "uses_tunnel", "coop", "region", "last_seen"];
    want.sort_unstable();
    let mut got = old.clone();
    got.sort_unstable();
    assert_eq!(got, want, "a server without new fields lists as before");

    let (status, _, body) = send_req(&app, Method::GET, &format!("/v1/servers/{}", server_id(1).to_uppercase()), "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::OK);
    let one: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(one["server"]["mods"][0]["sha256"], sha);
    assert_eq!(one["server"]["mods"][0]["url"], "https://github.com/someone/menu");
    let (status, _, _) = send_req(&app, Method::GET, &format!("/v1/servers/{}", server_id(9)), "198.51.100.5", &[], None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let cases: Vec<(&str, Value, &str)> = vec![
        ("description", json!("x".repeat(201)), "description must be at most 200 characters"),
        ("description", json!("a\u{2067}b"), "description contains non-printable or control characters"),
        ("tags", json!(["pvp", "nsfw"]), "tags must be from: roleplay, coop, pvp, freeroam, racing, drift, duel, chill, hardcore, events"),
        ("tags", json!(["pvp", "coop", "duel", "chill", "drift", "racing"]), "tags: at most 5"),
        ("website", json!("http://example.org"), "website must be a plain https:// address"),
        ("website", json!("https://203.0.113.9/"), "website must use a domain name"),
        ("mods", json!([{ "name": "M", "version": "1", "url": "https://github.com.evil.org/x", "sha256": sha }]), "mod url host must be github.com or git.gtahub.st"),
        ("mods", json!([{ "name": "M", "version": "1", "url": "https://github.com/x", "sha256": "abc" }]), "mod sha256 must be 64 hex characters"),
        ("uptime_s", json!(400_000_000u64), "uptime_s must be between 0 and 315360000"),
    ];
    for (key, val, msg) in cases {
        let mut v = sample_heartbeat(&server_id(5), "supersecret-token-05");
        v[key] = val;
        let (status, _, body) = send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.11", &[], Some(v)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{key}");
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["error"], msg);
    }
    let mut direct = sample_heartbeat(&server_id(6), "supersecret-token-06");
    direct["uses_tunnel"] = json!(false);
    direct["address"] = json!("198.51.100.7:27460");
    direct["show_address"] = json!(false);
    let (status, _, body) = send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.11", &[], Some(direct)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        serde_json::from_slice::<Value>(&body).unwrap()["error"],
        "show_address = false needs uses_tunnel = true (players have no other way in)"
    );
}

/// 0.20.0 `server_key`: listed lowercase, only the entry's secret holder can change it, a bad one
/// is refused, and a server that sends none lists as before.
#[tokio::test]
async fn server_key_is_listed_and_bound_to_the_secret() {
    let (app, clock, _) = make_app(Config::default());
    let key = "AB".repeat(32);
    let mut hb = sample_heartbeat(&server_id(1), "supersecret-token-01");
    hb["server_key"] = json!(key);
    let (status, _, body) = send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.10", &[], Some(hb.clone())).await;
    assert_eq!(status, StatusCode::OK, "{}", String::from_utf8_lossy(&body));
    send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.10", &[], Some(sample_heartbeat(&server_id(2), "supersecret-token-02"))).await;

    // Someone without the secret cannot put their key on this entry.
    clock.advance_secs(15);
    let mut forged = hb.clone();
    forged["secret"] = json!("someone-elses-secret");
    forged["server_key"] = json!("cd".repeat(32));
    let (status, _, _) = send_req(&app, Method::POST, "/v1/heartbeat", "198.51.100.9", &[], Some(forged)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    let (_, _, body) = send_req(&app, Method::GET, "/v1/servers", "198.51.100.5", &[], None).await;
    let list: Value = serde_json::from_slice(&body).unwrap();
    let find = |id: String| list["servers"].as_array().unwrap().iter().find(|s| s["server_id"] == json!(id)).unwrap().clone();
    assert_eq!(find(server_id(1))["server_key"], json!("ab".repeat(32)));
    assert!(find(server_id(2)).get("server_key").is_none(), "an older server without a key lists as before");

    for bad in [json!("ab".repeat(31)), json!("zz".repeat(32)), json!(" ".repeat(64))] {
        let mut v = sample_heartbeat(&server_id(5), "supersecret-token-05");
        v["server_key"] = bad;
        let (status, _, body) = send_req(&app, Method::POST, "/v1/heartbeat", "203.0.113.11", &[], Some(v)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap()["error"], "server_key must be 64 hex characters");
    }
}

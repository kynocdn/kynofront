//! The outbound dashboard channel — the end-to-end suite (issue #262,
//! reworked by issue #366).
//!
//! The node dials **out** to the dashboard: it opens an SSE
//! subscription, executes the commands that arrive on it and reports
//! every result back over an HTTP POST. This suite drives a **real
//! outbound client** against a **mock dashboard**
//! ([`crate::mock_dashboard`]) — the whole path: the handshake, the
//! SSE frames, the router and the result.
//!
//! The dashboard's Ed25519 signature is verified by the **mock**
//! verifier (issue #262, R9): the suite never touches a real key
//! pair, and the production key stays out of the test run.
//!
//! The dashboard is unreachable in one test — a real gateway is
//! started with a console API that points at a closed port, and the
//! gateway has to keep proxying (issue #262, R16).

use std::sync::Arc;
use std::time::Duration;

use crate::mock_dashboard::{Handshake, MockDashboard, Permit};
use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use ngx::console_client::ConsoleClient;
use ngx::runtime::Service;
use pangolin_core::{App, CertManager, CertProvider};
use tokio_util::sync::CancellationToken;

/// The organisation's access token — what a node presents to enrol
/// itself.
const ACCESS_TOKEN: &str = "the-e2e-access-token";

/// A node key the dashboard already knows.
const KNOWN_NODE_KEY: &str = "the-known-node-key";

/// How long a test waits for the node to answer.
const REPORT_TIMEOUT: Duration = Duration::from_secs(15);

/// A running node: the gateway's state and the outbound client.
struct Node {
    app: Arc<App>,
    shutdown: CancellationToken,
    handle: tokio::task::JoinHandle<anyhow::Result<()>>,
    /// The block reporter (issue #437) — the service that tells the
    /// console which clients the local limiter blocked.
    reporter: tokio::task::JoinHandle<anyhow::Result<()>>,
    _dir: tempfile::TempDir,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.shutdown.cancel();
        self.handle.abort();
        self.reporter.abort();
    }
}

/// Start a node that dials `console_api`.
///
/// `node_key` is the node's own credential and `access_token` the
/// organisation's enrolment token. An empty node key and an empty
/// access token mean "the node has nothing to dial with".
async fn start_node(console_api: &str, node_key: &str, access_token: &str) -> Node {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("pangolin.db");
    // The log directories point into the tempdir — the default ones
    // are relative to the working directory, and a test must not write
    // into the repository.
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    // The certificate directory points into the tempdir: the default
    // one is relative ("./certs"), and a test must not write into the
    // repository.
    let cert_manager = CertManager::new(
        dir.path().join("certs"),
        None,
        "https://acme-v02.api.letsencrypt.org/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        App::new(db_path.to_str().expect("utf8"), config, cert_manager).expect("App::new"),
    );
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_api_config(
            &db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: node_key.into(),
                access_token: access_token.into(),
                console_api: console_api.into(),
                // The node dials the dashboard, so it is a cluster
                // node (issue #371).
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("seed the api_config row");
    }

    let client = ConsoleClient::new(app.clone(), api::protocol::signature::dashboard_key())
        .expect("the outbound client");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { client.run(shutdown).await })
    };

    // The block reporter (issue #437): the node tells the console
    // which clients its own rate limiter blocked. It dials nothing
    // while there is nothing to report.
    let reporter = {
        let service =
            ngx::console_block::ConsoleBlockService::new(app.clone()).expect("the block reporter");
        let shutdown = shutdown.clone();
        let app_for_service = app.clone();
        tokio::spawn(async move {
            service
                .run(ngx::runtime::ServiceContext::new(app_for_service, shutdown))
                .await
        })
    };

    Node {
        app,
        shutdown,
        handle,
        reporter,
        _dir: dir,
    }
}

/// Put a site with a rate limit into the node's database and reload
/// the indexes, so the request path sees it.
async fn add_site_with_a_limit(app: &Arc<App>, name: &str, req_limit: u32) {
    let site = pangolin_core::types::Site {
        name: name.to_string(),
        backend: "http://127.0.0.1:8080".to_string(),
        enabled: true,
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        host_mode: pangolin_core::types::HostMode::Passthrough,
        host_custom: None,
        domain_count: 0,
    };
    let policy = pangolin_core::ratelimit::RateLimitPolicy {
        enabled: true,
        req_limit,
        req_window_secs: 60,
        page_limit: 0,
        page_window_secs: 3600,
        ip_capacity: 256,
        throttle_capacity: 256,
        throttle_secs: 600,
        custom_429_body: None,
        custom_403_body: None,
    };
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_site(&db, &site).expect("the site is written");
        pangolin_core::db::upsert_site_rate_limit(&db, name, &policy)
            .expect("the policy is written");
    }
    app.reload_indexes().await;
}

/// The limits of a site, as the request path sees them.
fn site_limits(app: &Arc<App>, name: &str) -> Arc<pangolin_core::ratelimit::SiteLimitConfig> {
    app.indexes
        .load()
        .limits
        .get(name)
        .cloned()
        .expect("the site's limits are published")
}

/// Decode the body of a result.
fn decode_body(report: &serde_json::Value) -> Vec<u8> {
    let encoded = report["body"].as_str().expect("the body is base64");
    BASE64.decode(encoded).expect("the body is base64")
}

/// The SSE parser reads a command frame out of one chunk.
#[test]
fn the_sse_parser_reads_a_command_frame() {
    let mut parser = ngx::sse_client::SseParser::new();
    let frames = parser.push(b"data: {\"id\":\"c-1\"}\n\n");
    assert_eq!(frames.len(), 1, "{frames:?}");
    assert_eq!(frames[0].data, "{\"id\":\"c-1\"}");
}

/// A frame that is not a command is not executed.
///
/// The dashboard's own control traffic must not be run as an API
/// request — the node only executes the frames it is told to.
#[tokio::test]
async fn a_frame_that_is_not_a_command_is_not_executed() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard
        .send_frame(
            "keepalive",
            "{\"id\":\"c-12\",\"method\":\"GET\",\"path\":\"/api/v1/sites\"}",
        )
        .await;
    assert!(
        dashboard
            .wait_for_result(Duration::from_secs(3))
            .await
            .is_none(),
        "a frame that is not a command must not be executed"
    );
}

/// An answer that does not fit in a report is reported as an error.
///
/// The raw log of a busy day is bigger than a report may carry. The
/// dashboard has to learn that the command failed — not wait for an
/// answer that never comes.
#[tokio::test]
async fn an_answer_that_does_not_fit_is_reported_as_an_error() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    // A bot log bigger than a report may carry.
    let dir = node.app.config.log.bot.dir.clone();
    std::fs::create_dir_all(&dir).expect("mkdir the bot log dir");
    let date = chrono::Utc::now().date_naive();
    let path = pangolin_core::bot_log::file_path_for(&dir, date);
    std::fs::write(&path, vec![b'x'; 2 * 1024 * 1024]).expect("write the log file");

    let path = format!("/api/v1/logs/bot/raw?date={}", date.format("%Y-%m-%d"));
    dashboard.send_get("c-11", &path).await;
    let report = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");

    assert_eq!(report["id"], "c-11");
    assert_eq!(report["status"], 413, "{report}");
    let body = decode_body(&report);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("the body is json");
    assert_eq!(json["error"]["code"], "result_too_large");
}

/// A tun read carries the four `last_error*` keys (issue #285, R14).
///
/// They are always there — `null` for a tun the gateway never refused
/// — and the token still never is.
#[tokio::test]
async fn a_tun_read_carries_the_last_error_keys() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;
    {
        let db = node.app.db.lock().await;
        pangolin_core::db::upsert_tun(
            &db,
            &pangolin_core::types::Tun {
                name: "office".into(),
                token: Some("the-tun-token".into()),
                token_hash: None,
                enabled: true,
                online: false,
                registered_at: None,
                last_seen_at: None,
                expires_at: None,
                last_error: None,
                last_error_kind: None,
                last_error_at: None,
                last_error_transport: None,
            },
        )
        .expect("seed the tun");
        assert!(
            pangolin_core::db::set_tun_last_error(
                &db,
                "office",
                pangolin_core::types::TunErrorKind::TokenMismatch,
                "the tunnel node presented a token that does not match the stored one",
                "quic",
            )
            .expect("record the error")
        );
    }

    dashboard.send_get("c-14", "/api/v1/tun/office").await;
    let report = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");

    assert_eq!(report["id"], "c-14");
    assert_eq!(report["status"], 200, "{report}");
    let body = decode_body(&report);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("the body is json");
    assert_eq!(json["last_error_kind"], "token_mismatch", "{json}");
    assert_eq!(
        json["last_error"],
        "the tunnel node presented a token that does not match the stored one"
    );
    assert_eq!(json["last_error_transport"], "quic");
    assert!(json["last_error_at"].is_string(), "{json}");
    let body = String::from_utf8_lossy(&body);
    assert!(!body.contains("the-tun-token"), "{body}");
}

/// The node subscribes and executes the command the dashboard sends.
#[tokio::test]
async fn the_node_executes_a_command_the_dashboard_sends() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard.send_get("c-1", "/api/v1/sites").await;
    let report = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");

    assert_eq!(report["id"], "c-1");
    assert_eq!(report["status"], 200);
    let body = decode_body(&report);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("the body is json");
    assert_eq!(json, serde_json::json!([]));
}

/// A command with a query string answers with the page it asked for.
///
/// The paging parameters are part of the request target, and the
/// target is what the node signs — so a paged read travels down the
/// channel without a change of the protocol.
#[tokio::test]
async fn a_paged_command_answers_with_the_page_it_asked_for() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    // Two sites, so a page of one is not the whole list.
    {
        let db = node.app.db.lock().await;
        let now = chrono::Utc::now().to_rfc3339();
        for name in ["first", "second"] {
            db.execute(
                "INSERT INTO sites (name, backend, enabled, host_mode, host_custom, created_at, updated_at)
                 VALUES (?1, 'http://127.0.0.1:9999', 1, 'passthrough', NULL, ?2, ?2)",
                rusqlite::params![name, now],
            )
            .expect("insert the site");
        }
    }

    dashboard
        .send_get("c-13", "/api/v1/sites?limit=1&offset=1")
        .await;
    let report = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");

    assert_eq!(report["id"], "c-13");
    assert_eq!(report["status"], 200, "{report}");
    let body = decode_body(&report);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("the body is json");
    assert_eq!(json.as_array().map(|a| a.len()), Some(1), "{json}");
    assert_eq!(json[0]["name"], "second", "{json}");
}

/// A write command is executed and its result reported.
#[tokio::test]
async fn the_node_executes_a_write_command() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard
        .send_command(serde_json::json!({
            "id": "c-2",
            "method": "POST",
            "path": "/api/v1/sites",
            "body": { "name": "e2e-site", "backend": "http://127.0.0.1:9999" },
        }))
        .await;
    let report = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");

    assert_eq!(report["id"], "c-2");
    assert_eq!(report["status"], 201);
    let body = decode_body(&report);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("the body is json");
    assert_eq!(json["name"], "e2e-site");

    // The site is really in the database — the command ran against
    // the node's own state.
    let db = node.app.db.lock().await;
    let sites = pangolin_core::db::list_sites(&db).expect("the sites");
    assert!(
        sites.iter().any(|s| s.name == "e2e-site"),
        "the site has to be in the database"
    );
}

/// A command for a resource that does not exist is answered with the
/// error envelope — and the node reports it like any other result.
#[tokio::test]
async fn the_node_reports_the_error_of_a_failing_command() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard.send_get("c-3", "/api/v1/sites/nope").await;
    let report = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");

    assert_eq!(report["status"], 404);
    let body = decode_body(&report);
    let json: serde_json::Value = serde_json::from_slice(&body).expect("the body is json");
    assert_eq!(json["error"]["code"], "site_not_found");
}

/// The node rejects a connect answer that echoes a different nonce.
///
/// The regression this pins: a man in the middle that answers the
/// `connect` request with its own nonce must not get a command
/// executed on the node.
#[tokio::test]
async fn the_node_rejects_a_connect_response_with_a_wrong_nonce() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.set_handshake(Handshake::WrongNonce).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard.send_get("c-4", "/api/v1/sites").await;
    assert!(
        dashboard
            .wait_for_result(Duration::from_secs(3))
            .await
            .is_none(),
        "the node must not execute a command on a handshake it refused"
    );
}

/// The node rejects a connect answer whose timestamp is outside
/// the window.
#[tokio::test]
async fn the_node_rejects_a_connect_response_outside_the_timestamp_window() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.set_handshake(Handshake::StaleTimestamp).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard.send_get("c-5", "/api/v1/sites").await;
    assert!(
        dashboard
            .wait_for_result(Duration::from_secs(3))
            .await
            .is_none(),
        "the node must not execute a command on a handshake it refused"
    );
}

/// The node rejects a connect answer whose signature does not verify.
#[tokio::test]
async fn the_node_rejects_a_connect_response_with_a_bad_signature() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.set_handshake(Handshake::BadSignature).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard.send_get("c-6", "/api/v1/sites").await;
    assert!(
        dashboard
            .wait_for_result(Duration::from_secs(3))
            .await
            .is_none(),
        "the node must not execute a command on a handshake it refused"
    );
}

/// The node does not dial the dashboard without a credential.
///
/// A gateway that was never configured — no access token, no node key
/// — reaches out to nothing and the proxy keeps serving (issue #262,
/// R13; issue #366, R12).
#[tokio::test]
async fn the_node_does_not_dial_without_a_credential() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", "").await;

    dashboard.send_get("c-7", "/api/v1/sites").await;
    assert!(
        dashboard
            .wait_for_result(Duration::from_secs(3))
            .await
            .is_none(),
        "a node without a credential must not dial"
    );
    assert_eq!(dashboard.connects(), 0, "the dashboard must not be called");
    assert!(
        !node.app.console_status().state.is_online(),
        "the channel must not report itself online"
    );
}

/// The node enrols itself with the access token (issue #366).
///
/// The node holds no node key yet: it makes one, keeps it and
/// presents it with the access token. The dashboard registers it, and
/// the command round trip works.
#[tokio::test]
async fn the_node_enrols_itself_with_the_access_token() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    // The node connects at once — with the access token it was given.
    let connected = wait_for(|| dashboard.connects() >= 1, Duration::from_secs(10)).await;
    assert!(connected, "the node has to connect at once");

    // The node made a key and stored it.
    let key = {
        let db = node.app.db.lock().await;
        pangolin_core::db::get_api_config(&db)
            .expect("the row")
            .expect("the row exists")
            .node_key
    };
    assert_eq!(
        key.len(),
        43,
        "the node key is 43 base64url characters: {key}"
    );

    // The connect request carried the access token and the node key.
    let headers = dashboard.connect_headers().await;
    let node_id = pangolin_core::node_id();
    assert_eq!(
        headers.get("authorization").and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {key}").as_str()),
        "the node key is the bearer credential"
    );
    assert_eq!(
        headers
            .get("x-pangolin-access-token")
            .and_then(|v| v.to_str().ok()),
        Some(ACCESS_TOKEN),
        "the access token is presented on the connect request"
    );
    assert_eq!(
        headers
            .get("x-pangolin-node-hostname")
            .and_then(|v| v.to_str().ok()),
        Some(node_id.as_str()),
        "the hostname travels as readable information"
    );
    assert!(
        headers.get("x-pangolin-node-sig").is_none(),
        "the node signs nothing any more"
    );

    // And the round trip works.
    dashboard.send_get("c-20", "/api/v1/sites").await;
    let result = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");
    assert_eq!(result["id"], "c-20");
    assert_eq!(result["status"], 200, "{result}");
}

/// The result request carries the credentials and nothing else.
///
/// The access token belongs to the connect request, and the hostname
/// is not a credential at all (issue #366).
#[tokio::test]
async fn the_result_request_carries_no_access_token_and_no_hostname() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    dashboard.send_get("c-21", "/api/v1/sites").await;
    let result = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");
    assert_eq!(result["id"], "c-21");

    let headers = dashboard.result_headers().await;
    assert!(
        headers.get("x-pangolin-access-token").is_none(),
        "the access token must not ride along on a result: {headers:?}"
    );
    assert!(
        headers.get("x-pangolin-node-hostname").is_none(),
        "the hostname must not ride along on a result: {headers:?}"
    );
    assert!(
        headers.get("x-pangolin-node-sig").is_none(),
        "the node signs nothing any more: {headers:?}"
    );
    assert!(
        headers.get("authorization").is_some(),
        "the node key is the bearer credential: {headers:?}"
    );
}

/// The dashboard refuses a node key it does not know, and says so in
/// its own words.
///
/// The two refusals an operator has to act on differently get two
/// different sentences (issue #366, R14).
#[tokio::test]
async fn the_two_dashboard_refusals_are_told_apart() {
    // The node holds a key the dashboard does not know and presents
    // no access token: `invalid_token`.
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "an-unknown-node-key", "").await;
    let refused = wait_for(
        || {
            node.app
                .console_status()
                .last_error
                .is_some_and(|e| e.contains("does not know this node key"))
        },
        Duration::from_secs(20),
    )
    .await;
    assert!(
        refused,
        "the node must say that the dashboard does not know its key: {:?}",
        node.app.console_status().last_error
    );

    // The node presents a key the dashboard does not know **and** an
    // access token the dashboard does not know: `invalid_access_token`.
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "an-unknown-node-key", "a-wrong-token").await;
    let refused = wait_for(
        || {
            node.app
                .console_status()
                .last_error
                .is_some_and(|e| e.contains("refused the access token"))
        },
        Duration::from_secs(20),
    )
    .await;
    assert!(
        refused,
        "the node must say that the access token was refused: {:?}",
        node.app.console_status().last_error
    );
}

/// A node key the dashboard already knows is let through — the access
/// token is ignored.
///
/// This is the "the dashboard already knows this key" case: the node
/// presents a key the dashboard has on file, and the access token is
/// not even looked at (issue #366).
#[tokio::test]
async fn a_known_node_key_is_let_through() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    let _node = start_node(dashboard.base_url(), KNOWN_NODE_KEY, "").await;

    let connected = wait_for(|| dashboard.connects() >= 1, Duration::from_secs(10)).await;
    assert!(connected, "a known node key must be let through");
}

/// A dashboard that answers `401` and holds the body open must not
/// park the channel.
///
/// The node reads the refusal's error code out of the body — and
/// gives up on it after a few seconds rather than waiting for ever.
/// Without the bound the node would neither back off nor reconnect,
/// and a cancelled shutdown would not be seen (issue #366).
#[tokio::test]
async fn a_dashboard_that_holds_a_refusal_open_does_not_park_the_channel() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.hold_the_refusal(true).await;
    let _node = start_node(dashboard.base_url(), "an-unknown-node-key", "").await;

    // The node tries again — it did not get stuck on the first
    // refusal.
    let reconnected = wait_for(|| dashboard.connects() >= 2, Duration::from_secs(40)).await;
    assert!(
        reconnected,
        "the node has to back off and try again (connects: {})",
        dashboard.connects()
    );
}

/// An access token that cannot travel in a request header is refused
/// **by name**.
///
/// The settings page refuses one, but the database can be edited by
/// hand — and the operator has to learn which credential is wrong
/// (issue #366).
#[tokio::test]
async fn an_access_token_that_cannot_travel_in_a_header_is_refused_by_name() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", "a token with a space").await;

    let refused = wait_for(
        || {
            node.app
                .console_status()
                .last_error
                .is_some_and(|e| e.contains("the access token cannot travel in a request header"))
        },
        Duration::from_secs(20),
    )
    .await;
    assert!(
        refused,
        "the node must name the access token: {:?}",
        node.app.console_status().last_error
    );
    assert_eq!(
        dashboard.connects(),
        0,
        "the dashboard must not be called with a broken credential"
    );
}

/// The node reconnects after the subscription ends.
#[tokio::test]
async fn the_node_reconnects_after_the_subscription_ends() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let _node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    // Wait for the first subscription.
    let joined = wait_for(|| dashboard.connects() >= 1, Duration::from_secs(10)).await;
    assert!(joined, "the node has to subscribe at least once");

    dashboard.close_subscriptions().await;

    // The node comes back on its own — within the backoff window.
    let rejoined = wait_for(|| dashboard.connects() >= 2, Duration::from_secs(30)).await;
    assert!(
        rejoined,
        "the node has to reconnect after the subscription ended (connects: {})",
        dashboard.connects()
    );
}

/// A dashboard that accepts the connection and then says nothing must
/// not park the channel.
///
/// The connect request has a bound on its **headers**: without one,
/// the node would neither back off nor reconnect, and the operator
/// would watch a channel that is neither online nor offline
/// (issue #368).
#[tokio::test]
async fn a_dashboard_that_answers_never_does_not_park_the_channel() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.hold_the_connect(true).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    // The node gives up on the attempt — and says why.
    let failed = wait_for(
        || {
            node.app
                .console_status()
                .last_error
                .as_deref()
                .is_some_and(|e| e.contains("accepted the connection"))
        },
        Duration::from_secs(40),
    )
    .await;
    assert!(
        failed,
        "the node must give up on the silent dashboard: {:?}",
        node.app.console_status().last_error
    );

    // And it tries again.
    let reconnected = wait_for(|| dashboard.connects() >= 2, Duration::from_secs(30)).await;
    assert!(
        reconnected,
        "the node has to back off and try again (connects: {})",
        dashboard.connects()
    );
}

/// The node dials the new address at once when the operator changes
/// the settings.
///
/// The channel is sitting out a backoff, and the operator points it
/// somewhere else: the change must not wait out the backoff
/// (issue #368).
///
/// The row is written **without** a signal: the admin UI and the
/// channel are not always in the same process, and the poll is what
/// makes the change take effect then.
#[tokio::test]
async fn the_node_reconnects_at_once_when_the_settings_change() {
    // A dashboard that is not there: the node fails and backs off.
    let node = start_node("http://127.0.0.1:1/api/v1/", "", ACCESS_TOKEN).await;
    // Let the node fail a few times, so the backoff has grown.
    tokio::time::sleep(Duration::from_secs(3)).await;

    // The operator points the node at a dashboard that is there.
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    {
        let db = node.app.db.lock().await;
        pangolin_core::db::update_api_settings(&db, None, None, Some(dashboard.base_url()), None)
            .expect("the operator saves the new address");
    }

    let connected = wait_for(|| dashboard.connects() >= 1, Duration::from_secs(10)).await;
    assert!(
        connected,
        "the node must dial the new address at once (connects: {})",
        dashboard.connects()
    );
}

/// The node reconnects when the operator asks for it.
///
/// The "reconnect now" button: the channel may be sitting out a
/// backoff, and the operator wants the dial to happen without waiting
/// for it (issue #368).
#[tokio::test]
async fn the_node_reconnects_when_the_operator_asks_for_it() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    let joined = wait_for(|| dashboard.connects() >= 1, Duration::from_secs(10)).await;
    assert!(joined, "the node has to subscribe at least once");

    // The operator asks for a reconnect.
    node.app.request_console_reconnect();

    let rejoined = wait_for(|| dashboard.connects() >= 2, Duration::from_secs(15)).await;
    assert!(
        rejoined,
        "the node must reconnect when the operator asks for it (connects: {})",
        dashboard.connects()
    );
}

/// The channel dials with the **new** key after a rotation.
///
/// The rotation is the one thing the operator may do with the node
/// key — and it has to take effect at once: the channel comes back
/// with the new bearer (issue #368).
#[tokio::test]
async fn the_channel_dials_with_the_rotated_node_key() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    let joined = wait_for(|| dashboard.connects() >= 1, Duration::from_secs(10)).await;
    assert!(joined, "the node has to subscribe at least once");

    // The operator rotates the node key.
    let rotated = pangolin_core::credential::generate_node_key();
    {
        let db = node.app.db.lock().await;
        pangolin_core::db::update_api_settings(&db, Some(&rotated), None, None, None)
            .expect("the operator rotates the key");
    }
    // The admin UI wakes the channel after it wrote the row.
    node.app.notify_console_changed();

    let rejoined = wait_for(|| dashboard.connects() >= 2, Duration::from_secs(15)).await;
    assert!(
        rejoined,
        "the node must reconnect after the rotation (connects: {})",
        dashboard.connects()
    );
    let headers = dashboard.connect_headers().await;
    assert_eq!(
        headers.get("authorization").and_then(|v| v.to_str().ok()),
        Some(format!("Bearer {rotated}").as_str()),
        "the channel must present the new key"
    );
}

/// A command the dashboard retries succeeds the second time — the
/// content write overwrites by natural key (issue #453) — and the
/// write of the first attempt is not undone.
///
/// The dashboard's timeout must not roll the node back: the create
/// happened, and the retry answers 200 with the site still there
/// (issue #262, R17).
#[tokio::test]
async fn a_retried_create_overwrites_and_the_dashboard_treats_it_as_success() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    let node = start_node(dashboard.base_url(), "", ACCESS_TOKEN).await;

    let command = serde_json::json!({
        "id": "c-9",
        "method": "POST",
        "path": "/api/v1/sites",
        "body": { "name": "retried-site", "backend": "http://127.0.0.1:9999" },
    });
    dashboard.send_command(command.clone()).await;
    let first = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");
    assert_eq!(first["status"], 201, "{first}");

    // The dashboard did not see the answer and retries the command.
    dashboard.send_command(command).await;
    let second = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");
    assert_eq!(second["status"], 200, "{second}");
    assert_eq!(second["id"], "c-9");

    // The write of the first attempt is still there — the retry did
    // not undo it.
    let db = node.app.db.lock().await;
    let sites = pangolin_core::db::list_sites(&db).expect("the sites");
    assert!(
        sites.iter().any(|s| s.name == "retried-site"),
        "the site has to survive the retry"
    );
}

/// A dashboard that is unreachable does not affect the gateway's
/// forwarding.
///
/// The gateway is the **real binary** here: it has to keep proxying
/// while its dashboard channel is failing (issue #262, R16).
#[tokio::test]
async fn a_dashboard_outage_does_not_affect_forwarding() {
    use crate::harness::{
        InspectingBackend, NgxProcess, init_pangolin_db, raw_request, wait_for_log,
    };

    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let ngx = NgxProcess::start(move |db_path| {
        init_pangolin_db(db_path);
        let conn = rusqlite::Connection::open(db_path).expect("open the database");
        // A console API that points at a closed port: the channel fails
        // from the first attempt on.
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO api_config (id, node_key, access_token, console_api, console_enabled, updated_at)
             VALUES (1, 'the-e2e-node-key', 'the-e2e-access-token',
                     'http://127.0.0.1:1/api/v1/', 1, ?1)",
            rusqlite::params![now],
        )
        .expect("seed the api_config row");
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO sites (name, backend, enabled, host_mode, host_custom, created_at, updated_at)
             VALUES ('direct-site', ?1, 1, 'passthrough', NULL, ?2, ?2)",
            rusqlite::params![format!("http://{backend_addr}"), now],
        )
        .expect("insert the site");
        let now = chrono::Utc::now().to_rfc3339();
        conn.execute(
            "INSERT INTO domains (domain, site_name, enabled, created_at) VALUES ('direct.test', 'direct-site', 1, ?1)",
            rusqlite::params![now],
        )
        .expect("insert the domain");
    })
    .await;

    let addr = format!("127.0.0.1:{}", ngx.http_port);
    let (status, body) = raw_request(&addr, "direct.test", "GET", "/api/echo", b"").await;
    assert_eq!(
        status, 200,
        "the gateway has to keep proxying while the dashboard is down (body={body:?})"
    );

    // The channel really was failing — the node could not reach the
    // dashboard it was told to dial. The channel writes that failure
    // to its own log line, and it does so on its own schedule: the
    // test waits for the line instead of reading the log once, because
    // the log's capture task can lose to the test task. The prefix is
    // "console:" since issue #430 renamed the product.
    assert!(
        wait_for_log(
            &ngx.log,
            "console: the channel failed",
            Duration::from_secs(30)
        )
        .await,
        "the dashboard channel has to report its failure:\n{}",
        ngx.log_string()
    );
}

/// The node's outbound client refuses a dashboard whose certificate
/// no root store signs.
///
/// The client's roots are the **system's** certificate store (issue
/// #262, R18): a dashboard with a self-signed certificate is refused,
/// exactly like a provider range list served by one. There is no
/// "skip verification" path.
#[tokio::test]
async fn the_outbound_client_refuses_an_invalid_certificate() {
    use std::convert::Infallible;
    use std::sync::Arc;

    use bytes::Bytes;
    use http_body_util::Full;
    use hyper::service::service_fn;
    use hyper_util::rt::TokioIo;
    use rustls::pki_types::pem::PemObject;
    use rustls::pki_types::{CertificateDer, PrivateKeyDer};
    use tokio::net::TcpListener;

    // A certificate nobody signed.
    let cert_key = rcgen::generate_simple_self_signed(vec!["localhost".to_string()])
        .expect("generate the self-signed certificate");
    let certs = vec![
        CertificateDer::from_pem_reader(cert_key.cert.pem().as_bytes())
            .expect("the certificate parses"),
    ];
    let key = PrivateKeyDer::from_pem_reader(cert_key.signing_key.serialize_pem().as_bytes())
        .expect("the key parses");
    let server_config = rustls::ServerConfig::builder()
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .expect("the server config builds");
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(server_config));

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the TLS server");
    let port = listener.local_addr().expect("the local address").port();
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let acceptor = acceptor.clone();
            tokio::spawn(async move {
                let Ok(tls) = acceptor.accept(stream).await else {
                    return;
                };
                let service = service_fn(|_req| async {
                    Ok::<_, Infallible>(hyper::Response::new(Full::new(Bytes::from_static(b"ok"))))
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(TokioIo::new(tls), service)
                    .await;
            });
        }
    });

    let client = ngx::http_client::build_stream_client().expect("the outbound client builds");
    let error = client
        .get(format!("https://localhost:{port}/"))
        .send()
        .await
        .expect_err("an untrusted certificate has to be refused");
    let message = format!("{error:?}");
    assert!(
        message.to_lowercase().contains("certificate"),
        "the refusal has to name the certificate: {message}"
    );
}

/// Wait until `condition` holds.
async fn wait_for<F: Fn() -> bool>(condition: F, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        if condition() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    condition()
}

// ── The certificate extension (issue #371) ───────────────────────────────

/// A self-signed certificate with the given name, generated on the
/// spot.
///
/// The node parses the blob with openssl, so the test generates a real
/// certificate rather than a PEM-looking string: a stub would not fail
/// when the parsing contract changes.
fn self_signed(domain: &str, expired: bool) -> String {
    use openssl::asn1::Asn1Time;
    use openssl::bn::{BigNum, MsbOption};
    use openssl::hash::MessageDigest;
    use openssl::nid::Nid;
    use openssl::x509::extension::SubjectAlternativeName;
    use openssl::x509::{X509, X509NameBuilder};

    let group = openssl::ec::EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).expect("curve");
    let ec_key = openssl::ec::EcKey::generate(&group).expect("ec key");
    let key_pem = String::from_utf8(ec_key.private_key_to_pem().expect("key pem")).expect("utf8");
    let pkey = openssl::pkey::PKey::from_ec_key(ec_key).expect("pkey");

    let mut builder = X509::builder().expect("builder");
    builder.set_version(2).expect("version");
    let mut name = X509NameBuilder::new().expect("name builder");
    name.append_entry_by_text("CN", domain).expect("cn");
    let name = name.build();
    builder.set_subject_name(&name).expect("subject");
    builder.set_issuer_name(&name).expect("issuer");
    builder.set_pubkey(&pkey).expect("pubkey");
    builder
        .set_not_before(&Asn1Time::days_from_now(0).expect("not before"))
        .expect("set not before");
    if expired {
        // A certificate that has expired already: the node can serve
        // it no more and has to renew it.
        builder
            .set_not_after(&Asn1Time::days_from_now(0).expect("not after"))
            .expect("set not after");
    } else {
        builder
            .set_not_after(&Asn1Time::days_from_now(365).expect("not after"))
            .expect("set not after");
    }
    let mut serial = BigNum::new().expect("bn");
    serial
        .rand(64, MsbOption::MAYBE_ZERO, false)
        .expect("serial");
    builder
        .set_serial_number(&serial.to_asn1_integer().expect("serial integer"))
        .expect("set serial");
    let mut san = SubjectAlternativeName::new();
    san.dns(domain);
    let san = san.build(&builder.x509v3_context(None, None)).expect("san");
    builder.append_extension(san).expect("append san");
    builder.sign(&pkey, MessageDigest::sha256()).expect("sign");

    format!(
        "{}\n{}\n",
        key_pem.trim_end(),
        String::from_utf8(builder.build().to_pem().expect("cert pem"))
            .expect("utf8")
            .trim_end()
    )
}

/// The expiry of the leaf certificate in a blob.
///
/// The blob is the key PEM followed by the chain; the leaf is the
/// first certificate in it. The node records this value in the row's
/// `expires_at`, so the test reads it the same way.
fn leaf_expiry(blob: &str) -> chrono::DateTime<chrono::Utc> {
    let pem = blob
        .split("-----BEGIN CERTIFICATE-----")
        .nth(1)
        .expect("the blob carries a certificate");
    let pem = format!("-----BEGIN CERTIFICATE-----{pem}");
    let cert = openssl::x509::X509::from_pem(pem.as_bytes()).expect("the certificate");
    let epoch = openssl::asn1::Asn1Time::from_unix(0).expect("the epoch");
    let diff = epoch.diff(cert.not_after()).expect("the difference");
    let unix = diff.days as i64 * 86_400 + diff.secs as i64;
    chrono::DateTime::from_timestamp(unix, 0).expect("the expiry")
}

/// A cluster node with a domain that has a valid certificate.
///
/// The blob is on disk and the row points at it — the node finds the
/// certificate valid and does not issue, which is what lets the test
/// drive the **permit** and the **publication** without an ACME
/// server.
async fn cluster_node_with_a_certificate(
    dashboard: &MockDashboard,
    domain: &str,
) -> (Arc<App>, std::path::PathBuf, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    config.acme.cert_dir = dir.path().join("certs").to_string_lossy().into_owned();
    // The ACME directory points at a closed port: the test drives the
    // **permit** and the **publication**, and the node must never
    // reach a real ACME server from a test.
    config.acme.acme_directory = "http://127.0.0.1:1/directory".to_string();
    // The certificate directory points into the tempdir: the default
    // one is relative ("./certs"), and a test must not write into the
    // repository.
    let cert_manager = CertManager::new(
        dir.path().join("certs"),
        None,
        "https://acme-v02.api.letsencrypt.org/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        App::new(
            dir.path().join("pangolin.db").to_str().expect("utf8"),
            config,
            cert_manager,
        )
        .expect("App::new"),
    );
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_api_config(
            &db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: KNOWN_NODE_KEY.into(),
                access_token: ACCESS_TOKEN.into(),
                console_api: dashboard.base_url().into(),
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("the row is seeded");
    }

    // The certificate: a real blob on disk and the row that points at
    // it.
    let cert_dir = app.cert_manager.cert_dir.clone();
    std::fs::create_dir_all(&cert_dir).expect("the cert dir");
    let blob = self_signed(domain, false);
    let path = cert_dir.join(domain);
    std::fs::write(&path, blob.as_bytes()).expect("the blob");
    // The row's expiry is the leaf's own expiry: the node records
    // what the material says, not what the test hoped for.
    let expiry = leaf_expiry(&blob);

    {
        let db = app.db.lock().await;
        let now = chrono::Utc::now();
        pangolin_core::db::upsert_domain(
            &db,
            &pangolin_core::types::Domain {
                domain: domain.to_string(),
                site_name: "the-site".into(),
                enabled: true,
                auto_issue: true,
                dns_provider: None,
                challenge_kind: None,
                created_at: now,
            },
        )
        .expect("the domain row");
        pangolin_core::db::upsert_cert(
            &db,
            &pangolin_core::types::Cert {
                domain: domain.to_string(),
                cert_file: path.to_string_lossy().into_owned(),
                key_file: path.to_string_lossy().into_owned(),
                expires_at: Some(expiry),
                created_at: now,
                sans: vec![domain.to_string()],
                source: "acme".into(),
                acme_dns_provider: None,
                acme_account_id: None,
                issued_at: now.timestamp(),
                status: pangolin_core::types::CertStatus::Issued,
                started_at: None,
                last_error: None,
                next_retry_at: None,
                error_class: None,
                attempt_count: 0,
                order_url: None,
            },
        )
        .expect("the certificate row");
    }
    // The temporary directory is returned with the node: dropping it
    // would take the certificate away from under the node's feet.
    (app, path, dir)
}

/// A cluster node with a domain row but no certificate.
///
/// The node may ask for a permit and it may sign — the ACME directory
/// points at a closed port, so the issuance fails right after the
/// permit. That is the window the permit arbitration exists for: the
/// issuer took the permit and did not deliver (issue #371, R6).
async fn cluster_node_with_a_domain(
    dashboard: &MockDashboard,
    domain: &str,
) -> (Arc<App>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    config.acme.cert_dir = dir.path().join("certs").to_string_lossy().into_owned();
    // The ACME directory points at a closed port: the test drives the
    // **permit**, and the node must never reach a real ACME server
    // from a test.
    config.acme.acme_directory = "http://127.0.0.1:1/directory".to_string();
    let cert_manager = CertManager::new(
        dir.path().join("certs"),
        None,
        "http://127.0.0.1:1/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        App::new(
            dir.path().join("pangolin.db").to_str().expect("utf8"),
            config,
            cert_manager,
        )
        .expect("App::new"),
    );
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_api_config(
            &db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: KNOWN_NODE_KEY.into(),
                access_token: ACCESS_TOKEN.into(),
                console_api: dashboard.base_url().into(),
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("the row is seeded");
        let now = chrono::Utc::now();
        pangolin_core::db::upsert_domain(
            &db,
            &pangolin_core::types::Domain {
                domain: domain.to_string(),
                site_name: "the-site".into(),
                enabled: true,
                auto_issue: true,
                dns_provider: None,
                challenge_kind: None,
                created_at: now,
            },
        )
        .expect("the domain row");
    }
    (app, dir)
}

/// A cluster node that serves a name with a wildcard certificate but
/// has no domain row for the certificate's own identifier.
///
/// The certificate is filed under `example.com` and covers
/// `*.example.com`; the node has a domain row for
/// `www.example.com` and **none** for `example.com` — so it may
/// serve the name, but it may not sign the identifier (issue #433).
async fn cluster_node_without_the_identifiers_domain(
    dashboard: &MockDashboard,
) -> (Arc<App>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    config.acme.cert_dir = dir.path().join("certs").to_string_lossy().into_owned();
    config.acme.acme_directory = "http://127.0.0.1:1/directory".to_string();
    let cert_manager = CertManager::new(
        dir.path().join("certs"),
        None,
        "http://127.0.0.1:1/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        App::new(
            dir.path().join("pangolin.db").to_str().expect("utf8"),
            config,
            cert_manager,
        )
        .expect("App::new"),
    );
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_api_config(
            &db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: KNOWN_NODE_KEY.into(),
                access_token: ACCESS_TOKEN.into(),
                console_api: dashboard.base_url().into(),
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("the row is seeded");
        let now = chrono::Utc::now();
        pangolin_core::db::upsert_domain(
            &db,
            &pangolin_core::types::Domain {
                domain: "www.example.com".to_string(),
                site_name: "the-site".into(),
                enabled: true,
                auto_issue: true,
                dns_provider: None,
                challenge_kind: None,
                created_at: now,
            },
        )
        .expect("the domain row");

        // The certificate: a wildcard blob on disk and the row that
        // points at it.
        let cert_dir = app.cert_manager.cert_dir.clone();
        std::fs::create_dir_all(&cert_dir).expect("the cert dir");
        let blob = self_signed("*.example.com", false);
        let path = cert_dir.join("example.com");
        std::fs::write(&path, blob.as_bytes()).expect("the blob");
        pangolin_core::db::upsert_cert(
            &db,
            &pangolin_core::types::Cert {
                domain: "example.com".to_string(),
                cert_file: path.to_string_lossy().into_owned(),
                key_file: path.to_string_lossy().into_owned(),
                expires_at: Some(leaf_expiry(&blob)),
                created_at: now,
                sans: vec!["*.example.com".to_string()],
                source: "acme".into(),
                acme_dns_provider: None,
                acme_account_id: None,
                issued_at: now.timestamp(),
                status: pangolin_core::types::CertStatus::Issued,
                started_at: None,
                last_error: None,
                next_retry_at: None,
                error_class: None,
                attempt_count: 0,
                order_url: None,
            },
        )
        .expect("the certificate row");
    }
    (app, dir)
}

/// The cluster provider of a node.
fn cluster_provider(app: Arc<App>) -> Arc<ngx::cert_provider::NodeCertProvider> {
    let parsed_certs = Arc::new(ngx::cert_cache::ParsedCertCache::new());
    let acme = Arc::new(ngx::acme::AcmeState::empty(parsed_certs));
    let dash =
        Arc::new(ngx::console_cert::ConsoleCert::new(app.clone()).expect("the dashboard client"));
    ngx::cert_provider::NodeCertProvider::new(app, acme, dash)
}

/// A granted permit lets the node finish and publish the certificate.
///
/// The node asks the dashboard for a permit **before** it issues; the
/// permit is granted, and the certificate it holds is published to the
/// dashboard's central store (issue #371, R5).
#[tokio::test]
async fn a_granted_permit_lets_the_node_publish_its_certificate() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::Granted).await;

    let (app, path, _dir) = cluster_node_with_a_certificate(&dashboard, "example.com").await;
    assert!(path.exists(), "the certificate must be on disk: {path:?}");
    let provider = cluster_provider(app.clone());

    let outcome = provider
        .ensure_cert("example.com")
        .await
        .expect("the attempt finishes");
    assert!(
        !outcome.issued(),
        "the certificate was already valid: {outcome:?}"
    );

    // The permit was asked for — with the certificate's identifier.
    let permits = dashboard.permits().await;
    assert_eq!(permits.len(), 1, "{permits:?}");
    assert_eq!(permits[0].0, "example.com");
    assert!(permits[0].1, "the permit must be granted: {permits:?}");

    // The certificate was published to the central store.
    let published = dashboard.published_certs().await;
    assert_eq!(published.len(), 1, "{published:?}");
    assert_eq!(published[0].0, "example.com");
    assert!(
        published[0].1.contains("-----BEGIN CERTIFICATE-----"),
        "the PEM must be published: {}",
        published[0].1
    );
}

/// A refused permit stops the issuance — and the reason is visible.
///
/// The node does not decide whether it may issue: the dashboard does.
/// A refusal is not an error, it is a decision (issue #371, R5).
#[tokio::test]
async fn a_refused_permit_stops_the_issuance() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::HeldByOther).await;

    let (app, path, _dir) = cluster_node_with_a_certificate(&dashboard, "example.com").await;
    assert!(path.exists(), "the certificate must be on disk: {path:?}");
    let provider = cluster_provider(app.clone());

    let outcome = provider
        .ensure_cert("example.com")
        .await
        .expect("the attempt finishes");
    let reason = outcome.reason().expect("the attempt was skipped");
    assert!(
        reason.contains("gw-02"),
        "the holder must be named: {reason}"
    );

    // Nothing was published: the node did not issue.
    assert!(
        dashboard.published_certs().await.is_empty(),
        "a refused permit must not publish anything"
    );
}

/// The node publishes the challenges it answers, and pulls the ones
/// its peers published (issue #371, R9 and R10).
#[tokio::test]
async fn the_node_publishes_and_pulls_its_challenges() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;

    let (app, _path, _dir) = cluster_node_with_a_certificate(&dashboard, "example.com").await;
    let provider = cluster_provider(app.clone());

    // The dashboard published a challenge of the issuer's node.
    dashboard
        .publish_challenge("the-peer-token", "the-peer-key-authorization")
        .await;

    // The node pulls it — its own file does not have it.
    let answer = provider
        .challenge_response("the-peer-token")
        .await
        .expect("the challenge is answered");
    assert_eq!(answer, "the-peer-key-authorization");

    // A challenge nobody published is not answered.
    assert!(
        provider
            .challenge_response("the-unknown-token")
            .await
            .is_none(),
        "an unknown challenge must not be answered"
    );
}

/// A standalone node does not dial the dashboard at all.
///
/// The node has credentials and a dashboard address, and it still does
/// not dial: the runtime mode is the node's product shape, and a
/// standalone node has no fleet (issue #371, R3).
#[tokio::test]
async fn a_standalone_node_does_not_dial_the_dashboard() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;

    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    // The certificate directory points into the tempdir: the default
    // one is relative ("./certs"), and a test must not write into the
    // repository.
    let cert_manager = CertManager::new(
        dir.path().join("certs"),
        None,
        "https://acme-v02.api.letsencrypt.org/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        App::new(
            dir.path().join("pangolin.db").to_str().expect("utf8"),
            config,
            cert_manager,
        )
        .expect("App::new"),
    );
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_api_config(
            &db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: KNOWN_NODE_KEY.into(),
                access_token: ACCESS_TOKEN.into(),
                console_api: dashboard.base_url().into(),
                // The node is a standalone node — and it does not dial.
                console_enabled: false,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("the row is seeded");
    }

    let client = ngx::console_client::ConsoleClient::new(
        app.clone(),
        api::protocol::signature::dashboard_key(),
    )
    .expect("the outbound client");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { client.run(shutdown).await })
    };

    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(
        dashboard.connects(),
        0,
        "a standalone node must not dial the dashboard"
    );

    shutdown.cancel();
    handle.abort();
}

/// One permit per identifier: the second applicant is refused.
///
/// The dashboard holds the identifier while the permit is live, and
/// the issuance's result releases it (issue #371, R6).
///
/// The first applicant here **fails** to issue — its ACME server is
/// not reachable — so it never publishes a result and the identifier
/// stays held. That is the window the arbitration exists for: the
/// issuer took the permit and did not deliver.
#[tokio::test]
async fn only_one_node_gets_the_permit_for_an_identifier() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::Granted).await;

    // The first applicant takes the permit — and then cannot deliver.
    let (app, _dir) = cluster_node_with_a_domain(&dashboard, "example.com").await;
    let provider = cluster_provider(app.clone());
    let first = provider.ensure_cert("example.com").await;
    assert!(
        first.is_err(),
        "the issuance cannot succeed without an ACME server: {first:?}"
    );

    // The second one is refused: the identifier is held.
    let (app, _dir) = cluster_node_with_a_domain(&dashboard, "example.com").await;
    let provider = cluster_provider(app.clone());
    let second = provider
        .ensure_cert("example.com")
        .await
        .expect("the second attempt");
    let reason = second.reason().expect("the second attempt was refused");
    assert!(
        reason.contains("gw-01"),
        "the holder must be named: {reason}"
    );

    // The permits the dashboard saw.
    let permits = dashboard.permits().await;
    assert_eq!(permits.len(), 2, "{permits:?}");
    assert!(
        permits[0].1,
        "the first permit must be granted: {permits:?}"
    );
    assert!(
        !permits[1].1,
        "the second permit must be refused: {permits:?}"
    );
}

/// The dashboard hands a certificate down and the node installs it.
///
/// The installation is a **command frame** down the subscription — the
/// node has no inbound management port (issue #371, R7).
#[tokio::test]
async fn a_certificate_the_dashboard_hands_down_is_installed() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;

    // A node with the channel up and the certificate provider
    // installed — the peer of the issuer.
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    config.acme.acme_directory = "http://127.0.0.1:1/directory".to_string();
    let cert_manager = CertManager::new(
        dir.path().join("certs"),
        None,
        "http://127.0.0.1:1/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        App::new(
            dir.path().join("pangolin.db").to_str().expect("utf8"),
            config,
            cert_manager,
        )
        .expect("App::new"),
    );
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_api_config(
            &db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: KNOWN_NODE_KEY.into(),
                access_token: ACCESS_TOKEN.into(),
                console_api: dashboard.base_url().into(),
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("the row is seeded");
    }
    // The certificate provider of the node: the API's `PUT` handler
    // dispatches through it.
    let provider = cluster_provider(app.clone());
    app.set_cert_provider(provider).await;

    let client = ConsoleClient::new(app.clone(), api::protocol::signature::dashboard_key())
        .expect("the outbound client");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { client.run(shutdown).await })
    };

    // The dashboard hands the certificate down.
    let blob = self_signed("example.com", false);
    dashboard
        .send_command(serde_json::json!({
            "id": "c-cert",
            "method": "PUT",
            "path": "/api/v1/certs/example.com",
            "body": { "blob": blob },
        }))
        .await;
    let report = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node reports the result");
    assert_eq!(report["id"], "c-cert");
    assert_eq!(report["status"], 200, "{report}");

    // The node holds the certificate, and it came from the central
    // store.
    let row = app
        .with_db_or(|db| pangolin_core::db::get_cert(db, "example.com").unwrap_or(None))
        .await
        .expect("the row is there");
    assert_eq!(row.source, "central", "the row must be filed as central");
    assert_eq!(row.status, pangolin_core::types::CertStatus::Issued);
    assert_eq!(row.sans, vec!["example.com".to_string()]);

    // And the blob on disk is the one the dashboard sent.
    let on_disk = tokio::fs::read_to_string(&row.cert_file)
        .await
        .expect("the blob");
    assert_eq!(on_disk, blob, "the blob must be the one that was sent");

    shutdown.cancel();
    handle.abort();
}

/// The permit request carries the material the node holds.
///
/// The KynoCDN Console compares it with its own copy to tell a
/// renewal from a first issuance: without it, the console refuses
/// every renewal of a certificate the node signed itself (issue #433).
#[tokio::test]
async fn the_permit_request_carries_the_material_the_node_holds() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::Granted).await;

    let (app, path, _dir) = cluster_node_with_a_certificate(&dashboard, "example.com").await;
    let blob = tokio::fs::read(&path).await.expect("the blob");
    let provider = cluster_provider(app.clone());

    provider
        .ensure_cert("example.com")
        .await
        .expect("the attempt finishes");

    let bodies = dashboard.permit_bodies().await;
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let body = &bodies[0];
    assert_eq!(body["domain"], "example.com");

    // The digest of the blob the node holds.
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(&blob);
    let digest = hex::encode(hasher.finalize().to_vec());
    assert_eq!(body["sha256"], digest.as_str(), "{body}");

    // The expiry of the leaf the node holds.
    let expiry = leaf_expiry(&String::from_utf8(blob).expect("the blob is utf8"));
    assert_eq!(body["expires_at"], expiry.to_rfc3339(), "{body}");
}

/// A node that holds nothing sends neither field.
///
/// No digest is ever invented: the console has to be able to tell
/// "the node holds nothing" from "the node holds something old"
/// (issue #433).
#[tokio::test]
async fn a_permit_request_without_material_carries_neither_field() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::Granted).await;

    let (app, _dir) = cluster_node_with_a_domain(&dashboard, "example.com").await;
    let provider = cluster_provider(app.clone());

    provider
        .ensure_cert("example.com")
        .await
        .expect_err("the issuance cannot succeed without an ACME server");

    let bodies = dashboard.permit_bodies().await;
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    let body = &bodies[0];
    assert_eq!(body["domain"], "example.com");
    assert!(body.get("sha256").is_none(), "{body}");
    assert!(body.get("expires_at").is_none(), "{body}");
}

/// A refused permit writes a retryable state to the row.
///
/// The refusal is a decision, not an error — but the operator has to
/// see it, and the node has to come back on the console's own
/// schedule instead of on the next renewal tick (issue #433).
#[tokio::test]
async fn a_refused_permit_writes_a_retryable_state() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::HeldByOther).await;

    let (app, _dir) = cluster_node_with_a_domain(&dashboard, "example.com").await;
    let provider = cluster_provider(app.clone());

    let outcome = provider
        .ensure_cert("example.com")
        .await
        .expect("the attempt finishes");
    assert!(outcome.reason().is_some(), "the attempt was skipped");

    let row = app
        .with_db_or(|db| pangolin_core::db::get_cert(db, "example.com").unwrap_or(None))
        .await
        .expect("the row is there");
    assert_eq!(row.status, pangolin_core::types::CertStatus::Failed);
    assert_eq!(
        row.error_class,
        Some(pangolin_core::types::CertErrorClass::Transient)
    );
    assert_eq!(row.attempt_count, 1);

    // The reason names the holder and the moment the node comes back.
    let last_error = row.last_error.expect("the reason");
    assert!(last_error.contains("gw-02"), "{last_error}");
    let next_retry_at = row.next_retry_at.expect("the next attempt");
    let in_secs = (next_retry_at - chrono::Utc::now()).num_seconds();
    assert!(
        (50..=60).contains(&in_secs),
        "the console asked to come back in 60s, not {in_secs}s"
    );
}

/// A refused permit does not touch a row that holds a valid
/// certificate.
///
/// The node asks for a permit on every tick and a peer holding it is
/// normal: marking the row as failed would make the dashboard's
/// failure counts meaningless (issue #433).
#[tokio::test]
async fn a_refused_permit_leaves_a_valid_certificate_alone() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::HeldByOther).await;

    let (app, _path, _dir) = cluster_node_with_a_certificate(&dashboard, "example.com").await;
    let provider = cluster_provider(app.clone());

    provider
        .ensure_cert("example.com")
        .await
        .expect("the attempt finishes");

    let row = app
        .with_db_or(|db| pangolin_core::db::get_cert(db, "example.com").unwrap_or(None))
        .await
        .expect("the row is there");
    assert_eq!(row.status, pangolin_core::types::CertStatus::Issued);
    assert!(row.next_retry_at.is_none(), "{row:?}");
    assert!(row.last_error.is_none(), "{row:?}");
    assert_eq!(row.attempt_count, 0);
}

/// The node does not ask for a permit for an identifier it cannot
/// sign.
///
/// A permit the node will never use blocks the identifier for the
/// console's permit lifetime, and the node takes a new one on every
/// tick (issue #433).
#[tokio::test]
async fn no_permit_is_asked_for_an_identifier_the_node_cannot_sign() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::Granted).await;

    let (app, _dir) = cluster_node_without_the_identifiers_domain(&dashboard).await;
    let provider = cluster_provider(app.clone());

    let outcome = provider
        .ensure_cert("www.example.com")
        .await
        .expect("the attempt finishes");
    let reason = outcome.reason().expect("the attempt was skipped");
    assert!(reason.contains("example.com"), "{reason}");
    assert!(reason.contains("domains"), "{reason}");

    // No permit was asked for at all.
    assert!(
        dashboard.permits().await.is_empty(),
        "the node must not ask for a permit it cannot use"
    );
}

/// A cluster node that serves a name with a **covering**
/// certificate whose leaf has expired.
///
/// The certificate is filed under `example.com` and covers
/// `*.example.com`, and its leaf has expired already: the node has
/// to renew it. The node holds a domain row for the identifier
/// (`example.com`) as well as for the name it serves
/// (`www.example.com`), so it may sign the identifier — the permit
/// is the only thing in the way (issue #433).
async fn cluster_node_with_an_expired_covering_certificate(
    dashboard: &MockDashboard,
) -> (Arc<App>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    config.acme.cert_dir = dir.path().join("certs").to_string_lossy().into_owned();
    config.acme.acme_directory = "http://127.0.0.1:1/directory".to_string();
    let cert_manager = CertManager::new(
        dir.path().join("certs"),
        None,
        "http://127.0.0.1:1/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        App::new(
            dir.path().join("pangolin.db").to_str().expect("utf8"),
            config,
            cert_manager,
        )
        .expect("App::new"),
    );
    {
        let db = app.db.lock().await;
        pangolin_core::db::upsert_api_config(
            &db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: KNOWN_NODE_KEY.into(),
                access_token: ACCESS_TOKEN.into(),
                console_api: dashboard.base_url().into(),
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("the row is seeded");
        let now = chrono::Utc::now();
        for domain in ["www.example.com", "example.com"] {
            pangolin_core::db::upsert_domain(
                &db,
                &pangolin_core::types::Domain {
                    domain: domain.to_string(),
                    site_name: "the-site".into(),
                    enabled: true,
                    auto_issue: true,
                    dns_provider: None,
                    challenge_kind: None,
                    created_at: now,
                },
            )
            .expect("the domain row");
        }

        // The certificate: an expired wildcard blob on disk and the
        // row that points at it.
        let cert_dir = app.cert_manager.cert_dir.clone();
        std::fs::create_dir_all(&cert_dir).expect("the cert dir");
        let blob = self_signed("*.example.com", true);
        let path = cert_dir.join("example.com");
        std::fs::write(&path, blob.as_bytes()).expect("the blob");
        pangolin_core::db::upsert_cert(
            &db,
            &pangolin_core::types::Cert {
                domain: "example.com".to_string(),
                cert_file: path.to_string_lossy().into_owned(),
                key_file: path.to_string_lossy().into_owned(),
                expires_at: Some(leaf_expiry(&blob)),
                created_at: now,
                sans: vec!["*.example.com".to_string()],
                source: "acme".into(),
                acme_dns_provider: None,
                acme_account_id: None,
                issued_at: now.timestamp(),
                status: pangolin_core::types::CertStatus::Issued,
                started_at: None,
                last_error: None,
                next_retry_at: None,
                error_class: None,
                attempt_count: 0,
                order_url: None,
            },
        )
        .expect("the certificate row");
    }
    (app, dir)
}

/// A refused permit writes the state onto the row the renewal loop
/// reads.
///
/// The node serves `www.example.com` with a certificate that is filed
/// under `example.com` — and that certificate's leaf has expired, so
/// the node has to renew it. The console refuses the permit, and the
/// state has to land on the row of the name the node was asked about
/// (`www.example.com`): the renewal loop decides from that row
/// whether it may try the name again. The identifier's own row stays
/// untouched — the covering certificate still resolves the
/// identifier, and a status flip would drop it (issue #433).
#[tokio::test]
async fn a_refused_permit_writes_the_state_onto_the_row_the_loop_reads() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::HeldByOther).await;

    let (app, _dir) = cluster_node_with_an_expired_covering_certificate(&dashboard).await;
    let provider = cluster_provider(app.clone());

    provider
        .ensure_cert("www.example.com")
        .await
        .expect("the attempt finishes");

    // The permit was asked for the identifier — the certificate that
    // covers the name, not the name itself.
    let bodies = dashboard.permit_bodies().await;
    assert_eq!(bodies.len(), 1, "{bodies:?}");
    assert_eq!(bodies[0]["domain"], "example.com");

    // The state is on the name's own row: the loop reads that one.
    let row = app
        .with_db_or(|db| pangolin_core::db::get_cert(db, "www.example.com").unwrap_or(None))
        .await
        .expect("the row is there");
    assert_eq!(row.status, pangolin_core::types::CertStatus::Failed);
    assert_eq!(
        row.error_class,
        Some(pangolin_core::types::CertErrorClass::Transient)
    );
    assert_eq!(row.attempt_count, 1);
    let next_retry_at = row.next_retry_at.expect("the next attempt");
    let in_secs = (next_retry_at - chrono::Utc::now()).num_seconds();
    assert!(
        (50..=60).contains(&in_secs),
        "the console asked to come back in 60s, not {in_secs}s"
    );

    // The identifier's own row is untouched: the certificate still
    // resolves the identifier, and the node still serves it.
    let covering = app
        .with_db_or(|db| pangolin_core::db::get_cert(db, "example.com").unwrap_or(None))
        .await
        .expect("the row is there");
    assert_eq!(covering.status, pangolin_core::types::CertStatus::Issued);
    assert!(covering.next_retry_at.is_none(), "{covering:?}");
    assert_eq!(covering.attempt_count, 0);
}

/// A refused permit keeps the status of the certificate the node
/// holds.
///
/// The status of a certificate belongs to the ACME engine: a refusal
/// says that no permit was granted, not that the certificate is
/// broken. Flipping the row would drop the certificate from the
/// candidates the identifier is resolved from — the node would ask for
/// its next permit under a different identifier and could sign a second
/// certificate for a name the fleet coordinates (issue #433).
///
/// The console's schedule still lands on the row: the renewal loop
/// reads `next_retry_at` whatever the row's status is.
#[tokio::test]
async fn a_refused_permit_keeps_the_status_of_the_certificate_it_holds() {
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    dashboard.set_permit(Permit::HeldByOther).await;

    let (app, _dir) = cluster_node_with_an_expired_covering_certificate(&dashboard).await;
    let provider = cluster_provider(app.clone());

    provider
        .ensure_cert("example.com")
        .await
        .expect("the attempt finishes");

    let row = app
        .with_db_or(|db| pangolin_core::db::get_cert(db, "example.com").unwrap_or(None))
        .await
        .expect("the row is there");
    // The status is the ACME engine's: a refusal does not break the
    // certificate.
    assert_eq!(row.status, pangolin_core::types::CertStatus::Issued);
    // The refusal is still visible, and the console's schedule is on
    // the row.
    assert_eq!(
        row.error_class,
        Some(pangolin_core::types::CertErrorClass::Transient)
    );
    assert_eq!(row.attempt_count, 1);
    let next_retry_at = row.next_retry_at.expect("the next attempt");
    let in_secs = (next_retry_at - chrono::Utc::now()).num_seconds();
    assert!(
        (50..=60).contains(&in_secs),
        "the console asked to come back in 60s, not {in_secs}s"
    );

    // The identifier is stable: the next attempt asks for the same
    // one, not for the name the node serves.
    provider
        .ensure_cert("www.example.com")
        .await
        .expect("the attempt finishes");
    let bodies = dashboard.permit_bodies().await;
    assert_eq!(bodies.len(), 2, "{bodies:?}");
    assert_eq!(bodies[1]["domain"], "example.com");
}

// ─────────────────────────────────────────────────────────────────
//  Issue #437 — the whole loop: the node reports, the console
//  dispatches, the node enforces, the console revokes.
// ─────────────────────────────────────────────────────────────────

#[tokio::test]
async fn a_blocked_client_is_reported_to_the_console() {
    // R1/R2/R5: the node tells the console which clients its own
    // rate limiter blocked — per site, with the channel's
    // credentials and nothing else.
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    let node = start_node(dashboard.base_url(), KNOWN_NODE_KEY, "").await;

    add_site_with_a_limit(&node.app, "example", 1).await;
    let cfg = site_limits(&node.app, "example");
    let client: std::net::IpAddr = "203.0.113.7".parse().expect("an address");

    // The first request is counted, the second one trips the site's
    // request limit.
    node.app.rate_limiter.check(
        "example",
        &cfg,
        Some(client),
        None,
        Some("/"),
        pangolin_core::ratelimit::ClientGeo::default(),
    );
    for _ in 0..2 {
        let decision = node.app.rate_limiter.check(
            "example",
            &cfg,
            Some(client),
            None,
            Some("/"),
            pangolin_core::ratelimit::ClientGeo::default(),
        );
        assert!(
            matches!(
                decision,
                pangolin_core::ratelimit::LimitDecision::Throttled { .. }
            ),
            "the client trips the limit, got {decision:?}"
        );
    }

    let report = dashboard
        .wait_for_block_report(REPORT_TIMEOUT)
        .await
        .expect("the console receives the block report");
    let blocks = report["blocks"]
        .as_array()
        .expect("the report carries blocks");
    let entry = blocks
        .iter()
        .find(|b| b["ip"] == "203.0.113.7")
        .expect("the report names the client");
    assert_eq!(entry["site"], "example", "the report names the site");
    assert_eq!(entry["status"], 429, "the verdict of the last rejection");
    assert!(
        entry["throttled"].as_u64().unwrap_or_default() >= 1,
        "the site's own counter is carried: {entry}"
    );

    // The report carries no organisation and no workspace: the node
    // has no such identity, and the bearer credential is the node's
    // identity (R5).
    assert!(
        report.get("organization").is_none() && report.get("workspace").is_none(),
        "the body carries no organisation and no workspace: {report}"
    );

    // The credentials are exactly the channel's three headers: no
    // access token and no hostname (R5).
    let headers = dashboard.block_report_headers().await;
    assert!(
        headers.get("authorization").is_some(),
        "the report carries the bearer credential: {headers:?}"
    );
    assert!(headers.get("x-pangolin-node-ts").is_some());
    assert!(headers.get("x-pangolin-node-nonce").is_some());
    assert!(
        headers.get("x-pangolin-access-token").is_none(),
        "the report carries no access token: {headers:?}"
    );
    assert!(
        headers.get("x-pangolin-node-hostname").is_none(),
        "the report carries no hostname: {headers:?}"
    );
}

#[tokio::test]
async fn a_peer_block_the_console_pushes_is_enforced_and_released() {
    // The whole loop: the console dispatches a peer block, the node
    // enforces it although the client's own counters never tripped,
    // and the console's revoke releases the client again (R7/R9/R14).
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    let node = start_node(dashboard.base_url(), KNOWN_NODE_KEY, "").await;

    add_site_with_a_limit(&node.app, "example", 100).await;
    let cfg = site_limits(&node.app, "example");
    let client: std::net::IpAddr = "203.0.113.7".parse().expect("an address");

    // The client's counters never tripped on this node.
    let decision = node.app.rate_limiter.check(
        "example",
        &cfg,
        Some(client),
        None,
        Some("/"),
        pangolin_core::ratelimit::ClientGeo::default(),
    );
    assert_eq!(
        decision,
        pangolin_core::ratelimit::LimitDecision::Allow,
        "the client is served before the peer block arrives"
    );

    // The console dispatches the block.
    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(600)).to_rfc3339();
    dashboard
        .send_command(serde_json::json!({
            "id": "cmd-peer-1",
            "method": "POST",
            "path": "/api/v1/peer_blocks",
            "body": {
                "blocks": [{
                    "ip": "203.0.113.7",
                    "site": "example",
                    "expires_at": expires_at,
                    "status": 429,
                    "source_node": "gw-02",
                }]
            }
        }))
        .await;
    let result = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node answers the command");
    assert_eq!(result["status"], 200, "{result}");

    // The client is now answered 429 with a retry delay, although
    // its own counters never tripped.
    let decision = node.app.rate_limiter.check(
        "example",
        &cfg,
        Some(client),
        None,
        Some("/"),
        pangolin_core::ratelimit::ClientGeo::default(),
    );
    match decision {
        pangolin_core::ratelimit::LimitDecision::PeerBlocked { retry_after } => {
            assert!(
                retry_after >= 1,
                "the retry delay is at least a second, got {retry_after}"
            );
        }
        other => panic!("the peer block answers 429, got {other:?}"),
    }
    assert_eq!(decision.status(), Some(429));

    // The console revokes the block, and the client is served again.
    dashboard
        .send_command(serde_json::json!({
            "id": "cmd-peer-2",
            "method": "DELETE",
            "path": "/api/v1/peer_blocks/example/203.0.113.7",
        }))
        .await;
    let result = dashboard
        .wait_for_result(REPORT_TIMEOUT)
        .await
        .expect("the node answers the command");
    assert_eq!(result["status"], 200, "{result}");

    let decision = node.app.rate_limiter.check(
        "example",
        &cfg,
        Some(client),
        None,
        Some("/"),
        pangolin_core::ratelimit::ClientGeo::default(),
    );
    assert_eq!(
        decision,
        pangolin_core::ratelimit::LimitDecision::Allow,
        "the client is served again after the revoke"
    );
}

#[tokio::test]
async fn a_peer_block_the_console_pushes_is_reported_back_by_nobody() {
    // R4: a block enforced because a peer said so is never reported
    // back to the console — it would be dispatched again, and the
    // fleet would keep re-blocking a client it has already blocked.
    let dashboard = MockDashboard::start(ACCESS_TOKEN).await;
    dashboard.enroll(KNOWN_NODE_KEY).await;
    let node = start_node(dashboard.base_url(), KNOWN_NODE_KEY, "").await;

    add_site_with_a_limit(&node.app, "example", 100).await;
    let cfg = site_limits(&node.app, "example");
    let client: std::net::IpAddr = "203.0.113.7".parse().expect("an address");

    node.app.rate_limiter.peer_blocks().push(
        client,
        "example".into(),
        chrono::Utc::now() + chrono::Duration::seconds(600),
        429,
        None,
    );

    // The client is rejected by the peer block.
    let decision = node.app.rate_limiter.check(
        "example",
        &cfg,
        Some(client),
        None,
        Some("/"),
        pangolin_core::ratelimit::ClientGeo::default(),
    );
    assert!(
        matches!(
            decision,
            pangolin_core::ratelimit::LimitDecision::PeerBlocked { .. }
        ),
        "the peer block applies, got {decision:?}"
    );

    // The reporter's tick finds a peer-sourced row and does not
    // report it.
    tokio::time::sleep(std::time::Duration::from_secs(7)).await;
    let reports = dashboard.block_reports().await;
    for report in &reports {
        let blocks = report["blocks"].as_array().expect("the blocks");
        assert!(
            !blocks.iter().any(|b| b["ip"] == "203.0.113.7"),
            "a peer block is never reported back: {report}"
        );
    }
}

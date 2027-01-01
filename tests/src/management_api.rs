//! The dashboard-facing management API — the router's integration suite
//! (issue #185, reworked by issue #262).
//!
//! Since issue #262 the API has **no listener**: the node dials **out**
//! to the dashboard, and the dashboard's commands are executed by
//! [`api::server::route`]. This suite drives the router itself, so the
//! resource shapes, the error envelope and the write semantics are
//! covered without a transport in between.
//!
//! The **channel** — the handshake, the SSE subscription, the report of
//! a result and the reconnection — is covered by [`crate::api_e2e`],
//! which drives a real outbound client against a mock dashboard.

use std::sync::Arc;

use api::server::{ApiRequest, ApiState};
use kyno_core::{App, CertManager};

/// The node id the suite's gateway is known by — the machine's
/// hostname, read at runtime (issue #364).
fn node_id() -> String {
    kyno_core::node_id()
}

/// A running gateway behind the router.
struct ApiServer {
    app: Arc<App>,
    state: ApiState,
    _dir: tempfile::TempDir,
}

impl ApiServer {
    /// Call the router and parse the answer as JSON.
    async fn call(&self, method: &str, path: &str, body: &[u8]) -> (u16, serde_json::Value) {
        let (status, body) = self.call_raw(method, path, body).await;
        let json = serde_json::from_slice(&body).unwrap_or(serde_json::Value::Null);
        (status, json)
    }

    /// Call the router and keep the answer's bytes.
    async fn call_raw(&self, method: &str, path: &str, body: &[u8]) -> (u16, Vec<u8>) {
        let request = ApiRequest::new(method, path, body.to_vec());
        let response = api::server::route(&self.state, request).await;
        (response.status, response.body)
    }
}

/// Start a gateway behind the router.
async fn start_api() -> ApiServer {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("kynofront.db");
    // The log directories point into the tempdir — the default ones
    // are relative to the working directory, and a test must not write
    // into the repository.
    let mut config = kyno_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    let app = Arc::new(
        App::new(
            db_path.to_str().expect("utf8"),
            config,
            CertManager::default(),
        )
        .expect("App::new"),
    );
    // The row the instance view reads.
    {
        let db = app.db.lock().await;
        kyno_core::db::upsert_api_config(
            &db,
            &kyno_core::db::ApiConfigRow {
                id: 1,
                node_key: "the-test-node-key".into(),
                access_token: "the-test-access-token".into(),
                console_api: "https://dash.example.com/api/v1/".into(),
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
        .expect("seed the api_config row");
    }
    let state = ApiState::new(app.clone(), api::protocol::signature::dashboard_key());
    ApiServer {
        app,
        state,
        _dir: dir,
    }
}

/// The error code of a failed answer.
fn error_code(json: &serde_json::Value) -> String {
    json["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// Create a site.
async fn create_site(server: &ApiServer, name: &str) {
    let body = serde_json::json!({
        "name": name,
        "backend": "http://127.0.0.1:8080",
    })
    .to_string();
    let (status, json) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
}

// ── The round trip ──────────────────────────────────────────────────────

#[tokio::test]
async fn a_request_reads_the_sites() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/sites", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json, serde_json::json!([]));
}

#[tokio::test]
async fn a_site_is_created_read_back_and_deleted() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "example",
        "backend": "http://127.0.0.1:8080",
    })
    .to_string();

    let (status, json) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
    assert_eq!(json["name"], "example");
    assert_eq!(json["backend"], "http://127.0.0.1:8080");

    let (status, json) = server.call("GET", "/api/v1/sites/example", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["name"], "example");

    let (status, json) = server.call("DELETE", "/api/v1/sites/example", b"").await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server.call("GET", "/api/v1/sites/example", b"").await;
    assert_eq!(status, 404, "{json}");
    assert_eq!(error_code(&json), "site_not_found");
}

#[tokio::test]
async fn a_site_that_exists_is_overwritten() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "example",
        "backend": "http://127.0.0.1:8080",
    })
    .to_string();
    let (status, _) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 201);
    let body = serde_json::json!({
        "name": "example",
        "backend": "http://127.0.0.1:9090",
    })
    .to_string();
    let (status, json) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 200, "{json}");
    let (status, json) = server.call("GET", "/api/v1/sites/example", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["backend"], "http://127.0.0.1:9090",
        "the second body wins: {json}"
    );
}

#[tokio::test]
async fn a_site_without_a_backend_is_an_error() {
    // The site cannot be produced without a backend: an execution
    // failure, not a contract violation (issue #453, R10).
    let server = start_api().await;
    let body = serde_json::json!({ "name": "example" }).to_string();
    let (status, json) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 500, "{json}");
    assert_eq!(error_code(&json), "internal_error");
}

// ── The namespace ───────────────────────────────────────────────────────

#[tokio::test]
async fn the_admin_routes_do_not_exist_on_the_api() {
    let server = start_api().await;
    for path in ["/", "/sites", "/settings", "/api/logs/stream"] {
        let (status, json) = server.call("GET", path, b"").await;
        assert_eq!(status, 404, "{path} -> {json}");
    }
}

#[tokio::test]
async fn an_unknown_endpoint_is_a_not_found() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/nope", b"").await;
    assert_eq!(status, 404, "{json}");
}

// ── The credentials are never echoed ────────────────────────────────────

#[tokio::test]
async fn a_dns_provider_never_echoes_its_token() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "api_token": "super-secret",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    assert_eq!(json["has_api_token"], true);

    let (status, body) = server.call_raw("GET", "/api/v1/dns_providers", b"").await;
    assert_eq!(status, 200);
    let body = String::from_utf8_lossy(&body).into_owned();
    assert!(!body.contains("super-secret"), "{body}");
}

#[tokio::test]
async fn a_tun_never_echoes_its_token_but_returns_it_once() {
    let server = start_api().await;
    let body = serde_json::json!({ "name": "office" }).to_string();
    let (status, json) = server.call("POST", "/api/v1/tun", body.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
    // The token is in the create answer — and nowhere else.
    let token = json["token"].as_str().expect("the token is returned");
    assert!(!token.is_empty());

    let (status, body) = server.call_raw("GET", "/api/v1/tun", b"").await;
    assert_eq!(status, 200);
    let body = String::from_utf8_lossy(&body).into_owned();
    assert!(!body.contains(token), "{body}");
    assert!(body.contains("\"has_token\":true"), "{body}");
}

// ── The write semantics ─────────────────────────────────────────────────

/// The global configuration is **merged** by a dashboard write
/// (issue #453, R8): a field the body omits keeps the stored value.
#[tokio::test]
async fn the_system_config_is_merged() {
    let server = start_api().await;
    // Set values first.
    let body = serde_json::json!({
        "provider": "cloudflare",
        "kyno_headers_enabled": false,
        "client_ip_header": "CF-Connecting-IP",
        "client_country_header": "CF-IPCountry",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "cloudflare");
    assert_eq!(json["client_ip_header"], "CF-Connecting-IP");

    // A second write that does not mention the headers keeps them.
    let body = serde_json::json!({ "provider": "cloudflare" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "cloudflare");
    assert_eq!(
        json["client_ip_header"], "CF-Connecting-IP",
        "an omitted header keeps the stored value: {json}"
    );
    assert_eq!(
        json["client_country_header"], "CF-IPCountry",
        "an omitted header keeps the stored value: {json}"
    );
    assert_eq!(
        json["kyno_headers_enabled"], false,
        "an omitted switch keeps the stored value: {json}"
    );
}

/// The dashboard manages the four log-retention values through the
/// same endpoint (issue #406, R9).
#[tokio::test]
async fn the_dashboard_push_stores_the_log_retention() {
    let server = start_api().await;
    let body = serde_json::json!({
        "provider": "direct",
        "log_access_retention_days": 14,
        "log_process_retention_days": 45,
    })
    .to_string();

    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["log_access_retention_days"], 14, "{json}");
    assert_eq!(json["log_process_retention_days"], 45, "{json}");

    // The read answers with the stored value.
    let (status, json) = server.call("GET", "/api/v1/system_config", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["log_access_retention_days"], 14, "{json}");
    assert_eq!(
        json["log_process_retention_days"], 45,
        "the read carries the process log's retention (issue #424): {json}"
    );
}

/// An omitted field keeps the stored value (issue #453, R8).
///
/// The console sends the ten fields it manages and omits
/// `log_process_retention_days`: the local value survives the push.
#[tokio::test]
async fn a_dashboard_push_without_the_retention_keeps_it() {
    let server = start_api().await;
    let body = serde_json::json!({
        "provider": "direct",
        "log_access_retention_days": 14,
        "log_bot_retention_days": 21,
        "log_referer_retention_days": 60,
        "log_process_retention_days": 5,
        "log_cleanup_interval_secs": 120,
    })
    .to_string();
    let (status, _json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200);

    // The ten fields the console sends, without
    // `log_process_retention_days`.
    let body = serde_json::json!({
        "provider": "direct",
        "kyno_headers_enabled": true,
        "client_ip_header": null,
        "client_country_header": null,
        "client_region_header": null,
        "origin_guard_enabled": false,
        "log_access_retention_days": 14,
        "log_bot_retention_days": 21,
        "log_referer_retention_days": 60,
        "log_cleanup_interval_secs": 120,
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["log_process_retention_days"], 5,
        "the omitted local field keeps its stored value: {json}"
    );
    assert_eq!(json["log_access_retention_days"], 14, "{json}");
    assert_eq!(json["log_bot_retention_days"], 21, "{json}");
    assert_eq!(json["log_referer_retention_days"], 60, "{json}");
    assert_eq!(json["log_cleanup_interval_secs"], 120, "{json}");
}

/// A body that carries a field the node does not know is ignored with
/// a warning (issue #453, R7).
#[tokio::test]
async fn a_system_config_with_an_unknown_field_is_ignored() {
    let server = start_api().await;
    let body = serde_json::json!({ "provider": "direct", "future_field": 1 }).to_string();

    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;

    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "direct", "{json}");
    assert!(
        json.get("future_field").is_none(),
        "the unknown field is not echoed: {json}"
    );
    let (status, json) = server.call("GET", "/api/v1/system_config", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "direct", "{json}");
}

/// A body without a provider keeps the stored one (issue #453, R8).
#[tokio::test]
async fn a_system_config_without_a_provider_keeps_the_stored_one() {
    let server = start_api().await;
    let body = serde_json::json!({ "provider": "cloudflare" }).to_string();
    let (status, _) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200);

    let body = serde_json::json!({ "kyno_headers_enabled": false }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["provider"], "cloudflare",
        "the stored provider is kept: {json}"
    );
    assert_eq!(json["kyno_headers_enabled"], false, "{json}");
}

/// The global origin guard may not be switched on for a provider that
/// publishes no source-IP ranges; the unusable field keeps its stored
/// value and the write still answers 2xx (issue #453, R9).
#[tokio::test]
async fn a_system_config_that_opens_the_guard_for_a_provider_without_ranges_keeps_it_off() {
    let server = start_api().await;
    let body = serde_json::json!({
        "provider": "direct",
        "origin_guard_enabled": true,
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "direct", "{json}");
    assert_eq!(
        json["origin_guard_enabled"], false,
        "the stored guard setting is kept: {json}"
    );
}

#[tokio::test]
async fn the_bot_list_is_replaced() {
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({ "bots": ["gptbot", "ccbot"] }).to_string();
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/site_rate_limit_bots/example",
            body.as_bytes(),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["bots"], serde_json::json!(["ccbot", "gptbot"]));

    // A second write with fewer entries drops the rest.
    let body = serde_json::json!({ "bots": ["gptbot"] }).to_string();
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/site_rate_limit_bots/example",
            body.as_bytes(),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["bots"], serde_json::json!(["gptbot"]));
}

#[tokio::test]
async fn the_origin_allow_list_is_replaced() {
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({ "cidrs": ["1.2.3.0/24"] }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_origin_allow/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["cidrs"], serde_json::json!(["1.2.3.0/24"]));

    let body = serde_json::json!({ "cidrs": [] }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_origin_allow/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["cidrs"], serde_json::json!([]));
}

#[tokio::test]
async fn a_site_provider_of_the_registry_is_written() {
    // The write goes through the same parser as the admin form, so
    // every provider of the registry is accepted.
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({ "provider": "cloudfront" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_providers/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "cloudfront");

    // The read-back carries the same value.
    let (status, json) = server
        .call("GET", "/api/v1/site_providers/example", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "cloudfront");
}

#[tokio::test]
async fn an_unknown_site_provider_keeps_the_stored_one() {
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({ "provider": "cloudfront" }).to_string();
    let (status, _) = server
        .call("PUT", "/api/v1/site_providers/example", body.as_bytes())
        .await;
    assert_eq!(status, 200);

    let body = serde_json::json!({ "provider": "bogus" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_providers/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["provider"], "cloudfront",
        "the stored provider is kept: {json}"
    );
    let (status, json) = server
        .call("GET", "/api/v1/site_providers/example", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "cloudfront", "{json}");
}

#[tokio::test]
async fn a_default_route_keeps_the_stored_manual_ranges() {
    // A default route matches every address — the guard's allowlist
    // must never hold one. The write keeps the stored list and answers
    // 2xx (issue #453, R9).
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({ "cidrs": ["1.2.3.0/24"] }).to_string();
    let (status, _) = server
        .call("PUT", "/api/v1/site_origin_allow/example", body.as_bytes())
        .await;
    assert_eq!(status, 200);

    let body = serde_json::json!({ "cidrs": ["0.0.0.0/0"] }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_origin_allow/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["cidrs"],
        serde_json::json!(["1.2.3.0/24"]),
        "the stored list is unchanged: {json}"
    );

    let (status, json) = server
        .call("GET", "/api/v1/site_origin_allow/example", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["cidrs"], serde_json::json!(["1.2.3.0/24"]));
}

/// A default route keeps the stored list on both write paths
/// (issue #453, R9).
#[tokio::test]
async fn a_default_route_keeps_the_stored_list_on_both_write_paths() {
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({ "cidrs": ["1.2.3.0/24"] }).to_string();
    let (status, _) = server
        .call("PUT", "/api/v1/site_origin_allow/example", body.as_bytes())
        .await;
    assert_eq!(status, 200);

    let body = serde_json::json!({ "origin_allow": ["0.0.0.0/0"] }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_providers/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server
        .call("GET", "/api/v1/site_origin_allow/example", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["cidrs"],
        serde_json::json!(["1.2.3.0/24"]),
        "the stored list is unchanged: {json}"
    );
}

#[tokio::test]
async fn a_reputation_key_is_kept_and_can_be_cleared() {
    let server = start_api().await;
    let body = serde_json::json!({ "abuseipdb_api_key": "key-1" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/badbots_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["has_abuseipdb_api_key"], true);
    assert_eq!(json["has_crowdsec_api_key"], false);

    // A write that mentions nothing keeps the stored fields
    // (issue #453, R8).
    let body = serde_json::json!({
        "enabled": true,
        "evidence_policy": "strict",
        "abuseipdb_api_key": "key-1",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/badbots_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["evidence_policy"], "strict", "{json}");

    let body = serde_json::json!({ "enabled": false }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/badbots_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["has_abuseipdb_api_key"], true);
    assert_eq!(json["enabled"], false);
    assert_eq!(
        json["evidence_policy"], "strict",
        "an omitted policy keeps the stored value: {json}"
    );

    // `null` clears it.
    let body = serde_json::json!({ "abuseipdb_api_key": null }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/badbots_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["has_abuseipdb_api_key"], false);
}

// ── The version counters ────────────────────────────────────────────────

/// The two counters travel with every answer (issue #273, R11).
#[tokio::test]
async fn the_system_config_reports_its_two_versions() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/system_config", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 1, "{json}");
    assert_eq!(json["synced_revision"], 0, "{json}");

    let body = serde_json::json!({ "provider": "cloudflare" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 2, "{json}");
    assert_eq!(
        json["synced_revision"], 2,
        "a dashboard write marks the row as synchronised: {json}"
    );

    let (status, json) = server.call("GET", "/api/v1/system_config", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 2, "{json}");
    assert_eq!(json["synced_revision"], 2, "{json}");
}

/// A write that changes nothing does not move the revision
/// (issue #273, R7).
#[tokio::test]
async fn a_dashboard_write_that_changes_nothing_leaves_the_revision_alone() {
    let server = start_api().await;
    let body = serde_json::json!({ "provider": "cloudflare" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 2, "{json}");

    // The same content again.
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["revision"], 2,
        "the content did not change, so the revision must not move: {json}"
    );
    assert_eq!(json["synced_revision"], 2, "{json}");
}

/// A local write makes the row drift: the revision moves, the sync
/// counter does not (issue #273, R9).
#[tokio::test]
async fn a_local_write_leaves_the_row_drifted() {
    let server = start_api().await;
    let body = serde_json::json!({ "provider": "cloudflare" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 2, "{json}");

    // The operator changes the configuration in the admin UI.
    let mut local = server
        .app
        .with_db_res(kyno_core::db::get_system_config)
        .await
        .expect("the row exists");
    local.provider = kyno_core::ProviderKey::CustomLb;
    server
        .app
        .with_db_res(move |db| {
            kyno_core::db::update_system_config(db, &local, kyno_core::ConfigWriteSource::Admin)
        })
        .await
        .expect("the local write lands");
    server.app.reload_indexes().await;

    let (status, json) = server.call("GET", "/api/v1/system_config", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 3, "{json}");
    assert_eq!(
        json["synced_revision"], 2,
        "a local write must not move the sync counter: {json}"
    );
    assert_ne!(json["revision"], json["synced_revision"]);
}

/// The reputation configuration carries the same counters
/// (issue #273, R11).
#[tokio::test]
async fn the_reputation_config_reports_its_two_versions() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/badbots_config", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 1, "{json}");
    assert_eq!(json["synced_revision"], 0, "{json}");

    let body = serde_json::json!({ "enabled": false }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/badbots_config", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["revision"], 2, "{json}");
    assert_eq!(json["synced_revision"], 2, "{json}");
}

#[tokio::test]
async fn an_unknown_field_is_ignored() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "example",
        "backend": "http://127.0.0.1:8080",
        "typo": true,
    })
    .to_string();
    let (status, json) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
    assert_eq!(json["name"], "example");
}

// ── The instance and the logs ───────────────────────────────────────────

#[tokio::test]
async fn the_instance_describes_the_node() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["node_id"], node_id());
    assert!(
        json.get("instance_id").is_none(),
        "the instance id is gone — the node id is the hostname: {json}"
    );
    assert_eq!(json["version"], kyno_core::VERSION);
    assert!(json["uptime_seconds"].is_number(), "{json}");
    assert_eq!(
        json["dashboard_key_fingerprint"],
        api::protocol::signature::fingerprint(&api::protocol::signature::embedded_dashboard_key())
    );
    // The node dials **out**, so the address the dashboard has to know
    // is the console API (issue #262, R14).
    assert_eq!(json["console_api"], "https://dash.example.com/api/v1/");
    assert!(
        json.get("dashboard").is_none(),
        "the dashboard address is gone: {json}"
    );
    assert!(json["capabilities"].is_array(), "{json}");
    assert_eq!(
        json["sync_epoch"], "",
        "a node with no committed version reports an empty epoch: {json}"
    );
    assert_eq!(
        json["sync_version"], "",
        "a node with no committed version reports an empty token: {json}"
    );
    assert!(
        json["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|c| c == "sync_state")),
        "sync_state is advertised as a capability: {json}"
    );
}

#[tokio::test]
async fn the_instance_reports_the_built_in_console_api_when_none_is_configured() {
    let server = start_api().await;
    {
        let db = server.app.db.lock().await;
        let mut row = kyno_core::db::get_api_config(&db)
            .expect("the row")
            .expect("the row");
        row.console_api = String::new();
        kyno_core::db::upsert_api_config(&db, &row).expect("write");
    }
    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["console_api"], kyno_core::db::DEFAULT_CONSOLE_API);
}

#[tokio::test]
async fn the_raw_logs_are_returned_byte_for_byte() {
    let server = start_api().await;
    let dir = server.app.config.log.bot.dir.clone();
    std::fs::create_dir_all(&dir).expect("mkdir the bot log dir");
    let date = chrono::Utc::now().date_naive();
    let path = kyno_core::bot_log::file_path_for(&dir, date);
    let content = b"{\"line\":1}\n{\"line\":2}\n";
    std::fs::write(&path, content).expect("write the log file");

    let (status, json) = server.call("GET", "/api/v1/logs/bot/dates", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json,
        serde_json::json!([date.format("%Y-%m-%d").to_string()])
    );

    let path = format!("/api/v1/logs/bot/raw?date={}", date.format("%Y-%m-%d"));
    let (status, body) = server.call_raw("GET", &path, b"").await;
    assert_eq!(status, 200);
    assert_eq!(body, content);
}

#[tokio::test]
async fn a_log_date_that_is_not_a_date_is_refused() {
    let server = start_api().await;
    let (status, json) = server
        .call("GET", "/api/v1/logs/bot/raw?date=yesterday", b"")
        .await;
    assert_eq!(status, 422, "{json}");
    assert_eq!(error_code(&json), "date_invalid");
}

#[tokio::test]
async fn the_access_log_is_empty_when_nothing_happened() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/logs/access", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json, serde_json::json!([]));
}

/// The tun log's snapshot: the same rows the admin UI's `/logs/tun`
/// page shows (issue #293). The dashboard reads them from here.
#[tokio::test]
async fn the_tun_log_snapshot_carries_the_rows() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/logs/tun", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json, serde_json::json!([]));

    server.app.push_tun_log(kyno_core::TunLogEntry::new(
        kyno_core::TunLogKind::Error,
        "office",
    ));

    let (status, json) = server.call("GET", "/api/v1/logs/tun", b"").await;
    assert_eq!(status, 200, "{json}");
    let row = &json[0];
    assert_eq!(row["kind"], "error");
    assert_eq!(row["tun"], "office");
}

// ── The guards the review found ─────────────────────────────────────────

#[tokio::test]
async fn a_rotated_token_is_the_one_the_tunnel_uses() {
    // The stored digest has to follow the new token: `upsert_tun`
    // prefers the digest it already has, so a rotation that does not
    // drop it leaves the tunnel on the old credential.
    let server = start_api().await;
    let body = serde_json::json!({ "name": "office" }).to_string();
    let (status, json) = server.call("POST", "/api/v1/tun", body.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
    let old_token = json["token"]
        .as_str()
        .expect("the token is returned")
        .to_string();

    let body = serde_json::json!({ "token": "the-new-token" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/tun/office", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["token"], "the-new-token");

    const TS: &str = "1700000000";
    const NONCE: &str = "00112233445566778899aabbccddeeff";
    let db = server.app.db.lock().await;
    let new_proof = pangolin_tun::proof_for("the-new-token", TS, NONCE);
    assert_eq!(
        kyno_core::db::tun_auth_state(&db, "office", TS, NONCE, &new_proof).expect("the lookup"),
        kyno_core::db::TunAuthState::Authenticated,
        "the rotated token has to be the stored one"
    );
    let old_proof = pangolin_tun::proof_for(&old_token, TS, NONCE);
    assert_eq!(
        kyno_core::db::tun_auth_state(&db, "office", TS, NONCE, &old_proof).expect("the lookup"),
        kyno_core::db::TunAuthState::TokenMismatch,
        "the old token has to stop working"
    );
}

#[tokio::test]
async fn an_ip_rule_is_deleted_by_its_natural_key() {
    // The id is `<scope>|<kind>|<cidr>` and a CIDR contains a `/`, so
    // the id is the rest of the path.
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "example",
        "backend": "http://127.0.0.1:8080",
    })
    .to_string();
    let (status, _) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 201);

    let body = serde_json::json!({
        "scope": "example",
        "kind": "blacklist",
        "cidr": "10.0.0.0/8",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/ip_rules", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    assert_eq!(json["id"], "example|blacklist|10.0.0.0/8");

    let (status, json) = server
        .call(
            "DELETE",
            "/api/v1/ip_rules/example|blacklist|10.0.0.0/8",
            b"",
        )
        .await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server.call("GET", "/api/v1/ip_rules", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json, serde_json::json!([]));
}

#[tokio::test]
async fn a_per_site_write_for_a_site_that_does_not_exist_is_written() {
    // The console writes a per-site sub-resource without requiring the
    // site to exist; an orphan row is accepted (issue #453, R6).
    let server = start_api().await;
    let body = serde_json::json!({ "enabled": true }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_rate_limits/nope", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");

    let body = serde_json::json!({ "bots": ["gptbot"] }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_rate_limit_bots/nope", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["bots"], serde_json::json!(["gptbot"]));

    let body = serde_json::json!({ "provider": "direct" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_providers/nope", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");

    let body = serde_json::json!({ "cidrs": ["1.2.3.0/24"] }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_origin_allow/nope", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["cidrs"], serde_json::json!(["1.2.3.0/24"]));
}

// ── The DNS provider credentials are keyed by their name (issue #432) ─────

/// A DNS provider credential is written **by its name**.
///
/// The KynoDash pushes a credential to the nodes that are
/// supposed to hold it: a node that already has the name has to take
/// the write, and a node that has not has to be able to create it
/// (issue #432, R1 and R2).
#[tokio::test]
async fn a_dns_provider_is_written_by_its_name() {
    let server = start_api().await;
    // A node that does not hold the credential yet creates it.
    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "api_token": "the-token",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");

    // The same write on a node that already holds it replaces it.
    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "enabled": true,
        "api_token": "the-new-token",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");

    // The stored credential is the new one.
    let db = server.app.db.lock().await;
    let stored = kyno_core::db::get_dns_provider(&db, "cf")
        .expect("the lookup")
        .expect("the credential is stored");
    let config: serde_json::Value =
        serde_json::from_str(&stored.config).expect("the config is JSON");
    assert_eq!(config["api_token"], "the-new-token");
}

/// A `PUT` under a name the node does not hold creates the
/// credential.
///
/// The KynoDash's update push must not be refused by a node
/// that never saw the credential (issue #432, R2).
#[tokio::test]
async fn a_dns_provider_put_creates_the_credential_the_node_does_not_hold() {
    let server = start_api().await;
    let body = serde_json::json!({
        "kind": "cloudflare",
        "api_token": "the-token",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/dns_providers/cf", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");

    let (status, json) = server.call("GET", "/api/v1/dns_providers/cf", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["name"], "cf");
    assert_eq!(json["has_api_token"], true);
}

// ── The staged sync write contract (issue #453) ─────────────────────────

/// A PUT of a resource that is not there creates it (issue #453, R5).
#[tokio::test]
async fn put_creates_the_resource_the_node_does_not_hold() {
    let server = start_api().await;

    let body = serde_json::json!({ "backend": "http://127.0.0.1:8080" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/sites/new-site", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    let (status, json) = server.call("GET", "/api/v1/sites/new-site", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["name"], "new-site");

    let body = serde_json::json!({ "site_name": "new-site" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/domains/new.example", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    let (status, json) = server.call("GET", "/api/v1/domains/new.example", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["site_name"], "new-site");

    let body = serde_json::json!({ "enabled": true }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/tun/new-tun", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    let (status, json) = server.call("GET", "/api/v1/tun/new-tun", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["name"], "new-tun");
}

/// Overwriting a tunnel without a token keeps the stored token, so its
/// clients do not lose their connection (issue #453, R5).
#[tokio::test]
async fn a_tun_overwrite_keeps_the_stored_token() {
    let server = start_api().await;
    let body = serde_json::json!({ "name": "office" }).to_string();
    let (status, json) = server.call("POST", "/api/v1/tun", body.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
    let token = json["token"]
        .as_str()
        .expect("the created tunnel returns its token")
        .to_string();

    // A second POST overwrites by name and carries no token.
    let body = serde_json::json!({ "name": "office", "enabled": false }).to_string();
    let (status, json) = server.call("POST", "/api/v1/tun", body.as_bytes()).await;
    assert_eq!(status, 200, "{json}");
    assert!(
        json.get("token").is_none(),
        "an overwrite must not return a fresh token: {json}"
    );
    assert_eq!(json["tun"]["has_token"], true, "{json}");
    assert_eq!(json["tun"]["enabled"], false, "{json}");

    const TS: &str = "1700000000";
    const NONCE: &str = "00112233445566778899aabbccddeeff";
    let db = server.app.db.lock().await;
    let proof = pangolin_tun::proof_for(&token, TS, NONCE);
    // The overwrite disables the row, but the proof is verified first:
    // Disabled means it matched the stored token, while a cleared or
    // replaced token would have returned TokenMismatch.
    assert_eq!(
        kyno_core::db::tun_auth_state(&db, "office", TS, NONCE, &proof).expect("the lookup"),
        kyno_core::db::TunAuthState::Disabled,
        "the stored token survives the overwrite"
    );
}

/// A write that names a site or DNS credential the node does not hold
/// is stored as given (issue #453, R5).
#[tokio::test]
async fn a_domain_write_stores_references_the_node_does_not_hold() {
    let server = start_api().await;
    let body = serde_json::json!({
        "domain": "dangling.example",
        "site_name": "ghost-site",
        "dns_provider": "ghost-provider",
        "challenge_kind": "dns-01",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/domains", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");

    // An unknown challenge kind keeps the stored one.
    let body = serde_json::json!({ "challenge_kind": "nonsense" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/domains/dangling.example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server
        .call("GET", "/api/v1/domains/dangling.example", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["site_name"], "ghost-site", "{json}");
    assert_eq!(json["dns_provider"], "ghost-provider", "{json}");
    assert_eq!(json["challenge_kind"], "dns-01", "{json}");
}

/// A body with an extra field answers 2xx on every content write
/// endpoint (issue #453, R7).
#[tokio::test]
async fn a_content_write_with_unknown_fields_is_accepted_everywhere() {
    let server = start_api().await;
    let cases: Vec<(&str, &str, &str)> = vec![
        (
            "POST",
            "/api/v1/sites",
            r#"{"name":"example","backend":"http://127.0.0.1:8080","future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/sites/example",
            r#"{"enabled":true,"future_field":1}"#,
        ),
        (
            "POST",
            "/api/v1/domains",
            r#"{"domain":"example.com","site_name":"example","future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/domains/other.example",
            r#"{"site_name":"example","future_field":1}"#,
        ),
        (
            "POST",
            "/api/v1/dns_providers",
            r#"{"name":"cf","kind":"cloudflare","api_token":"t","future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/dns_providers/cf",
            r#"{"api_token":"t2","future_field":1}"#,
        ),
        (
            "POST",
            "/api/v1/tun",
            r#"{"name":"office","future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/tun/office",
            r#"{"enabled":false,"future_field":1}"#,
        ),
        (
            "POST",
            "/api/v1/ip_rules",
            r#"{"scope":"global","kind":"whitelist","cidr":"1.2.3.0/24","future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/site_rate_limits/example",
            r#"{"enabled":true,"future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/site_rate_limit_bots/example",
            r#"{"bots":["gptbot"],"future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/site_providers/example",
            r#"{"provider":"direct","future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/site_origin_allow/example",
            r#"{"cidrs":["1.2.3.0/24"],"future_field":1}"#,
        ),
        ("PUT", "/api/v1/system_config", r#"{"future_field":1}"#),
        (
            "PUT",
            "/api/v1/badbots_config",
            r#"{"enabled":true,"future_field":1}"#,
        ),
        (
            "PUT",
            "/api/v1/sync_state",
            r#"{"sync_epoch":"e","sync_version":"v","future_field":1}"#,
        ),
    ];
    for (method, path, body) in cases {
        let (status, json) = server.call(method, path, body.as_bytes()).await;
        assert!(
            (200..300).contains(&status),
            "{method} {path} must answer 2xx, got {status}: {json}"
        );
    }
}

/// A wrong JSON type or an unknown enum value keeps the stored value
/// while the other fields of the body still apply (issue #453, R9).
#[tokio::test]
async fn a_wrong_json_type_or_unknown_enum_keeps_the_stored_value() {
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({
        "host_mode": "backend",
        "backend": "http://127.0.0.1:8080",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/sites/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["host_mode"], "backend", "{json}");

    let body = serde_json::json!({
        "host_mode": "nonsense",
        "backend": "http://x",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/sites/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["host_mode"], "backend",
        "an unknown enum keeps the stored value: {json}"
    );
    assert_eq!(
        json["backend"], "http://x",
        "the other usable field is applied: {json}"
    );

    let body = serde_json::json!({
        "enabled": "not-a-bool",
        "backend": "http://y",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/sites/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["enabled"], true,
        "a wrong JSON type keeps the stored value: {json}"
    );
    assert_eq!(json["backend"], "http://y", "{json}");
}

/// An unparseable tunnel expiry keeps the stored expiry (issue #453,
/// R9).
#[tokio::test]
async fn an_unparseable_tunnel_expiry_keeps_the_stored_one() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "office",
        "expires_at": "2030-01-01T00:00:00Z",
    })
    .to_string();
    let (status, json) = server.call("POST", "/api/v1/tun", body.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
    let (status, stored) = server.call("GET", "/api/v1/tun/office", b"").await;
    assert_eq!(status, 200, "{stored}");

    let body = serde_json::json!({ "expires_at": "not-a-date" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/tun/office", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server.call("GET", "/api/v1/tun/office", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["expires_at"], stored["expires_at"],
        "the stored expiry is unchanged: {json}"
    );
}

/// An unsafe bot id keeps the stored bot list and answers 2xx
/// (issue #453, R9).
#[tokio::test]
async fn an_unsafe_bot_id_keeps_the_stored_bot_list() {
    let server = start_api().await;
    create_site(&server, "example").await;
    let body = serde_json::json!({ "bots": ["gptbot"] }).to_string();
    let (status, _) = server
        .call(
            "PUT",
            "/api/v1/site_rate_limit_bots/example",
            body.as_bytes(),
        )
        .await;
    assert_eq!(status, 200);

    let body = serde_json::json!({ "bots": ["gptbot", "../evil"] }).to_string();
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/site_rate_limit_bots/example",
            body.as_bytes(),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json["bots"],
        serde_json::json!(["gptbot"]),
        "the stored list is unchanged: {json}"
    );
    let (status, json) = server
        .call("GET", "/api/v1/site_rate_limit_bots/example", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["bots"], serde_json::json!(["gptbot"]));
}

/// An absent field on a per-site sub-resource keeps the stored value
/// (issue #453, R8).
#[tokio::test]
async fn an_absent_field_keeps_the_stored_per_site_fields() {
    let server = start_api().await;
    create_site(&server, "example").await;

    let body = serde_json::json!({ "enabled": true, "req_limit": 10 }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_rate_limits/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    let body = serde_json::json!({ "req_limit": 20 }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_rate_limits/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["policy"]["enabled"], true, "{json}");
    assert_eq!(json["policy"]["req_limit"], 20, "{json}");
    assert_eq!(json["policy"]["req_window_secs"], 60, "{json}");

    let body = serde_json::json!({
        "provider": "cloudfront",
        "client_ip_header": "CF-Connecting-IP",
    })
    .to_string();
    let (status, _) = server
        .call("PUT", "/api/v1/site_providers/example", body.as_bytes())
        .await;
    assert_eq!(status, 200);
    let body = serde_json::json!({ "country_header": "CF-IPCountry" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/site_providers/example", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["provider"], "cloudfront", "{json}");
    assert_eq!(json["client_ip_header"], "CF-Connecting-IP", "{json}");
    assert_eq!(json["country_header"], "CF-IPCountry", "{json}");
}

/// A content write that cannot produce or store the resource answers
/// 5xx; only a non-JSON body answers 400 malformed_request
/// (issue #453, R10).
#[tokio::test]
async fn a_content_write_that_cannot_produce_the_resource_is_an_error() {
    let server = start_api().await;

    let body = serde_json::json!({ "backend": "http://127.0.0.1:8080" }).to_string();
    let (status, json) = server.call("POST", "/api/v1/sites", body.as_bytes()).await;
    assert_eq!(status, 500, "{json}");
    assert_eq!(error_code(&json), "internal_error", "{json}");

    let body = serde_json::json!({
        "scope": "global",
        "kind": "whitelist",
        "cidr": "not-a-cidr",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/ip_rules", body.as_bytes())
        .await;
    assert_eq!(status, 500, "{json}");
    assert_eq!(error_code(&json), "internal_error", "{json}");

    let (status, json) = server
        .call("PUT", "/api/v1/system_config", b"not json")
        .await;
    assert_eq!(status, 400, "{json}");
    assert_eq!(error_code(&json), "malformed_request", "{json}");
}

/// DELETE of a resource the node does not hold is idempotent
/// (issue #453, R11).
#[tokio::test]
async fn a_delete_of_an_unknown_site_is_a_success() {
    let server = start_api().await;
    let (status, json) = server.call("DELETE", "/api/v1/sites/not-there", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["deleted"], true, "{json}");
}

/// The commit persists the epoch and version verbatim and the instance
/// reports them (issue #453, R1, R2, R4, R13).
#[tokio::test]
async fn the_sync_state_is_committed_and_reported_by_the_instance() {
    let server = start_api().await;
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/sync_state",
            br#"{"sync_epoch":"a1b2","sync_version":"20261229-500"}"#,
        )
        .await;
    assert_eq!(status, 200, "{json}");
    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "a1b2", "{json}");
    assert_eq!(json["sync_version"], "20261229-500", "{json}");

    // The node never parses, validates or rewrites the pair.
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/sync_state",
            br#"{"sync_epoch":"zz","sync_version":"not-a-token"}"#,
        )
        .await;
    assert_eq!(status, 200, "{json}");
    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "zz", "{json}");
    assert_eq!(json["sync_version"], "not-a-token", "{json}");

    let (status, json) = server.call("PUT", "/api/v1/sync_state", b"not json").await;
    assert_eq!(status, 400, "{json}");
    assert_eq!(error_code(&json), "malformed_request", "{json}");
}

/// A fresh database reports empty sync state (issue #453, R2, R3).
#[tokio::test]
async fn a_fresh_database_reports_empty_sync_state() {
    let server = start_api().await;
    {
        let db = server.app.db.lock().await;
        db.execute("DELETE FROM api_config", [])
            .expect("clear the api_config row");
    }
    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "", "{json}");
    assert_eq!(json["sync_version"], "", "{json}");
}

/// The committed pair survives a process restart (issue #453, R1, R3).
#[tokio::test]
async fn a_sync_state_commit_survives_a_restart() {
    let server = start_api().await;
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/sync_state",
            br#"{"sync_epoch":"a1b2","sync_version":"20261229-500"}"#,
        )
        .await;
    assert_eq!(status, 200, "{json}");

    let ApiServer {
        app,
        state,
        _dir: dir,
    } = server;
    drop(state);
    drop(app);

    let db_path = dir.path().join("kynofront.db");
    let mut config = kyno_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    let app = Arc::new(
        App::new(
            db_path.to_str().expect("utf8"),
            config,
            CertManager::default(),
        )
        .expect("App::new"),
    );
    let state = ApiState::new(app.clone(), api::protocol::signature::dashboard_key());
    let server = ApiServer {
        app,
        state,
        _dir: dir,
    };
    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "a1b2", "{json}");
    assert_eq!(json["sync_version"], "20261229-500", "{json}");
}

/// Commands are applied in arrival order: a batch whose site write
/// precedes its domain write attaches the domain to that site
/// (issue #453, R12).
#[tokio::test]
async fn a_site_written_before_its_domain_is_attached() {
    let server = start_api().await;
    let site = serde_json::json!({
        "name": "ordered",
        "backend": "http://127.0.0.1:8080",
    })
    .to_string();
    let (status, json) = server.call("POST", "/api/v1/sites", site.as_bytes()).await;
    assert_eq!(status, 201, "{json}");
    let domain = serde_json::json!({
        "domain": "ordered.example",
        "site_name": "ordered",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/domains", domain.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    let (status, json) = server
        .call("GET", "/api/v1/domains/ordered.example", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["site_name"], "ordered", "{json}");
}

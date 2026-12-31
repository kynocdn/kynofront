//! The write handlers' own tests (issue #371, issue #432).
//!
//! The certificate endpoints are the **targets** of the command frames
//! the KynoDash pushes down the subscription: the node has no inbound
//! management port, and the KynoDash never calls the node over HTTP.
//! What the router answers is still a contract, and it is pinned here.
//!
//! The DNS provider credentials are keyed by their name (issue #432):
//! a write matches the stored row by the name it carries, and a delete
//! takes the domains that referenced it with it.

use std::sync::Arc;

use kyno_core::{App, CertManager};

use crate::protocol::signature::dashboard_key;
use crate::server::write::MAX_PEER_BLOCK_BATCH;
use crate::server::{ApiRequest, ApiState};

/// A gateway behind the router, on a temporary database.
struct TestServer {
    app: Arc<App>,
    state: ApiState,
    _dir: tempfile::TempDir,
}

impl TestServer {
    /// Call the router and parse the answer as JSON.
    async fn call(&self, method: &str, path: &str, body: &[u8]) -> (u16, serde_json::Value) {
        let request = ApiRequest::new(method, path, body.to_vec());
        let response = crate::server::route(&self.state, request).await;
        let json = serde_json::from_slice(&response.body).unwrap_or(serde_json::Value::Null);
        (response.status, json)
    }
}

/// Start a gateway behind the router.
async fn start_api() -> TestServer {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("kynofront.db");
    let mut config = kyno_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    config.acme.cert_dir = dir.path().join("certs").to_string_lossy().into_owned();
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
    let state = ApiState::new(app.clone(), dashboard_key());
    TestServer {
        app,
        state,
        _dir: dir,
    }
}

/// Put the node under the console's management (issue #371).
async fn set_console_managed(server: &TestServer, console_enabled: bool) {
    server
        .app
        .with_db_res(move |db| {
            kyno_core::db::ensure_api_config(db)?;
            kyno_core::db::update_api_settings(db, None, None, None, Some(console_enabled))?;
            Ok(())
        })
        .await
        .expect("the mode is written");
}

/// The error code of a failed answer.
fn error_code(json: &serde_json::Value) -> String {
    json["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_string()
}

/// A standalone node refuses a certificate the KynoDash pushes.
///
/// The node issues its own certificates: a pushed one would silently
/// replace a local certificate with a copy of somebody else's
/// (issue #371, R8).
#[tokio::test]
async fn a_standalone_node_refuses_a_pushed_certificate() {
    let server = start_api().await;
    set_console_managed(&server, false).await;

    let (status, json) = server
        .call("PUT", "/api/v1/certs/example.com", br#"{"blob":"x"}"#)
        .await;
    assert_eq!(status, 409, "{json}");
    assert_eq!(error_code(&json), "cert_mode_local", "{json}");
}

/// A cluster node without a certificate provider cannot install one.
///
/// The provider is installed by the gateway's process; a node that
/// runs the API without the ACME pipeline has none, and the answer
/// says so instead of pretending to have installed it.
#[tokio::test]
async fn a_cluster_node_without_a_provider_says_so() {
    let server = start_api().await;
    set_console_managed(&server, true).await;

    let (status, json) = server
        .call("PUT", "/api/v1/certs/example.com", br#"{"blob":"x"}"#)
        .await;
    assert_eq!(status, 500, "{json}");
    assert_eq!(error_code(&json), "internal_error", "{json}");
}

/// A body that is not the expected shape is refused.
#[tokio::test]
async fn a_body_without_a_blob_is_refused() {
    let server = start_api().await;
    set_console_managed(&server, true).await;

    let (status, json) = server
        .call("PUT", "/api/v1/certs/example.com", br#"{"nope":1}"#)
        .await;
    assert_eq!(status, 400, "{json}");
    assert_eq!(error_code(&json), "malformed_request", "{json}");
}

/// Withdrawing a certificate the node does not hold is not an error.
///
/// The KynoDash must not have to know whether the node got the first
/// message — the withdrawal is idempotent (issue #371, R8).
#[tokio::test]
async fn withdrawing_a_certificate_is_idempotent() {
    let server = start_api().await;
    set_console_managed(&server, true).await;

    let (status, json) = server
        .call("DELETE", "/api/v1/certs/example.com", b"")
        .await;
    // The node has no certificate provider, so it cannot withdraw
    // either — but the answer is never a `404`: the KynoDash must not
    // have to know whether the node held the certificate.
    assert!(
        status == 500 || status == 200,
        "the withdrawal must not be a 404: {json}"
    );
}

// ── The DNS provider credentials (issue #432) ────────────────────────────

/// The stored DNS provider row.
async fn stored_provider(server: &TestServer, name: &str) -> Option<kyno_core::types::DnsProvider> {
    let key = name.to_string();
    server
        .app
        .with_db_or(move |db| kyno_core::db::get_dns_provider(db, &key).unwrap_or(None))
        .await
}

/// The DNS provider a stored domain points at.
async fn stored_domain_provider(server: &TestServer, domain: &str) -> Option<String> {
    let key = domain.to_string();
    server
        .app
        .with_db_or(move |db| {
            kyno_core::db::get_domain(db, &key)
                .unwrap_or(None)
                .and_then(|d| d.dns_provider)
        })
        .await
}

/// The credential blob of a stored provider, read back as JSON.
fn config_of(provider: &kyno_core::types::DnsProvider) -> serde_json::Value {
    serde_json::from_str(&provider.config).unwrap_or(serde_json::Value::Null)
}

/// A credential is written **by its name**.
///
/// The name is the credential's key, so a write under a name that is
/// taken replaces the stored credential instead of being refused
/// (issue #432, R1).
#[tokio::test]
async fn a_dns_provider_post_replaces_the_credential_under_the_same_name() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "api_token": "first",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");

    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "enabled": true,
        "api_token": "second",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    // The write landed: the credential was replaced, not refused.
    assert_eq!(status, 200, "{json}");
    let stored = stored_provider(&server, "cf")
        .await
        .expect("the credential is stored");
    assert_eq!(config_of(&stored)["api_token"], "second");
}

/// A write under a name that is not taken creates the credential.
#[tokio::test]
async fn a_dns_provider_post_creates_a_credential_that_is_not_there_yet() {
    let server = start_api().await;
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
    let stored = stored_provider(&server, "cf")
        .await
        .expect("the credential is stored");
    assert_eq!(config_of(&stored)["api_token"], "the-token");
}

/// The path names the credential, so a `PUT` under a name that is not
/// taken creates it (issue #432, R2).
#[tokio::test]
async fn a_dns_provider_put_creates_a_credential_that_is_not_there_yet() {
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
    let stored = stored_provider(&server, "cf")
        .await
        .expect("the credential is stored");
    assert_eq!(config_of(&stored)["api_token"], "the-token");
}

/// The body's `name` does not move the credential: the path names it.
#[tokio::test]
async fn a_dns_provider_put_ignores_the_name_in_the_body() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "somewhere-else",
        "kind": "cloudflare",
        "api_token": "the-token",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/dns_providers/cf", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    assert!(stored_provider(&server, "cf").await.is_some());
    assert!(
        stored_provider(&server, "somewhere-else").await.is_none(),
        "the body's name must not create a second credential"
    );
}

/// A replacement keeps the secret and the flag the body omits.
///
/// A credential in use must not be quietly disabled or stripped by a
/// write that only means to change one of its fields (issue #432, R4).
#[tokio::test]
async fn a_dns_provider_replacement_keeps_the_fields_the_body_omits() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "enabled": true,
        "api_token": "the-secret",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");

    // The write mentions neither the kind, nor the flag, nor the
    // secret.
    let (status, json) = server.call("PUT", "/api/v1/dns_providers/cf", b"{}").await;
    assert_eq!(status, 200, "{json}");
    let stored = stored_provider(&server, "cf")
        .await
        .expect("the credential is stored");
    assert_eq!(stored.kind, kyno_core::types::DnsProviderKind::Cloudflare);
    assert!(stored.enabled, "an omitted flag keeps the stored one");
    assert_eq!(config_of(&stored)["api_token"], "the-secret");
}

/// A replacement keeps the credentials of the kind it keeps.
///
/// The stored blob belongs to the stored kind, so a write that does
/// not mention the kind has to keep it — and the fields that kind
/// needs with it (issue #432, R4).
#[tokio::test]
async fn a_dns_provider_replacement_keeps_the_credentials_of_its_kind() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "ali",
        "kind": "aliyun",
        "access_key_id": "the-id",
        "access_key_secret": "the-secret",
        "region": "cn-beijing",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");

    // Only the access key id is written; the rest is kept.
    let body = serde_json::json!({ "access_key_id": "the-new-id" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/dns_providers/ali", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    let stored = stored_provider(&server, "ali")
        .await
        .expect("the credential is stored");
    assert_eq!(stored.kind, kyno_core::types::DnsProviderKind::Aliyun);
    let config = config_of(&stored);
    assert_eq!(config["access_key_id"], "the-new-id");
    assert_eq!(config["access_key_secret"], "the-secret");
    assert_eq!(config["region"], "cn-beijing");
}

/// A create without a kind is an execution failure — the credential
/// cannot be produced without it (issue #453, R10).
#[tokio::test]
async fn a_dns_provider_create_without_a_kind_is_an_error() {
    let server = start_api().await;
    let body = serde_json::json!({ "name": "cf", "api_token": "t" }).to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 500, "{json}");
    assert_eq!(error_code(&json), "internal_error", "{json}");
    assert!(stored_provider(&server, "cf").await.is_none());
}

/// A create without the credentials of its kind is an execution
/// failure, and the row it would have written is not there afterwards
/// (issue #453, R10).
#[tokio::test]
async fn a_dns_provider_create_without_the_credentials_of_its_kind_is_an_error() {
    let server = start_api().await;
    let body = serde_json::json!({ "name": "cf", "kind": "cloudflare" }).to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 500, "{json}");
    assert_eq!(error_code(&json), "internal_error", "{json}");
    assert!(stored_provider(&server, "cf").await.is_none());
}

/// A create without the flag means "enabled".
#[tokio::test]
async fn a_dns_provider_create_without_the_enabled_flag_is_enabled() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "api_token": "t",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");
    let stored = stored_provider(&server, "cf")
        .await
        .expect("the credential is stored");
    assert!(stored.enabled);
}

/// A field the write cannot apply safely keeps the stored row
/// (issue #453, R9).
#[tokio::test]
async fn a_dns_provider_kind_change_without_credentials_keeps_the_stored_row() {
    let server = start_api().await;
    let body = serde_json::json!({
        "name": "cf",
        "kind": "cloudflare",
        "enabled": true,
        "api_token": "the-secret",
    })
    .to_string();
    let (status, json) = server
        .call("POST", "/api/v1/dns_providers", body.as_bytes())
        .await;
    assert_eq!(status, 201, "{json}");

    // The write changes the kind and does not bring the credentials the
    // new kind needs. The stored kind and blob are kept and the write
    // still answers 2xx.
    let body = serde_json::json!({ "kind": "tencent" }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/dns_providers/cf", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    let stored = stored_provider(&server, "cf")
        .await
        .expect("the credential is stored");
    assert_eq!(
        stored.kind,
        kyno_core::types::DnsProviderKind::Cloudflare,
        "the unusable kind change must not change the stored kind"
    );
    assert!(stored.enabled);
    assert_eq!(config_of(&stored)["api_token"], "the-secret");
}

/// A deleted credential takes the domains that referenced it with it.
///
/// The name is the credential's key: a domain that kept the name of a
/// deleted credential would be picked up by the next credential
/// created under that name (issue #432, R6).
#[tokio::test]
async fn a_dns_provider_delete_unlinks_the_domains_that_referenced_it() {
    let server = start_api().await;
    {
        let now = chrono::Utc::now();
        server
            .app
            .with_db_res(move |db| {
                kyno_core::db::upsert_dns_provider(
                    db,
                    &kyno_core::types::DnsProvider {
                        name: "cf".into(),
                        kind: kyno_core::types::DnsProviderKind::Cloudflare,
                        enabled: true,
                        config: r#"{"api_token":"t"}"#.into(),
                        created_at: now,
                        updated_at: now,
                    },
                )?;
                kyno_core::db::upsert_domain(
                    db,
                    &kyno_core::types::Domain {
                        domain: "example.com".into(),
                        site_name: "site".into(),
                        enabled: true,
                        auto_issue: true,
                        dns_provider: Some("cf".into()),
                        challenge_kind: None,
                        created_at: now,
                    },
                )?;
                Ok(())
            })
            .await
            .expect("the rows are written");
    }

    let (status, json) = server.call("DELETE", "/api/v1/dns_providers/cf", b"").await;
    assert_eq!(status, 200, "{json}");
    assert!(stored_provider(&server, "cf").await.is_none());
    assert_eq!(
        stored_domain_provider(&server, "example.com").await,
        None,
        "the domain must not keep the name of a deleted credential"
    );
}

/// Deleting a credential the node does not hold is not an error.
#[tokio::test]
async fn a_dns_provider_delete_of_a_credential_that_is_not_there_is_idempotent() {
    let server = start_api().await;
    let (status, json) = server.call("DELETE", "/api/v1/dns_providers/cf", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["name"], "cf");
    assert_eq!(json["deleted"], true);
}

/// The read of a credential that is not there is still a not-found.
///
/// Only the writes changed: the read path keeps its answer
/// (issue #432, R3).
#[tokio::test]
async fn a_dns_provider_read_of_a_credential_that_is_not_there_is_a_not_found() {
    let server = start_api().await;
    let (status, json) = server.call("GET", "/api/v1/dns_providers/cf", b"").await;
    assert_eq!(status, 404, "{json}");
    assert_eq!(error_code(&json), "dns_provider_not_found", "{json}");
}

// ── The peer blocks (issue #437) ─────────────────────────────────────────

/// The body of a batch that pushes one peer block.
fn peer_block_body(ip: &str, site: &str, expires_in_secs: i64) -> Vec<u8> {
    let expires_at = (chrono::Utc::now() + chrono::Duration::seconds(expires_in_secs)).to_rfc3339();
    format!(
        r#"{{"blocks":[{{"ip":"{ip}","site":"{site}","expires_at":"{expires_at}","status":429,"source_node":"gw-02"}}]}}"#
    )
    .into_bytes()
}

/// The batch upsert stores the block and answers the node's blocks.
#[tokio::test]
async fn a_peer_block_batch_is_stored() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.7", "example", 600),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json.as_array().map(|a| a.len()), Some(1), "{json}");
    assert_eq!(json[0]["ip"], "203.0.113.7", "{json}");
    assert_eq!(json[0]["site"], "example", "{json}");
    assert_eq!(json[0]["status"], 429, "{json}");
    assert_eq!(json[0]["source_node"], "gw-02", "{json}");
}

/// The dispatch is **incremental**: only the entries in the body are
/// touched, and the node's other blocks are left alone (issue #437,
/// R7).
#[tokio::test]
async fn a_peer_block_batch_leaves_the_other_blocks_alone() {
    let server = start_api().await;

    for (ip, site) in [
        ("203.0.113.1", "a"),
        ("203.0.113.2", "a"),
        ("203.0.113.3", "b"),
    ] {
        let (status, json) = server
            .call(
                "POST",
                "/api/v1/peer_blocks",
                &peer_block_body(ip, site, 600),
            )
            .await;
        assert_eq!(status, 200, "{json}");
    }
    assert_eq!(server.app.rate_limiter.peer_blocks().len(), 3);

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.9", "a", 600),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json.as_array().map(|a| a.len()),
        Some(4),
        "the node holds four peer blocks now: {json}"
    );
    // The three existing ones are unchanged.
    let store = server.app.rate_limiter.peer_blocks();
    for ip in ["203.0.113.1", "203.0.113.2", "203.0.113.3"] {
        let ip: std::net::IpAddr = ip.parse().expect("an address");
        assert!(
            store.get("a", ip).is_some() || store.get("b", ip).is_some(),
            "the block of {ip} must survive the push"
        );
    }
}

/// The same block pushed twice is one block (issue #437, R7).
#[tokio::test]
async fn a_peer_block_pushed_twice_is_one_block() {
    let server = start_api().await;

    for _ in 0..2 {
        let (status, json) = server
            .call(
                "POST",
                "/api/v1/peer_blocks",
                &peer_block_body("203.0.113.7", "example", 600),
            )
            .await;
        assert_eq!(status, 200, "{json}");
    }
    assert_eq!(server.app.rate_limiter.peer_blocks().len(), 1);
}

/// A lease is clamped to an hour, whatever the console asked for
/// (issue #437, R8).
#[tokio::test]
async fn a_peer_block_lease_is_clamped_to_an_hour() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.7", "example", 86_400),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    let expires_at = json[0]["expires_at"]
        .as_str()
        .expect("the expiry is a timestamp")
        .parse::<chrono::DateTime<chrono::Utc>>()
        .expect("the expiry parses");
    let remaining = expires_at - chrono::Utc::now();
    assert!(
        remaining.num_seconds() <= 3600,
        "the lease is clamped to an hour, got {remaining:?}"
    );
    assert!(
        remaining.num_seconds() > 3600 - 60,
        "the clamped lease is still an hour, got {remaining:?}"
    );
}

/// An expiry in the past is accepted and stored as expired — it never
/// applies (issue #437).
#[tokio::test]
async fn an_expired_peer_block_is_accepted_and_stored() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.7", "example", -600),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json.as_array().map(|a| a.len()), Some(1), "{json}");
    // The block is stored, and it does not apply.
    let ip: std::net::IpAddr = "203.0.113.7".parse().expect("an address");
    assert!(
        server
            .app
            .rate_limiter
            .peer_blocks()
            .retry_after("example", ip)
            .is_none(),
        "an expired block never applies"
    );
}

/// A site the node does not serve is accepted and stored — the
/// console's site set and the node's site set can differ (issue
/// #437).
#[tokio::test]
async fn a_peer_block_for_an_unknown_site_is_stored() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.7", "not-served", 600),
        )
        .await;
    assert_eq!(status, 200, "{json}");
    let ip: std::net::IpAddr = "203.0.113.7".parse().expect("an address");
    assert!(
        server
            .app
            .rate_limiter
            .peer_blocks()
            .get("not-served", ip)
            .is_some(),
        "the block is stored even though the node does not serve the site"
    );
}

/// A body with one malformed address refuses the **whole** batch and
/// names the offending entry (issue #437).
#[tokio::test]
async fn a_peer_block_batch_with_a_malformed_address_is_refused() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.7", "example", 600),
        )
        .await;
    assert_eq!(status, 200, "{json}");

    let body = br#"{"blocks":[{"ip":"203.0.113.8","site":"example","expires_at":"2026-12-28T01:35:00Z"},{"ip":"not-an-address","site":"example","expires_at":"2026-12-28T01:35:00Z"}]}"#;
    let (status, json) = server.call("POST", "/api/v1/peer_blocks", body).await;
    assert_eq!(status, 422, "{json}");
    assert_eq!(error_code(&json), "peer_block_invalid", "{json}");
    assert_eq!(
        json["error"]["field"], "blocks[1].ip",
        "the error names the offending entry: {json}"
    );
    // The batch was refused whole: the good entry of the body was not
    // applied either.
    let ip: std::net::IpAddr = "203.0.113.8".parse().expect("an address");
    assert!(
        server
            .app
            .rate_limiter
            .peer_blocks()
            .get("example", ip)
            .is_none(),
        "no entry of a refused batch is applied"
    );
}

/// The read-back is the node's current peer blocks (issue #437, R15).
#[tokio::test]
async fn the_peer_block_read_answers_the_nodes_blocks() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.7", "example", 600),
        )
        .await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server.call("GET", "/api/v1/peer_blocks", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json.as_array().map(|a| a.len()), Some(1), "{json}");
    assert_eq!(json[0]["ip"], "203.0.113.7", "{json}");
    assert_eq!(json[0]["site"], "example", "{json}");
}

/// The read is paged like the other list endpoints (issue #437, R15).
#[tokio::test]
async fn the_peer_block_read_is_paged() {
    let server = start_api().await;

    for ip in ["203.0.113.1", "203.0.113.2", "203.0.113.3"] {
        let (status, json) = server
            .call(
                "POST",
                "/api/v1/peer_blocks",
                &peer_block_body(ip, "example", 600),
            )
            .await;
        assert_eq!(status, 200, "{json}");
    }

    let (status, json) = server.call("GET", "/api/v1/peer_blocks?limit=2", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json.as_array().map(|a| a.len()), Some(2), "{json}");

    let (status, json) = server
        .call("GET", "/api/v1/peer_blocks?limit=2&offset=2", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json.as_array().map(|a| a.len()), Some(1), "{json}");
}

/// The revoke is idempotent: the first delete removes the block, the
/// second answers `200` (issue #437, R14).
#[tokio::test]
async fn revoking_a_peer_block_is_idempotent() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/peer_blocks",
            &peer_block_body("203.0.113.7", "example", 600),
        )
        .await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server
        .call("DELETE", "/api/v1/peer_blocks/example/203.0.113.7", b"")
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(
        json.as_array().map(|a| a.len()),
        Some(0),
        "the block is gone: {json}"
    );

    // The second revoke changes nothing and is not an error.
    let (status, json) = server
        .call("DELETE", "/api/v1/peer_blocks/example/203.0.113.7", b"")
        .await;
    assert_eq!(status, 200, "{json}");
}

/// The sync state is stored verbatim, reported by `GET /api/v1/instance`
/// and advertised in `capabilities` (issue #453).
#[tokio::test]
async fn the_sync_state_is_stored_verbatim_and_reported_by_instance() {
    let server = start_api().await;

    // A node that holds no version reports empty strings.
    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "");
    assert_eq!(json["sync_version"], "");
    assert!(
        json["capabilities"]
            .as_array()
            .is_some_and(|caps| caps.iter().any(|c| c == "sync_state")),
        "the capability is advertised: {json}"
    );

    // The node never parses or validates the pair.
    let body = serde_json::json!({
        "sync_epoch": "zz",
        "sync_version": "not-a-token",
    })
    .to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/sync_state", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "zz");
    assert_eq!(json["sync_version"], "not-a-token");

    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "zz");
    assert_eq!(json["sync_version"], "not-a-token");
}

/// A missing or non-string commit field is stored as an empty string and
/// still answers 200; a non-JSON body is `400 malformed_request`
/// (issue #453).
#[tokio::test]
async fn sync_state_treats_missing_or_wrong_typed_fields_as_empty() {
    let server = start_api().await;
    let body = serde_json::json!({ "sync_epoch": "e1", "sync_version": "v1" }).to_string();
    let (status, _) = server
        .call("PUT", "/api/v1/sync_state", body.as_bytes())
        .await;
    assert_eq!(status, 200);

    let body = serde_json::json!({ "sync_epoch": "e2", "sync_version": 7 }).to_string();
    let (status, json) = server
        .call("PUT", "/api/v1/sync_state", body.as_bytes())
        .await;
    assert_eq!(status, 200, "{json}");
    assert_eq!(json["sync_epoch"], "e2");
    assert_eq!(json["sync_version"], "");

    let (status, json) = server.call("PUT", "/api/v1/sync_state", b"not json").await;
    assert_eq!(status, 400, "{json}");
    assert_eq!(error_code(&json), "malformed_request");
}

/// The node advertises the capability (issue #437, R16).
#[tokio::test]
async fn the_instance_advertises_the_peer_blocks_capability() {
    let server = start_api().await;

    let (status, json) = server.call("GET", "/api/v1/instance", b"").await;
    assert_eq!(status, 200, "{json}");
    let capabilities = json["capabilities"].as_array().expect("the capabilities");
    assert!(
        capabilities.iter().any(|c| c == "peer_blocks"),
        "the capability is advertised: {json}"
    );
}

/// A dispatch that carries more entries than the node accepts is
/// refused — one frame must not be able to ask the node to allocate
/// an unbounded amount of memory.
#[tokio::test]
async fn a_peer_block_batch_over_the_cap_is_refused() {
    let server = start_api().await;

    let entries: Vec<String> = (0..=MAX_PEER_BLOCK_BATCH)
        .map(|i| {
            format!(
                r#"{{"ip":"203.0.113.{}","site":"example","expires_at":"2026-12-28T01:35:00Z"}}"#,
                i % 200
            )
        })
        .collect();
    let body = format!(r#"{{"blocks":[{}]}}"#, entries.join(","));

    let (status, json) = server
        .call("POST", "/api/v1/peer_blocks", body.as_bytes())
        .await;
    assert_eq!(status, 422, "{json}");
    assert_eq!(error_code(&json), "peer_block_invalid", "{json}");
    assert_eq!(
        json["error"]["field"], "blocks",
        "the error names the body: {json}"
    );
    assert_eq!(
        server.app.rate_limiter.peer_blocks().len(),
        0,
        "no entry of a refused batch is applied"
    );
}

/// The read-back has a **stable order**: the console reconciles against
/// it after a reconnect, and a list whose order shifts when a block
/// expires would make the console see duplicates and misses.
#[tokio::test]
async fn the_peer_block_read_has_a_stable_order() {
    let server = start_api().await;

    for (ip, site) in [
        ("203.0.113.9", "b"),
        ("203.0.113.2", "a"),
        ("203.0.113.1", "b"),
        ("203.0.113.1", "a"),
    ] {
        let (status, json) = server
            .call(
                "POST",
                "/api/v1/peer_blocks",
                &peer_block_body(ip, site, 600),
            )
            .await;
        assert_eq!(status, 200, "{json}");
    }

    let (status, json) = server.call("GET", "/api/v1/peer_blocks", b"").await;
    assert_eq!(status, 200, "{json}");
    let order: Vec<(String, String)> = json
        .as_array()
        .expect("the blocks")
        .iter()
        .map(|b| {
            (
                b["site"].as_str().expect("the site").to_string(),
                b["ip"].as_str().expect("the address").to_string(),
            )
        })
        .collect();
    let mut sorted = order.clone();
    sorted.sort();
    assert_eq!(
        order, sorted,
        "the list is ordered by site and address: {json}"
    );
}

// ── The provider guard safety (issue #453) ───────────────────────────────

/// `PUT /api/v1/site_providers/{site}` must not store an origin guard
/// `on` when the effective provider and the manual ranges cannot give
/// it anything to check: the proxy would fail open while the API
/// reports the site guarded.
#[tokio::test]
async fn a_site_provider_put_cannot_enable_the_guard_without_ranges() {
    let server = start_api().await;
    // `direct` publishes no source-IP ranges.
    let (status, json) = server
        .call("PUT", "/api/v1/system_config", br#"{"provider":"direct"}"#)
        .await;
    assert_eq!(status, 200, "{json}");

    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/site_providers/example.com",
            br#"{"origin_guard":"on"}"#,
        )
        .await;
    assert_eq!(status, 200, "{json}");
    assert!(json["provider"].is_null(), "{json}");
    let stored = server
        .app
        .with_db_res(|db| kyno_core::db::get_site_provider(db, "example.com"))
        .await
        .expect("read");
    assert!(stored.is_none(), "the unusable guard must not be stored");

    // With manual ranges the same guard is safe and is stored.
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/site_origin_allow/example.com",
            br#"{"cidrs":["203.0.113.0/24"]}"#,
        )
        .await;
    assert_eq!(status, 200, "{json}");
    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/site_providers/example.com",
            br#"{"origin_guard":"on"}"#,
        )
        .await;
    assert_eq!(status, 200, "{json}");
    let stored = server
        .app
        .with_db_res(|db| kyno_core::db::get_site_provider(db, "example.com"))
        .await
        .expect("read")
        .expect("the guard is stored");
    assert_eq!(
        stored.origin_guard_enabled,
        Some(true),
        "manual ranges make the guard safe"
    );
}

/// An absent `challenge_kind` keeps the stored value, even on a
/// wildcard domain where the stored value could not be chosen again.
#[tokio::test]
async fn an_absent_challenge_kind_keeps_the_stored_value_on_a_wildcard() {
    let server = start_api().await;
    let now = chrono::Utc::now();
    server
        .app
        .with_db_res(move |db| {
            kyno_core::db::upsert_domain(
                db,
                &kyno_core::types::Domain {
                    domain: "*.example.com".into(),
                    site_name: "site".into(),
                    enabled: true,
                    auto_issue: true,
                    dns_provider: Some("cf".into()),
                    challenge_kind: Some(kyno_core::types::ChallengeKind::Http01),
                    created_at: now,
                },
            )
        })
        .await
        .expect("the domain row is written");

    let (status, json) = server
        .call("POST", "/api/v1/domains", br#"{"domain":"*.example.com"}"#)
        .await;
    assert_eq!(status, 200, "{json}");
    let stored = server
        .app
        .with_db_res(|db| kyno_core::db::get_domain(db, "*.example.com"))
        .await
        .expect("read")
        .expect("the domain is stored");
    assert!(
        matches!(
            stored.challenge_kind,
            Some(kyno_core::types::ChallengeKind::Http01)
        ),
        "an absent field keeps the stored value: {:?}",
        stored.challenge_kind
    );
}

/// A domain write refuses a name that is not filename-safe before it
/// reaches the database.
#[tokio::test]
async fn a_domain_write_refuses_a_traversal_domain() {
    let server = start_api().await;

    let (status, json) = server
        .call(
            "POST",
            "/api/v1/domains",
            br#"{"domain":"../../etc/passwd","site_name":"example"}"#,
        )
        .await;
    assert_eq!(status, 400, "{json}");
    assert_eq!(error_code(&json), "malformed_request", "{json}");

    let (status, json) = server
        .call(
            "PUT",
            "/api/v1/domains/..%2F..%2Fetc%2Fpasswd",
            br#"{"site_name":"example"}"#,
        )
        .await;
    assert_eq!(status, 400, "{json}");
    assert_eq!(error_code(&json), "malformed_request", "{json}");

    let stored = server
        .app
        .with_db_or(|db| kyno_core::db::get_domain(db, "../../etc/passwd").unwrap_or(None))
        .await;
    assert!(stored.is_none(), "no row may be written");
}

/// The certificate endpoints refuse a traversal domain with
/// `400 malformed_request` before any database or filesystem access.
#[tokio::test]
async fn certificate_endpoints_refuse_a_path_traversal_domain() {
    let server = start_api().await;
    set_console_managed(&server, true).await;

    let probe = std::path::Path::new("/tmp/kynofront-probe");
    let _ = tokio::fs::remove_file(probe).await;
    tokio::fs::write(probe, b"probe")
        .await
        .expect("the probe file is written");

    let traversal = "..%2F..%2F..%2Ftmp%2Fkynofront-probe";
    let requests = [
        ("DELETE", format!("/api/v1/certs/{traversal}"), Vec::new()),
        (
            "PUT",
            format!("/api/v1/certs/{traversal}"),
            br#"{"blob":"x"}"#.to_vec(),
        ),
        ("GET", format!("/api/v1/certs/{traversal}"), Vec::new()),
        ("GET", format!("/api/v1/certs/{traversal}/blob"), Vec::new()),
    ];
    for (method, path, body) in requests {
        let (status, json) = server.call(method, &path, &body).await;
        assert_eq!(status, 400, "{method} {path}: {json}");
        assert_eq!(
            error_code(&json),
            "malformed_request",
            "{method} {path}: {json}"
        );
        assert!(probe.exists(), "{method} {path} removed the probe file");
    }

    let _ = tokio::fs::remove_file(probe).await;
}

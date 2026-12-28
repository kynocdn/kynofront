//! The node's four outbound certificate calls (issue #371).
//!
//! A cluster node does not hold the certificate material of the whole
//! fleet: it asks the KynoCDN Console for a **permit** before it issues,
//! publishes the result to the KynoCDN Console's central store, and pulls
//! the challenges of its peers. Those four calls are here.
//!
//! They travel the **same outbound channel** as the rest of the
//! protocol and carry the **same credentials**: the node key as the
//! bearer credential, the timestamp and the nonce. There is no new
//! authentication scheme and no new header — see `docs/apis/dash.md`.
//!
//! The node has **no inbound management port**: everything the
//! KynoCDN Console wants of the node travels down the subscription as a
//! command frame, and the node executes it with its own `/api/v1/`
//! routes.

use std::sync::Arc;

use api::client::NodeClient;
use pangolin_core::App;
use serde::{Deserialize, Serialize};

/// The endpoint a node asks for a permit at, relative to the console API
/// base.
pub const PERMITS_PATH: &str = "certs/permits";

/// The endpoint a node publishes a certificate at, relative to the
/// console API base.
pub const CERTS_PATH: &str = "certs";

/// The endpoint a node publishes an http-01 challenge at, relative to
/// the console API base.
pub const CHALLENGES_PATH: &str = "certs/challenges";

/// The shortest delay a refused permit may schedule.
///
/// A console cannot make the node hammer it: the node asks again
/// after at least this many seconds.
pub const MIN_RETRY_AFTER_SECS: u64 = 60;

/// The delay a node waits before it asks again after it found out
/// that it cannot sign an identifier at all.
///
/// It is the delay the console's own `not_issuer` refusal carries:
/// the operator has to add the domain row, and a node that asked
/// every minute would only fill the log.
pub const NOT_ISSUER_DELAY_SECS: u64 = 900;

/// The material the node already holds for an identifier.
///
/// The KynoCDN Console compares it with its own copy to decide
/// whether a renewal is allowed: a node whose copy is not older than
/// the central one may re-issue.
///
/// Both fields are **optional in the permit request** — a node that
/// holds nothing for the identifier (a first issuance) sends neither,
/// and no digest is ever invented. The struct itself carries the
/// values the node has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct HeldMaterial {
    /// The SHA-256 hex digest of the blob, lowercase.
    pub sha256: String,
    /// When the leaf certificate expires, RFC-3339.
    pub expires_at: String,
}

/// The answer to a permit request.
///
/// The KynoCDN Console grants at most one permit per certificate identifier:
/// `granted` is the whole answer, the rest tells the node what to do
/// next.
///
/// The reasons the node knows are `held_by_other`, `covered`,
/// `not_issuer` and `not_eligible`; any other reason is read as a
/// refusal with an unknown cause.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PermitAnswer {
    /// Whether the node may issue the certificate.
    #[serde(default)]
    pub granted: bool,
    /// The permit's id — the KynoCDN Console's handle for it.
    #[serde(default)]
    pub permit_id: Option<String>,
    /// When the permit expires, RFC-3339.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// Why the permit was refused: `held_by_other`, `covered`,
    /// `not_issuer` or `not_eligible`.
    #[serde(default)]
    pub reason: Option<String>,
    /// Which node holds the permit, when it was refused.
    #[serde(default)]
    pub holder: Option<String>,
    /// How long the node should wait before asking again.
    #[serde(default)]
    pub retry_after_secs: Option<u64>,
}

impl PermitAnswer {
    /// The reason a refused permit carries, in words.
    ///
    /// The node logs this and comes back on the console's own
    /// schedule — the permit is the KynoCDN Console's decision, not an
    /// error.
    pub fn refusal(&self) -> String {
        match self.reason.as_deref() {
            Some("held_by_other") => match self.holder.as_deref() {
                Some(holder) => format!("the permit is held by {holder}"),
                None => "the permit is held by another node".to_string(),
            },
            Some("covered") => {
                "the central store already has a certificate covering this name".to_string()
            }
            Some("not_issuer") => {
                "this node has no domain row for the name — it cannot sign it".to_string()
            }
            Some("not_eligible") => {
                "the KynoCDN Console does not coordinate this node's certificates — \
                 the node is not in cluster mode, or it does not offer the 'certs' \
                 capability"
                    .to_string()
            }
            Some(other) => format!("the permit was refused: {other}"),
            None => "the permit was refused".to_string(),
        }
    }

    /// How long the node waits before it asks for the permit again.
    ///
    /// The console's own `retry_after_secs` wins when it carries one; the
    /// table below is the fallback for the reasons the console names no
    /// time for. The delay is clamped into `[60, ceiling]`: a console
    /// cannot make the node hammer it, and it cannot park the node for
    /// longer than the renewal tick.
    pub fn retry_after(&self, ceiling_secs: u64) -> u64 {
        let delay = match self.retry_after_secs.filter(|secs| *secs > 0) {
            Some(secs) => secs,
            None => self.fallback_delay(),
        };
        delay.clamp(MIN_RETRY_AFTER_SECS, ceiling_secs.max(MIN_RETRY_AFTER_SECS))
    }

    /// The delay a refusal falls back to when the console names no
    /// time of its own.
    ///
    /// | reason | delay |
    /// | --- | --- |
    /// | `held_by_other` | 60 s — the console sends it anyway |
    /// | `covered` | 300 s |
    /// | `not_issuer` | 900 s — the node is not the issuer |
    /// | `not_eligible` | 900 s — the console's view has to change |
    fn fallback_delay(&self) -> u64 {
        match self.reason.as_deref() {
            Some("held_by_other") => 60,
            Some("covered") => 300,
            Some("not_issuer") => NOT_ISSUER_DELAY_SECS,
            Some("not_eligible") => 900,
            // A reason the node does not know: come back in five
            // minutes and see whether the console still says no.
            _ => 300,
        }
    }
}

/// The body of a permit request.
///
/// The two optional fields describe the material the node already
/// holds for the identifier: the KynoCDN Console compares them with
/// its own copy to tell a renewal from a first issuance. A node that
/// holds nothing for the identifier sends neither.
#[derive(Debug, Serialize)]
struct PermitRequest<'a> {
    /// The identifier the permit is asked for.
    domain: &'a str,
    /// The SHA-256 hex digest of the blob the node holds.
    #[serde(skip_serializing_if = "Option::is_none")]
    sha256: Option<&'a str>,
    /// When the leaf certificate the node holds expires, RFC-3339.
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<&'a str>,
}

/// The node's side of the certificate protocol.
pub struct ConsoleCert {
    app: Arc<App>,
    http: reqwest::Client,
}

impl ConsoleCert {
    /// Build the client.
    ///
    /// The HTTP client is the gateway's own control-plane client: it
    /// verifies the KynoCDN Console's certificate against the system's
    /// certificate store, the same way the provider range fetch does.
    pub fn new(app: Arc<App>) -> anyhow::Result<Self> {
        let http = crate::http_client::build_stream_client()?;
        Ok(Self { app, http })
    }

    /// Ask the KynoCDN Console for a permit to issue `domain`.
    ///
    /// The identifier is the certificate's primary domain — the same
    /// string every node of the fleet asks for, so the KynoCDN Console can
    /// hand out one permit and only one.
    ///
    /// `held` is the material the node already holds for the identifier:
    /// the console compares it with its own copy to tell a renewal from
    /// a first issuance. A node that holds nothing for the identifier
    /// sends neither field.
    pub async fn request_permit(
        &self,
        domain: &str,
        held: Option<&HeldMaterial>,
    ) -> anyhow::Result<PermitAnswer> {
        let body = PermitRequest {
            domain,
            sha256: held.map(|held| held.sha256.as_str()),
            expires_at: held.map(|held| held.expires_at.as_str()),
        };
        let body = serde_json::to_vec(&body)?;
        let answer = self.post(PERMITS_PATH, &body).await?;
        serde_json::from_value(answer)
            .map_err(|e| anyhow::anyhow!("the permit answer is not understood: {e}"))
    }

    /// Publish a signed certificate to the KynoCDN Console's central store.
    pub async fn publish_cert(&self, domain: &str, blob: &str) -> anyhow::Result<()> {
        let body = serde_json::json!({ "domain": domain, "blob": blob });
        let body = serde_json::to_vec(&body)?;
        self.post(CERTS_PATH, &body).await?;
        Ok(())
    }

    /// Publish an http-01 challenge the node is answering.
    ///
    /// A peer node has no copy of the challenge file, so the issuer
    /// node publishes it: the validator may hit the peer, and the peer
    /// pulls the answer from the KynoCDN Console.
    pub async fn publish_challenge(
        &self,
        domain: &str,
        token: &str,
        key_authorization: &str,
    ) -> anyhow::Result<()> {
        let body = serde_json::json!({
            "domain": domain,
            "token": token,
            "key_authorization": key_authorization,
        });
        let body = serde_json::to_vec(&body)?;
        self.post(CHALLENGES_PATH, &body).await?;
        Ok(())
    }

    /// Pull the key authorization of a challenge from the KynoCDN Console.
    ///
    /// `None` means "the KynoCDN Console does not know this token" — the
    /// caller answers `404`.
    pub async fn pull_challenge(&self, token: &str) -> anyhow::Result<Option<String>> {
        // The token is opaque, but it goes into a path: a token with a
        // slash in it would change the path's shape.
        let path = format!("{CHALLENGES_PATH}/{}", urlencoding::encode(token));
        let answer = self.get(&path).await?;
        // The answer is a JSON object; a KynoCDN Console that answers with the
        // bare key authorization is accepted too — the shape is the
        // KynoCDN Console's, and the node must not fail on a cosmetic
        // difference.
        if let Some(text) = answer.get("key_authorization").and_then(|v| v.as_str()) {
            return Ok(Some(text.to_string()));
        }
        if let Some(text) = answer.as_str() {
            return Ok(Some(text.to_string()));
        }
        Ok(None)
    }

    /// The credentials and the target of one request.
    ///
    /// `None` when the node has nothing to authenticate with — a node
    /// without a node key cannot call the KynoCDN Console.
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> anyhow::Result<(reqwest::Url, http::HeaderMap)> {
        let row = self
            .app
            .with_db_or(|db| pangolin_core::db::get_api_config(db).unwrap_or(None))
            .await;
        let Some(row) = row else {
            anyhow::bail!("the KynoCDN Console is not configured");
        };
        if row.node_key.trim().is_empty() {
            anyhow::bail!("there is no node key to authenticate with");
        }
        let target = crate::console_client::endpoint(row.effective_console_api(), path)?;
        let client = NodeClient::new(row.node_key.clone())?;
        let request = client.request(
            method,
            &target.target,
            body,
            api::protocol::now_secs(),
            &NodeClient::nonce(),
        );
        Ok((target.url, request.headers))
    }

    /// A `POST` to the KynoCDN Console.
    async fn post(&self, path: &str, body: &[u8]) -> anyhow::Result<serde_json::Value> {
        let (url, headers) = self.request("POST", path, body).await?;
        let mut builder = self
            .http
            .post(url.clone())
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_vec());
        for (name, value) in headers.iter() {
            builder = builder.header(name, value);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("the request to {} failed: {e}", url))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| anyhow::anyhow!("the answer from {} could not be read: {e}", url))?;
        if !status.is_success() {
            anyhow::bail!("the KynoCDN Console refused the request: {status}");
        }
        if bytes.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| anyhow::anyhow!("the answer from {} is not JSON: {e}", url))
    }

    /// A `GET` to the KynoCDN Console.
    async fn get(&self, path: &str) -> anyhow::Result<serde_json::Value> {
        let (url, headers) = self.request("GET", path, b"").await?;
        let mut builder = self.http.get(url.clone());
        for (name, value) in headers.iter() {
            builder = builder.header(name, value);
        }
        let response = builder
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("the request to {} failed: {e}", url))?;
        let status = response.status();
        let bytes = response
            .bytes()
            .await
            .map_err(|e| anyhow::anyhow!("the answer from {} could not be read: {e}", url))?;
        if status == reqwest::StatusCode::NOT_FOUND {
            return Ok(serde_json::Value::Null);
        }
        if !status.is_success() {
            anyhow::bail!("the KynoCDN Console refused the request: {status}");
        }
        if bytes.is_empty() {
            return Ok(serde_json::Value::Null);
        }
        serde_json::from_slice(&bytes)
            .map_err(|e| anyhow::anyhow!("the answer from {} is not JSON: {e}", url))
    }
}

#[cfg(test)]
mod tests;

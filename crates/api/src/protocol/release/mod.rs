//! The **managed release** contract (issue #441).
//!
//! The KynoCDN Console takes a node over and publishes a version onto
//! it. This module is the contract of that exchange: the frames, the
//! state machine, the digests, the limits and the error codes. It
//! carries **no router and no storage** — the node's endpoints land in
//! issue #442 and the storage in issue #444 — so what is here is the
//! part the two sides have to agree on.
//!
//! ## The pieces
//!
//! * the **capability** — `managed_release`, contract version
//!   `managed_release/1`. Both sides declare it before anything is
//!   enabled; a side that does not declare it is a side the other one
//!   refuses to publish to.
//! * the **frames** — bind, begin, chunk, authorize, cancel.
//! * the **status** — the only authoritative answer about what the
//!   node holds. A lost result never triggers a second write: the
//!   console asks the status and reads the facts.
//! * the **state machine** — written as *state in, state out*.
//!
//! ## Why the state is a value
//!
//! The binding epoch, the chunks that have arrived and the release
//! authorization have to survive a restart of the process: a node that
//! restarts in the middle of a release has to carry on, and a lost
//! result must not turn into a second release. So no function here
//! hides mutable state — every one of them takes the state and returns
//! the state, and the state is serializable, so a restart is a
//! round-trip through JSON and nothing else.
//!
//! ## The managed scope
//!
//! Eleven kinds of business resource are managed (see
//! [MANAGED_FIELDS]): sites, domains, DNS providers, tunnels, IP
//! rules, the per-site rate limit, the per-site bot list, the
//! per-site provider override, the per-site manual ranges, the system
//! configuration and the reputation configuration. The certificates
//! are protected on their own (issue #445), the peer blocks are a
//! memory lease and not a versioned business, the provider registry
//! is read-only, and the channel credentials, the process
//! configuration, the sessions, the logs and the statistics are not
//! the console's to write at all.
//!
//! The **model** — the takeover, the phases, the failures and the
//! recovery — is in the managed-release design document
//! (docs/design/managed-release.md); the **wire protocol** is in the
//! API reference (docs/apis/dash.md).
//!
//! ## What is not here
//!
//! The **apply** and **verify** timeouts are clamped here and
//! enforced by the applier (issue #442) — the switch and the
//! verification are the applier's work. The **storage** of the state
//! is issue #444. Nothing here opens a port, reads a clock or talks
//! to the console.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::protocol::canonical::sha256_hex;
use crate::protocol::error::ApiError;

// ── The capability and the contract ─────────────────────────────────────

/// The name of the capability both sides have to declare.
pub const CAPABILITY: &str = "managed_release";

/// The version of the contract.
///
/// The version is part of the capability's name: a peer that declares
/// another version speaks another contract, and the node refuses it
/// rather than guessing.
pub const CONTRACT: &str = "managed_release/1";

/// The response header the KynoCDN Console declares its capabilities
/// in.
///
/// The value is a comma-separated list of `name/version` entries. The
/// header is **not** covered by the Ed25519 signature — the signature
/// covers the canonical string of the connect request, and the header
/// rides on the response's headers — so it carries the same trust as
/// the command frames: the trust of the channel. A production
/// deployment has to use HTTPS; stripping the header only closes the
/// release management, it opens nothing.
pub const HEADER_CAPABILITIES: &str = "x-pangolin-dashboard-capabilities";

// ── The limits the node advertises ──────────────────────────────────────

/// The largest frame the node accepts, in bytes.
///
/// The same bound the node's own reports carry (1 MiB): one frame in,
/// one result out, both at most 1 MiB.
pub const DEFAULT_MAX_FRAME_BYTES: u64 = 1024 * 1024;

/// The largest chunk of a release payload, in raw bytes.
///
/// 512 KiB of payload is 699 051 bytes of base64, so the whole result
/// of a chunk is about 683 KiB — roughly two thirds of the frame
/// limit, with room for long ids, the response headers and the
/// envelope. The theoretical maximum would be about 767 KiB, which
/// would sit on the limit with nothing to spare.
pub const DEFAULT_MAX_CHUNK_BYTES: u64 = 512 * 1024;

/// The largest release payload the node accepts, in bytes.
///
/// A budget of the node, not a constant of the protocol: the eleven
/// managed kinds are small JSON, and ten thousand sites come to
/// roughly 20 MB.
pub const DEFAULT_MAX_RELEASE_BYTES: u64 = 64 * 1024 * 1024;

/// The largest number of chunks a release may have.
///
/// The bound keeps the `missing_chunks` array of the status answer
/// small — the array is a list of indices, and without the bound the
/// status answer itself could grow past 1 MiB.
pub const DEFAULT_MAX_CHUNK_COUNT: u32 = 4096;

/// The largest status answer, in bytes.
///
/// The status is a fixed-size object with a bounded array; the bound
/// is what the answer has to stay under.
pub const MAX_STATUS_BYTES: usize = 1024 * 1024;

/// The longest id the node accepts, in bytes.
///
/// The ids of a release — the release id, the target version and the
/// baseline — are echoed in the status answer, and the answer has to
/// stay under [MAX_STATUS_BYTES]. The bound keeps a handful of ids
/// from eating it.
pub const MAX_ID_LEN: usize = 256;

// ── The timeouts ────────────────────────────────────────────────────────

/// The shortest staging window the node accepts, in seconds.
pub const MIN_CHUNK_IDLE_SECS: u32 = 30;

/// The longest staging window the node accepts, in seconds.
pub const MAX_CHUNK_IDLE_SECS: u32 = 3600;

/// The shortest step timeout the node accepts, in seconds.
pub const MIN_STEP_SECS: u32 = 1;

/// The longest step timeout the node accepts, in seconds.
pub const MAX_STEP_SECS: u32 = 3600;

/// The longest lifetime of a release authorization, in seconds.
///
/// Measured from the moment the node received it: an authorization
/// that asks for more is silently shortened.
pub const MAX_AUTHORIZATION_TTL_SECS: i64 = 3600;

/// The staging window the node uses when the console proposes none.
pub const DEFAULT_CHUNK_IDLE_SECS: u32 = 300;

/// The apply timeout the node uses when the console proposes none.
pub const DEFAULT_APPLY_SECS: u32 = 30;

/// The verify timeout the node uses when the console proposes none.
pub const DEFAULT_VERIFY_SECS: u32 = 60;

// ── The error codes ─────────────────────────────────────────────────────

/// The error codes of the managed-release contract.
///
/// The module owns them: the API's own codes
/// (crate::protocol::error::codes) are the envelope's, and this
/// contract adds its own set beside them. The **envelope** does not
/// change — it is still `{ "error": { "code", "message", "field" } }`.
pub mod codes {
    /// The node is not bound to the KynoCDN Console.
    pub const NOT_BOUND: &str = "not_bound";
    /// The frame's epoch is not the node's current epoch.
    pub const BINDING_EPOCH_MISMATCH: &str = "binding_epoch_mismatch";
    /// A release is already going on.
    pub const RELEASE_IN_PROGRESS: &str = "release_in_progress";
    /// The release was cancelled.
    pub const RELEASE_CANCELLED: &str = "release_cancelled";
    /// The release is in force.
    pub const RELEASE_APPLIED: &str = "release_applied";
    /// The candidate did not pass the checks.
    pub const RELEASE_REJECTED: &str = "release_rejected";
    /// The switch or the verification failed.
    pub const RELEASE_FAILED: &str = "release_failed";
    /// The release is not known to the node.
    pub const RELEASE_UNKNOWN: &str = "release_unknown";
    /// The release cannot be cancelled any more.
    pub const RELEASE_NOT_CANCELLABLE: &str = "release_not_cancellable";
    /// The release id is already used by another release.
    pub const RELEASE_ID_CONFLICT: &str = "release_id_conflict";
    /// The snapshot the console asked for is not the current one.
    pub const SNAPSHOT_STALE: &str = "snapshot_stale";
    /// The authorization is not valid any more.
    pub const AUTHORIZATION_EXPIRED: &str = "authorization_expired";
    /// The authorization does not bind this manifest or this version.
    pub const AUTHORIZATION_MISMATCH: &str = "authorization_mismatch";
    /// The step the frame belongs to ran out of time.
    pub const STEP_TIMEOUT: &str = "step_timeout";
    /// The frame speaks another contract.
    pub const CONTRACT_UNSUPPORTED: &str = "contract_unsupported";
    /// The chunk's bytes do not match the digest the chunk declares.
    pub const CHUNK_DIGEST_MISMATCH: &str = "chunk_digest_mismatch";
    /// The assembled payload does not match the declared digest.
    pub const PAYLOAD_DIGEST_MISMATCH: &str = "payload_digest_mismatch";
    /// A resource does not match the digest the manifest declares.
    pub const MANIFEST_DIGEST_MISMATCH: &str = "manifest_digest_mismatch";
    /// The chunk at this index is a different one.
    pub const CHUNK_CONFLICT: &str = "chunk_conflict";
    /// The chunk's index is outside the release.
    pub const CHUNK_INDEX_OUT_OF_RANGE: &str = "chunk_index_out_of_range";
    /// The declared chunk count or payload size does not fit.
    pub const CHUNK_COUNT_MISMATCH: &str = "chunk_count_mismatch";
    /// The chunk is larger than the node accepts.
    pub const CHUNK_TOO_LARGE: &str = "chunk_too_large";
    /// The release is larger than the node accepts.
    pub const RELEASE_TOO_LARGE: &str = "release_too_large";
    /// A full release leaves a managed field out.
    pub const MANIFEST_INCOMPLETE: &str = "manifest_incomplete";
    /// The release names a kind of resource the node does not manage.
    pub const UNKNOWN_RESOURCE_KIND: &str = "unknown_resource_kind";
    /// The release points at a resource that is not there.
    pub const MISSING_REFERENCE: &str = "missing_reference";
    /// The release carries a field that is not allowed there.
    pub const CANDIDATE_INVALID: &str = "candidate_invalid";
    /// The peer does not declare the managed-release capability.
    pub const PEER_CAPABILITY_MISSING: &str = "peer_capability_missing";
    /// The node is bound, so the ordinary resource writes are refused.
    pub const TAKEOVER_BOUND: &str = "takeover_bound";
    /// The base version is not the version in force.
    pub const BASE_MISMATCH: &str = "base_mismatch";
    /// A delta was asked for without a baseline to build on.
    pub const DELTA_WITHOUT_BASELINE: &str = "delta_without_baseline";
}

// ── The managed scope ───────────────────────────────────────────────────

/// The managed kinds of resource, and the fields the console manages
/// for each of them.
///
/// The fields are the **top-level** fields of the resource body — the
/// fields of the console-facing write DTO, without the key and
/// without the credentials. A **full** release has to carry every one
/// of them: an omitted field is MANIFEST_INCOMPLETE. A **delta** may
/// leave them out — an omitted field inherits the baseline.
///
/// The credentials are not in this table: they travel in the
/// `secrets` map of the payload, and a full release may leave them
/// out — the node then keeps its own material.
pub const MANAGED_FIELDS: &[(&str, &[&str])] = &[
    (
        "site",
        &[
            "backend",
            "host_mode",
            "host_custom",
            "enabled",
            "rate_limit",
            "rate_limit_bots",
            "provider",
            "route_mode",
            "direct_protocol",
            "direct_host",
            "tun_name",
            "tunnel_protocol",
            "tunnel_host",
        ],
    ),
    (
        "domain",
        &[
            "site_name",
            "enabled",
            "auto_issue",
            "dns_provider",
            "challenge_kind",
        ],
    ),
    ("dns_provider", &["kind", "enabled"]),
    ("tun", &["enabled", "expires_at"]),
    ("ip_rule", &["scope", "kind", "cidr", "note"]),
    (
        "site_rate_limit",
        &[
            "enabled",
            "req_limit",
            "req_window_secs",
            "page_limit",
            "page_window_secs",
            "ip_capacity",
            "throttle_capacity",
            "throttle_secs",
            "custom_429_body",
            "custom_403_body",
        ],
    ),
    ("site_rate_limit_bot", &["bots"]),
    (
        "site_provider",
        &[
            "provider",
            "client_ip_header",
            "country_header",
            "region_header",
            "origin_guard",
            "origin_allow",
        ],
    ),
    ("site_origin_allow", &["cidrs"]),
    (
        "system_config",
        &[
            "provider",
            "pgl_headers_enabled",
            "client_ip_header",
            "client_country_header",
            "client_region_header",
            "origin_guard_enabled",
            "log_access_retention_days",
            "log_bot_retention_days",
            "log_referer_retention_days",
            "log_process_retention_days",
            "log_cleanup_interval_secs",
        ],
    ),
    ("badbots_config", &["enabled", "evidence_policy"]),
];

/// The credential fields of the managed kinds.
///
/// A credential is **never** part of a resource body: it travels in
/// the `secrets` map, so the console never reads one back and the
/// digest of a resource covers its configuration only. The DNS
/// provider's credentials are all listed, although only the one of the
/// provider's kind is used.
pub const CREDENTIAL_FIELDS: &[(&str, &[&str])] = &[
    (
        "dns_provider",
        &[
            "api_token",
            "access_key_id",
            "access_key_secret",
            "secret_id",
            "secret_key",
        ],
    ),
    ("tun", &["token"]),
    ("badbots_config", &["abuseipdb_api_key", "crowdsec_api_key"]),
];

/// The kinds whose key **is** the name of a site.
///
/// Their key names a site that has to exist — the site the rate
/// limit, the bot list, the provider override and the manual ranges
/// belong to.
pub const SITE_KEYED_KINDS: &[&str] = &[
    "site_rate_limit",
    "site_rate_limit_bot",
    "site_provider",
    "site_origin_allow",
];

/// The references a resource body carries: the field and the kind it
/// points at.
///
/// A field that is absent or `null` points at nothing. The scope of
/// an IP rule is the exception — the scope `global` points at no site.
pub const REFERENCES: &[(&str, &[(&str, &str)])] = &[
    ("site", &[("tun_name", "tun")]),
    (
        "domain",
        &[("site_name", "site"), ("dns_provider", "dns_provider")],
    ),
    ("ip_rule", &[("scope", "site")]),
];

/// The scope of an IP rule that applies to no site.
pub const GLOBAL_SCOPE: &str = "global";

/// The managed fields of a kind, if the node manages it.
pub fn managed_fields(kind: &str) -> Option<&'static [&'static str]> {
    MANAGED_FIELDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, fields)| *fields)
}

/// The credential fields of a kind.
pub fn credential_fields(kind: &str) -> &'static [&'static str] {
    CREDENTIAL_FIELDS
        .iter()
        .find(|(k, _)| *k == kind)
        .map(|(_, fields)| *fields)
        .unwrap_or(&[])
}

/// Whether the node manages this kind of resource.
pub fn is_managed_kind(kind: &str) -> bool {
    managed_fields(kind).is_some()
}

// ── The digests ─────────────────────────────────────────────────────────

/// The digest of some bytes: `sha256:` and the lower-case hex.
///
/// The two levels of digest are distinct on purpose: the **transport**
/// digest covers the bytes that arrived (integrity), the **manifest**
/// digest covers the canonical JSON of a resource (the same thing on
/// both sides, across the snapshot and the delta).
pub fn digest_of(bytes: &[u8]) -> String {
    format!("sha256:{}", sha256_hex(bytes))
}

/// The digest of the canonical JSON of a value.
pub fn digest_of_value(value: &Value) -> Result<String, CanonicalError> {
    Ok(digest_of(canonical_json(value)?.as_bytes()))
}

/// The digest of "no resource at all" — the digest a `delete` entry
/// carries.
pub fn digest_of_absent() -> String {
    digest_of(b"null")
}

/// Whether a digest has the shape the contract demands:
/// `sha256:` and 64 lower-case hex characters.
pub fn is_valid_digest(digest: &str) -> bool {
    let Some(hex) = digest.strip_prefix("sha256:") else {
        return false;
    };
    hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A value the canonical JSON cannot represent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CanonicalError {
    /// What went wrong.
    pub message: String,
}

impl std::fmt::Display for CanonicalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.message)
    }
}

/// The canonical JSON of a value.
///
/// The keys are sorted by code point, there is no whitespace, and the
/// result is UTF-8. A **number with a fraction** is refused: the
/// managed resources carry none, and a number whose spelling is
/// ambiguous would give two sides two different digests.
pub fn canonical_json(value: &Value) -> Result<String, CanonicalError> {
    let mut out = String::new();
    write_canonical(value, &mut out)?;
    Ok(out)
}

/// Write a value in canonical JSON.
fn write_canonical(value: &Value, out: &mut String) -> Result<(), CanonicalError> {
    match value {
        Value::Null => out.push_str("null"),
        Value::Bool(b) => out.push_str(if *b { "true" } else { "false" }),
        Value::Number(n) => {
            if n.is_f64() {
                return Err(CanonicalError {
                    message: "a number with a fraction has no canonical spelling".to_string(),
                });
            }
            out.push_str(&n.to_string());
        }
        Value::String(s) => {
            let encoded = serde_json::to_string(s).map_err(|e| CanonicalError {
                message: format!("a string could not be encoded: {e}"),
            })?;
            out.push_str(&encoded);
        }
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_canonical(item, out)?;
            }
            out.push(']');
        }
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            // The Ord of a String is the order of its bytes, and the
            // UTF-8 encoding orders the code points the same way.
            keys.sort();
            out.push('{');
            for (i, key) in keys.into_iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                let encoded = serde_json::to_string(key).map_err(|e| CanonicalError {
                    message: format!("a key could not be encoded: {e}"),
                })?;
                out.push_str(&encoded);
                out.push(':');
                write_canonical(&map[key], out)?;
            }
            out.push('}');
        }
    }
    Ok(())
}

// ── The peer ────────────────────────────────────────────────────────────

/// One capability a peer declared.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Capability {
    /// The name of the capability.
    pub name: String,
    /// The version of the capability.
    pub version: String,
}

/// The capabilities the peer declared.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Peer {
    /// The contract the peer declared, if it declared one the node
    /// can speak.
    pub contract: Option<String>,
}

impl Peer {
    /// Whether the peer declared the managed-release capability.
    pub fn supports_managed_release(&self) -> bool {
        self.contract.as_deref() == Some(CONTRACT)
    }
}

/// Parse the value of the capabilities header.
///
/// The value is a comma-separated list of `name/version` entries. An
/// entry that does not have that shape is skipped: a header the node
/// cannot read is a header that declares nothing.
pub fn parse_capabilities(header: &str) -> Vec<Capability> {
    let mut out = Vec::new();
    for entry in header.split(',') {
        let entry = entry.trim();
        if entry.is_empty() {
            continue;
        }
        let Some((name, version)) = entry.split_once('/') else {
            continue;
        };
        let name = name.trim();
        let version = version.trim();
        if name.is_empty() || version.is_empty() {
            continue;
        }
        out.push(Capability {
            name: name.to_string(),
            version: version.to_string(),
        });
    }
    out
}

/// The version of the contract.
///
/// The version is read out of CONTRACT itself: a contract that moves
/// to /2 must not keep matching a peer that declares /1.
pub fn contract_version() -> &'static str {
    match CONTRACT.split_once('/') {
        Some((_, version)) => version,
        None => CONTRACT,
    }
}

/// The peer as the node sees it, from the capabilities header.
///
/// A missing header, an unreadable header and a header that declares
/// another version of the capability all mean the same thing: the
/// peer does not have it.
pub fn peer_from_header(header: Option<&str>) -> Peer {
    let Some(header) = header else {
        return Peer::default();
    };
    let declared = parse_capabilities(header)
        .into_iter()
        .find(|c| c.name == CAPABILITY && c.version == contract_version());
    Peer {
        contract: declared.map(|_| CONTRACT.to_string()),
    }
}

// ── The frames ──────────────────────────────────────────────────────────

/// The request that binds the node to the KynoCDN Console.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BindRequest {
    /// The contract the frame speaks.
    pub contract: String,
    /// The epoch the console believes the node is at.
    ///
    /// The node owns the epoch: the console learns it from the status
    /// answer or from the answer to this frame. A console that binds
    /// with a stale epoch is refused instead of taking the node over
    /// behind the console's back.
    pub epoch: u64,
}

/// The request that cancels a release that has not taken effect.
///
/// The release id is in the path of the command; the frame itself
/// carries the epoch and the contract.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CancelRelease {
    /// The contract the frame speaks.
    pub contract: String,
    /// The binding epoch the frame was issued under.
    pub epoch: u64,
}

/// The begin frame — the start of a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeginRelease {
    /// The contract the frame speaks.
    pub contract: String,
    /// The binding epoch the frame was issued under.
    pub epoch: u64,
    /// The console's id for this release.
    pub release_id: String,
    /// The version the release publishes.
    ///
    /// An opaque string: the node compares it for equality and never
    /// orders it.
    pub target_version: String,
    /// The version the release builds on. Absent means a **full**
    /// release.
    #[serde(default)]
    pub base_version: Option<String>,
    /// The number of chunks the payload is split into.
    pub chunk_count: u32,
    /// The size of the assembled payload, in bytes.
    pub payload_bytes: u64,
    /// The digest of the assembled payload.
    pub payload_digest: String,
    /// The resources the release carries.
    pub manifest: Vec<ManifestEntry>,
    /// The timeouts the console proposes.
    #[serde(default)]
    pub timeouts: Timeouts,
}

/// One resource of a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestEntry {
    /// The kind of resource.
    pub kind: String,
    /// The key of the resource — the name of the site, the domain,
    /// the tunnel and so on.
    pub key: String,
    /// What the release does with the resource.
    pub op: Op,
    /// The digest of the resource body.
    ///
    /// The digest of the canonical JSON of the body — the
    /// configuration only, without the credentials. A `delete` entry
    /// carries the digest of "no resource at all".
    pub digest: String,
}

/// What a release does with a resource.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    /// The resource is written.
    Set,
    /// The resource is removed.
    Delete,
}

/// The timeouts the console proposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Timeouts {
    /// How long the staging window stays open, in seconds.
    #[serde(default = "default_chunk_idle_secs")]
    pub chunk_idle_secs: u32,
    /// How long the switch may take, in seconds.
    #[serde(default = "default_apply_secs")]
    pub apply_secs: u32,
    /// How long the verification may take, in seconds.
    #[serde(default = "default_verify_secs")]
    pub verify_secs: u32,
}

/// The staging window the node uses when the console proposes none.
pub fn default_chunk_idle_secs() -> u32 {
    DEFAULT_CHUNK_IDLE_SECS
}

/// The apply timeout the node uses when the console proposes none.
pub fn default_apply_secs() -> u32 {
    DEFAULT_APPLY_SECS
}

/// The verify timeout the node uses when the console proposes none.
pub fn default_verify_secs() -> u32 {
    DEFAULT_VERIFY_SECS
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            chunk_idle_secs: DEFAULT_CHUNK_IDLE_SECS,
            apply_secs: DEFAULT_APPLY_SECS,
            verify_secs: DEFAULT_VERIFY_SECS,
        }
    }
}

impl Timeouts {
    /// The timeouts the node actually uses.
    ///
    /// The console proposes; the node **clamps silently** — the same
    /// rule the peer-block lease follows. A console that proposes
    /// more than the node allows gets the node's bound, not an error.
    pub fn clamped(&self) -> Timeouts {
        Timeouts {
            chunk_idle_secs: self
                .chunk_idle_secs
                .clamp(MIN_CHUNK_IDLE_SECS, MAX_CHUNK_IDLE_SECS),
            apply_secs: self.apply_secs.clamp(MIN_STEP_SECS, MAX_STEP_SECS),
            verify_secs: self.verify_secs.clamp(MIN_STEP_SECS, MAX_STEP_SECS),
        }
    }
}

/// A chunk of a release payload.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseChunk {
    /// The contract the frame speaks.
    pub contract: String,
    /// The binding epoch the frame was issued under.
    pub epoch: u64,
    /// The release the chunk belongs to.
    pub release_id: String,
    /// The index of the chunk.
    pub index: u32,
    /// The number of chunks the payload is split into.
    pub chunk_count: u32,
    /// The digest of the chunk's bytes.
    pub digest: String,
    /// The chunk's bytes, base64-encoded.
    pub payload: String,
}

/// The authorization of a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseAuthorization {
    /// The contract the frame speaks.
    pub contract: String,
    /// The binding epoch the frame was issued under.
    pub epoch: u64,
    /// The release the authorization is for.
    pub release_id: String,
    /// The version the authorization publishes.
    pub target_version: String,
    /// The digest of the manifest the authorization binds.
    pub manifest_digest: String,
    /// When the authorization was issued, in Unix seconds.
    pub issued_at: i64,
    /// When the authorization runs out, in Unix seconds.
    pub expires_at: i64,
}

/// The document a release's chunks carry.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ReleasePayload {
    /// The contract the payload speaks.
    pub contract: String,
    /// The resources the release carries.
    pub entries: Vec<PayloadEntry>,
}

/// One resource of a release payload.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PayloadEntry {
    /// The kind of resource.
    pub kind: String,
    /// The key of the resource.
    pub key: String,
    /// What the release does with the resource.
    pub op: Op,
    /// The resource body — the configuration, without the
    /// credentials.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resource: Option<Value>,
    /// The credential directives.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub secrets: BTreeMap<String, SecretDirective>,
}

/// What a release does with a credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretDirective {
    /// Keep the node's own material.
    Keep,
    /// Clear the credential.
    Clear,
    /// Replace the credential with this value.
    Replace(String),
}

impl SecretDirective {
    /// The directive a field the payload does not mention has:
    /// **keep**.
    pub fn default_for_absent() -> SecretDirective {
        SecretDirective::Keep
    }
}

impl Serialize for SecretDirective {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        match self {
            SecretDirective::Keep => serializer.serialize_str("keep"),
            SecretDirective::Clear => serializer.serialize_none(),
            // A value is written as an object: the bare string "keep"
            // is the directive to keep, so a value that reads "keep"
            // needs a spelling of its own.
            SecretDirective::Replace(value) => {
                let mut object = serde_json::Map::new();
                object.insert("replace".to_string(), Value::String(value.clone()));
                Value::Object(object).serialize(serializer)
            }
        }
    }
}

impl<'de> Deserialize<'de> for SecretDirective {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        // The value is read as a serde_json::Value and not as an
        // Option: serde's Option turns an explicit null into None,
        // and "clear the credential" must not look like "the field is
        // absent".
        let value = Value::deserialize(deserializer)?;
        Ok(match value {
            Value::Null => SecretDirective::Clear,
            Value::String(s) if s == "keep" => SecretDirective::Keep,
            Value::String(s) => SecretDirective::Replace(s),
            // The unambiguous spelling of a value — the one that may
            // carry the string "keep" itself.
            Value::Object(mut object) if object.len() == 1 => {
                let Some(replacement) = object.remove("replace") else {
                    return Err(serde::de::Error::custom(
                        "a secret directive is \"keep\", null, a value or {\"replace\": ..}",
                    ));
                };
                let Some(replacement) = replacement.as_str() else {
                    return Err(serde::de::Error::custom(
                        "the \"replace\" of a secret directive is a string",
                    ));
                };
                SecretDirective::Replace(replacement.to_string())
            }
            other => {
                return Err(serde::de::Error::custom(format!(
                    "a secret directive is \"keep\", null, a value or {{\"replace\": ..}}, got {other}"
                )));
            }
        })
    }
}

// ── The state ───────────────────────────────────────────────────────────

/// The state of the managed-release contract on one node.
///
/// The whole state is serializable: a restart of the process is a
/// round-trip through JSON and nothing else.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct ReleaseState {
    /// The binding: the epoch and whether the node is bound.
    #[serde(default)]
    pub binding: Binding,
    /// The candidate release.
    #[serde(default)]
    pub candidate: Option<Candidate>,
    /// The version in force.
    #[serde(default)]
    pub current_version: Option<String>,
    /// The last version that applied and verified.
    #[serde(default)]
    pub last_known_good_version: Option<String>,
}

/// The binding of the node to the KynoCDN Console.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct Binding {
    /// The epoch.
    ///
    /// The node owns it and keeps it: every bind and every unbind
    /// advances it by one. Only a frame that carries the current
    /// epoch is accepted.
    #[serde(default)]
    pub epoch: u64,
    /// Whether the node is bound.
    #[serde(default)]
    pub state: BindingState,
}

/// Whether the node is bound to the KynoCDN Console.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum BindingState {
    /// The node is not bound.
    #[default]
    Unbound,
    /// The node is bound.
    Bound,
}

/// A chunk the node kept.
///
/// The bytes are kept as they arrived, and the digest is stored with
/// them — so a chunk that comes back is compared without decoding it
/// again.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredChunk {
    /// The digest of the chunk's bytes.
    pub digest: String,
    /// The chunk's bytes, base64-encoded.
    ///
    /// The bytes are shared and not copied: the state of a release is
    /// cloned on every frame, and a release of a hundred chunks would
    /// copy its whole payload over and over again.
    pub payload: Arc<str>,
}

/// The candidate release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Candidate {
    /// The console's id for this release.
    pub release_id: String,
    /// The version the release publishes.
    pub target_version: String,
    /// The version the release builds on — None for a full release.
    #[serde(default)]
    pub base_version: Option<String>,
    /// Where the release stands.
    pub phase: Phase,
    /// The number of chunks the payload is split into.
    pub chunk_count: u32,
    /// The size of the assembled payload, in bytes.
    pub payload_bytes: u64,
    /// The digest of the assembled payload.
    pub payload_digest: String,
    /// The resources the release carries.
    pub manifest: Vec<ManifestEntry>,
    /// The digest of the manifest.
    pub manifest_digest: String,
    /// The timeouts the node uses.
    #[serde(default)]
    pub timeouts: Timeouts,
    /// The chunks that arrived, by index.
    #[serde(default)]
    pub chunks: BTreeMap<u32, StoredChunk>,
    /// The authorization, if the console sent one.
    #[serde(default)]
    pub authorization: Option<ReleaseAuthorization>,
    /// The failure the candidate ran into.
    #[serde(default)]
    pub error: Option<StatusError>,
    /// When the candidate started, in Unix seconds.
    #[serde(default)]
    pub started_at: i64,
    /// When the last chunk arrived, in Unix seconds.
    #[serde(default)]
    pub last_chunk_at: i64,
}

/// Where a release stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The chunks are arriving.
    Staging,
    /// Every chunk arrived and the payload checks out.
    Staged,
    /// The release is being switched in.
    Applying,
    /// The switch is done and the result is being verified.
    Verifying,
    /// The release is in force.
    Applied,
    /// The candidate was refused — the old version is untouched.
    Rejected,
    /// The switch or the verification failed — the old version is
    /// back.
    Failed,
    /// The release was cancelled before it took effect.
    Cancelled,
    /// The staging window ran out.
    Expired,
}

impl Phase {
    /// Whether the candidate is still taking frames.
    pub fn is_active(self) -> bool {
        matches!(
            self,
            Phase::Staging | Phase::Staged | Phase::Applying | Phase::Verifying
        )
    }
}

/// The failure the node reports about its candidate.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusError {
    /// The stable code.
    pub code: String,
    /// The message for the operator's log.
    pub message: String,
    /// The offending field, when the failure names one.
    #[serde(default)]
    pub field: Option<String>,
}

/// The key of a managed resource.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ResourceKey {
    /// The kind of resource.
    pub kind: String,
    /// The key of the resource.
    pub key: String,
}

impl ResourceKey {
    /// A key.
    pub fn new(kind: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            kind: kind.into(),
            key: key.into(),
        }
    }
}

/// The managed resources a node holds.
///
/// The inventory is what a **delta** may point at: the resources the
/// release does not carry stay where they are.
pub type Inventory = BTreeSet<ResourceKey>;

impl Candidate {
    /// Whether every chunk of the release arrived.
    pub fn chunks_complete(&self) -> bool {
        self.chunks.len() as u32 == self.chunk_count
    }

    /// The indices of the chunks that have not arrived.
    ///
    /// The array is bounded by the number of chunks, and the number of
    /// chunks is bounded by the limit the node advertises — so the
    /// status answer stays small.
    pub fn missing_chunks(&self) -> Vec<u32> {
        (0..self.chunk_count)
            .filter(|index| !self.chunks.contains_key(index))
            .collect()
    }

    /// The authorization, if it is still valid at `now`.
    ///
    /// The epoch is part of the answer: an authorization of an older
    /// takeover authorizes nothing in this one.
    pub fn valid_authorization(&self, now: i64, epoch: u64) -> Option<&ReleaseAuthorization> {
        let auth = self.authorization.as_ref()?;
        if auth.expires_at <= now || auth.epoch != epoch {
            return None;
        }
        Some(auth)
    }
}

// ── The status ──────────────────────────────────────────────────────────

/// The limits the node advertises.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Limits {
    /// The largest frame the node accepts, in bytes.
    pub max_frame_bytes: u64,
    /// The largest chunk of a payload, in raw bytes.
    pub max_chunk_bytes: u64,
    /// The largest payload the node accepts, in bytes.
    pub max_release_bytes: u64,
    /// The largest number of chunks a release may have.
    pub max_chunk_count: u32,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            max_chunk_bytes: DEFAULT_MAX_CHUNK_BYTES,
            max_release_bytes: DEFAULT_MAX_RELEASE_BYTES,
            max_chunk_count: DEFAULT_MAX_CHUNK_COUNT,
        }
    }
}

/// What the peer declared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerStatus {
    /// The contract the peer declared — null when it declared none.
    pub contract: Option<String>,
}

/// The candidate as the status answer shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CandidateStatus {
    /// The console's id for the release.
    pub release_id: String,
    /// The version the release publishes.
    pub target_version: String,
    /// The version the release builds on — null for a full release.
    pub base_version: Option<String>,
    /// Where the release stands.
    pub phase: Phase,
    /// The number of chunks the payload is split into.
    pub chunk_count: u32,
    /// The number of chunks that arrived.
    pub chunks_received: u32,
    /// The indices of the chunks that have not arrived.
    pub missing_chunks: Vec<u32>,
    /// Whether the release carries a valid authorization.
    pub authorized: bool,
}

/// The status answer — the only authoritative answer about the node.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseStatus {
    /// The contract the node speaks.
    pub contract: String,
    /// The binding.
    pub binding: Binding,
    /// What the peer declared.
    pub peer: PeerStatus,
    /// The limits the node advertises.
    pub limits: Limits,
    /// The version in force — null before the first release.
    pub current_version: Option<String>,
    /// The last version that applied and verified.
    pub last_known_good_version: Option<String>,
    /// The candidate.
    pub candidate: Option<CandidateStatus>,
    /// The failure the node ran into.
    pub error: Option<StatusError>,
}

impl ReleaseStatus {
    /// The size of the answer, in bytes.
    pub fn size_in_bytes(&self) -> usize {
        serde_json::to_vec(self)
            .map(|v| v.len())
            .unwrap_or(usize::MAX)
    }
}

// ── The outcome ─────────────────────────────────────────────────────────

/// What a frame did: the state it left behind and the answer it gives.
///
/// A frame that **rejects** a candidate changes the state *and*
/// fails: the candidate's phase becomes `rejected` and the frame
/// answers with the error. The two facts belong together — a caller
/// that kept only the error would lose the rejection, and a caller
/// that kept only the state would lose the reason.
#[derive(Debug, Clone)]
pub struct Outcome {
    /// The state after the frame.
    pub state: ReleaseState,
    /// The error the frame answers with — None when it succeeded.
    pub error: Option<ApiError>,
}

impl Outcome {
    /// A frame that changed nothing and failed.
    pub fn refused(state: &ReleaseState, error: ApiError) -> Self {
        Self {
            state: state.clone(),
            error: Some(error),
        }
    }

    /// A frame that succeeded.
    pub fn accepted(state: ReleaseState) -> Self {
        Self { state, error: None }
    }

    /// A frame that rejected the candidate.
    pub fn rejected(state: ReleaseState, error: ApiError) -> Self {
        Self {
            state,
            error: Some(error),
        }
    }

    /// A frame that failed and moved the candidate on — the staging
    /// window ran out, for instance.
    pub fn expired(state: ReleaseState, error: ApiError) -> Self {
        Self {
            state,
            error: Some(error),
        }
    }

    /// The state to keep and the answer to send.
    pub fn into_parts(self) -> (ReleaseState, Option<ApiError>) {
        (self.state, self.error)
    }
}

// ── The state machine ───────────────────────────────────────────────────

/// The status answer of a node.
///
/// The answer is small by construction: a fixed-size object and a
/// bounded array. It has to be answerable in **every** phase — while
/// a release is being switched in as well — because it is the only
/// authoritative answer about the node.
pub fn status(state: &ReleaseState, peer: &Peer, limits: &Limits, now: i64) -> ReleaseStatus {
    let candidate = state.candidate.as_ref().map(|c| CandidateStatus {
        release_id: c.release_id.clone(),
        target_version: c.target_version.clone(),
        base_version: c.base_version.clone(),
        phase: effective_phase(c, now),
        chunk_count: c.chunk_count,
        chunks_received: c.chunks.len() as u32,
        missing_chunks: c.missing_chunks(),
        authorized: c.valid_authorization(now, state.binding.epoch).is_some(),
    });
    ReleaseStatus {
        contract: CONTRACT.to_string(),
        binding: state.binding.clone(),
        peer: PeerStatus {
            contract: peer.contract.clone(),
        },
        limits: *limits,
        current_version: state.current_version.clone(),
        last_known_good_version: state.last_known_good_version.clone(),
        candidate,
        error: state.candidate.as_ref().and_then(|c| c.error.clone()),
    }
}

/// Bind the node to the KynoCDN Console.
///
/// The node allocates the new epoch — the console learns it from the
/// answer. A console that binds with an epoch the node does not
/// hold is refused: the takeover needs the console and the node to
/// agree on where they are.
pub fn bind(state: &ReleaseState, request: &BindRequest, peer: &Peer) -> Outcome {
    if let Err(error) = check_contract(&request.contract) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_peer(peer) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_epoch(state, request.epoch) {
        return Outcome::refused(state, error);
    }
    let mut next = state.clone();
    next.binding.epoch += 1;
    next.binding.state = BindingState::Bound;
    // A takeover voids the candidate of the takeover before it: the
    // authorization of that candidate belongs to the old epoch.
    next.candidate = None;
    Outcome::accepted(next)
}

/// The **local** unbind — the operator's action on the node (issue
/// #447).
///
/// The channel has no unbind endpoint: the unbind happens on the
/// node. What it does to the state is the contract's business: the
/// epoch moves on, the node is unbound, the candidate is void, and
/// the last working configuration stays where it is.
pub fn unbind(state: &ReleaseState) -> ReleaseState {
    let mut next = state.clone();
    next.binding.epoch += 1;
    next.binding.state = BindingState::Unbound;
    next.candidate = None;
    next
}

/// Start a release.
pub fn begin(
    state: &ReleaseState,
    request: &BeginRelease,
    peer: &Peer,
    limits: &Limits,
    now: i64,
) -> Outcome {
    if let Err(error) = check_contract(&request.contract) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_peer(peer) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_epoch(state, request.epoch) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_bound(state) {
        return Outcome::refused(state, error);
    }

    // The ids of the release are echoed in the status answer: they
    // have to be short and printable.
    if !is_valid_id(&request.release_id) {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "the release id is empty, too long or carries a control character",
                Some("release_id"),
            ),
        );
    }
    if !is_valid_id(&request.target_version) {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "the target version is empty, too long or carries a control character",
                Some("target_version"),
            ),
        );
    }
    if let Some(base) = &request.base_version
        && !is_valid_id(base)
    {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "the base version is empty, too long or carries a control character",
                Some("base_version"),
            ),
        );
    }

    let manifest_digest = match manifest_digest(&request.manifest) {
        Ok(digest) => digest,
        Err(error) => return Outcome::refused(state, error),
    };

    // The same release id: the same release, or a conflict.
    if let Some(candidate) = &state.candidate {
        if candidate.release_id == request.release_id {
            if candidate.manifest_digest == manifest_digest
                && candidate.target_version == request.target_version
                && candidate.base_version == request.base_version
                && candidate.chunk_count == request.chunk_count
                && candidate.payload_bytes == request.payload_bytes
                && candidate.payload_digest == request.payload_digest
                && candidate.timeouts == request.timeouts.clamped()
            {
                // The same frame again: the facts, never a second
                // release.
                return Outcome::accepted(state.clone());
            }
            return Outcome::refused(
                state,
                ApiError::conflict(
                    codes::RELEASE_ID_CONFLICT,
                    "the release id is already used by another release",
                ),
            );
        }
        // A candidate whose staging window ran out is dead: it does
        // not refuse the release that comes after it.
        let stale = matches!(candidate.phase, Phase::Staging | Phase::Staged)
            && staging_window_over(candidate, now);
        if candidate.phase.is_active() && !stale {
            return Outcome::refused(
                state,
                ApiError::conflict(codes::RELEASE_IN_PROGRESS, "a release is already going on"),
            );
        }
    }

    // The baseline of a delta.
    if let Some(base) = &request.base_version {
        match &state.current_version {
            None => {
                return Outcome::refused(
                    state,
                    ApiError::conflict(
                        codes::DELTA_WITHOUT_BASELINE,
                        "the node runs no version, so a delta has no baseline",
                    ),
                );
            }
            Some(current) if current != base => {
                return Outcome::refused(
                    state,
                    ApiError::conflict(
                        codes::BASE_MISMATCH,
                        format!("the release builds on {base}, the node runs {current}"),
                    ),
                );
            }
            Some(_) => {}
        }
    }

    // The limits the node advertises.
    if request.payload_bytes > limits.max_release_bytes {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::RELEASE_TOO_LARGE,
                format!(
                    "the release declares {} bytes, the node accepts {}",
                    request.payload_bytes, limits.max_release_bytes
                ),
                Some("payload_bytes"),
            ),
        );
    }
    if request.chunk_count > limits.max_chunk_count {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::RELEASE_TOO_LARGE,
                format!(
                    "the release declares {} chunks, the node accepts {}",
                    request.chunk_count, limits.max_chunk_count
                ),
                Some("chunk_count"),
            ),
        );
    }
    // A release of no chunks never reaches the staged phase: it would
    // sit in the staging window and refuse every other release.
    if request.chunk_count == 0 {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "a release carries at least one chunk",
                Some("chunk_count"),
            ),
        );
    }
    // The chunks cannot hold more than the node accepts each.
    if request.payload_bytes > request.chunk_count as u64 * limits.max_chunk_bytes {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CHUNK_COUNT_MISMATCH,
                format!(
                    "the release declares {} bytes in {} chunks, a chunk holds at most {} bytes",
                    request.payload_bytes, request.chunk_count, limits.max_chunk_bytes
                ),
                Some("payload_bytes"),
            ),
        );
    }

    // The manifest.
    let mut seen: BTreeSet<(&str, &str)> = BTreeSet::new();
    for (index, entry) in request.manifest.iter().enumerate() {
        if !is_managed_kind(&entry.kind) {
            return Outcome::refused(
                state,
                ApiError::unprocessable(
                    codes::UNKNOWN_RESOURCE_KIND,
                    format!(
                        "the node does not manage the resource kind '{}'",
                        entry.kind
                    ),
                    Some(&format!("manifest[{index}].kind")),
                ),
            );
        }
        if entry.key.trim().is_empty() {
            return Outcome::refused(
                state,
                ApiError::unprocessable(
                    codes::CANDIDATE_INVALID,
                    "the resource carries no key",
                    Some(&format!("manifest[{index}].key")),
                ),
            );
        }
        if !seen.insert((entry.kind.as_str(), entry.key.as_str())) {
            return Outcome::refused(
                state,
                ApiError::unprocessable(
                    codes::CANDIDATE_INVALID,
                    "the manifest names the resource twice",
                    Some(&format!("manifest[{index}]")),
                ),
            );
        }
        if !is_valid_digest(&entry.digest) {
            return Outcome::refused(
                state,
                ApiError::unprocessable(
                    codes::CANDIDATE_INVALID,
                    "the resource digest is not a sha256 digest",
                    Some(&format!("manifest[{index}].digest")),
                ),
            );
        }
        // A full release writes; it never removes — a resource the
        // full release does not name is removed by the switch.
        if request.base_version.is_none() && entry.op != Op::Set {
            return Outcome::refused(
                state,
                ApiError::unprocessable(
                    codes::CANDIDATE_INVALID,
                    "a full release only writes resources",
                    Some(&format!("manifest[{index}].op")),
                ),
            );
        }
    }

    let mut next = state.clone();
    next.candidate = Some(Candidate {
        release_id: request.release_id.clone(),
        target_version: request.target_version.clone(),
        base_version: request.base_version.clone(),
        phase: Phase::Staging,
        chunk_count: request.chunk_count,
        payload_bytes: request.payload_bytes,
        payload_digest: request.payload_digest.clone(),
        manifest: request.manifest.clone(),
        manifest_digest,
        timeouts: request.timeouts.clamped(),
        chunks: BTreeMap::new(),
        authorization: None,
        error: None,
        started_at: now,
        last_chunk_at: now,
    });
    Outcome::accepted(next)
}

/// Take one chunk of a release.
///
/// The chunks are assembled as a **set**: they may arrive in any
/// order, and the same chunk may arrive twice. A chunk that is not
/// the one the release expects is refused, and the candidate stays
/// where it is — a half chunk never takes effect.
pub fn accept_chunk(
    state: &ReleaseState,
    chunk: &ReleaseChunk,
    peer: &Peer,
    limits: &Limits,
    inventory: &Inventory,
    now: i64,
) -> Outcome {
    if let Err(error) = check_contract(&chunk.contract) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_peer(peer) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_epoch(state, chunk.epoch) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_bound(state) {
        return Outcome::refused(state, error);
    }

    let Some(candidate) = &state.candidate else {
        return Outcome::refused(
            state,
            ApiError::not_found(codes::RELEASE_UNKNOWN, "no release is going on"),
        );
    };
    if candidate.release_id != chunk.release_id {
        return Outcome::refused(
            state,
            ApiError::not_found(codes::RELEASE_UNKNOWN, "no such release"),
        );
    }
    match candidate.phase {
        Phase::Cancelled => {
            return Outcome::refused(
                state,
                ApiError::conflict(codes::RELEASE_CANCELLED, "the release was cancelled"),
            );
        }
        Phase::Expired => {
            return Outcome::refused(
                state,
                ApiError::conflict(
                    codes::STEP_TIMEOUT,
                    "the staging window of the release ran out",
                ),
            );
        }
        Phase::Applied => {
            return Outcome::refused(
                state,
                ApiError::conflict(codes::RELEASE_APPLIED, "the release is in force"),
            );
        }
        Phase::Rejected => {
            return Outcome::refused(
                state,
                ApiError::conflict(
                    codes::RELEASE_REJECTED,
                    "the release did not pass the checks",
                ),
            );
        }
        Phase::Failed => {
            return Outcome::refused(
                state,
                ApiError::conflict(codes::RELEASE_FAILED, "the release failed to go through"),
            );
        }
        Phase::Staging | Phase::Staged => {}
        Phase::Applying | Phase::Verifying => {
            return Outcome::refused(
                state,
                ApiError::conflict(
                    codes::RELEASE_IN_PROGRESS,
                    "the release no longer takes chunks",
                ),
            );
        }
    }

    // The staging window is the deadline of the candidate: a chunk
    // that arrives after it does not revive the release.
    if staging_window_over(candidate, now) {
        let mut next = state.clone();
        expire(&mut next);
        return Outcome::expired(
            next,
            ApiError::conflict(
                codes::STEP_TIMEOUT,
                "the staging window of the release ran out",
            ),
        );
    }

    if chunk.chunk_count != candidate.chunk_count {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CHUNK_COUNT_MISMATCH,
                format!(
                    "the chunk declares {} chunks, the release has {}",
                    chunk.chunk_count, candidate.chunk_count
                ),
                Some("chunk_count"),
            ),
        );
    }
    if chunk.index >= candidate.chunk_count {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CHUNK_INDEX_OUT_OF_RANGE,
                format!(
                    "the chunk's index {} is outside the release's {} chunks",
                    chunk.index, candidate.chunk_count
                ),
                Some("index"),
            ),
        );
    }

    let Ok(bytes) = BASE64.decode(chunk.payload.as_bytes()) else {
        return Outcome::refused(
            state,
            ApiError::malformed("the chunk's payload is not valid base64"),
        );
    };
    if bytes.len() as u64 > limits.max_chunk_bytes {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CHUNK_TOO_LARGE,
                format!(
                    "the chunk carries {} bytes, the node accepts {}",
                    bytes.len(),
                    limits.max_chunk_bytes
                ),
                Some("payload"),
            ),
        );
    }
    if digest_of(&bytes) != chunk.digest {
        return Outcome::refused(
            state,
            ApiError::unprocessable(
                codes::CHUNK_DIGEST_MISMATCH,
                "the chunk's bytes do not match the digest it declares",
                Some(&format!("chunks[{}]", chunk.index)),
            ),
        );
    }

    // The same chunk again is the same chunk; a different one at the
    // same index is a conflict.
    if let Some(stored) = candidate.chunks.get(&chunk.index) {
        if stored.digest == chunk.digest {
            let mut next = state.clone();
            advance_in_place(&mut next, now);
            return Outcome::accepted(next);
        }
        return Outcome::refused(
            state,
            ApiError::conflict(
                codes::CHUNK_CONFLICT,
                format!("the chunk at index {} is a different one", chunk.index),
            )
            .with_field(format!("chunks[{}]", chunk.index)),
        );
    }

    let mut next = state.clone();
    if let Some(candidate) = next.candidate.as_mut() {
        candidate.chunks.insert(
            chunk.index,
            StoredChunk {
                digest: chunk.digest.clone(),
                payload: Arc::from(chunk.payload.as_str()),
            },
        );
        candidate.last_chunk_at = now;
    }
    // The state is cloned once and then moved through the checks: a
    // release of a hundred chunks would copy its payload a hundred
    // times over otherwise.
    match stage_in_place(&mut next, inventory) {
        Some(error) => Outcome::rejected(next, error),
        None => {
            advance_in_place(&mut next, now);
            Outcome::accepted(next)
        }
    }
}

/// Check the payload of a candidate whose chunks are all there.
///
/// The payload is assembled in the order of the indices and checked
/// against the manifest: the size, the digest, the digest of every
/// resource, the shape of every resource and the references of every
/// resource. A payload that does not check out **rejects** the
/// candidate — the version in force is not touched.
pub fn stage(state: &ReleaseState, inventory: &Inventory) -> Outcome {
    let mut next = state.clone();
    match stage_in_place(&mut next, inventory) {
        Some(error) => Outcome::rejected(next, error),
        None => Outcome::accepted(next),
    }
}

/// The staging check, in place.
///
/// The payload of a candidate whose chunks are all there is checked
/// against its manifest. A candidate that does not check out is
/// **rejected**, and the version in force is not touched.
fn stage_in_place(state: &mut ReleaseState, inventory: &Inventory) -> Option<ApiError> {
    let Some(candidate) = &state.candidate else {
        return None;
    };
    if candidate.phase != Phase::Staging || !candidate.chunks_complete() {
        return None;
    }
    match assemble(state, inventory) {
        Ok(()) => {
            if let Some(candidate) = state.candidate.as_mut() {
                candidate.phase = Phase::Staged;
                candidate.error = None;
            }
            None
        }
        Err(error) => {
            if let Some(candidate) = state.candidate.as_mut() {
                candidate.phase = Phase::Rejected;
                candidate.error = Some(StatusError {
                    code: error.code.clone(),
                    message: error.message.clone(),
                    field: error.field.clone(),
                });
            }
            Some(error)
        }
    }
}

/// Authorize a release.
///
/// The authorization binds the manifest and the version: an
/// authorization that names another one does not apply. The frame
/// answers with the facts at once — the release starts applying
/// itself — and the console watches the phase through the status
/// query. A resend of the same authorization is a fact query: it
/// never publishes a second time.
pub fn authorize(
    state: &ReleaseState,
    authorization: &ReleaseAuthorization,
    peer: &Peer,
    now: i64,
) -> Outcome {
    if let Err(error) = check_contract(&authorization.contract) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_peer(peer) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_epoch(state, authorization.epoch) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_bound(state) {
        return Outcome::refused(state, error);
    }

    let Some(candidate) = &state.candidate else {
        return Outcome::refused(
            state,
            ApiError::not_found(codes::RELEASE_UNKNOWN, "no release is going on"),
        );
    };
    if candidate.release_id != authorization.release_id {
        return Outcome::refused(
            state,
            ApiError::not_found(codes::RELEASE_UNKNOWN, "no such release"),
        );
    }
    match candidate.phase {
        Phase::Cancelled => {
            return Outcome::refused(
                state,
                ApiError::conflict(codes::RELEASE_CANCELLED, "the release was cancelled"),
            );
        }
        Phase::Expired => {
            return Outcome::refused(
                state,
                ApiError::conflict(
                    codes::STEP_TIMEOUT,
                    "the staging window of the release ran out",
                ),
            );
        }
        Phase::Rejected => {
            return Outcome::refused(
                state,
                ApiError::conflict(
                    codes::RELEASE_REJECTED,
                    "the release did not pass the checks",
                ),
            );
        }
        Phase::Failed => {
            return Outcome::refused(
                state,
                ApiError::conflict(codes::RELEASE_FAILED, "the release failed to go through"),
            );
        }
        Phase::Staging | Phase::Staged | Phase::Applying | Phase::Verifying | Phase::Applied => {}
    }

    // The authorization has to arrive inside the staging window: a
    // candidate whose window ran out waits for nothing.
    if matches!(candidate.phase, Phase::Staging | Phase::Staged)
        && staging_window_over(candidate, now)
    {
        let mut next = state.clone();
        expire(&mut next);
        return Outcome::expired(
            next,
            ApiError::conflict(
                codes::STEP_TIMEOUT,
                "the staging window of the release ran out",
            ),
        );
    }

    if authorization.manifest_digest != candidate.manifest_digest {
        return Outcome::refused(
            state,
            ApiError::conflict(
                codes::AUTHORIZATION_MISMATCH,
                "the authorization does not bind this manifest",
            )
            .with_field("manifest_digest"),
        );
    }
    if authorization.target_version != candidate.target_version {
        return Outcome::refused(
            state,
            ApiError::conflict(
                codes::AUTHORIZATION_MISMATCH,
                "the authorization does not bind this version",
            )
            .with_field("target_version"),
        );
    }
    if authorization.expires_at <= now {
        return Outcome::refused(
            state,
            ApiError::conflict(
                codes::AUTHORIZATION_EXPIRED,
                "the authorization has run out",
            )
            .with_field("expires_at"),
        );
    }

    let mut next = state.clone();
    // The lifetime is measured from the moment the node received the
    // authorization: an authorization that asks for more is
    // shortened, silently.
    let expires_at = authorization
        .expires_at
        .min(now.saturating_add(MAX_AUTHORIZATION_TTL_SECS));
    let already_started = next
        .candidate
        .as_ref()
        .map(|c| !matches!(c.phase, Phase::Staging | Phase::Staged))
        .unwrap_or(false);
    if let Some(candidate) = next.candidate.as_mut() {
        candidate.authorization = Some(ReleaseAuthorization {
            expires_at,
            ..authorization.clone()
        });
    }
    if already_started {
        // The release is on its way: the authorization is a fact
        // query, never a second release.
        return Outcome::accepted(next);
    }
    advance_in_place(&mut next, now);
    Outcome::accepted(next)
}

/// Cancel a release that has not taken effect.
///
/// The cancel is idempotent, and it is refused for a release that is
/// already being switched in — the switch cannot be called back.
pub fn cancel(
    state: &ReleaseState,
    release_id: &str,
    request: &CancelRelease,
    peer: &Peer,
) -> Outcome {
    if let Err(error) = check_contract(&request.contract) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_peer(peer) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_epoch(state, request.epoch) {
        return Outcome::refused(state, error);
    }
    if let Err(error) = check_bound(state) {
        return Outcome::refused(state, error);
    }

    let Some(candidate) = &state.candidate else {
        return Outcome::refused(
            state,
            ApiError::not_found(codes::RELEASE_UNKNOWN, "no release is going on"),
        );
    };
    if candidate.release_id != release_id {
        return Outcome::refused(
            state,
            ApiError::not_found(codes::RELEASE_UNKNOWN, "no such release"),
        );
    }
    match candidate.phase {
        Phase::Cancelled => return Outcome::accepted(state.clone()),
        Phase::Applying | Phase::Verifying | Phase::Applied => {
            return Outcome::refused(
                state,
                ApiError::conflict(
                    codes::RELEASE_NOT_CANCELLABLE,
                    "the release already took effect",
                ),
            );
        }
        Phase::Staging | Phase::Staged | Phase::Rejected | Phase::Failed | Phase::Expired => {}
    }

    let mut next = state.clone();
    if let Some(candidate) = next.candidate.as_mut() {
        candidate.phase = Phase::Cancelled;
    }
    Outcome::accepted(next)
}

/// Advance the candidate.
///
/// A candidate that has every chunk and a valid authorization starts
/// applying **on its own**: there is no local approval and no second
/// confirmation. A candidate whose staging window ran out expires,
/// and the version in force is not touched.
pub fn advance(state: &ReleaseState, now: i64) -> ReleaseState {
    let mut next = state.clone();
    advance_in_place(&mut next, now);
    next
}

/// The advance of the candidate, in place.
///
/// A candidate that has every chunk and a valid authorization starts
/// applying **on its own**: there is no local approval and no second
/// confirmation. A candidate whose staging window ran out expires,
/// and the version in force is not touched.
fn advance_in_place(state: &mut ReleaseState, now: i64) {
    let epoch = state.binding.epoch;
    let Some(candidate) = state.candidate.as_mut() else {
        return;
    };
    if candidate.phase == Phase::Staged
        && candidate.chunks_complete()
        && candidate.valid_authorization(now, epoch).is_some()
    {
        candidate.phase = Phase::Applying;
        // The version that is being put in force. The rollback in
        // `fail` falls back to the last known good one.
        state.current_version = Some(candidate.target_version.clone());
    }
    if matches!(candidate.phase, Phase::Staging | Phase::Staged)
        && staging_window_over(candidate, now)
    {
        candidate.phase = Phase::Expired;
    }
}

/// The switch starts.
///
/// The candidate only goes in with an **authorization that is valid at
/// this moment**: an expired one does not execute, and the candidate
/// stays `staged` until the staging window runs out.
pub fn begin_apply(state: &ReleaseState, now: i64) -> ReleaseState {
    let mut next = state.clone();
    let epoch = next.binding.epoch;
    if let Some(candidate) = next.candidate.as_mut()
        && candidate.phase == Phase::Staged
        && candidate.valid_authorization(now, epoch).is_some()
    {
        candidate.phase = Phase::Applying;
        // The version that is being put in force.
        next.current_version = Some(candidate.target_version.clone());
    }
    next
}

/// The verification starts.
pub fn begin_verify(state: &ReleaseState) -> ReleaseState {
    let mut next = state.clone();
    if let Some(candidate) = next.candidate.as_mut()
        && candidate.phase == Phase::Applying
    {
        candidate.phase = Phase::Verifying;
    }
    next
}

/// The release is in force.
///
/// The version in force becomes the target version, and the target
/// version becomes the last known good one — the baseline a delta may
/// build on.
pub fn complete(state: &ReleaseState) -> ReleaseState {
    let mut next = state.clone();
    // Only a candidate that is being verified may complete: a
    // candidate that was refused, cancelled or expired never publishes
    // a version.
    let verifying = next
        .candidate
        .as_ref()
        .is_some_and(|candidate| candidate.phase == Phase::Verifying);
    if !verifying {
        return next;
    }
    let version = next.candidate.as_ref().map(|c| c.target_version.clone());
    if let Some(candidate) = next.candidate.as_mut() {
        candidate.phase = Phase::Applied;
        candidate.error = None;
    }
    if let Some(version) = version {
        next.current_version = Some(version.clone());
        next.last_known_good_version = Some(version);
    }
    next
}

/// The switch or the verification failed.
///
/// The version in force falls back to the last known good one, and
/// the failure is reported without a secret in it.
pub fn fail(state: &ReleaseState, error: StatusError) -> ReleaseState {
    let mut next = state.clone();
    // Only a candidate that is being switched in may fail: a
    // candidate that never went in has nothing to roll back.
    let switching = next
        .candidate
        .as_ref()
        .is_some_and(|candidate| matches!(candidate.phase, Phase::Applying | Phase::Verifying));
    if !switching {
        return next;
    }
    if let Some(candidate) = next.candidate.as_mut() {
        candidate.phase = Phase::Failed;
        candidate.error = Some(error);
    }
    next.current_version = next.last_known_good_version.clone();
    next
}

// ── The helpers ─────────────────────────────────────────────────────────

/// The frames that speak another contract are refused.
fn check_contract(contract: &str) -> Result<(), ApiError> {
    if contract == CONTRACT {
        return Ok(());
    }
    Err(ApiError::unprocessable(
        codes::CONTRACT_UNSUPPORTED,
        format!("the frame speaks '{contract}', the node speaks '{CONTRACT}'"),
        Some("contract"),
    ))
}

/// The frames that arrive while the peer has not declared the
/// capability are refused.
fn check_peer(peer: &Peer) -> Result<(), ApiError> {
    if peer.supports_managed_release() {
        return Ok(());
    }
    Err(ApiError::conflict(
        codes::PEER_CAPABILITY_MISSING,
        "the peer does not declare the managed_release capability",
    ))
}

/// The frames that carry another epoch are refused.
///
/// Only the epoch the node is at is accepted: a frame of an older
/// epoch belongs to a takeover that is over, and a frame of a newer
/// one belongs to a takeover the node does not know.
fn check_epoch(state: &ReleaseState, epoch: u64) -> Result<(), ApiError> {
    if epoch == state.binding.epoch {
        return Ok(());
    }
    Err(ApiError::conflict(
        codes::BINDING_EPOCH_MISMATCH,
        format!(
            "the frame carries epoch {epoch}, the node is at epoch {}",
            state.binding.epoch
        ),
    ))
}

/// The frames that arrive while the node is not bound are refused.
fn check_bound(state: &ReleaseState) -> Result<(), ApiError> {
    match state.binding.state {
        BindingState::Bound => Ok(()),
        BindingState::Unbound => Err(ApiError::conflict(
            codes::NOT_BOUND,
            "the node is not bound to the KynoCDN Console",
        )),
    }
}

/// Whether an id is one the node accepts.
///
/// An id is a short, printable string: the status answer echoes it,
/// and the answer has to stay under MAX_STATUS_BYTES.
fn is_valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_LEN && !id.chars().any(|c| c.is_control())
}

/// Whether the staging window of the candidate has run out.
///
/// The window is the deadline of the candidate: the chunks have to
/// arrive inside it, and so does the authorization.
fn staging_window_over(candidate: &Candidate, now: i64) -> bool {
    now - candidate.last_chunk_at >= candidate.timeouts.chunk_idle_secs as i64
}

/// The phase of the candidate as the console sees it.
///
/// A candidate whose staging window ran out is **expired**, whether
/// the node has noticed it yet or not: the status query is the
/// authority, and it is what the console reads to decide whether the
/// release is still alive.
fn effective_phase(candidate: &Candidate, now: i64) -> Phase {
    if matches!(candidate.phase, Phase::Staging | Phase::Staged)
        && staging_window_over(candidate, now)
    {
        return Phase::Expired;
    }
    candidate.phase
}

/// Expire the candidate.
///
/// The version in force is not touched: the candidate simply stops
/// taking frames.
fn expire(state: &mut ReleaseState) {
    if let Some(candidate) = state.candidate.as_mut() {
        candidate.phase = Phase::Expired;
    }
}

/// The digest of a manifest.
///
/// The digest of the canonical JSON of the whole manifest — the same
/// manifest has to produce the same digest on both sides.
fn manifest_digest(manifest: &[ManifestEntry]) -> Result<String, ApiError> {
    let value = serde_json::to_value(manifest).map_err(|_| {
        ApiError::unprocessable(
            codes::CANDIDATE_INVALID,
            "the manifest could not be read",
            Some("manifest"),
        )
    })?;
    digest_of_value(&value).map_err(|error| {
        ApiError::unprocessable(
            codes::CANDIDATE_INVALID,
            error.message.clone(),
            Some("manifest"),
        )
    })
}

/// Assemble the payload of a candidate and check it against its
/// manifest.
///
/// The size, the digest, the digest of every resource, the shape of
/// every resource and the references of every resource are checked.
/// A payload that does not check out rejects the candidate.
fn assemble(state: &ReleaseState, inventory: &Inventory) -> Result<(), ApiError> {
    let Some(candidate) = &state.candidate else {
        return Err(ApiError::internal("the candidate is gone"));
    };
    let mut bytes: Vec<u8> = Vec::new();
    for index in 0..candidate.chunk_count {
        let Some(chunk) = candidate.chunks.get(&index) else {
            return Err(ApiError::internal(
                "a chunk of a complete candidate is missing",
            ));
        };
        let raw = BASE64
            .decode(chunk.payload.as_bytes())
            .map_err(|_| ApiError::internal("a stored chunk is not valid base64"))?;
        bytes.extend_from_slice(&raw);
    }
    if bytes.len() as u64 != candidate.payload_bytes {
        return Err(ApiError::unprocessable(
            codes::CHUNK_COUNT_MISMATCH,
            format!(
                "the assembled payload is {} bytes, the release declares {}",
                bytes.len(),
                candidate.payload_bytes
            ),
            Some("payload_bytes"),
        ));
    }
    if digest_of(&bytes) != candidate.payload_digest {
        return Err(ApiError::unprocessable(
            codes::PAYLOAD_DIGEST_MISMATCH,
            "the assembled payload does not match the digest the release declares",
            Some("payload_digest"),
        ));
    }
    // The message of a parse failure never carries the payload: the
    // payload holds the credentials.
    let payload: ReleasePayload = serde_json::from_slice(&bytes).map_err(|_| {
        ApiError::unprocessable(
            codes::CANDIDATE_INVALID,
            "the payload is not a release payload",
            Some("payload"),
        )
    })?;
    check_payload(&payload, candidate, inventory)
}

/// The checks the payload has to pass.
fn check_payload(
    payload: &ReleasePayload,
    candidate: &Candidate,
    inventory: &Inventory,
) -> Result<(), ApiError> {
    if payload.contract != CONTRACT {
        return Err(ApiError::unprocessable(
            codes::CONTRACT_UNSUPPORTED,
            format!(
                "the payload speaks '{}', the node speaks '{CONTRACT}'",
                payload.contract
            ),
            Some("payload.contract"),
        ));
    }
    // The payload has to carry exactly the resources of the manifest:
    // the same names and the same count. The count matters on its
    // own — a payload that names one resource twice would otherwise
    // match a manifest that names it once.
    // The manifest is looked up by key and not scanned: a release of
    // ten thousand sites would square the comparisons otherwise.
    let manifest_by_key: BTreeMap<(&str, &str), &ManifestEntry> = candidate
        .manifest
        .iter()
        .map(|entry| ((entry.kind.as_str(), entry.key.as_str()), entry))
        .collect();
    let manifest_keys: BTreeSet<(&str, &str)> = manifest_by_key.keys().copied().collect();
    let payload_keys: BTreeSet<(&str, &str)> = payload
        .entries
        .iter()
        .map(|entry| (entry.kind.as_str(), entry.key.as_str()))
        .collect();
    if manifest_keys != payload_keys || payload.entries.len() != candidate.manifest.len() {
        return Err(ApiError::unprocessable(
            codes::CANDIDATE_INVALID,
            "the payload does not carry the resources the manifest names",
            Some("payload.entries"),
        ));
    }
    // A full release has to carry every managed field; a delta may
    // leave them out — they inherit the baseline.
    let full = candidate.base_version.is_none();
    for entry in &payload.entries {
        let Some(manifest) = manifest_by_key.get(&(entry.kind.as_str(), entry.key.as_str())) else {
            return Err(ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "the payload carries a resource the manifest does not name",
                Some(&resource_field(&entry.kind, &entry.key, "kind")),
            ));
        };
        if manifest.op != entry.op {
            return Err(ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "the payload does the other thing with the resource than the manifest says",
                Some(&resource_field(&entry.kind, &entry.key, "op")),
            ));
        }
        let digest = match &entry.resource {
            Some(resource) => digest_of_value(resource).map_err(|error| {
                ApiError::unprocessable(
                    codes::CANDIDATE_INVALID,
                    error.message.clone(),
                    Some(&resource_field(&entry.kind, &entry.key, "resource")),
                )
            })?,
            None => digest_of_absent(),
        };
        if digest != manifest.digest {
            return Err(ApiError::unprocessable(
                codes::MANIFEST_DIGEST_MISMATCH,
                "the resource does not match the digest the manifest declares",
                Some(&resource_field(&entry.kind, &entry.key, "digest")),
            ));
        }
        check_entry(entry, full)?;
    }
    check_references(&payload.entries, candidate, inventory)
}

/// The checks one resource body has to pass.
fn check_entry(entry: &PayloadEntry, full: bool) -> Result<(), ApiError> {
    let Some(fields) = managed_fields(&entry.kind) else {
        return Err(ApiError::unprocessable(
            codes::UNKNOWN_RESOURCE_KIND,
            format!(
                "the node does not manage the resource kind '{}'",
                entry.kind
            ),
            Some(&resource_field(&entry.kind, &entry.key, "kind")),
        ));
    };
    let credentials = credential_fields(&entry.kind);
    if entry.op == Op::Delete {
        if entry.resource.is_some() || !entry.secrets.is_empty() {
            return Err(ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "a resource that is removed carries no body",
                Some(&resource_field(&entry.kind, &entry.key, "resource")),
            ));
        }
        return Ok(());
    }
    let Some(resource) = entry.resource.as_ref() else {
        return Err(ApiError::unprocessable(
            codes::CANDIDATE_INVALID,
            "the resource carries no body",
            Some(&resource_field(&entry.kind, &entry.key, "resource")),
        ));
    };
    let Some(object) = resource.as_object() else {
        return Err(ApiError::unprocessable(
            codes::CANDIDATE_INVALID,
            "the body of the resource is not an object",
            Some(&resource_field(&entry.kind, &entry.key, "resource")),
        ));
    };
    for name in object.keys() {
        if credentials.contains(&name.as_str()) {
            return Err(ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                "a credential travels in the secrets map, not in the body",
                Some(&resource_field(&entry.kind, &entry.key, name)),
            ));
        }
        if !fields.contains(&name.as_str()) {
            return Err(ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                format!("the field '{name}' is not managed for this kind of resource"),
                Some(&resource_field(&entry.kind, &entry.key, name)),
            ));
        }
    }
    for name in entry.secrets.keys() {
        if !credentials.contains(&name.as_str()) {
            return Err(ApiError::unprocessable(
                codes::CANDIDATE_INVALID,
                format!("the field '{name}' is not a credential of this kind of resource"),
                Some(&resource_field(&entry.kind, &entry.key, name)),
            ));
        }
    }
    if full {
        for name in fields {
            if !object.contains_key(*name) {
                return Err(ApiError::unprocessable(
                    codes::MANIFEST_INCOMPLETE,
                    format!("a full release has to carry the field '{name}'"),
                    Some(&resource_field(&entry.kind, &entry.key, name)),
                ));
            }
        }
    }
    Ok(())
}

/// The checks the references of the payload have to pass.
///
/// A **full** release replaces the node's managed set, so every
/// reference has to resolve inside the release. A **delta** leaves
/// the rest alone, so a reference may also point at a resource the
/// node already holds.
fn check_references(
    entries: &[PayloadEntry],
    candidate: &Candidate,
    inventory: &Inventory,
) -> Result<(), ApiError> {
    let carried: BTreeSet<ResourceKey> = entries
        .iter()
        .filter(|entry| entry.op == Op::Set)
        .map(|entry| ResourceKey::new(entry.kind.clone(), entry.key.clone()))
        .collect();
    // What the release removes is gone after the switch: a reference
    // to a resource the same release deletes points at nothing.
    let removed: BTreeSet<ResourceKey> = entries
        .iter()
        .filter(|entry| entry.op == Op::Delete)
        .map(|entry| ResourceKey::new(entry.kind.clone(), entry.key.clone()))
        .collect();
    let full = candidate.base_version.is_none();
    let resolvable = |kind: &str, key: &str| -> bool {
        let wanted = ResourceKey::new(kind.to_string(), key.to_string());
        carried.contains(&wanted)
            || (!full && inventory.contains(&wanted) && !removed.contains(&wanted))
    };
    for entry in entries {
        if entry.op == Op::Delete {
            continue;
        }
        // The per-site resources belong to a site.
        if SITE_KEYED_KINDS.contains(&entry.kind.as_str()) && !resolvable("site", &entry.key) {
            return Err(ApiError::unprocessable(
                codes::MISSING_REFERENCE,
                format!("the site '{}' does not exist", entry.key),
                Some(&resource_field(&entry.kind, &entry.key, "site")),
            ));
        }
        let Some(references) = REFERENCES
            .iter()
            .find(|(kind, _)| *kind == entry.kind)
            .map(|(_, references)| *references)
        else {
            continue;
        };
        for (field, kind) in references {
            let Some(value) = entry.resource.as_ref().and_then(|body| body.get(*field)) else {
                continue;
            };
            let Some(target) = value.as_str() else {
                continue;
            };
            if target.is_empty() {
                continue;
            }
            if *kind == "site" && *field == "scope" && target == GLOBAL_SCOPE {
                continue;
            }
            if !resolvable(kind, target) {
                return Err(ApiError::unprocessable(
                    codes::MISSING_REFERENCE,
                    format!("the {kind} '{target}' does not exist"),
                    Some(&resource_field(&entry.kind, &entry.key, field)),
                ));
            }
        }
    }
    Ok(())
}

/// The name of the offending field of a resource.
fn resource_field(kind: &str, key: &str, field: &str) -> String {
    format!("{kind}:{key}.{field}")
}

// ── The snapshot ────────────────────────────────────────────────────────

/// The node's sanitized managed configuration.
///
/// The snapshot is what the console diffs against: the configuration
/// of the managed resources **without their credentials**. A
/// credential is reported as a `has_*` boolean and never as a value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    /// The contract the snapshot speaks.
    pub contract: String,
    /// The binding epoch the snapshot was taken at.
    pub epoch: u64,
    /// The version in force.
    #[serde(default)]
    pub current_version: Option<String>,
    /// The managed resources.
    pub resources: Vec<SnapshotEntry>,
}

/// One managed resource of a snapshot.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SnapshotEntry {
    /// The kind of resource.
    pub kind: String,
    /// The key of the resource.
    pub key: String,
    /// The body of the resource — the configuration, without the
    /// credentials.
    pub resource: Value,
    /// Which credentials are configured.
    #[serde(default)]
    pub has_secrets: BTreeMap<String, bool>,
}

/// The answer of the snapshot pin.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotPin {
    /// The contract the node speaks.
    pub contract: String,
    /// The epoch the snapshot was taken at.
    pub epoch: u64,
    /// The digest of the whole snapshot — the id the console pins.
    pub snapshot_id: String,
    /// The number of chunks the snapshot is split into.
    pub chunk_count: u32,
    /// The size of the assembled snapshot, in bytes.
    pub snapshot_bytes: u64,
}

/// The bytes of a snapshot — the canonical JSON of the snapshot.
pub fn snapshot_bytes(snapshot: &Snapshot) -> Result<Vec<u8>, CanonicalError> {
    let value = serde_json::to_value(snapshot).map_err(|e| CanonicalError {
        message: format!("the snapshot could not be read: {e}"),
    })?;
    Ok(canonical_json(&value)?.into_bytes())
}

/// The digest of a snapshot — the id the console pins.
pub fn snapshot_id(snapshot: &Snapshot) -> Result<String, CanonicalError> {
    Ok(digest_of(&snapshot_bytes(snapshot)?))
}

/// Pin a snapshot: its digest and the chunks it is split into.
///
/// The node recomputes the snapshot on demand and keeps **nothing**:
/// a stale snapshot id is refused with SNAPSHOT_STALE and the console
/// pins a new one.
pub fn pin_snapshot(
    snapshot: &Snapshot,
    chunk_size: u64,
    limits: &Limits,
) -> Result<(SnapshotPin, Vec<Vec<u8>>), CanonicalError> {
    let bytes = snapshot_bytes(snapshot)?;
    // A chunk of zero would be a pin the console can never fetch, and
    // a chunk bigger than the node accepts would be a chunk the
    // channel refuses.
    if chunk_size == 0 {
        return Err(CanonicalError {
            message: "the snapshot chunk size is zero".to_string(),
        });
    }
    let size = chunk_size.min(limits.max_chunk_bytes.max(1));
    let size = usize::try_from(size).map_err(|_| CanonicalError {
        message: "the snapshot chunk size does not fit the platform".to_string(),
    })?;
    let chunks = split_chunks(&bytes, size);
    let chunk_count = u32::try_from(chunks.len()).map_err(|_| CanonicalError {
        message: "the snapshot needs more chunks than the contract can count".to_string(),
    })?;
    let pin = SnapshotPin {
        contract: CONTRACT.to_string(),
        epoch: snapshot.epoch,
        snapshot_id: digest_of(&bytes),
        chunk_count,
        snapshot_bytes: bytes.len() as u64,
    };
    Ok((pin, chunks))
}

/// Split bytes into chunks of at most `chunk_size` bytes.
pub fn split_chunks(bytes: &[u8], chunk_size: usize) -> Vec<Vec<u8>> {
    if chunk_size == 0 {
        return Vec::new();
    }
    bytes
        .chunks(chunk_size)
        .map(|chunk| chunk.to_vec())
        .collect()
}

#[cfg(test)]
mod tests;

//! The write handlers.
//!
//! Content writes follow the KynoCDN Console's staged sync write
//! contract (issue #453): every write overwrites by its natural key,
//! unknown fields are ignored, an absent or unusable field keeps the
//! stored value (with a warning naming the field), and a content write
//! answers 2xx or 5xx only. The sole 4xx is a body that is not valid
//! JSON (400 malformed_request). Certificates and peer blocks keep
//! their own validation and status codes: neither is part of a sync
//! batch.

use std::collections::{BTreeSet, HashMap};

use pangolin_core::provider::{ProviderKey, SiteProviderOverride};
use pangolin_core::ratelimit::{RateLimitPolicy, RuleKind};
use pangolin_core::types::{ChallengeKind, DnsProviderKind, Domain, HostMode, Site};

use super::read;
use super::{ApiResponse, Ctx};
use crate::dto::write::PeerBlockBatchDto;
use crate::protocol::error::ApiError;

/// Log a field the API kept the stored value for.
///
/// The warning always names the field, so an operator can find the
/// console field that the node could not apply.
fn warn_ignored(resource: &str, field: &str, reason: impl std::fmt::Display) {
    log::warn!("api: ignoring field '{field}' in {resource} write: {reason}");
}

/// A content-write body read field by field.
///
/// One bad field must not turn the whole write into a 400: the body is
/// parsed as a JSON object once, then every field is read on its own.
struct ContentBody {
    resource: &'static str,
    fields: serde_json::Map<String, serde_json::Value>,
}

impl ContentBody {
    /// Parse the raw request body as a JSON object.
    ///
    /// Empty or invalid JSON is 400 malformed_request; a valid JSON
    /// value that is not an object is treated as an empty body so the
    /// caller's natural-key check answers 5xx instead of a 4xx.
    fn parse(ctx: &Ctx<'_>, resource: &'static str) -> Result<Self, ApiError> {
        if ctx.body.is_empty() {
            return Err(ApiError::malformed("the request body is empty"));
        }
        let value: serde_json::Value = serde_json::from_slice(ctx.body)
            .map_err(|e| ApiError::malformed(format!("the request body is not valid JSON: {e}")))?;
        let fields = match value {
            serde_json::Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        Ok(Self { resource, fields })
    }

    /// Wrap an already parsed nested JSON object.
    fn from_map(resource: &'static str, map: &serde_json::Map<String, serde_json::Value>) -> Self {
        Self {
            resource,
            fields: map.clone(),
        }
    }

    /// Warn about every key outside the resource's known fields.
    fn ignore_unknown(&self, known: &[&str]) {
        for key in self.fields.keys() {
            if !known.contains(&key.as_str()) {
                warn_ignored(self.resource, key, "the field is not known");
            }
        }
    }

    /// The raw JSON value of a field.
    fn raw(&self, key: &str) -> Option<&serde_json::Value> {
        self.fields.get(key)
    }

    /// A string field. An absent or null field is None; a wrong JSON
    /// type is logged and treated as absent.
    fn string(&self, key: &str) -> Option<String> {
        match self.fields.get(key) {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::String(value)) => Some(value.clone()),
            Some(other) => {
                warn_ignored(
                    self.resource,
                    key,
                    format!("expected a string, got {other}"),
                );
                None
            }
        }
    }

    /// A field where explicit null means clear/inherit. Returns None
    /// for absent or wrong-type (logged), Some(None) for null, and
    /// Some(Some(value)) for a string.
    fn nullable_string(&self, key: &str) -> Option<Option<String>> {
        match self.fields.get(key) {
            None => None,
            Some(serde_json::Value::Null) => Some(None),
            Some(serde_json::Value::String(value)) => Some(Some(value.clone())),
            Some(other) => {
                warn_ignored(
                    self.resource,
                    key,
                    format!("expected a string or null, got {other}"),
                );
                None
            }
        }
    }

    /// A boolean field; an absent/null/wrong-type field keeps the
    /// stored value (wrong type is logged).
    fn bool(&self, key: &str) -> Option<bool> {
        match self.fields.get(key) {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Bool(value)) => Some(*value),
            Some(other) => {
                warn_ignored(
                    self.resource,
                    key,
                    format!("expected a boolean, got {other}"),
                );
                None
            }
        }
    }

    /// A non-negative integer field; an absent/null/wrong-type field
    /// keeps the stored value (wrong type is logged).
    fn unsigned(&self, key: &str) -> Option<u64> {
        match self.fields.get(key) {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Number(number)) => match number.as_u64() {
                Some(value) => Some(value),
                None => {
                    warn_ignored(self.resource, key, "expected a non-negative integer");
                    None
                }
            },
            Some(other) => {
                warn_ignored(
                    self.resource,
                    key,
                    format!("expected an integer, got {other}"),
                );
                None
            }
        }
    }

    /// A u32 integer field.
    fn u32(&self, key: &str) -> Option<u32> {
        let value = self.unsigned(key)?;
        match u32::try_from(value) {
            Ok(value) => Some(value),
            Err(_) => {
                warn_ignored(self.resource, key, format!("{value} is too large"));
                None
            }
        }
    }

    /// An array-of-strings field. Absent/null/wrong-shape is None; a
    /// wrong shape is logged.
    fn string_array(&self, key: &str) -> Option<Vec<String>> {
        match self.fields.get(key) {
            None | Some(serde_json::Value::Null) => None,
            Some(serde_json::Value::Array(items)) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    match item {
                        serde_json::Value::String(value) => out.push(value.clone()),
                        other => {
                            warn_ignored(
                                self.resource,
                                key,
                                format!("expected an array of strings, got an item {other}"),
                            );
                            return None;
                        }
                    }
                }
                Some(out)
            }
            Some(other) => {
                warn_ignored(
                    self.resource,
                    key,
                    format!("expected an array of strings, got {other}"),
                );
                None
            }
        }
    }
}

/// Parse one rate-limit field through the admin UI's own policy parser
/// so the API accepts exactly the values the form accepts.
fn parsed_policy_for(param: &str, value: &str) -> Result<RateLimitPolicy, String> {
    let mut params = HashMap::new();
    params.insert(param.to_string(), value.to_string());
    let parsed = admin::routes::ratelimit::parse_policy(&params);
    match parsed.error {
        Some(error) => Err(error),
        None => Ok(parsed.policy),
    }
}

macro_rules! policy_number {
    ($body:expr, $policy:expr, $json:literal, $param:literal, $field:ident) => {
        if let Some(raw) = $body.unsigned($json) {
            match parsed_policy_for($param, &raw.to_string()) {
                Ok(parsed) => $policy.$field = parsed.$field,
                Err(error) => warn_ignored($body.resource, $json, error),
            }
        }
    };
}

macro_rules! policy_page {
    ($body:expr, $policy:expr, $json:literal, $param:literal, $field:ident) => {
        match $body.nullable_string($json) {
            None => {}
            Some(None) => $policy.$field = None,
            Some(Some(raw)) => match parsed_policy_for($param, &raw) {
                Ok(parsed) => $policy.$field = parsed.$field,
                Err(error) => warn_ignored($body.resource, $json, error),
            },
        }
    };
}

/// Overlay the body's rate-limit fields on a stored/default policy.
fn apply_rate_limit_fields(body: &ContentBody, policy: &mut RateLimitPolicy) {
    body.ignore_unknown(&[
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
    ]);
    if let Some(value) = body.bool("enabled") {
        policy.enabled = value;
    }
    policy_number!(body, policy, "req_limit", "rate_limit_req_limit", req_limit);
    policy_number!(
        body,
        policy,
        "req_window_secs",
        "rate_limit_req_window_secs",
        req_window_secs
    );
    policy_number!(
        body,
        policy,
        "page_limit",
        "rate_limit_page_limit",
        page_limit
    );
    policy_number!(
        body,
        policy,
        "page_window_secs",
        "rate_limit_page_window_secs",
        page_window_secs
    );
    policy_number!(
        body,
        policy,
        "ip_capacity",
        "rate_limit_ip_capacity",
        ip_capacity
    );
    policy_number!(
        body,
        policy,
        "throttle_capacity",
        "rate_limit_throttle_capacity",
        throttle_capacity
    );
    policy_number!(
        body,
        policy,
        "throttle_secs",
        "rate_limit_throttle_secs",
        throttle_secs
    );
    policy_page!(
        body,
        policy,
        "custom_429_body",
        "rate_limit_custom_429_body",
        custom_429_body
    );
    policy_page!(
        body,
        policy,
        "custom_403_body",
        "custom_403_body",
        custom_403_body
    );
}

/// Parse the provider override's origin guard tri-state the same way
/// the admin form parser does.
fn parse_origin_guard_value(raw: &str) -> Result<Option<bool>, String> {
    match raw.trim() {
        "" | "inherit" => Ok(None),
        "off" | "false" | "0" => Ok(Some(false)),
        "on" | "true" | "1" => Ok(Some(true)),
        other => Err(format!("unknown origin_guard value '{other}'")),
    }
}

/// Validate and normalize a site's manual source ranges.
///
/// A default route and an unparseable CIDR are both refused as a
/// whole list: the stored list is kept instead.
fn normalize_origin_allow(lines: &[String]) -> Result<Vec<String>, String> {
    let mut out = Vec::new();
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() {
            continue;
        }
        if pangolin_core::cidr::is_default_route(line) {
            return Err(format!(
                "the source range '{line}' is a default route, which matches every address"
            ));
        }
        match pangolin_core::cidr::normalize_cidr(line) {
            Ok(cidr) => out.push(cidr),
            Err(e) => return Err(format!("invalid source range '{line}': {e}")),
        }
    }
    Ok(out)
}

/// Whether a provider override carries no field at all (the site
/// inherits every global default again).
fn override_is_empty(over: &SiteProviderOverride) -> bool {
    over.provider.is_none()
        && over.client_ip_header.is_none()
        && over.country_header.is_none()
        && over.region_header.is_none()
        && over.origin_guard_enabled.is_none()
}

/// Overlay the body's provider-override fields on the stored override.
///
/// Absent fields keep the stored value; explicit null means inherit
/// (today's meaning for these fields). The origin allow list is
/// replaced only when the body carries a usable list.
fn apply_provider_fields(
    body: &ContentBody,
    over: &mut Option<SiteProviderOverride>,
    origin_allow: &mut Option<Vec<String>>,
) {
    body.ignore_unknown(&[
        "provider",
        "client_ip_header",
        "country_header",
        "region_header",
        "origin_guard",
        "origin_allow",
    ]);
    let mut current = over.clone().unwrap_or_default();

    if let Some(value) = body.nullable_string("provider") {
        match value {
            None => current.provider = None,
            Some(raw) => {
                let trimmed = raw.trim();
                if trimmed.is_empty() {
                    current.provider = None;
                } else {
                    match trimmed.parse::<ProviderKey>() {
                        Ok(key) => current.provider = Some(key),
                        Err(e) => warn_ignored(body.resource, "provider", e),
                    }
                }
            }
        }
    }

    fn apply_header(body: &ContentBody, key: &str, slot: &mut Option<String>) {
        if let Some(value) = body.nullable_string(key) {
            *slot = value
                .map(|raw| raw.trim().to_string())
                .filter(|raw| !raw.is_empty());
        }
    }
    apply_header(body, "client_ip_header", &mut current.client_ip_header);
    apply_header(body, "country_header", &mut current.country_header);
    apply_header(body, "region_header", &mut current.region_header);

    if let Some(value) = body.nullable_string("origin_guard") {
        match value {
            None => current.origin_guard_enabled = None,
            Some(raw) => match parse_origin_guard_value(&raw) {
                Ok(guard) => current.origin_guard_enabled = guard,
                Err(e) => warn_ignored(body.resource, "origin_guard", e),
            },
        }
    }

    if let Some(list) = body.string_array("origin_allow") {
        match normalize_origin_allow(&list) {
            Ok(cidrs) => *origin_allow = Some(cidrs),
            Err(e) => warn_ignored(body.resource, "origin_allow", e),
        }
    }

    *over = if override_is_empty(&current) {
        None
    } else {
        Some(current)
    };
}

/// Keep the origin guard off when the effective provider and manual
/// ranges cannot give it anything to check.
///
/// A guard stored `on` for a provider with published ranges only works
/// when the provider really publishes them: switching a site to
/// `direct` or `custom_lb` without manual ranges would otherwise make
/// the proxy fail open while the API reports it guarded. The unusable
/// field keeps its stored value instead of refusing the whole write
/// (issue #453).
fn reconcile_origin_guard(
    resource: &str,
    over: &mut Option<SiteProviderOverride>,
    stored: Option<&SiteProviderOverride>,
    global_provider: ProviderKey,
    manual_ranges: &[String],
) {
    if over.as_ref().and_then(|o| o.origin_guard_enabled) != Some(true) {
        return;
    }
    let effective_provider = over
        .as_ref()
        .and_then(|o| o.provider)
        .unwrap_or(global_provider);
    if admin::routes::provider::guard_can_be_enabled(effective_provider, manual_ranges).is_ok() {
        return;
    }
    warn_ignored(
        resource,
        "origin_guard",
        "the origin guard cannot be enabled without published or manual ranges",
    );
    let stored_guard = stored.and_then(|o| o.origin_guard_enabled);
    if let Some(current) = over.as_mut() {
        current.origin_guard_enabled = stored_guard;
    }
    if over.as_ref().and_then(|o| o.origin_guard_enabled) == Some(true) {
        let stored_key = stored.and_then(|o| o.provider);
        if let Some(current) = over.as_mut() {
            current.provider = stored_key;
        }
    }
    if over.as_ref().is_some_and(override_is_empty) {
        *over = None;
    }
}

/// Resolve a site's backend from the body or keep the stored one.
fn resolve_site_backend(body: &ContentBody, existing: Option<&Site>) -> Result<String, ApiError> {
    if let Some(raw) = body.string("backend")
        && !raw.is_empty()
    {
        if let Err(e) = pangolin_core::parse::parse_backend(&raw) {
            if let Some(site) = existing {
                warn_ignored("sites", "backend", e);
                return Ok(site.backend.clone());
            }
            log::warn!("api: sites write has an invalid backend: {e}");
            return Err(ApiError::internal(format!(
                "the site backend is invalid: {e}"
            )));
        }
        return Ok(raw);
    }

    let mut params = HashMap::new();
    for key in [
        "route_mode",
        "direct_protocol",
        "direct_host",
        "tun_name",
        "tunnel_protocol",
        "tunnel_host",
    ] {
        if let Some(value) = body.string(key) {
            params.insert(key.to_string(), value);
        }
    }
    if !params.is_empty() {
        let assembled = admin::routes::sites::helpers::site_backend_from_form(&params);
        if !assembled.is_empty() {
            match pangolin_core::parse::parse_backend(&assembled) {
                Ok(_) => return Ok(assembled),
                Err(e) => {
                    if let Some(site) = existing {
                        warn_ignored("sites", "backend", e);
                        return Ok(site.backend.clone());
                    }
                    return Err(ApiError::internal(format!(
                        "the site backend is invalid: {e}"
                    )));
                }
            }
        }
    }

    if let Some(site) = existing {
        return Ok(site.backend.clone());
    }
    Err(ApiError::internal("the site backend is required"))
}

// ── Sites ───────────────────────────────────────────────────────────────

/// `POST /api/v1/sites` — overwrite by name.
pub async fn create_site(ctx: &Ctx<'_>) -> ApiResponse {
    write_site(ctx, None).await
}

/// `PUT /api/v1/sites/{name}` — create or overwrite by name.
pub async fn update_site(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    write_site(ctx, Some(name)).await
}

async fn write_site(ctx: &Ctx<'_>, path_name: Option<&str>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "sites") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&[
        "name",
        "backend",
        "enabled",
        "host_mode",
        "host_custom",
        "rate_limit",
        "rate_limit_bots",
        "provider",
        "route_mode",
        "direct_protocol",
        "direct_host",
        "tun_name",
        "tunnel_protocol",
        "tunnel_host",
    ]);

    let target_name = match path_name {
        Some(name) => name.to_string(),
        None => match body.string("name") {
            Some(name) if !name.is_empty() => name,
            _ => {
                return ApiResponse::error(&ApiError::internal("the site name is required"));
            }
        },
    };

    let stored_global_provider = ctx.state.app.system_config.load().provider;
    let key = target_name.clone();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let global_provider = match pangolin_core::db::get_system_config(db) {
                Ok(cfg) => cfg.provider,
                Err(rusqlite::Error::QueryReturnedNoRows) => stored_global_provider,
                Err(e) => return Err(e),
            };
            let existing = pangolin_core::db::get_site(db, &key)?;
            let stored_policy = pangolin_core::db::get_site_rate_limit(db, &key)?;
            let stored_provider = pangolin_core::db::get_site_provider(db, &key)?;
            let stored_origin_allow = pangolin_core::db::get_site_origin_allow(db, &key)?;
            let created = existing.is_none();

            let backend = match resolve_site_backend(&body, existing.as_ref()) {
                Ok(backend) => backend,
                Err(e) => return Ok(Err(e)),
            };
            let host_mode = match body.string("host_mode") {
                None => existing
                    .as_ref()
                    .map(|site| site.host_mode)
                    .unwrap_or(HostMode::Passthrough),
                Some(raw) => match raw.parse::<HostMode>() {
                    Ok(mode) => mode,
                    Err(e) => {
                        warn_ignored("sites", "host_mode", e);
                        existing
                            .as_ref()
                            .map(|site| site.host_mode)
                            .unwrap_or(HostMode::Passthrough)
                    }
                },
            };
            let host_custom = match body.nullable_string("host_custom") {
                None => existing.as_ref().and_then(|site| site.host_custom.clone()),
                Some(None) => None,
                Some(Some(raw)) => {
                    if raw.is_empty() {
                        None
                    } else {
                        Some(raw)
                    }
                }
            };
            let enabled = body
                .bool("enabled")
                .unwrap_or_else(|| existing.as_ref().map(|site| site.enabled).unwrap_or(true));

            let mut policy = stored_policy.unwrap_or_default();
            let mut write_policy = false;
            if let Some(value) = body.raw("rate_limit") {
                match value {
                    serde_json::Value::Object(map) => {
                        let nested = ContentBody::from_map("sites", map);
                        apply_rate_limit_fields(&nested, &mut policy);
                        write_policy = true;
                    }
                    serde_json::Value::Null => {}
                    _ => warn_ignored("sites", "rate_limit", "expected an object"),
                }
            }

            let mut provider = stored_provider.clone();
            let mut origin_allow: Option<Vec<String>> = None;
            let mut write_provider = false;
            if let Some(value) = body.raw("provider") {
                match value {
                    serde_json::Value::Object(map) => {
                        let nested = ContentBody::from_map("sites", map);
                        apply_provider_fields(&nested, &mut provider, &mut origin_allow);
                        write_provider = true;
                    }
                    serde_json::Value::Null => {}
                    _ => warn_ignored("sites", "provider", "expected an object"),
                }
            }

            if write_provider {
                let ranges = origin_allow
                    .as_deref()
                    .unwrap_or(stored_origin_allow.as_slice());
                reconcile_origin_guard(
                    "sites",
                    &mut provider,
                    stored_provider.as_ref(),
                    global_provider,
                    ranges,
                );
            }

            let mut bots_to_write: Option<BTreeSet<String>> = None;
            if let Some(ids) = body.string_array("rate_limit_bots") {
                let mut set = BTreeSet::new();
                let mut invalid = None;
                for id in ids {
                    if !pangolin_core::bot::is_safe_bot_id(&id) {
                        invalid = Some(id);
                        break;
                    }
                    set.insert(id);
                }
                match invalid {
                    Some(id) => warn_ignored(
                        "sites",
                        "rate_limit_bots",
                        format!("'{id}' is not a valid bot id"),
                    ),
                    None => bots_to_write = Some(set),
                }
            }

            let now = chrono::Utc::now();
            let site = Site {
                name: target_name.clone(),
                backend,
                enabled,
                created_at: existing.as_ref().map(|site| site.created_at).unwrap_or(now),
                updated_at: now,
                host_mode,
                host_custom,
                domain_count: existing.as_ref().map(|site| site.domain_count).unwrap_or(0),
            };

            pangolin_core::db::upsert_site(db, &site)?;
            if write_policy {
                pangolin_core::db::upsert_site_rate_limit(db, &site.name, &policy)?;
            }
            if write_provider {
                match &provider {
                    Some(over) => pangolin_core::db::upsert_site_provider(db, &site.name, over)?,
                    None => {
                        pangolin_core::db::delete_site_provider(db, &site.name)?;
                    }
                }
            }
            if let Some(cidrs) = &origin_allow {
                pangolin_core::db::replace_site_origin_allow(db, &site.name, cidrs)?;
            }
            if let Some(bots) = &bots_to_write {
                pangolin_core::db::set_site_rate_limit_bots(db, &site.name, bots)?;
            }
            Ok(Ok((created, site)))
        })
        .await;
    match outcome {
        Ok(Ok((created, site))) => {
            ctx.state.app.reload_indexes().await;
            ApiResponse::json_of(if created { 201 } else { 200 }, &site)
        }
        Ok(Err(e)) => ApiResponse::error(&e),
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

/// `DELETE /api/v1/sites/{name}` — idempotent.
pub async fn delete_site(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    {
        let key = name.to_string();
        let _ = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::delete_site(db, &key))
            .await;
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(200, &serde_json::json!({ "name": name, "deleted": true }))
}

// ── Domains ─────────────────────────────────────────────────────────────

/// Parse a domain's challenge kind.
///
/// The empty string and `auto` mean no explicit kind (the planner
/// picks); an unknown value is reported so the caller keeps the
/// stored one.
fn parse_challenge_kind(raw: &str) -> Result<Option<ChallengeKind>, String> {
    let value = raw.trim();
    if value.is_empty() || value.eq_ignore_ascii_case("auto") {
        return Ok(None);
    }
    value.parse::<ChallengeKind>().map(Some)
}

/// `POST /api/v1/domains` — overwrite by domain name.
pub async fn create_domain(ctx: &Ctx<'_>) -> ApiResponse {
    write_domain(ctx, None).await
}

/// `PUT /api/v1/domains/{domain}` — create or overwrite by domain name.
pub async fn update_domain(ctx: &Ctx<'_>, domain: &str) -> ApiResponse {
    write_domain(ctx, Some(domain)).await
}

async fn write_domain(ctx: &Ctx<'_>, path_domain: Option<&str>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "domains") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&[
        "domain",
        "site_name",
        "enabled",
        "auto_issue",
        "dns_provider",
        "challenge_kind",
    ]);

    let target_domain = match path_domain {
        Some(domain) => domain.to_string(),
        None => match body.string("domain") {
            Some(domain) if !domain.is_empty() => domain,
            _ => {
                return ApiResponse::error(&ApiError::internal("the domain name is required"));
            }
        },
    };

    let domain_name = target_domain.clone();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let existing = pangolin_core::db::get_domain(db, &domain_name)?;
            let created = existing.is_none();

            if created && !pangolin_core::is_valid_domain(&domain_name) {
                return Ok(Err(ApiError::internal(format!(
                    "'{domain_name}' is not a valid domain name"
                ))));
            }

            let stored_site = existing.as_ref().map(|d| d.site_name.clone());
            let site_name = match body.string("site_name") {
                Some(value) if !value.is_empty() => value,
                Some(_) | None => stored_site.unwrap_or_default(),
            };
            if site_name.is_empty() {
                return Ok(Err(ApiError::internal("the domain site_name is required")));
            }

            let enabled = body
                .bool("enabled")
                .unwrap_or_else(|| existing.as_ref().map(|d| d.enabled).unwrap_or(true));
            let auto_issue = body
                .bool("auto_issue")
                .unwrap_or_else(|| existing.as_ref().map(|d| d.auto_issue).unwrap_or(false));

            let mut dns_provider = existing.as_ref().and_then(|d| d.dns_provider.clone());
            if let Some(value) = body.nullable_string("dns_provider") {
                match value {
                    None => dns_provider = None,
                    Some(raw) => {
                        let trimmed = raw.trim();
                        dns_provider = if trimmed.is_empty() {
                            None
                        } else {
                            Some(trimmed.to_string())
                        };
                    }
                }
            }

            let mut challenge_kind = existing.as_ref().and_then(|d| d.challenge_kind);
            let mut challenge_kind_supplied = false;
            if let Some(value) = body.nullable_string("challenge_kind") {
                match value {
                    None => {
                        challenge_kind = None;
                        challenge_kind_supplied = true;
                    }
                    Some(raw) => match parse_challenge_kind(&raw) {
                        Ok(kind) => {
                            challenge_kind = kind;
                            challenge_kind_supplied = true;
                        }
                        Err(e) => warn_ignored("domains", "challenge_kind", e),
                    },
                }
            }

            if domain_name.starts_with("*.") {
                if dns_provider.is_none() {
                    if let Some(stored) = existing.as_ref().and_then(|d| d.dns_provider.clone()) {
                        warn_ignored(
                            "domains",
                            "dns_provider",
                            "a wildcard domain needs a DNS provider",
                        );
                        dns_provider = Some(stored);
                    } else {
                        return Ok(Err(ApiError::internal(
                            "a wildcard domain needs a DNS provider",
                        )));
                    }
                }
                if challenge_kind_supplied && matches!(challenge_kind, Some(ChallengeKind::Http01))
                {
                    warn_ignored(
                        "domains",
                        "challenge_kind",
                        "a wildcard domain cannot use http-01",
                    );
                    challenge_kind = match existing.as_ref().and_then(|d| d.challenge_kind) {
                        Some(ChallengeKind::Http01) => None,
                        other => other,
                    };
                }
            }

            let domain = Domain {
                domain: domain_name.clone(),
                site_name,
                enabled,
                auto_issue,
                dns_provider,
                challenge_kind,
                created_at: existing
                    .as_ref()
                    .map(|d| d.created_at)
                    .unwrap_or_else(chrono::Utc::now),
            };

            pangolin_core::db::upsert_domain(db, &domain)?;
            Ok(Ok((created, domain)))
        })
        .await;
    match outcome {
        Ok(Ok((created, domain))) => {
            ctx.state.app.reload_indexes().await;
            ApiResponse::json_of(if created { 201 } else { 200 }, &domain)
        }
        Ok(Err(e)) => ApiResponse::error(&e),
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

/// `DELETE /api/v1/domains/{domain}` — idempotent.
pub async fn delete_domain(ctx: &Ctx<'_>, domain: &str) -> ApiResponse {
    {
        let key = domain.to_string();
        let _ = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::delete_domain(db, &key))
            .await;
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(
        200,
        &serde_json::json!({ "domain": domain, "deleted": true }),
    )
}

// ── DNS providers ───────────────────────────────────────────────────────

/// `POST /api/v1/dns_providers` — create or replace, keyed by the name.
pub async fn create_dns_provider(ctx: &Ctx<'_>) -> ApiResponse {
    write_dns_provider(ctx, None).await
}

/// `PUT /api/v1/dns_providers/{name}` — create or replace, keyed by the path.
pub async fn update_dns_provider(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    write_dns_provider(ctx, Some(name)).await
}

async fn write_dns_provider(ctx: &Ctx<'_>, path_name: Option<&str>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "dns_providers") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&[
        "name",
        "kind",
        "enabled",
        "api_token",
        "access_key_id",
        "access_key_secret",
        "region",
        "secret_id",
        "secret_key",
    ]);

    let name = match path_name {
        Some(name) => name.to_string(),
        None => match body.string("name") {
            Some(name) if !name.is_empty() => name,
            _ => {
                return ApiResponse::error(&ApiError::internal(
                    "the DNS provider name is required",
                ));
            }
        },
    };

    let provider_name = name.clone();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let existing = pangolin_core::db::get_dns_provider(db, &provider_name)?;
            let created = existing.is_none();

            let kind = match body.string("kind") {
                None => existing.as_ref().map(|p| p.kind),
                Some(raw) => match raw.parse::<DnsProviderKind>() {
                    Ok(kind) => Some(kind),
                    Err(e) => {
                        warn_ignored("dns_providers", "kind", e);
                        existing.as_ref().map(|p| p.kind)
                    }
                },
            };
            let Some(kind) = kind else {
                return Ok(Err(ApiError::internal(
                    "the DNS provider kind is required for a new credential",
                )));
            };

            let enabled = body
                .bool("enabled")
                .unwrap_or_else(|| existing.as_ref().map(|p| p.enabled).unwrap_or(true));

            let mut params = HashMap::new();
            params.insert("kind".to_string(), kind.to_string());
            for key in [
                "api_token",
                "access_key_id",
                "access_key_secret",
                "region",
                "secret_id",
                "secret_key",
            ] {
                if let Some(value) = body.string(key) {
                    params.insert(key.to_string(), value);
                }
            }
            let parsed = match admin::routes::dns::mutate::parse_dns_provider_form(
                &params,
                &provider_name,
                existing.as_ref(),
                admin::i18n::Lang::En,
            ) {
                Ok(parsed) => parsed,
                Err(msg) => {
                    if let Some(stored) = existing.as_ref() {
                        // A field that cannot be applied safely keeps the stored
                        // value (issue #453): a kind change without the new
                        // kind's credentials leaves the stored kind and blob alone.
                        warn_ignored(
                            "dns_providers",
                            "kind",
                            format!("the credential could not be produced: {msg}"),
                        );
                        admin::routes::dns::mutate::DnsProviderForm {
                            name: provider_name.clone(),
                            kind: stored.kind,
                            enabled: stored.enabled,
                            config: stored.config.clone(),
                        }
                    } else {
                        log::warn!(
                            "api: the DNS provider '{provider_name}' could not be produced: {msg}"
                        );
                        return Ok(Err(ApiError::internal(format!(
                            "the DNS provider '{provider_name}' could not be produced: {msg}"
                        ))));
                    }
                }
            };
            let now = chrono::Utc::now();
            let provider = pangolin_core::types::DnsProvider {
                name: provider_name.clone(),
                kind: parsed.kind,
                enabled,
                config: parsed.config,
                created_at: existing.as_ref().map(|p| p.created_at).unwrap_or(now),
                updated_at: now,
            };
            pangolin_core::db::upsert_dns_provider(db, &provider)?;
            Ok(Ok((created, provider)))
        })
        .await;
    match outcome {
        Ok(Ok((created, provider))) => {
            ctx.state.app.reload_indexes().await;
            let status = if created {
                201
            } else {
                log::info!("api: the DNS provider '{}' was replaced", provider.name);
                200
            };
            ApiResponse::json_of(status, &crate::dto::views::DnsProviderView::of(&provider))
        }
        Ok(Err(e)) => ApiResponse::error(&e),
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

/// `DELETE /api/v1/dns_providers/{name}` — idempotent.
pub async fn delete_dns_provider(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    {
        let key = name.to_string();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::delete_dns_provider_txn(db, &key))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(200, &serde_json::json!({ "name": name, "deleted": true }))
}

// ── Tunnel nodes ────────────────────────────────────────────────────────

/// Turn a tunnel-name validation failure into the API's English
/// message (the admin form renders the same rule through its i18n
/// catalog).
fn tun_name_error(err: admin::routes::tun::helpers::TunNameError) -> ApiError {
    let message = match err {
        admin::routes::tun::helpers::TunNameError::Required => "the tunnel name is required",
        admin::routes::tun::helpers::TunNameError::TooLong => "the tunnel name is too long",
        admin::routes::tun::helpers::TunNameError::Charset => {
            "the tunnel name may contain only letters, digits, '_' and '-'"
        }
    };
    ApiError::internal(message)
}

/// Parse the tunnel's expiry: RFC-3339 or the admin form's
/// `YYYY-MM-DDTHH:MM` spelling. An empty string clears the expiry.
fn parse_tun_expiry(raw: &str) -> Result<Option<chrono::DateTime<chrono::Utc>>, String> {
    let value = raw.trim();
    if value.is_empty() {
        return Ok(None);
    }
    if let Ok(dt) = chrono::DateTime::parse_from_rfc3339(value) {
        return Ok(Some(dt.with_timezone(&chrono::Utc)));
    }
    if let Ok(naive) = chrono::NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M") {
        return Ok(Some(chrono::DateTime::from_naive_utc_and_offset(
            naive,
            chrono::Utc,
        )));
    }
    Err(format!("'{value}' is not an RFC-3339 timestamp"))
}

/// `POST /api/v1/tun` — overwrite by name.
pub async fn create_tun(ctx: &Ctx<'_>) -> ApiResponse {
    write_tun(ctx, None).await
}

/// `PUT /api/v1/tun/{name}` — create or overwrite by name.
pub async fn update_tun(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    write_tun(ctx, Some(name)).await
}

async fn write_tun(ctx: &Ctx<'_>, path_name: Option<&str>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "tun") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&["name", "token", "enabled", "expires_at"]);

    let name = match path_name {
        Some(name) => name.to_string(),
        None => match body.string("name") {
            Some(name) if !name.is_empty() => name,
            _ => return ApiResponse::error(&ApiError::internal("the tunnel name is required")),
        },
    };

    let tun_name = name.clone();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let existing = pangolin_core::db::get_tun(db, &tun_name)?;
            let created = existing.is_none();

            if created && let Err(e) = admin::routes::tun::helpers::validate_tun_name(&tun_name) {
                return Ok(Err(tun_name_error(e)));
            }

            let mut tun = match existing {
                Some(tun) => tun,
                None => pangolin_core::types::Tun {
                    name: tun_name.clone(),
                    token: None,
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
            };

            let mut returned_token: Option<String> = None;
            if let Some(raw) = body.string("token")
                && !raw.is_empty()
            {
                tun.token = Some(raw.clone());
                tun.token_hash = None;
                returned_token = Some(raw);
            }
            if let Some(enabled) = body.bool("enabled") {
                tun.enabled = enabled;
            }
            if let Some(raw) = body.nullable_string("expires_at")
                && let Some(raw) = raw
            {
                match parse_tun_expiry(&raw) {
                    Ok(expiry) => tun.expires_at = expiry,
                    Err(e) => warn_ignored("tun", "expires_at", e),
                }
            }

            if created && tun.token.as_deref().unwrap_or("").is_empty() {
                match admin::routes::tun::helpers::generate_token() {
                    Ok(token) => {
                        tun.token = Some(token.clone());
                        tun.token_hash = None;
                        returned_token = Some(token);
                    }
                    Err(e) => {
                        return Ok(Err(ApiError::internal(format!(
                            "the token could not be generated: {e}"
                        ))));
                    }
                }
            }

            pangolin_core::db::upsert_tun(db, &tun)?;
            Ok(Ok((created, tun, returned_token)))
        })
        .await;
    match outcome {
        Ok(Ok((created, tun, returned_token))) => {
            ctx.state.app.reload_indexes().await;
            let view = crate::dto::views::TunView::of(&tun);
            let mut body_json = serde_json::json!({ "tun": view });
            if let Some(token) = returned_token {
                body_json["token"] = serde_json::Value::String(token);
            }
            ApiResponse::json_of(if created { 201 } else { 200 }, &body_json)
        }
        Ok(Err(e)) => ApiResponse::error(&e),
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

/// `DELETE /api/v1/tun/{name}` — idempotent.
pub async fn delete_tun(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    {
        let key = name.to_string();
        let _ = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::delete_tun(db, &key))
            .await;
    }
    ApiResponse::json_of(200, &serde_json::json!({ "name": name, "deleted": true }))
}

// ── IP rules ────────────────────────────────────────────────────────────

/// `POST /api/v1/ip_rules` — overwrite by natural key.
pub async fn create_ip_rule(ctx: &Ctx<'_>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "ip_rules") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&["scope", "kind", "cidr", "note"]);

    let scope = body
        .string("scope")
        .unwrap_or_else(|| pangolin_core::ratelimit::GLOBAL_SCOPE.to_string());
    let Some(kind) = body.string("kind").and_then(|raw| RuleKind::parse(&raw)) else {
        log::warn!("api: ip_rules write has a missing or invalid kind");
        return ApiResponse::error(&ApiError::internal(
            "the IP rule kind is required and must be whitelist or blacklist",
        ));
    };
    let raw_cidr = match body.string("cidr") {
        Some(raw) if !raw.trim().is_empty() => raw,
        _ => {
            log::warn!("api: ip_rules write has a missing cidr");
            return ApiResponse::error(&ApiError::internal("the IP rule cidr is required"));
        }
    };
    let cidr = match pangolin_core::cidr::normalize_cidr(&raw_cidr) {
        Ok(cidr) => cidr,
        Err(e) => {
            log::warn!("api: ip_rules write has an invalid cidr: {e}");
            return ApiResponse::error(&ApiError::internal(format!(
                "the IP rule cidr is invalid: {e}"
            )));
        }
    };
    let id = admin::routes::ratelimit::rule_id(&scope, kind, &cidr);
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let existing = pangolin_core::db::get_ip_rule(db, &id)?;
            let existed = existing.is_some();
            let note = match body.nullable_string("note") {
                None => existing.as_ref().and_then(|rule| rule.note.clone()),
                Some(None) => None,
                Some(Some(raw)) if raw.is_empty() => None,
                Some(Some(raw)) => Some(raw),
            };
            let rule = pangolin_core::ratelimit::IpRule {
                id: id.clone(),
                scope,
                kind,
                cidr,
                note,
                created_at: existing
                    .as_ref()
                    .map(|rule| rule.created_at)
                    .unwrap_or_else(chrono::Utc::now),
            };
            pangolin_core::db::upsert_ip_rule(db, &rule)?;
            Ok((existed, rule))
        })
        .await;
    match outcome {
        Ok((existed, rule)) => {
            ctx.state.app.reload_indexes().await;
            ApiResponse::json_of(if existed { 200 } else { 201 }, &rule)
        }
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

/// `DELETE /api/v1/ip_rules/{id}` — idempotent.
pub async fn delete_ip_rule(ctx: &Ctx<'_>, id: &str) -> ApiResponse {
    {
        let key = id.to_string();
        let _ = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::delete_ip_rule(db, &key))
            .await;
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(200, &serde_json::json!({ "id": id, "deleted": true }))
}

// ── The per-site rate limits ────────────────────────────────────────────

/// `PUT /api/v1/site_rate_limits/{site}` — merge onto the stored policy.
pub async fn put_site_rate_limit(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "site_rate_limits") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    let key = site.to_string();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let stored = pangolin_core::db::get_site_rate_limit(db, &key)?;
            let mut policy = stored.unwrap_or_default();
            apply_rate_limit_fields(&body, &mut policy);
            pangolin_core::db::upsert_site_rate_limit(db, &key, &policy)?;
            Ok(policy)
        })
        .await;
    match outcome {
        Ok(policy) => {
            ctx.state.app.reload_indexes().await;
            ApiResponse::json_of(
                200,
                &crate::dto::views::SiteRateLimitView {
                    site_name: site.to_string(),
                    policy,
                },
            )
        }
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

/// `DELETE /api/v1/site_rate_limits/{site}` — idempotent.
pub async fn delete_site_rate_limit(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    {
        let key = site.to_string();
        let _ = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::delete_site_rate_limit(db, &key))
            .await;
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(
        200,
        &serde_json::json!({ "site_name": site, "deleted": true }),
    )
}

/// `PUT /api/v1/site_rate_limit_bots/{site}` — replace when usable.
pub async fn put_site_rate_limit_bots(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "site_rate_limit_bots") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&["bots"]);
    let key = site.to_string();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let mut effective = pangolin_core::db::get_site_rate_limit_bots(db, &key)?;
            let mut wrote = false;
            if let Some(ids) = body.string_array("bots") {
                let mut set = BTreeSet::new();
                let mut invalid = None;
                for id in ids {
                    if !pangolin_core::bot::is_safe_bot_id(&id) {
                        invalid = Some(id);
                        break;
                    }
                    set.insert(id);
                }
                match invalid {
                    Some(id) => warn_ignored(
                        "site_rate_limit_bots",
                        "bots",
                        format!("'{id}' is not a valid bot id"),
                    ),
                    None => {
                        pangolin_core::db::set_site_rate_limit_bots(db, &key, &set)?;
                        effective = set;
                        wrote = true;
                    }
                }
            }
            Ok((effective, wrote))
        })
        .await;
    match outcome {
        Ok((effective, wrote)) => {
            if wrote {
                ctx.state.app.reload_indexes().await;
            }
            ApiResponse::json_of(
                200,
                &crate::dto::views::SiteRateLimitBotsView {
                    site_name: site.to_string(),
                    bots: effective.into_iter().collect(),
                },
            )
        }
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

// ── The per-site provider override ──────────────────────────────────────

/// `PUT /api/v1/site_providers/{site}` — merge onto the stored override.
pub async fn put_site_provider(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "site_providers") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    let key = site.to_string();
    let stored_global_provider = ctx.state.app.system_config.load().provider;
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let global_provider = match pangolin_core::db::get_system_config(db) {
                Ok(cfg) => cfg.provider,
                Err(rusqlite::Error::QueryReturnedNoRows) => stored_global_provider,
                Err(e) => return Err(e),
            };
            let mut over = pangolin_core::db::get_site_provider(db, &key)?;
            let stored = over.clone();
            let stored_origin_allow = pangolin_core::db::get_site_origin_allow(db, &key)?;
            let mut origin_allow: Option<Vec<String>> = None;
            apply_provider_fields(&body, &mut over, &mut origin_allow);
            let ranges = origin_allow
                .as_deref()
                .unwrap_or(stored_origin_allow.as_slice());
            reconcile_origin_guard(
                "site_providers",
                &mut over,
                stored.as_ref(),
                global_provider,
                ranges,
            );
            match &over {
                Some(over) => pangolin_core::db::upsert_site_provider(db, &key, over)?,
                None => {
                    pangolin_core::db::delete_site_provider(db, &key)?;
                }
            }
            if let Some(cidrs) = &origin_allow {
                pangolin_core::db::replace_site_origin_allow(db, &key, cidrs)?;
            }
            Ok(over)
        })
        .await;
    match outcome {
        Ok(over) => {
            ctx.state.app.reload_indexes().await;
            match over {
                Some(over) => {
                    ApiResponse::json_of(200, &crate::dto::views::SiteProviderView::of(site, &over))
                }
                None => ApiResponse::json_of(
                    200,
                    &serde_json::json!({ "site_name": site, "provider": null }),
                ),
            }
        }
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

/// `DELETE /api/v1/site_providers/{site}` — idempotent.
pub async fn delete_site_provider(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    {
        let key = site.to_string();
        let _ = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::delete_site_provider(db, &key))
            .await;
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(
        200,
        &serde_json::json!({ "site_name": site, "deleted": true }),
    )
}

// ── The per-site manual ranges ──────────────────────────────────────────

/// `PUT /api/v1/site_origin_allow/{site}` — replace when usable.
pub async fn put_site_origin_allow(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "site_origin_allow") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&["cidrs"]);
    let key = site.to_string();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let mut effective = pangolin_core::db::get_site_origin_allow(db, &key)?;
            let mut wrote = false;
            if let Some(list) = body.string_array("cidrs") {
                match normalize_origin_allow(&list) {
                    Ok(cidrs) => {
                        pangolin_core::db::replace_site_origin_allow(db, &key, &cidrs)?;
                        effective = cidrs;
                        wrote = true;
                    }
                    Err(e) => warn_ignored("site_origin_allow", "cidrs", e),
                }
            }
            Ok((effective, wrote))
        })
        .await;
    match outcome {
        Ok((effective, wrote)) => {
            if wrote {
                ctx.state.app.reload_indexes().await;
            }
            ApiResponse::json_of(
                200,
                &crate::dto::views::SiteOriginAllowView {
                    site_name: site.to_string(),
                    cidrs: effective,
                },
            )
        }
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

// ── The singletons ──────────────────────────────────────────────────────

/// Whether a header name is usable: empty clears it; a non-empty value
/// must be a valid HTTP header name.
fn resolve_header_field(body: &ContentBody, key: &str, stored: Option<String>) -> Option<String> {
    let Some(value) = body.nullable_string(key) else {
        return stored;
    };
    let raw = value?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if http::HeaderName::from_bytes(trimmed.as_bytes()).is_err() {
        warn_ignored(
            body.resource,
            key,
            format!("'{trimmed}' is not a valid HTTP header name"),
        );
        return stored;
    }
    Some(trimmed.to_string())
}

/// `PUT /api/v1/system_config` — merge onto the stored configuration.
pub async fn put_system_config(ctx: &Ctx<'_>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "system_config") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&[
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
    ]);
    let fallback = ctx.state.app.system_config.load_full();
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let current = match pangolin_core::db::get_system_config(db) {
                Ok(cfg) => cfg,
                Err(rusqlite::Error::QueryReturnedNoRows) => (*fallback).clone(),
                Err(e) => return Err(e),
            };

            let mut provider = current.provider;
            if let Some(raw) = body.string("provider") {
                match raw.parse::<ProviderKey>() {
                    Ok(parsed) => provider = parsed,
                    Err(e) => warn_ignored("system_config", "provider", e),
                }
            }
            let pgl_headers_enabled = body
                .bool("pgl_headers_enabled")
                .unwrap_or(current.pgl_headers_enabled);
            let client_ip_header =
                resolve_header_field(&body, "client_ip_header", current.client_ip_header.clone());
            let client_country_header = resolve_header_field(
                &body,
                "client_country_header",
                current.client_country_header.clone(),
            );
            let client_region_header = resolve_header_field(
                &body,
                "client_region_header",
                current.client_region_header.clone(),
            );
            let mut origin_guard_enabled = body
                .bool("origin_guard_enabled")
                .unwrap_or(current.origin_guard_enabled);

            let retention = |key: &str, stored: u32| -> u32 {
                let Some(value) = body.u32(key) else {
                    return stored;
                };
                if value > admin::routes::system::MAX_RETENTION_DAYS {
                    warn_ignored(
                        "system_config",
                        key,
                        format!(
                            "{value} is more than the maximum of {} days",
                            admin::routes::system::MAX_RETENTION_DAYS
                        ),
                    );
                    stored
                } else {
                    value
                }
            };
            let log_access_retention_days = retention(
                "log_access_retention_days",
                current.log_access_retention_days,
            );
            let log_bot_retention_days =
                retention("log_bot_retention_days", current.log_bot_retention_days);
            let log_referer_retention_days = retention(
                "log_referer_retention_days",
                current.log_referer_retention_days,
            );
            let log_process_retention_days = retention(
                "log_process_retention_days",
                current.log_process_retention_days,
            );

            let log_cleanup_interval_secs = match body.unsigned("log_cleanup_interval_secs") {
                None => current.log_cleanup_interval_secs,
                Some(value) => {
                    let min = admin::routes::system::MIN_CLEANUP_INTERVAL_SECS;
                    let max = admin::routes::system::MAX_CLEANUP_INTERVAL_SECS;
                    if value != 0 && value < min {
                        warn_ignored(
                            "system_config",
                            "log_cleanup_interval_secs",
                            format!("{value} is below the minimum of {min} seconds"),
                        );
                        current.log_cleanup_interval_secs
                    } else if value > max {
                        warn_ignored(
                            "system_config",
                            "log_cleanup_interval_secs",
                            format!("{value} is above the maximum of {max} seconds"),
                        );
                        current.log_cleanup_interval_secs
                    } else {
                        value
                    }
                }
            };

            // The global origin guard cannot run without published or manual
            // ranges. A field that would create the conflict keeps its stored
            // value instead of rejecting the whole write.
            if origin_guard_enabled && pangolin_core::provider::spec(provider).ranges.is_none() {
                if origin_guard_enabled != current.origin_guard_enabled {
                    warn_ignored(
                        "system_config",
                        "origin_guard_enabled",
                        "the provider publishes no source-IP ranges",
                    );
                    origin_guard_enabled = current.origin_guard_enabled;
                } else if provider != current.provider {
                    warn_ignored(
                        "system_config",
                        "provider",
                        "the provider publishes no source-IP ranges for the enabled origin guard",
                    );
                    provider = current.provider;
                }
            }

            let cfg = pangolin_core::SystemConfig {
                provider,
                pgl_headers_enabled,
                client_ip_header,
                client_country_header,
                client_region_header,
                origin_guard_enabled,
                log_access_retention_days,
                log_bot_retention_days,
                log_referer_retention_days,
                log_process_retention_days,
                log_cleanup_interval_secs,
                revision: 0,
                synced_revision: 0,
                updated_at: chrono::Utc::now(),
            };
            pangolin_core::db::update_system_config(
                db,
                &cfg,
                pangolin_core::ConfigWriteSource::Dashboard,
            )
        })
        .await;
    let written = match outcome {
        Ok(written) => written,
        Err(e) => return ApiResponse::error(&read::database_error(e)),
    };
    ctx.state.app.reload_indexes().await;
    ctx.state.app.signal_log_retention();
    ApiResponse::json_of(200, &written)
}

/// `PUT /api/v1/badbots_config` — merge onto the stored configuration.
pub async fn put_badbots_config(ctx: &Ctx<'_>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "badbots_config") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&[
        "enabled",
        "evidence_policy",
        "abuseipdb_api_key",
        "crowdsec_api_key",
    ]);
    let outcome = ctx
        .state
        .app
        .with_db_res(move |db| {
            let current = pangolin_core::db::get_badbots_config(db)?;

            let enabled = body.bool("enabled").unwrap_or(current.enabled);
            let evidence_policy = match body.string("evidence_policy") {
                None => current.evidence_policy,
                Some(raw) => match pangolin_core::BadbotsEvidencePolicy::parse(&raw) {
                    Some(policy) => policy,
                    None => {
                        warn_ignored(
                            "badbots_config",
                            "evidence_policy",
                            format!("unknown policy '{raw}'"),
                        );
                        current.evidence_policy
                    }
                },
            };

            fn resolve_credential(
                body: &ContentBody,
                key: &str,
                stored: Option<String>,
            ) -> Option<String> {
                match body.nullable_string(key) {
                    None => stored,
                    Some(None) => None,
                    Some(Some(raw)) => {
                        let trimmed = raw.trim();
                        if trimmed.is_empty() {
                            stored
                        } else {
                            Some(trimmed.to_string())
                        }
                    }
                }
            }
            let abuseipdb_api_key = resolve_credential(
                &body,
                "abuseipdb_api_key",
                current.abuseipdb_api_key.clone(),
            );
            let crowdsec_api_key =
                resolve_credential(&body, "crowdsec_api_key", current.crowdsec_api_key.clone());

            let cfg = pangolin_core::BadbotsSettings {
                enabled,
                evidence_policy,
                abuseipdb_api_key,
                crowdsec_api_key,
                revision: 0,
                synced_revision: 0,
                updated_at: chrono::Utc::now(),
            };
            pangolin_core::db::update_badbots_config(
                db,
                &cfg,
                pangolin_core::ConfigWriteSource::Dashboard,
            )
        })
        .await;
    let written = match outcome {
        Ok(written) => written,
        Err(e) => return ApiResponse::error(&read::database_error(e)),
    };
    ctx.state.app.rebuild_badbots().await;
    let view = crate::dto::views::BadbotsSettingsView::from(&written);
    ApiResponse::json_of(200, &view)
}

// ── The sync state (issue #453) ─────────────────────────────────────────

/// `PUT /api/v1/sync_state` — persist the console's epoch and version.
///
/// Both values are stored verbatim; the node never parses or compares
/// them. A missing or non-string field is stored as an empty string
/// and still answers 200.
pub async fn put_sync_state(ctx: &Ctx<'_>) -> ApiResponse {
    let body = match ContentBody::parse(ctx, "sync_state") {
        Ok(body) => body,
        Err(e) => return ApiResponse::error(&e),
    };
    body.ignore_unknown(&["sync_epoch", "sync_version"]);
    let sync_epoch = body.string("sync_epoch").unwrap_or_default();
    let sync_version = body.string("sync_version").unwrap_or_default();
    let epoch_for_db = sync_epoch.clone();
    let version_for_db = sync_version.clone();
    let written = ctx
        .state
        .app
        .with_db_res(move |db| {
            pangolin_core::db::set_sync_state(db, &epoch_for_db, &version_for_db)
        })
        .await;
    match written {
        Ok(()) => ApiResponse::json_of(
            200,
            &serde_json::json!({
                "sync_epoch": sync_epoch,
                "sync_version": sync_version,
            }),
        ),
        Err(e) => ApiResponse::error(&read::database_error(e)),
    }
}

// ── The certificates (issue #371) ───────────────────────────────────────

/// The body of `PUT /api/v1/certs/{domain}`.
///
/// The body carries the **blob** and nothing else: the SAN list, the
/// expiry and the issuance time are parsed from the leaf certificate
/// by the node, so a KynoCDN Console cannot talk the node into believing
/// something the material does not say.
#[derive(Debug, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct CertInstallDto {
    /// The private key PEM followed by the certificate chain.
    blob: String,
}

/// Whether the KynoCDN Console manages this node.
///
/// The switch decides whether a certificate may be handed down at all:
/// a node the console does not manage issues its certificates itself
/// and refuses a certificate the console pushes (issue #423).
async fn console_enabled(ctx: &Ctx<'_>) -> bool {
    ctx.state
        .app
        .with_db_or(|db| pangolin_core::db::get_api_config(db).unwrap_or(None))
        .await
        .is_some_and(|row| row.console_enabled)
}

/// `PUT /api/v1/certs/{domain}` — install (or overwrite) a certificate.
///
/// The installation **overwrites** the certificate the node holds: one
/// fleet, one certificate. The node validates the material first — the
/// private key has to belong to the leaf certificate, the leaf's SANs
/// have to cover the identifier, and the certificate must not be
/// expired. A material that fails the check changes nothing on the
/// node.
pub async fn put_cert(ctx: &Ctx<'_>, domain: &str) -> ApiResponse {
    // A node the console does not manage issues its own certificates:
    // it has no fleet to share them with, and a pushed certificate
    // would silently replace a local one.
    if !console_enabled(ctx).await {
        return ApiResponse::error(&ApiError::conflict(
            "cert_mode_local",
            "the KynoCDN Console does not manage this node, so it does not accept \
             certificates pushed from the console",
        ));
    }

    let dto: CertInstallDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };

    let Some(provider) = ctx.state.app.cert_provider().await else {
        return ApiResponse::error(&ApiError::internal(
            "this node has no certificate provider installed",
        ));
    };

    let request = pangolin_core::CertInstall {
        domain: domain.to_string(),
        blob: dto.blob,
    };
    match provider.install_cert(&request).await {
        Ok(view) => ApiResponse::json_of(200, &view),
        Err(pangolin_core::CertError::Invalid(message)) => {
            ApiResponse::error(&ApiError::unprocessable("cert_invalid", message, None))
        }
        Err(pangolin_core::CertError::WrongMode(message)) => {
            ApiResponse::error(&ApiError::conflict("cert_mode_local", message))
        }
        Err(pangolin_core::CertError::Storage(message)) => ApiResponse::error(&ApiError::internal(
            format!("the certificate could not be stored: {message}"),
        )),
    }
}

/// `DELETE /api/v1/certs/{domain}` — withdraw a certificate.
///
/// Idempotent: withdrawing a certificate the node does not hold is not
/// an error — the KynoCDN Console must not have to know whether the node got
/// the first message.
pub async fn delete_cert(ctx: &Ctx<'_>, domain: &str) -> ApiResponse {
    let Some(provider) = ctx.state.app.cert_provider().await else {
        return ApiResponse::error(&ApiError::internal(
            "this node has no certificate provider installed",
        ));
    };
    match provider.remove_cert(domain).await {
        Ok(()) => ApiResponse::json_of(
            200,
            &serde_json::json!({
                "status": "ok",
                "domain": domain,
            }),
        ),
        Err(e) => ApiResponse::error(&ApiError::internal(format!(
            "the certificate could not be withdrawn: {e}"
        ))),
    }
}

// ── The peer blocks (issue #437) ────────────────────────────────────────

/// The most peer blocks one dispatch may carry.
///
/// The body is the console's set of *changes*, so a batch is normally
/// small — the reporter sends at most 200 entries per batch. The cap
/// is what keeps a single frame from asking the node to allocate an
/// unbounded amount of memory.
const MAX_PEER_BLOCK_BATCH: usize = 4096;

/// The error code of a refused peer block.
///
/// The batch is refused **whole**: a body with one malformed address
/// applies none of its entries, so the console never has to reason
/// about a half-applied dispatch.
fn peer_block_invalid(field: &str, message: impl Into<String>) -> ApiError {
    ApiError::unprocessable("peer_block_invalid", message, Some(field))
}

/// `POST /api/v1/peer_blocks` — a batch upsert.
///
/// The dispatch is **incremental**: only the entries in the body are
/// touched, and the node's other peer blocks are left alone. The
/// answer is the node's current peer blocks, in the same shape the
/// `GET` returns — so the console can reconcile against it without a
/// second round trip.
pub async fn upsert_peer_blocks(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: PeerBlockBatchDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };

    if dto.blocks.len() > MAX_PEER_BLOCK_BATCH {
        return ApiResponse::error(&peer_block_invalid(
            "blocks",
            format!(
                "a dispatch carries at most {MAX_PEER_BLOCK_BATCH} peer blocks, got {}",
                dto.blocks.len()
            ),
        ));
    }

    // The whole batch is validated **before** any of it is applied: a
    // body with one malformed address must not leave the store half
    // updated.
    let mut parsed: Vec<PeerBlockRequest> = Vec::with_capacity(dto.blocks.len());
    for (index, block) in dto.blocks.iter().enumerate() {
        let field = |name: &str| format!("blocks[{index}].{name}");

        let ip = match block.ip.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => match raw.parse::<std::net::IpAddr>() {
                Ok(ip) => ip,
                Err(_) => {
                    return ApiResponse::error(&peer_block_invalid(
                        &field("ip"),
                        format!("{raw:?} is not a client address"),
                    ));
                }
            },
            _ => {
                return ApiResponse::error(&peer_block_invalid(
                    &field("ip"),
                    "the client address is missing",
                ));
            }
        };
        let site = match block.site.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => raw.to_string(),
            _ => {
                return ApiResponse::error(&peer_block_invalid(
                    &field("site"),
                    "the site is missing",
                ));
            }
        };
        let expires_at = match block.expires_at.as_deref().map(str::trim) {
            Some(raw) if !raw.is_empty() => match chrono::DateTime::parse_from_rfc3339(raw) {
                Ok(at) => at.with_timezone(&chrono::Utc),
                Err(e) => {
                    return ApiResponse::error(&peer_block_invalid(
                        &field("expires_at"),
                        format!("{raw:?} is not an RFC-3339 timestamp: {e}"),
                    ));
                }
            },
            _ => {
                return ApiResponse::error(&peer_block_invalid(
                    &field("expires_at"),
                    "the end of the lease is missing",
                ));
            }
        };
        parsed.push(PeerBlockRequest {
            ip,
            site,
            expires_at,
            status: block.status.unwrap_or(429),
            source_node: block.source_node.clone(),
        });
    }

    let store = ctx.state.app.rate_limiter.peer_blocks();
    // The whole batch is **one** write: the store copies its map once
    // and swaps it once, so a dispatch of N blocks costs one copy of
    // the map and not N.
    //
    // The lease is clamped by the store: a console must not be able
    // to pin a client address on a node for ever.
    let blocks = parsed.into_iter().map(|request| {
        pangolin_core::peer_blocks::PeerBlock::new(
            request.ip,
            request.site,
            request.expires_at,
            request.status,
            request.source_node,
        )
    });
    store.extend(blocks);
    ApiResponse::json_of(200, &read::peer_block_views(store))
}

/// One validated peer block of a batch.
struct PeerBlockRequest {
    ip: std::net::IpAddr,
    site: String,
    expires_at: chrono::DateTime<chrono::Utc>,
    status: u16,
    source_node: Option<String>,
}

/// `DELETE /api/v1/peer_blocks/{site}/{ip}` — revoke one peer block.
///
/// The revoke is **idempotent**: revoking a block the node does not
/// hold answers `200` and changes nothing. The console must not have
/// to know whether the node got the first message.
pub async fn delete_peer_block(ctx: &Ctx<'_>, site: &str, ip: &str) -> ApiResponse {
    let Ok(ip) = ip.trim().parse::<std::net::IpAddr>() else {
        return ApiResponse::error(&peer_block_invalid(
            "ip",
            format!("{ip:?} is not a client address"),
        ));
    };
    let store = ctx.state.app.rate_limiter.peer_blocks();
    store.remove(site, ip);
    ApiResponse::json_of(200, &read::peer_block_views(store))
}

// ── The reload ──────────────────────────────────────────────────────────

/// `POST /api/v1/reload` — re-read every index from the database.
pub async fn reload(ctx: &Ctx<'_>) -> ApiResponse {
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(
        200,
        &serde_json::json!({
            "status": "ok",
            "message": "Configuration reloaded successfully.",
        }),
    )
}

#[cfg(test)]
mod tests;

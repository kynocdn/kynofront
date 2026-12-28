//! IP reputation configuration (issue #141).
//!
//! The reputation check is configured in the **database**, not in
//! `ngx.yml`: the only credential it needs is a provider API key, and
//! a key in the configuration file ends up in backups, in a config
//! management system and in a shell history. The settings page and the
//! KynoCDN Console edit the `badbots_config` singleton row, and the
//! gateway rebuilds the library from it.
//!
//! The key fields carry the stored key: the settings page shows it in
//! a masked field the operator can reveal, so a key can be read back
//! instead of being retyped from the provider's console. The masking is
//! a **display** concern — the field submits the true value. An empty
//! field keeps the stored key instead of clearing it, and clearing a
//! key is an explicit action — its own checkbox.
//!
//! A field that still carries what the page rendered is **not** a change:
//! the page also carries that value in a hidden field, and the two
//! together are what tells an untouched field from a typed one. Without
//! that, a page left open while the key was rotated elsewhere would
//! write the old key back the moment the operator saved anything else.
//!
//! The KynoCDN Console writes the row through the other flavour of the
//! parser: it never sees a key, so it can only replace one it was given
//! — and a key it does not mention keeps the stored one.

use std::sync::Arc;

use bytes::Bytes;
use http::{Response, StatusCode};
use http_body_util::Full;
use pangolin_core::{App, BadbotsEvidencePolicy, BadbotsSettings};

use super::helpers::{param_bool, redirect};
use crate::i18n::Lang;

/// Parse the form-encoded body of the reputation form.
///
/// `current` is the stored row: a key field that is empty keeps the
/// stored key, a key field that still carries what the page rendered
/// keeps it as well, and only the matching "clear" checkbox removes it.
/// A field the form does not carry keeps its stored value as well —
/// this is the **merge** flavour, the one the admin form uses.
///
/// The two version counters are left at zero: they are the **write
/// layer's** business — `db::update_badbots_config` decides them and
/// ignores whatever the parser put here (issue #273).
pub fn parse_badbots_form(
    body: &[u8],
    current: &BadbotsSettings,
) -> Result<BadbotsSettings, String> {
    parse_badbots_form_with(body, current, current.evidence_policy, current.enabled)
}

/// Parse the form-encoded body of the reputation form the way the
/// **KynoCDN Console** writes it: the body is the desired state (issue
/// #273).
///
/// A field the body does not mention falls back to its default — the
/// check is on and the evidence bar is `lenient`. The credentials are
/// the exception: a key the body does not mention **keeps the stored
/// one**, because the KynoCDN Console only ever sees *whether* a key is
/// configured and could not restore a key it never read. A key the body
/// does mention replaces the stored one — the console never sends the
/// "rendered" field, so every key it sends counts as a change.
pub fn parse_badbots_form_replaced(
    body: &[u8],
    current: &BadbotsSettings,
) -> Result<BadbotsSettings, String> {
    parse_badbots_form_with(body, current, BadbotsEvidencePolicy::Lenient, true)
}

/// The shared body of the two flavours of the reputation form.
///
/// The two flavours differ in exactly two values — what an omitted
/// field falls back to — and in nothing else, so they share one
/// parser: the **merge** flavour passes the stored values, the
/// **replace** flavour the documented defaults.
///
/// `current` is the stored row. It is the fallback for the
/// credentials in both flavours: a key the body does not mention
/// keeps the stored one — the KynoCDN Console never sees a key, and
/// the admin form's empty field means "keep what is stored".
fn parse_badbots_form_with(
    body: &[u8],
    current: &BadbotsSettings,
    policy_fallback: BadbotsEvidencePolicy,
    enabled_fallback: bool,
) -> Result<BadbotsSettings, String> {
    let policy_raw = super::helpers::require_param(body, "badbots_evidence_policy")
        .unwrap_or_else(|| policy_fallback.as_str().to_string());
    let evidence_policy = BadbotsEvidencePolicy::parse(&policy_raw).ok_or_else(|| {
        format!("Invalid evidence policy '{policy_raw}'. Expected one of: strict, lenient.")
    })?;

    Ok(BadbotsSettings {
        enabled: param_bool(body, "badbots_enabled", enabled_fallback),
        evidence_policy,
        abuseipdb_api_key: api_key(
            body,
            "badbots_abuseipdb_api_key",
            "badbots_abuseipdb_clear",
            "badbots_abuseipdb_key_rendered",
            current.abuseipdb_api_key.clone(),
        ),
        crowdsec_api_key: api_key(
            body,
            "badbots_crowdsec_api_key",
            "badbots_crowdsec_clear",
            "badbots_crowdsec_key_rendered",
            current.crowdsec_api_key.clone(),
        ),
        revision: 0,
        synced_revision: 0,
        updated_at: chrono::Utc::now(),
    })
}

/// The new value of a key field.
///
/// Four rules, in this order:
///
/// * the "clear" checkbox is ticked → the key is removed;
/// * the field carries what the page rendered → the stored key is kept;
/// * the field carries a new value → the key is replaced by it;
/// * the field is empty → the stored key is kept.
///
/// The second rule is what keeps a **stale page** from reverting a key
/// another writer stored in the meantime. The field is prefilled with
/// the stored key, so an untouched field posts the key the page
/// rendered — and a key the operator never touched must not overwrite
/// one that was rotated since the page was rendered. The hidden
/// `rendered_field` carries the value the page rendered, and the
/// comparison is what tells "the operator did not touch it" from "the
/// operator typed this key".
///
/// An empty field counts as empty: it is a stray space in a password
/// input, not an intent to remove the credential. Only the checkbox
/// removes a key.
fn api_key(
    body: &[u8],
    field: &str,
    clear_field: &str,
    rendered_field: &str,
    current: Option<String>,
) -> Option<String> {
    if param_bool(body, clear_field, false) {
        return None;
    }
    match super::helpers::require_param(body, field) {
        Some(value) => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return current;
            }
            // The field still carries what the page rendered: the
            // operator did not touch it, so the stored key stands.
            let rendered = super::helpers::require_param(body, rendered_field).unwrap_or_default();
            if trimmed == rendered.trim() {
                return current;
            }
            Some(trimmed.to_string())
        }
        None => current,
    }
}

/// Persist the settings and rebuild the reputation library.
///
/// The library is rebuilt because a provider key is baked into the
/// instance when it is built: a new key needs a new instance, there is
/// no way to change one in place. The rebuild happens **after** the
/// row is written, so the new instance always carries the stored key.
///
/// The write is a **local** one: the write layer leaves the sync
/// counter alone, so the row counts as drifted from what the
/// KynoCDN Console last pushed (issue #273).
pub async fn save_badbots_settings(app: &Arc<App>, cfg: BadbotsSettings) -> Result<(), String> {
    // The write runs on the blocking pool (issue #254).
    app.with_db_res(move |db| {
        pangolin_core::db::update_badbots_config(db, &cfg, pangolin_core::ConfigWriteSource::Admin)
    })
    .await
    .map_err(|e| format!("Database error: {e}"))?;
    app.rebuild_badbots().await;
    Ok(())
}

/// `POST /settings/badbots` — validate, persist, rebuild, redirect.
///
/// A failure re-renders the settings page with the error message
/// inline, where the operator was, instead of a standalone error
/// page. The page is rendered from the stored row, so the values that
/// were typed but not saved are lost.
///
/// The page comes back on the **reputation** tab (issue #364): the
/// operator stays where the form is.
pub async fn handle_update_badbots(
    app: &Arc<App>,
    csrf: &str,
    body: &[u8],
    lang: Lang,
) -> http::Result<Response<Full<Bytes>>> {
    let current = match app.badbots_settings().await {
        Ok(c) => c,
        Err(e) => {
            return super::settings::render_with_badbots_error(
                app,
                csrf,
                &format!("Reading the current settings failed: {e}"),
                lang,
            )
            .await;
        }
    };
    let parsed = match parse_badbots_form(body, &current) {
        Ok(p) => p,
        Err(msg) => {
            return super::settings::render_with_badbots_error(app, csrf, &msg, lang).await;
        }
    };
    if let Err(msg) = save_badbots_settings(app, parsed).await {
        return super::settings::render_with_badbots_error(app, csrf, &msg, lang).await;
    }
    Ok(redirect("/settings?tab=reputation"))
}

/// `GET /api/badbots/config` — the current settings as JSON.
///
/// The keys are **not** part of the response: only whether a key is
/// configured.
pub async fn handle_get_badbots_config(app: &Arc<App>) -> http::Result<Response<Full<Bytes>>> {
    let settings = match app.badbots_settings().await {
        Ok(s) => s,
        Err(e) => {
            return Response::builder()
                .status(StatusCode::INTERNAL_SERVER_ERROR)
                .header("Content-Type", "application/json")
                .body(Full::new(Bytes::from(
                    serde_json::json!({ "error": format!("reading the settings failed: {e}") })
                        .to_string(),
                )))
                .map_err(|e: http::Error| {
                    log::error!("badbots: building the error response failed: {e}");
                    e
                });
        }
    };
    let body = serde_json::json!({
        "enabled": settings.enabled,
        "evidence_policy": settings.evidence_policy.as_str(),
        "abuseipdb_api_key_configured": settings.abuseipdb_api_key.is_some(),
        "crowdsec_api_key_configured": settings.crowdsec_api_key.is_some(),
        "updated_at": settings.updated_at.to_rfc3339(),
    });
    Response::builder()
        .status(StatusCode::OK)
        .header("Content-Type", "application/json")
        .body(Full::new(Bytes::from(body.to_string())))
}

#[cfg(test)]
mod tests;

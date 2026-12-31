//! Domains POST / DELETE handlers.
//!
//! Behaviour is preserved byte-for-byte from the pre-refactor
//! `routes/domains.rs` — only file layout changed.

use askama::Template;

use crate::i18n::Lang;
use std::sync::Arc;

use bytes::Bytes;
use http::Response;
use http_body_util::Full;

use crate::routes::helpers::parse_form;
use crate::templates::{DomainsEditTemplate, DomainsNewTemplate};
use crate::{App, redirect_response};

use std::collections::HashMap;

use kyno_core::types::{ChallengeKind, Domain};

type Resp = Response<Full<Bytes>>;

/// The parsed contents of a domain form.
///
/// Everything the handler needs to write the domain row.
pub struct DomainForm {
    pub site_name: String,
    pub enabled: bool,
    pub auto_issue: bool,
    pub dns_provider: Option<String>,
    pub challenge_kind: Option<ChallengeKind>,
}

/// Parse and validate a domain form.
///
/// The same parser serves the HTML form and the KynoDash-facing JSON
/// API (issue #185) — a submission the form rejects is rejected here
/// too, with the same message.
///
/// * `domain` — the domain itself: from the form on create, from the
///   path on update. It must be filename-safe on both paths because a
///   stored domain becomes a certificate blob file name.
/// * `existing` — the stored row on update, `None` on create. It
///   decides the defaults of the fields the submission omits.
/// * `dns_provider_exists` — whether a named DNS provider exists; a
///   domain that names one that does not exist is rejected.
pub fn parse_domain_form(
    params: &HashMap<String, String>,
    domain: &str,
    existing: Option<&Domain>,
    dns_provider_exists: &dyn Fn(&str) -> bool,
    lang: Lang,
) -> Result<DomainForm, String> {
    // The domain name is required on create; on update it is the
    // primary key and comes from the path.
    if existing.is_none() && domain.is_empty() {
        return Err(lang.t("domains.error.name_required").into_owned());
    }
    let site_name = match existing {
        Some(e) => params
            .get("site_name")
            .cloned()
            .unwrap_or_else(|| e.site_name.clone()),
        None => params.get("site_name").cloned().unwrap_or_default(),
    };
    if site_name.is_empty() {
        return Err(lang.t("domains.error.select_site").into_owned());
    }
    if !kyno_core::is_filename_safe_domain(domain) {
        // On update the domain is the immutable primary key and the
        // edit form has no field for it; the operator has to delete
        // and recreate the row instead of editing a name.
        let message = if existing.is_some() {
            lang.t("domains.error.invalid_stored_domain")
        } else {
            lang.t("domains.error.invalid_format")
        };
        return Err(message.into_owned());
    }
    let dns_provider = params
        .get("dns_provider")
        .cloned()
        .unwrap_or_default()
        .trim()
        .to_string();
    let dns_provider = if dns_provider.is_empty() {
        None
    } else {
        Some(dns_provider)
    };
    // Per-domain challenge kind (issue #55). The form value is one of
    // `"auto"` (NULL — planner picks), `"http-01"`, `"dns-01"`,
    // `"dns-persist-01"`. Anything else (empty, garbage) is treated
    // as `"auto"` to preserve the legacy behaviour and keep the
    // form forgiving when the dropdown is missing. The mapping
    // is delegated to the canonical `FromStr` impl on
    // `ChallengeKind` so a fourth variant would only need to be
    // added in one place.
    let challenge_kind_raw = params
        .get("challenge_kind")
        .map(String::as_str)
        .unwrap_or("")
        .trim();
    let challenge_kind = challenge_kind_raw.parse::<ChallengeKind>().ok();

    // Wildcard domains must have a DNS association (DNS-01 is the only
    // way to validate `*.example.com`).
    if domain.starts_with("*.") && dns_provider.is_none() {
        return Err(lang.t("domains.error.wildcard_needs_dns").into_owned());
    }
    // Issue #55 / RFC 8555 §8.3: a wildcard SAN cannot be validated
    // with http-01. Reject the combination at save time so the
    // operator sees a clear error before the ACME server refuses.
    // The error message MUST contain the literal "RFC 8555 §8.3" —
    // the planner emits the same string and the admin UI test grep
    // for it.
    if domain.starts_with("*.") && matches!(challenge_kind, Some(ChallengeKind::Http01)) {
        return Err(lang.t("domains.error.wildcard_http01").into_owned());
    }
    // If a DNS provider is referenced, verify it exists.
    if let Some(ref name) = dns_provider
        && !dns_provider_exists(name)
    {
        return Err(lang.tf("domains.error.dns_provider_missing", [("name", name)]));
    }

    // The checkboxes: present ⇒ true, absent ⇒ the stored value (or
    // the documented default on create).
    let enabled = params
        .get("enabled")
        .map(|_| true)
        .unwrap_or_else(|| existing.map(|e| e.enabled).unwrap_or(true));
    let auto_issue = params
        .get("auto_issue")
        .map(|_| true)
        .unwrap_or_else(|| existing.map(|e| e.auto_issue).unwrap_or(false));

    Ok(DomainForm {
        site_name,
        enabled,
        auto_issue,
        dns_provider,
        challenge_kind,
    })
}

/// The values a failed save shows again (issue #426).
///
/// The operator's input is not lost: the typed domain, the chosen
/// options and the source site all come back with the form.
///
/// The checkboxes are stored as *presence*, not as a value: a checked
/// box is a submitted field, an absent one is not. The parser decides
/// what an absent box means — the stored row on an update, the create
/// default on a create — and the re-renders show what the save will
/// apply, so the form never states a state the save ignores.
struct FormValues {
    /// The typed domain.
    domain: String,
    /// The site the form was opened from — the page the operator
    /// returns to after a successful save.
    return_site: Option<String>,
    /// The site's dropdown choice on the unscoped form.
    site_name: String,
    /// Whether the `enabled` checkbox was submitted.
    enabled_present: bool,
    /// Whether the `auto_issue` checkbox was submitted.
    auto_issue_present: bool,
    /// The submitted DNS provider — `None` when the field was not
    /// submitted at all, `Some("")` for "no DNS provider".
    dns_provider: Option<String>,
    /// The submitted challenge kind — `None` when the field was not
    /// submitted at all.
    challenge_kind: Option<String>,
}

impl FormValues {
    /// The values the submitted form carries.
    fn from_params(params: &HashMap<String, String>) -> Self {
        FormValues {
            domain: params.get("domain").cloned().unwrap_or_default(),
            return_site: params
                .get("next_site")
                .cloned()
                .filter(|name| !name.is_empty()),
            site_name: params.get("site_name").cloned().unwrap_or_default(),
            enabled_present: params.contains_key("enabled"),
            auto_issue_present: params.contains_key("auto_issue"),
            dns_provider: params.get("dns_provider").cloned(),
            challenge_kind: params.get("challenge_kind").cloned(),
        }
    }
}

fn ok_html(body: String) -> http::Result<Resp> {
    Ok(Response::builder()
        .status(200)
        .header("Content-Type", "text/html; charset=utf-8")
        .body(Full::new(Bytes::from(body)))
        .expect("response builder for 200 OK should not fail"))
}

/// Where a saved domain sends the operator.
///
/// The source site travels as a **name**, never as a URL: the target
/// is derived from the sites table, so the field cannot be turned into
/// an open redirect (issue #426). A name that matches no site falls
/// back to the global list.
async fn domain_save_target(app: &Arc<App>, next_site: Option<&str>) -> String {
    let Some(name) = next_site else {
        return "/domains".to_string();
    };
    // The read runs on the blocking pool (issue #254).
    let key = name.to_string();
    let exists = app
        .with_db_or(move |db| kyno_core::db::get_site(db, &key).unwrap_or(None).is_some())
        .await;
    if exists {
        format!("/site/{}/domains", urlencoding::encode(name))
    } else {
        "/domains".to_string()
    }
}

pub async fn handle_create(
    app: &Arc<App>,
    body: &[u8],
    csrf: &str,
    lang: Lang,
) -> http::Result<Resp> {
    let params = parse_form(body);
    let domain = params.get("domain").cloned().unwrap_or_default();
    let values = FormValues::from_params(&params);
    // The whole form is validated by one shared parser (issue #185):
    // the JSON API validates through the very same function.
    // The parse reads the DNS providers, so it runs on the blocking
    // pool with the connection in hand (issue #254).
    let domain_for_db = domain.clone();
    let parsed = match app
        .with_db(move |conn| {
            parse_domain_form(
                &params,
                &domain_for_db,
                None,
                &|name| {
                    kyno_core::db::get_dns_provider(conn, name)
                        .unwrap_or(None)
                        .is_some()
                },
                lang,
            )
        })
        .await
    {
        Ok(parsed) => parsed,
        Err(e) => {
            log::warn!("domains: the form could not be parsed: {e}");
            return render_create_page_with_error(
                app,
                &lang.t("domains.error.form_check_failed"),
                csrf,
                &values,
                lang,
            )
            .await;
        }
    };
    let parsed = match parsed {
        Ok(p) => p,
        Err(msg) => {
            return render_create_page_with_error(app, &msg, csrf, &values, lang).await;
        }
    };

    let d = kyno_core::types::Domain {
        domain,
        site_name: parsed.site_name,
        enabled: parsed.enabled,
        auto_issue: parsed.auto_issue,
        dns_provider: parsed.dns_provider,
        challenge_kind: parsed.challenge_kind,
        created_at: chrono::Utc::now(),
    };

    // The write runs on the blocking pool, under one connection: the
    // domain row, its cert placeholder and the link-cache refresh
    // belong to the same write (issue #254).
    let cert_links = app.cert_links.clone();
    let cert_dir = app.cert_manager.cert_dir.clone();
    let result = app
        .with_db_res(move |db| {
            let result = kyno_core::db::upsert_domain(db, &d);
            // Phase-1 lifecycle write (issue #45): an auto-issue domain gets a
            // Pending placeholder row in `certs` immediately, so the dashboard
            // and `/certs` table reflect the operator's intent before the
            // background ACME loop has had a chance to tick. The helper is
            // idempotent — pre-existing rows (Issued, Failed, …) are preserved
            // so the operator's history isn't clobbered by a re-save of the
            // domain form.
            if matches!(result, Ok(())) && d.auto_issue {
                let _ = kyno_core::db::ensure_pending_cert_row(db, &d.domain, &cert_dir);
            }
            // fix/cert_www: refresh the domain → cert link cache. If the
            // upsert succeeded, recompute this domain's link (it may have
            // gained a cert, or the cert it points to may have changed).
            // Failures are logged and ignored — a stale cache entry is
            // recoverable via `load_from_db` at next startup.
            if result.is_ok()
                && let Err(e) = cert_links.relink_for_domain(db, &d.domain)
            {
                log::warn!(
                    "cert_links: relink for {} after create failed: {}",
                    d.domain,
                    e
                );
            }
            result
        })
        .await;

    match result {
        Ok(()) => {
            app.reload_indexes().await;
            // The operator returns to the list the form was opened from
            // (issue #426).
            let target = domain_save_target(app, values.return_site.as_deref()).await;
            Ok(crate::see_other_response(&target))
        }
        Err(e) => {
            render_create_page_with_error(app, &format!("Database error: {e}"), csrf, &values, lang)
                .await
        }
    }
}

/// POST /api/domains/{domain}/edit — update an existing domain's
/// non-PK fields (site_name, enabled, auto_issue, dns_provider).
///
/// Issue #57 lifts the deliberate post-creation immutability of
/// domains. The PK (`domain` itself) is preserved and the existing
/// `created_at` is kept — only the operator-editable fields can change.
/// Validation is copied from `handle_create` so the wildcard
/// (DNS-01) and DNS-provider-exists invariants survive the edit path.
///
/// On success, `reload_indexes().await` fires `dns_change_notify`,
/// waking the `AcmeState` background loop so the cert state machine
/// (Pending/Issuing/Issued/Failed/Skipped) reacts immediately to
/// changes in `enabled` / `auto_issue` / `dns_provider`.
pub async fn handle_update(
    app: &Arc<App>,
    domain: Option<String>,
    body: &[u8],
    csrf: &str,
    lang: Lang,
) -> http::Result<Resp> {
    let Some(domain_pk) = domain else {
        return Ok(crate::not_found(lang, csrf));
    };
    let params = parse_form(body);
    let values = FormValues::from_params(&params);

    // Look up the existing row — 404 if absent. The PK is immutable;
    // we read everything else from the DB and overlay the form fields.
    let existing = {
        // The read runs on the blocking pool (issue #254).
        let key = domain_pk.clone();
        app.with_db_or(move |db| kyno_core::db::get_domain(db, &key).unwrap_or(None))
            .await
    };
    let Some(existing) = existing else {
        return Ok(crate::not_found(lang, csrf));
    };

    // The whole form is validated by one shared parser (issue #185):
    // the JSON API validates through the very same function.
    //
    // The parse reads the DNS providers, so it runs on the blocking
    // pool with the connection in hand (issue #254).
    let domain_for_db = domain_pk.clone();
    let existing_for_db = existing.clone();
    let parsed = match app
        .with_db(move |conn| {
            parse_domain_form(
                &params,
                &domain_for_db,
                Some(&existing_for_db),
                &|name| {
                    kyno_core::db::get_dns_provider(conn, name)
                        .unwrap_or(None)
                        .is_some()
                },
                lang,
            )
        })
        .await
    {
        Ok(parsed) => parsed,
        Err(e) => {
            log::warn!("domains: the form could not be parsed: {e}");
            return render_edit_page_with_error(
                app,
                &domain_pk,
                &lang.t("domains.error.form_check_failed"),
                csrf,
                &existing,
                &values,
                lang,
            )
            .await;
        }
    };
    let parsed = match parsed {
        Ok(p) => p,
        Err(msg) => {
            return render_edit_page_with_error(
                app, &domain_pk, &msg, csrf, &existing, &values, lang,
            )
            .await;
        }
    };

    let updated = kyno_core::types::Domain {
        domain: existing.domain.clone(),
        site_name: parsed.site_name,
        enabled: parsed.enabled,
        auto_issue: parsed.auto_issue,
        dns_provider: parsed.dns_provider,
        challenge_kind: parsed.challenge_kind,
        // PK and created_at are immutable; preserve them.
        created_at: existing.created_at,
    };

    // The write runs on the blocking pool, under one connection: the
    // domain row, its cert placeholder and the link-cache refresh
    // belong to the same write (issue #254).
    let cert_links = app.cert_links.clone();
    let cert_dir = app.cert_manager.cert_dir.clone();
    let result = app
        .with_db_res(move |db| {
            let result = kyno_core::db::upsert_domain(db, &updated);
            // Phase-1 lifecycle write (issue #45): if the operator turned
            // auto-issue on (or left it on) and there's no cert row yet, plant
            // a Pending placeholder so the dashboard reflects intent before
            // the background ACME loop ticks. The helper is idempotent so
            // pre-existing rows (Issued, Failed, …) are preserved.
            if matches!(result, Ok(())) && updated.auto_issue {
                let _ = kyno_core::db::ensure_pending_cert_row(db, &updated.domain, &cert_dir);
            }
            // fix/cert_www: refresh the cert link. See handle_create for
            // the rationale; same warning-on-failure pattern.
            if result.is_ok()
                && let Err(e) = cert_links.relink_for_domain(db, &updated.domain)
            {
                log::warn!(
                    "cert_links: relink for {} after update failed: {}",
                    updated.domain,
                    e
                );
            }
            result
        })
        .await;

    match result {
        Ok(()) => {
            // Wake AcmeState so cert issuance / state transition
            // follows the field change immediately rather than on the
            // next tick.
            app.reload_indexes().await;
            // The operator returns to the list the form was opened from
            // (issue #426).
            let target = domain_save_target(app, values.return_site.as_deref()).await;
            Ok(crate::see_other_response(&target))
        }
        Err(e) => {
            render_edit_page_with_error(
                app,
                &domain_pk,
                &format!("Database error: {e}"),
                csrf,
                &existing,
                &values,
                lang,
            )
            .await
        }
    }
}

/// Re-render the Edit-domain form with an inline error. Mirrors
/// `render_create_page_with_error` but populates the form with the
/// existing row's values (site_name, dns_provider, auto_issue) so the
/// operator doesn't lose their in-flight edits.
async fn render_edit_page_with_error(
    app: &Arc<App>,
    domain_pk: &str,
    error: &str,
    csrf: &str,
    existing: &kyno_core::types::Domain,
    values: &FormValues,
    lang: Lang,
) -> http::Result<Resp> {
    // The reads run on the blocking pool, under one connection
    // (issue #254).
    let (sites, dns_providers) = app
        .with_db_or(|db| {
            (
                kyno_core::db::list_sites(db).unwrap_or_default(),
                kyno_core::db::list_dns_providers(db).unwrap_or_default(),
            )
        })
        .await;
    let html = DomainsEditTemplate {
        sites,
        dns_providers,
        error: Some(error),
        active_nav: "domains",
        preselected_site: Some(existing.site_name.clone()),
        preselected_site_name: Some(existing.site_name.clone()),
        return_site: values.return_site.clone(),
        domain_value: values.domain.clone(),
        dns_provider_value: values
            .dns_provider
            .clone()
            .unwrap_or_else(|| existing.dns_provider.clone().unwrap_or_default()),
        auto_issue_checked: values.auto_issue_present || existing.auto_issue,
        edit_domain: Some(domain_pk.to_string()),
        current_auto_issue: existing.auto_issue,
        enabled_checked: values.enabled_present || existing.enabled,
        challenge_kind_value: values.challenge_kind.clone().unwrap_or_else(|| {
            existing
                .challenge_kind
                .map(|k| k.as_str().to_string())
                .unwrap_or_default()
        }),
        action: "update",
        lang,
    }
    .render()
    .unwrap();
    ok_html(crate::render_with_assets_and_csrf(html, csrf))
}

/// Re-render the New-domain form with an inline error. Uses the new
/// `pages/domains/new.html` template via `DomainsNewTemplate` (rather
/// than the legacy single-struct form). Behaviour matches the
/// pre-refactor: re-fetches sites and DNS providers so the dropdowns
/// are populated, and applies the inline error to the form.
///
/// The operator's input comes back with the form (issue #426): the
/// typed domain, the chosen options and the source site — which stays
/// locked, because the domain belongs to that site.
async fn render_create_page_with_error(
    app: &Arc<App>,
    error: &str,
    csrf: &str,
    values: &FormValues,
    lang: Lang,
) -> http::Result<Resp> {
    // The reads run on the blocking pool, under one connection
    // (issue #254).
    let (sites, dns_providers) = app
        .with_db_or(|db| {
            (
                kyno_core::db::list_sites(db).unwrap_or_default(),
                kyno_core::db::list_dns_providers(db).unwrap_or_default(),
            )
        })
        .await;
    // A source site locks the site field; without one the dropdown
    // stays unlocked and keeps the operator's choice. A source site
    // that names no site locks nothing: the form would point the
    // operator at a page that does not exist (issue #426).
    let source_site = values
        .return_site
        .as_ref()
        .filter(|name| sites.iter().any(|site| &site.name == *name))
        .cloned();
    let (locked_site, selected_site) = match &source_site {
        Some(site) => (Some(site.clone()), Some(site.clone())),
        None => (
            None,
            Some(values.site_name.clone()).filter(|name| !name.is_empty()),
        ),
    };
    let html = DomainsNewTemplate {
        sites,
        dns_providers,
        error: Some(error),
        active_nav: "domains",
        preselected_site: selected_site,
        preselected_site_name: locked_site,
        return_site: source_site,
        domain_value: values.domain.clone(),
        dns_provider_value: values.dns_provider.clone().unwrap_or_default(),
        auto_issue_checked: values.auto_issue_present,
        edit_domain: None,
        current_auto_issue: values.auto_issue_present,
        // `parse_domain_form` reads an absent `enabled` on create as
        // the create default — true — so the form shows the state the
        // save will apply. The parser is shared with the published
        // `/api/v1/` API and is not changed here (issue #426).
        enabled_checked: true,
        challenge_kind_value: values.challenge_kind.clone().unwrap_or_default(),
        action: "create",
        lang,
    }
    .render()
    .unwrap();
    ok_html(crate::render_with_assets_and_csrf(html, csrf))
}

/// DEPRECATED: use `DELETE /api/domains/{domain}` (`api_handle_delete`
/// below). This form-POST handler is kept as a fallback during the
/// migration window (issue #48). All admin UIs now use the
/// `templates/components/_hx_delete_button.html` partial instead.
pub async fn handle_delete(
    app: &Arc<App>,
    domain: Option<String>,
    _csrf: &str,
    _lang: Lang,
) -> http::Result<Resp> {
    if let Some(d) = domain
        && !d.is_empty()
    {
        let key = d.clone();
        let _ = app
            .with_db_res(move |db| kyno_core::db::delete_domain(db, &key))
            .await;
        // fix/cert_www: drop this domain's link from the cache. Any
        // cert row that previously covered it is left in place — the
        // cert may still serve other domains — but this one
        // should no longer claim it.
        app.cert_links.remove_domain(&d);
        app.reload_indexes().await;
    }
    Ok(redirect_response("/domains"))
}

/// HTMX DELETE /api/domains/{domain} — returns an empty 200 body so HTMX
/// (with hx-swap="delete") can drop the row.
pub async fn api_handle_delete(
    app: &Arc<App>,
    domain: String,
    csrf: &str,
    lang: Lang,
) -> http::Result<Resp> {
    if domain.is_empty() {
        return Ok(crate::not_found(lang, csrf));
    }
    let key = domain.clone();
    let _ = app
        .with_db_res(move |db| kyno_core::db::delete_domain(db, &key))
        .await;
    // fix/cert_www: see handle_delete above.
    app.cert_links.remove_domain(&domain);
    app.reload_indexes().await;
    Ok(Response::builder()
        .status(200)
        .header("Content-Type", "text/html; charset=utf-8")
        .body(Full::new(Bytes::new()))
        .unwrap())
}

#[cfg(test)]
mod tests;

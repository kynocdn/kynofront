//! Domains full-page renders.

use askama::Template;
use std::sync::Arc;

use bytes::Bytes;
use http::Response;
use http_body_util::Full;

use crate::App;
use crate::i18n::Lang;
use crate::templates::{
    DomainsEditTemplate, DomainsListTemplate, DomainsNewTemplate, SiteDomainsTemplate,
};

type Resp = Response<Full<Bytes>>;

fn ok_html(body: String) -> http::Result<Resp> {
    Ok(Response::builder()
        .status(200)
        .header("Content-Type", "text/html; charset=utf-8")
        .body(Full::new(Bytes::from(body)))
        .unwrap())
}

/// The shared not-found page, naming the site that is gone.
///
/// The site's own pages say **which** site is missing: a stale link
/// must not read like a mistyped URL (issue #426).
fn site_not_found(lang: Lang, csrf: &str) -> Resp {
    crate::not_found_with(
        lang,
        lang.t("domains.error.site_not_found").into_owned(),
        csrf,
    )
}

pub async fn render(app: &Arc<App>, csrf: &str, lang: Lang) -> http::Result<Resp> {
    // The reads run on the blocking pool, under one connection
    // (issue #254).
    let (domains, sites) = app
        .with_db_or(|db| {
            (
                pangolin_core::db::list_domains(db).unwrap_or_default(),
                pangolin_core::db::list_sites(db).unwrap_or_default(),
            )
        })
        .await;
    let html = DomainsListTemplate {
        domains,
        sites,
        active_nav: "domains",
        lang,
    }
    .render()
    .unwrap();
    ok_html(crate::render_with_assets_and_csrf(html, csrf))
}

/// Render the New-domain page (`GET /domains/new`).
///
/// The optional `site` parameter scopes the form to one site: the
/// site field is locked and every exit path — the back link, the
/// Cancel button and the redirect after a successful save — returns to
/// that site's own domain list (issue #426).
///
/// A name that matches no site answers the shared not-found page: a
/// stale link says so instead of dropping the operator into the
/// unscoped form.
pub async fn render_create_page(
    app: &Arc<App>,
    csrf: &str,
    lang: Lang,
    site: Option<&str>,
) -> http::Result<Resp> {
    // The reads run on the blocking pool, under one connection
    // (issue #254).
    let (sites, dns_providers) = app
        .with_db_or(|db| {
            (
                pangolin_core::db::list_sites(db).unwrap_or_default(),
                pangolin_core::db::list_dns_providers(db).unwrap_or_default(),
            )
        })
        .await;
    let source_site = match site {
        Some(name) => {
            let Some(found) = sites.iter().find(|s| s.name == name) else {
                return Ok(site_not_found(lang, csrf));
            };
            Some(found.name.clone())
        }
        None => None,
    };
    let html = DomainsNewTemplate {
        sites,
        dns_providers,
        error: None,
        active_nav: "domains",
        preselected_site: source_site.clone(),
        preselected_site_name: source_site.clone(),
        return_site: source_site,
        domain_value: String::new(),
        dns_provider_value: String::new(),
        auto_issue_checked: false,
        edit_domain: None,
        current_auto_issue: false,
        enabled_checked: true,
        challenge_kind_value: String::new(),
        action: "create",
        lang,
    }
    .render()
    .unwrap();
    ok_html(crate::render_with_assets_and_csrf(html, csrf))
}

/// Render the Edit-domain page (`GET /domains/{domain}/edit`).
///
/// Issue #57: pre-fills the `DomainsEditTemplate` with the row's
/// current values for all 4 editable fields (site_name, enabled,
/// auto_issue, dns_provider). The PK (`domain`) is rendered read-only
/// in the form via `lock_domain()`; the site dropdown is also locked
/// (we still send the value in a hidden field). Returns 404 if the
/// row doesn't exist.
///
/// The optional `return_site` parameter names the site the form was
/// opened from: the back link, the Cancel button and the redirect
/// after a successful save all point back at that site's domain list
/// (issue #426). It is validated like on the create page: a name that
/// matches no site answers the shared not-found page.
pub async fn render_edit_page(
    app: &Arc<App>,
    domain: Option<String>,
    csrf: &str,
    lang: Lang,
    return_site: Option<&str>,
) -> http::Result<Resp> {
    let Some(domain_pk) = domain else {
        return Ok(crate::not_found(lang, csrf));
    };
    if domain_pk.is_empty() {
        return Ok(crate::not_found(lang, csrf));
    }
    // The reads run on the blocking pool, under one connection
    // (issue #254).
    let (sites, dns_providers, existing) = app
        .with_db_or(move |db| {
            (
                pangolin_core::db::list_sites(db).unwrap_or_default(),
                pangolin_core::db::list_dns_providers(db).unwrap_or_default(),
                pangolin_core::db::get_domain(db, &domain_pk).unwrap_or(None),
            )
        })
        .await;

    let Some(existing) = existing else {
        return Ok(crate::not_found(lang, csrf));
    };

    let source_site = match return_site {
        Some(name) => {
            let Some(found) = sites.iter().find(|s| s.name == name) else {
                return Ok(site_not_found(lang, csrf));
            };
            Some(found.name.clone())
        }
        None => None,
    };

    let html = DomainsEditTemplate {
        sites,
        dns_providers,
        error: None,
        active_nav: "domains",
        preselected_site: Some(existing.site_name.clone()),
        preselected_site_name: Some(existing.site_name.clone()),
        return_site: source_site,
        domain_value: existing.domain.clone(),
        dns_provider_value: existing.dns_provider.clone().unwrap_or_default(),
        auto_issue_checked: existing.auto_issue,
        edit_domain: Some(existing.domain.clone()),
        current_auto_issue: existing.auto_issue,
        enabled_checked: existing.enabled,
        // Pre-fill the dropdown from the row's stored kind (issue #55)
        // so the operator sees the persisted value, not a hardcoded
        // "Auto". Mirrors `render_edit_page_with_error` in mutate.rs.
        challenge_kind_value: existing
            .challenge_kind
            .map(|k| k.as_str().to_string())
            .unwrap_or_default(),
        action: "update",
        lang,
    }
    .render()
    .unwrap();
    ok_html(crate::render_with_assets_and_csrf(html, csrf))
}

/// Render the site-specific domains sub-page (`/site/{name}/domains`).
/// This shows domains mapped to a single site with a per-row delete
/// button.
///
/// An unknown site answers the shared not-found page — the whole page,
/// not a bare fragment (issue #426).
pub async fn render_for_site(
    app: &Arc<App>,
    site_name: &str,
    csrf: &str,
    lang: Lang,
) -> http::Result<Resp> {
    // The reads run on the blocking pool, under one connection
    // (issue #254).
    let (all_domains, sites) = app
        .with_db_or(|db| {
            (
                pangolin_core::db::list_domains(db).unwrap_or_default(),
                pangolin_core::db::list_sites(db).unwrap_or_default(),
            )
        })
        .await;
    let Some(site) = sites.iter().find(|s| s.name == site_name).cloned() else {
        return Ok(site_not_found(lang, csrf));
    };

    let site_name_owned = site_name.to_owned();
    let domains: Vec<_> = all_domains
        .into_iter()
        .filter(|d| d.site_name == site_name_owned)
        .collect();

    let html = SiteDomainsTemplate {
        site,
        domains,
        sites,
        active_nav: "domains",
        lang,
    }
    .render()
    .unwrap();
    ok_html(crate::render_with_assets_and_csrf(html, csrf))
}

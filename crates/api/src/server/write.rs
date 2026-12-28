//! The write handlers.
//!
//! Every write validates through the **admin UI's own parsers**, so a
//! body the HTML form would reject is rejected here too — with the
//! same message (issue #185, R11). The write semantics differ per
//! resource and are documented in `docs/apis/dash.md`:
//!
//! | resource | semantics |
//! | --- | --- |
//! | `site_rate_limit_bots`, `site_origin_allow` | **replace** |
//! | `dns_providers` | **create or replace**, keyed by the name |
//! | everything else | **full replace** |
//!
//! The two global singletons (`system_config`, `badbots_config`) are a
//! **full replace** too since issue #273 — the KynoCDN Console owns them,
//! and what it pushes is what the node gets.

use std::collections::BTreeSet;

use pangolin_core::types::{Domain, Site};

use super::read;
use super::{ApiResponse, Ctx};
use crate::dto::write::{
    BadbotsConfigDto, DnsProviderDto, DomainDto, IpRuleDto, PeerBlockBatchDto, RateLimitDto,
    SiteDto, SiteProviderDto, SystemConfigDto, TunDto, encode_form,
};
use crate::protocol::error::ApiError;

/// The error code of a rejected site form.
fn site_form_code(err: &admin::routes::sites::helpers::SiteFormError) -> String {
    use admin::routes::sites::helpers::SiteFormSection;
    match err.section {
        SiteFormSection::Provider => "provider_invalid".to_string(),
        SiteFormSection::RateLimit => "rate_limit_invalid".to_string(),
        SiteFormSection::Guard => "origin_guard_invalid".to_string(),
        SiteFormSection::Field => match err.field {
            Some(field) => format!("{field}_invalid"),
            None => "site_invalid".to_string(),
        },
    }
}

// ── Sites ───────────────────────────────────────────────────────────────

/// `POST /api/v1/sites`
pub async fn create_site(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: SiteDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let name = dto.name.clone().unwrap_or_default();
    let global_provider = ctx.state.app.system_config.load().provider;
    let params = dto.to_params();
    let parsed = match admin::routes::sites::helpers::parse_site_form(
        &params,
        &name,
        None,
        global_provider,
        // The API is a machine-facing surface: its JSON error
        // bodies stay in English.
        admin::i18n::Lang::En,
    ) {
        Ok(p) => p,
        Err(e) => {
            return ApiResponse::error(&ApiError::unprocessable(
                site_form_code(&e),
                e.message.clone(),
                e.field,
            ));
        }
    };

    {
        let name = parsed.name.clone();
        let exists = ctx
            .state
            .app
            .with_db_or(move |db| {
                pangolin_core::db::get_site(db, &name)
                    .unwrap_or(None)
                    .is_some()
            })
            .await;
        if exists {
            return ApiResponse::error(&read::site_exists(&parsed.name));
        }
    }

    let site = Site {
        name: parsed.name.clone(),
        backend: parsed.backend.clone(),
        enabled: dto.enabled.unwrap_or(true),
        created_at: chrono::Utc::now(),
        updated_at: chrono::Utc::now(),
        host_mode: parsed.host_mode,
        host_custom: parsed.host_custom.clone(),
        domain_count: 0,
    };

    {
        // The writes run on the blocking pool, under one connection:
        // the site's row and its sub-resources belong to the same
        // write (issue #254).
        let site_for_db = site.clone();
        let rate_limit = parsed.rate_limit.clone();
        let rate_limit_bots = parsed.rate_limit_bots.clone();
        let provider = parsed.provider;
        let written = ctx
            .state
            .app
            .with_db_res(move |db| {
                pangolin_core::db::upsert_site(db, &site_for_db)?;
                if let Some(policy) = &rate_limit {
                    pangolin_core::db::upsert_site_rate_limit(db, &site_for_db.name, policy)?;
                }
                if provider.present {
                    write_site_provider(db, &site_for_db.name, &provider)?;
                }
                if let Some(bots) = &rate_limit_bots {
                    pangolin_core::db::set_site_rate_limit_bots(db, &site_for_db.name, bots)?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(201, &site)
}

/// `PUT /api/v1/sites/{name}`
pub async fn update_site(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    let dto: SiteDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let key = name.to_string();
    let stored_policy = ctx
        .state
        .app
        .with_db_or(move |db| {
            pangolin_core::db::get_site_rate_limit(db, &key)
                .ok()
                .flatten()
        })
        .await;
    let global_provider = ctx.state.app.system_config.load().provider;
    let params = dto.to_params();
    let parsed = match admin::routes::sites::helpers::parse_site_form(
        &params,
        name,
        stored_policy.as_ref(),
        global_provider,
        // The API is a machine-facing surface: its JSON error bodies
        // stay in English.
        admin::i18n::Lang::En,
    ) {
        Ok(p) => p,
        Err(e) => {
            return ApiResponse::error(&ApiError::unprocessable(
                site_form_code(&e),
                e.message.clone(),
                e.field,
            ));
        }
    };

    let existing = {
        let key = name.to_string();
        ctx.state
            .app
            .with_db_or(move |db| pangolin_core::db::get_site(db, &key).unwrap_or(None))
            .await
    };
    let Some(existing) = existing else {
        return ApiResponse::error(&read::site_not_found(name));
    };

    let site = Site {
        name: parsed.name.clone(),
        backend: parsed.backend.clone(),
        enabled: dto.enabled.unwrap_or(existing.enabled),
        created_at: existing.created_at,
        updated_at: chrono::Utc::now(),
        host_mode: parsed.host_mode,
        host_custom: parsed.host_custom.clone(),
        domain_count: existing.domain_count,
    };

    {
        // The writes run on the blocking pool, under one connection:
        // the site's row and its sub-resources belong to the same
        // write (issue #254).
        let site_for_db = site.clone();
        let rate_limit = parsed.rate_limit.clone();
        let rate_limit_bots = parsed.rate_limit_bots.clone();
        let provider = parsed.provider;
        let written = ctx
            .state
            .app
            .with_db_res(move |db| {
                pangolin_core::db::upsert_site(db, &site_for_db)?;
                if let Some(policy) = &rate_limit {
                    pangolin_core::db::upsert_site_rate_limit(db, &site_for_db.name, policy)?;
                }
                if provider.present {
                    write_site_provider(db, &site_for_db.name, &provider)?;
                }
                if let Some(bots) = &rate_limit_bots {
                    pangolin_core::db::set_site_rate_limit_bots(db, &site_for_db.name, bots)?;
                }
                Ok(())
            })
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(200, &site)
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

/// Write a site's provider override (and its manual ranges).
fn write_site_provider(
    db: &rusqlite::Connection,
    site_name: &str,
    parsed: &admin::routes::provider::ParsedProvider,
) -> rusqlite::Result<()> {
    match &parsed.over {
        Some(over) => pangolin_core::db::upsert_site_provider(db, site_name, over)?,
        None => {
            pangolin_core::db::delete_site_provider(db, site_name)?;
        }
    }
    if parsed.origin_allow_present {
        pangolin_core::db::replace_site_origin_allow(db, site_name, &parsed.manual_ranges)?;
    }
    Ok(())
}

// ── Domains ─────────────────────────────────────────────────────────────

/// `POST /api/v1/domains`
pub async fn create_domain(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: DomainDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let domain = dto.domain.clone().unwrap_or_default();
    let params = dto.to_params();
    // The parse reads the DNS providers, so it runs on the blocking
    // pool with the connection in hand (issue #254).
    let domain_for_db = domain.clone();
    let parsed = match ctx
        .state
        .app
        .with_db(move |conn| {
            admin::routes::domains::mutate::parse_domain_form(
                &params,
                &domain_for_db,
                None,
                &|name| {
                    pangolin_core::db::get_dns_provider(conn, name)
                        .unwrap_or(None)
                        .is_some()
                },
                // The API is a machine-facing surface: its JSON error
                // bodies stay in English.
                admin::i18n::Lang::En,
            )
        })
        .await
    {
        Ok(parsed) => parsed,
        Err(e) => {
            log::warn!("api: the domain form could not be parsed: {e}");
            // The query panicked: that is the API failing, not the
            // submission being wrong (docs/apis/dash.md: 500
            // `internal_error` is "something the API did not expect").
            return ApiResponse::error(&ApiError::internal("the domain form could not be checked"));
        }
    };
    let parsed = match parsed {
        Ok(p) => p,
        Err(msg) => {
            return ApiResponse::error(&ApiError::unprocessable("domain_invalid", msg, None));
        }
    };

    {
        let key = domain.clone();
        let exists = ctx
            .state
            .app
            .with_db_or(move |db| {
                pangolin_core::db::get_domain(db, &key)
                    .unwrap_or(None)
                    .is_some()
            })
            .await;
        if exists {
            return ApiResponse::error(&read::domain_exists(&domain));
        }
    }

    let d = Domain {
        domain: domain.clone(),
        site_name: parsed.site_name,
        enabled: dto.enabled.unwrap_or(parsed.enabled),
        auto_issue: dto.auto_issue.unwrap_or(parsed.auto_issue),
        dns_provider: parsed.dns_provider,
        challenge_kind: parsed.challenge_kind,
        created_at: chrono::Utc::now(),
    };

    {
        let d_for_db = d.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::upsert_domain(db, &d_for_db))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(201, &d)
}

/// `PUT /api/v1/domains/{domain}`
pub async fn update_domain(ctx: &Ctx<'_>, domain: &str) -> ApiResponse {
    let dto: DomainDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let existing = {
        let key = domain.to_string();
        ctx.state
            .app
            .with_db_or(move |db| pangolin_core::db::get_domain(db, &key).unwrap_or(None))
            .await
    };
    let Some(existing) = existing else {
        return ApiResponse::error(&ApiError::not_found(
            "domain_not_found",
            format!("no domain named '{domain}'"),
        ));
    };
    let params = dto.to_params();
    // The parse reads the DNS providers, so it runs on the blocking
    // pool with the connection in hand (issue #254).
    let domain_for_db = domain.to_string();
    let existing_for_db = existing.clone();
    let parsed = match ctx
        .state
        .app
        .with_db(move |conn| {
            admin::routes::domains::mutate::parse_domain_form(
                &params,
                &domain_for_db,
                Some(&existing_for_db),
                &|name| {
                    pangolin_core::db::get_dns_provider(conn, name)
                        .unwrap_or(None)
                        .is_some()
                },
                // The API is a machine-facing surface: its JSON error
                // bodies stay in English.
                admin::i18n::Lang::En,
            )
        })
        .await
    {
        Ok(parsed) => parsed,
        Err(e) => {
            log::warn!("api: the domain form could not be parsed: {e}");
            // The query panicked: that is the API failing, not the
            // submission being wrong (docs/apis/dash.md: 500
            // `internal_error` is "something the API did not expect").
            return ApiResponse::error(&ApiError::internal("the domain form could not be checked"));
        }
    };
    let parsed = match parsed {
        Ok(p) => p,
        Err(msg) => {
            return ApiResponse::error(&ApiError::unprocessable("domain_invalid", msg, None));
        }
    };

    let updated = Domain {
        domain: existing.domain.clone(),
        site_name: parsed.site_name,
        enabled: dto.enabled.unwrap_or(parsed.enabled),
        auto_issue: dto.auto_issue.unwrap_or(parsed.auto_issue),
        dns_provider: parsed.dns_provider,
        challenge_kind: parsed.challenge_kind,
        created_at: existing.created_at,
    };
    {
        let updated_for_db = updated.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::upsert_domain(db, &updated_for_db))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(200, &updated)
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
///
/// The name is the credential's key: the write matches the stored row
/// by the name the body carries, creates the row when there is none
/// and replaces it when there is one (issue #432).
pub async fn create_dns_provider(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: DnsProviderDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let name = dto.name.clone().unwrap_or_default();
    write_dns_provider(ctx, &name, dto).await
}

/// `PUT /api/v1/dns_providers/{name}` — create or replace, keyed by the path.
///
/// The body's `name` is ignored: the path names the credential the
/// write is about (issue #432).
pub async fn update_dns_provider(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    let dto: DnsProviderDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    write_dns_provider(ctx, name, dto).await
}

/// Write a DNS provider credential under `name`.
///
/// The name is the credential's key, so the write matches the stored
/// row by it: there is no second identity and no separate "is this a
/// create or an update" question. The row was not there → the write
/// creates it (`201`) and the body has to carry the kind and that
/// kind's credentials. The row was there → the write replaces it
/// (`200`) and every field the body omits keeps the stored value.
///
/// The `kind` and the `enabled` flag are resolved **before** the
/// parse, because the parameter map cannot tell "absent" from
/// "explicitly false" (see `put_presence_flag`): an omitted flag and
/// an explicit `false` have to end up differently.
///
/// The name the write is about is the path's on an update and the
/// body's on a create — the body never moves a credential.
async fn write_dns_provider(ctx: &Ctx<'_>, name: &str, dto: DnsProviderDto) -> ApiResponse {
    // The read decides whether the write creates the credential or
    // replaces it, so a failed read is an error and not "the row is
    // not there": a write that took the create branch on a failed
    // read would answer `201` for a credential that was replaced.
    let existing = {
        let key = name.to_string();
        match ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::get_dns_provider(db, &key))
            .await
        {
            Ok(row) => row,
            Err(e) => return ApiResponse::error(&read::database_read_error(e)),
        }
    };
    let mut params = dto.to_params();
    let enabled = match &existing {
        Some(row) => {
            // A replacement that does not mention the kind keeps the
            // stored one: the stored credentials belong to it.
            if dto.kind.is_none() {
                params.insert("kind".into(), row.kind.to_string());
            }
            dto.enabled.unwrap_or(row.enabled)
        }
        // A create without the flag means "enabled".
        None => dto.enabled.unwrap_or(true),
    };
    let parsed = match admin::routes::dns::mutate::parse_dns_provider_form(
        &params,
        name,
        existing.as_ref(),
        // The API is a machine-facing surface: its JSON error bodies
        // stay in English.
        admin::i18n::Lang::En,
    ) {
        Ok(p) => p,
        Err(msg) => {
            return ApiResponse::error(&ApiError::unprocessable("dns_provider_invalid", msg, None));
        }
    };
    let now = chrono::Utc::now();
    let provider = pangolin_core::types::DnsProvider {
        name: parsed.name,
        kind: parsed.kind,
        // The parser reads the flag by presence — the admin form's
        // checkbox — so the effective value is the one resolved
        // above, not `parsed.enabled`.
        enabled,
        config: parsed.config,
        created_at: existing.as_ref().map(|p| p.created_at).unwrap_or(now),
        updated_at: now,
    };
    {
        let provider_for_db = provider.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::upsert_dns_provider(db, &provider_for_db))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    // The write created the credential or replaced it — the status
    // says which. A replacement overwrites the credentials the
    // operator may have set locally, so it leaves a trace in the
    // log.
    let status = if existing.is_some() {
        log::info!("api: the DNS provider '{name}' was replaced");
        200
    } else {
        201
    };
    ApiResponse::json_of(status, &crate::dto::views::DnsProviderView::of(&provider))
}

/// `DELETE /api/v1/dns_providers/{name}` — idempotent.
///
/// The credential and the domains that referenced it go together, in
/// one transaction: the name is the credential's key, and a domain
/// that kept the name of a deleted credential would be picked up by
/// the next credential created under that name (issue #432).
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

/// `POST /api/v1/tun`
///
/// The token is returned **once**, in this response — it is never
/// readable again.
pub async fn create_tun(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: TunDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let name = dto.name.clone().unwrap_or_default();
    let params = match dto.to_params() {
        Ok(p) => p,
        Err(e) => return ApiResponse::error(&e),
    };
    let parsed = match admin::routes::tun::mutate::parse_tun_form(
        &params,
        &name,
        None,
        // The API is a machine-facing surface: its JSON error bodies
        // stay in English.
        admin::i18n::Lang::En,
    ) {
        Ok(p) => p,
        Err(msg) => {
            return ApiResponse::error(&ApiError::unprocessable("tun_invalid", msg, None));
        }
    };
    {
        let key = name.clone();
        let exists = ctx
            .state
            .app
            .with_db_or(move |db| {
                pangolin_core::db::get_tun(db, &key)
                    .unwrap_or(None)
                    .is_some()
            })
            .await;
        if exists {
            return ApiResponse::error(&read::tun_exists(&name));
        }
    }
    // A submission without a token gets a fresh one.
    let token = match parsed.token {
        Some(t) => t,
        None => match admin::routes::tun::helpers::generate_token() {
            Ok(t) => t,
            Err(e) => {
                return ApiResponse::error(&ApiError::internal(format!(
                    "the token could not be generated: {e}"
                )));
            }
        },
    };
    let tun = pangolin_core::types::Tun {
        name: parsed.name,
        token: Some(token.clone()),
        token_hash: None,
        enabled: parsed.enabled,
        online: false,
        registered_at: None,
        last_seen_at: None,
        expires_at: parsed.expires_at,
        last_error: None,
        last_error_kind: None,
        last_error_at: None,
        last_error_transport: None,
    };
    {
        let tun_for_db = tun.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::upsert_tun(db, &tun_for_db))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    let view = crate::dto::views::TunView::of(&tun);
    ApiResponse::json_of(
        201,
        &serde_json::json!({
            "tun": view,
            // The token is returned exactly once — here.
            "token": token,
        }),
    )
}

/// `PUT /api/v1/tun/{name}`
///
/// The token is returned **once**, in this response — and only when
/// the body rotated it.
pub async fn update_tun(ctx: &Ctx<'_>, name: &str) -> ApiResponse {
    let dto: TunDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let existing = {
        let key = name.to_string();
        ctx.state
            .app
            .with_db_or(move |db| pangolin_core::db::get_tun(db, &key).unwrap_or(None))
            .await
    };
    let Some(mut tun) = existing else {
        return ApiResponse::error(&ApiError::not_found(
            "tun_not_found",
            format!("no tunnel named '{name}'"),
        ));
    };
    let params = match dto.to_params() {
        Ok(p) => p,
        Err(e) => return ApiResponse::error(&e),
    };
    let parsed = match admin::routes::tun::mutate::parse_tun_form(
        &params,
        name,
        Some(&tun),
        // The API is a machine-facing surface: its JSON error bodies
        // stay in English.
        admin::i18n::Lang::En,
    ) {
        Ok(p) => p,
        Err(msg) => {
            return ApiResponse::error(&ApiError::unprocessable("tun_invalid", msg, None));
        }
    };
    let rotated = parsed.token.clone();
    if let Some(new_token) = rotated.clone() {
        tun.token = Some(new_token);
        // The stored digest belongs to the *old* token: `upsert_tun`
        // prefers it over the cleartext one, so it has to be dropped
        // for the rotation to take effect.
        tun.token_hash = None;
    }
    tun.expires_at = parsed.expires_at;
    tun.enabled = parsed.enabled;
    {
        let tun_for_db = tun.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::upsert_tun(db, &tun_for_db))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    let view = crate::dto::views::TunView::of(&tun);
    let mut body = serde_json::json!({ "tun": view });
    if let Some(token) = rotated {
        body["token"] = serde_json::Value::String(token);
    }
    ApiResponse::json_of(200, &body)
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

/// `POST /api/v1/ip_rules`
pub async fn create_ip_rule(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: IpRuleDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let params = dto.to_params();
    let rule = {
        // The parse reads the site names, so it runs on the blocking
        // pool with the connection in hand (issue #254).
        match ctx
            .state
            .app
            .with_db(move |db| {
                let sites = pangolin_core::db::list_sites(db)
                    .unwrap_or_default()
                    .into_iter()
                    .map(|s| s.name)
                    .collect::<Vec<_>>();
                admin::routes::ratelimit::parse_ip_rule_form(&params, &|scope| {
                    sites.iter().any(|s| s == scope)
                })
            })
            .await
        {
            Ok(rule) => rule,
            Err(e) => {
                log::warn!("api: the IP rule form could not be parsed: {e}");
                // The query panicked: that is the API failing, not the
                // submission being wrong (docs/apis/dash.md: 500
                // `internal_error` is "something the API did not expect").
                return ApiResponse::error(&ApiError::internal(
                    "the IP rule form could not be checked",
                ));
            }
        }
    };
    let rule = match rule {
        Ok(r) => r,
        Err(e) => {
            let code = match e {
                admin::routes::ratelimit::IpRuleFormError::InvalidKind => "ip_rule_kind_invalid",
                admin::routes::ratelimit::IpRuleFormError::InvalidCidr => "ip_rule_cidr_invalid",
                admin::routes::ratelimit::IpRuleFormError::UnknownScope => "ip_rule_scope_invalid",
            };
            return ApiResponse::error(&ApiError::unprocessable(
                code,
                // The API is a machine-facing surface: its JSON error
                // bodies stay in English.
                e.message(admin::i18n::Lang::En),
                None,
            ));
        }
    };
    {
        let rule_for_db = rule.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::upsert_ip_rule(db, &rule_for_db))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(201, &rule)
}

/// `DELETE /api/v1/ip_rules/{id}` — idempotent.
///
/// The id is the rule's natural key, `<scope>|<kind>|<cidr>`.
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

/// Whether the site exists.
///
/// The per-site sub-resources carry no foreign key, so a write for a
/// site that does not exist would leave an orphan row behind — and
/// the orphan would attach itself to a site of that name created
/// later.
async fn site_exists(ctx: &Ctx<'_>, site: &str) -> bool {
    let key = site.to_string();
    ctx.state
        .app
        .with_db_or(move |db| {
            pangolin_core::db::get_site(db, &key)
                .unwrap_or(None)
                .is_some()
        })
        .await
}

/// `PUT /api/v1/site_rate_limits/{site}` — full replace.
pub async fn put_site_rate_limit(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    if !site_exists(ctx, site).await {
        return ApiResponse::error(&read::site_not_found(site));
    }
    let dto: RateLimitDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let params = dto.to_params();
    let parsed = admin::routes::ratelimit::parse_policy(&params);
    if let Some(msg) = &parsed.error {
        return ApiResponse::error(&ApiError::unprocessable(
            "rate_limit_invalid",
            msg.clone(),
            Some("rate_limit"),
        ));
    }
    {
        let key = site.to_string();
        let policy = parsed.policy.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| pangolin_core::db::upsert_site_rate_limit(db, &key, &policy))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(
        200,
        &crate::dto::views::SiteRateLimitView {
            site_name: site.to_string(),
            policy: parsed.policy,
        },
    )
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

/// `PUT /api/v1/site_rate_limit_bots/{site}` — replace.
///
/// The list the body carries **is** the site's list: an entry the
/// body omits is removed.
pub async fn put_site_rate_limit_bots(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    if !site_exists(ctx, site).await {
        return ApiResponse::error(&read::site_not_found(site));
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        bots: Vec<String>,
    }
    let body: Body = match ctx.json_body() {
        Ok(b) => b,
        Err(e) => return ApiResponse::error(&e),
    };
    let mut bots = BTreeSet::new();
    for id in &body.bots {
        if !pangolin_core::bot::is_safe_bot_id(id) {
            return ApiResponse::error(&ApiError::unprocessable(
                "bot_id_invalid",
                format!("'{id}' is not a valid bot id"),
                Some("bots"),
            ));
        }
        bots.insert(id.clone());
    }
    {
        let key = site.to_string();
        let bots_for_db = bots.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| {
                pangolin_core::db::set_site_rate_limit_bots(db, &key, &bots_for_db)
            })
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(
        200,
        &crate::dto::views::SiteRateLimitBotsView {
            site_name: site.to_string(),
            bots: bots.into_iter().collect(),
        },
    )
}

// ── The per-site provider override ──────────────────────────────────────

/// `PUT /api/v1/site_providers/{site}` — full replace.
pub async fn put_site_provider(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    if !site_exists(ctx, site).await {
        return ApiResponse::error(&read::site_not_found(site));
    }
    let dto: SiteProviderDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let mut params = crate::dto::write::Params::new();
    dto.write_params(&mut params);
    // The API is a machine-facing surface: its JSON error bodies stay
    // in English.
    let parsed = admin::routes::provider::parse_site_provider(&params, admin::i18n::Lang::En);
    if let Some(e) = &parsed.error {
        return ApiResponse::error(&ApiError::unprocessable(
            e.code,
            e.message.clone(),
            Some(e.field),
        ));
    }
    {
        let key = site.to_string();
        let provider = parsed;
        let written = ctx
            .state
            .app
            .with_db_res(move |db| write_site_provider(db, &key, &provider))
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    let view = {
        let key = site.to_string();
        let site_name = site.to_string();
        ctx.state
            .app
            .with_db_or(move |db| {
                pangolin_core::db::get_site_provider(db, &key)
                    .unwrap_or(None)
                    .map(|over| crate::dto::views::SiteProviderView::of(&site_name, &over))
            })
            .await
    };
    match view {
        Some(v) => ApiResponse::json_of(200, &v),
        None => ApiResponse::json_of(
            200,
            &serde_json::json!({ "site_name": site, "provider": null }),
        ),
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

/// `PUT /api/v1/site_origin_allow/{site}` — replace.
///
/// The list the body carries **is** the site's list: an entry the
/// body omits is removed.
pub async fn put_site_origin_allow(ctx: &Ctx<'_>, site: &str) -> ApiResponse {
    if !site_exists(ctx, site).await {
        return ApiResponse::error(&read::site_not_found(site));
    }
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Body {
        cidrs: Vec<String>,
    }
    let body: Body = match ctx.json_body() {
        Ok(b) => b,
        Err(e) => return ApiResponse::error(&e),
    };
    let mut cidrs = Vec::with_capacity(body.cidrs.len());
    for raw in &body.cidrs {
        // A default route matches every address: it is not a range,
        // it is "allow the whole internet". The guard's allowlist is
        // the one place where that must be refused.
        if pangolin_core::cidr::is_default_route(raw) {
            return ApiResponse::error(&ApiError::unprocessable(
                "cidr_default_route",
                format!("The source range '{raw}' is a default route — it matches every address."),
                Some("cidrs"),
            ));
        }
        match pangolin_core::cidr::normalize_cidr(raw) {
            Ok(c) => cidrs.push(c),
            Err(e) => {
                return ApiResponse::error(&ApiError::unprocessable(
                    "cidr_invalid",
                    format!("Invalid source range: {e}"),
                    Some("cidrs"),
                ));
            }
        }
    }
    {
        let key = site.to_string();
        let cidrs_for_db = cidrs.clone();
        let written = ctx
            .state
            .app
            .with_db_res(move |db| {
                pangolin_core::db::replace_site_origin_allow(db, &key, &cidrs_for_db)
            })
            .await;
        if let Err(e) = written {
            return ApiResponse::error(&read::database_error(e));
        }
    }
    ctx.state.app.reload_indexes().await;
    ApiResponse::json_of(
        200,
        &crate::dto::views::SiteOriginAllowView {
            site_name: site.to_string(),
            cidrs,
        },
    )
}

// ── The singletons ──────────────────────────────────────────────────────

/// `PUT /api/v1/system_config` — replace.
///
/// The body is the desired state: a field the body does not mention is
/// cleared or falls back to its default. The write is the KynoCDN Console's,
/// so the write layer marks the row as synchronised and the answer
/// carries the two version counters (issue #273).
pub async fn put_system_config(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: SystemConfigDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let params = dto.to_params();
    let body = encode_form(&params);
    let parsed = match admin::routes::system::parse_system_config_form_replaced(body.as_bytes()) {
        Ok(c) => c,
        Err(msg) => {
            return ApiResponse::error(&ApiError::unprocessable(
                "system_config_invalid",
                msg,
                None,
            ));
        }
    };
    let written = {
        let cfg = parsed;
        ctx.state
            .app
            .with_db_res(move |db| {
                pangolin_core::db::update_system_config(
                    db,
                    &cfg,
                    pangolin_core::ConfigWriteSource::Dashboard,
                )
            })
            .await
    };
    let written = match written {
        Ok(w) => w,
        Err(e) => return ApiResponse::error(&read::database_error(e)),
    };
    ctx.state.app.reload_indexes().await;
    // The cleanup worker reads the retention from the in-memory
    // configuration, so the reload above is enough for it to see the
    // new values — but it is waiting on its interval. The poke makes
    // them apply at once instead of after up to one interval (issue
    // #406, R7).
    ctx.state.app.signal_log_retention();
    ApiResponse::json_of(200, &written)
}

/// `PUT /api/v1/badbots_config` — replace.
///
/// The body is the desired state: a field the body does not mention
/// falls back to its default. The credentials are the exception — a
/// key the body does not mention keeps the stored one. The write is
/// the KynoCDN Console's, so the write layer marks the row as synchronised
/// and the answer carries the two version counters (issue #273).
pub async fn put_badbots_config(ctx: &Ctx<'_>) -> ApiResponse {
    let dto: BadbotsConfigDto = match ctx.json_body() {
        Ok(d) => d,
        Err(e) => return ApiResponse::error(&e),
    };
    let current = match ctx.state.app.badbots_settings().await {
        Ok(c) => c,
        Err(e) => {
            return ApiResponse::error(&ApiError::internal(format!(
                "reading the reputation configuration failed: {e}"
            )));
        }
    };
    let params = dto.to_params();
    let body = encode_form(&params);
    let parsed =
        match admin::routes::badbots::parse_badbots_form_replaced(body.as_bytes(), &current) {
            Ok(c) => c,
            Err(msg) => {
                return ApiResponse::error(&ApiError::unprocessable(
                    "badbots_config_invalid",
                    msg,
                    None,
                ));
            }
        };
    let written = {
        let cfg = parsed;
        ctx.state
            .app
            .with_db_res(move |db| {
                pangolin_core::db::update_badbots_config(
                    db,
                    &cfg,
                    pangolin_core::ConfigWriteSource::Dashboard,
                )
            })
            .await
    };
    let written = match written {
        Ok(w) => w,
        Err(e) => return ApiResponse::error(&read::database_error(e)),
    };
    ctx.state.app.rebuild_badbots().await;
    let view = crate::dto::views::BadbotsSettingsView::from(&written);
    ApiResponse::json_of(200, &view)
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

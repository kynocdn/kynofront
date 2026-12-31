use super::*;

use std::sync::Arc;

use kyno_core::CertManager;
use kyno_core::config::Config;
use tempfile::TempDir;

fn make_test_app() -> (TempDir, Arc<App>) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("test.db");
    let app = Arc::new(
        App::new(
            db_path.to_str().expect("utf8"),
            Config::default(),
            CertManager::default(),
        )
        .expect("App::new"),
    );
    (dir, app)
}

/// R10: the site form's provider view carries the static trust state
/// of the provider headers, computed in `provider_view_for` and
/// recomputed in `provider_view_from_submitted`.
#[tokio::test]
async fn the_provider_view_reports_the_header_trust_state() {
    let (_dir, app) = make_test_app();
    let global = GlobalProviderConfig {
        provider: ProviderKey::Direct,
        ..Default::default()
    };

    // A publishing provider whose list has not been fetched: the
    // headers are not believed until the fetch succeeds.
    let view = provider_view_for(
        &app,
        global.clone(),
        SiteProviderOverride {
            provider: Some(ProviderKey::Cloudflare),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    assert_eq!(view.header_trust, "not_fetched");

    // A provider that publishes no list and a site with no manual
    // ranges: nothing can be verified, so the headers are believed
    // from any peer.
    let view = provider_view_for(
        &app,
        global.clone(),
        SiteProviderOverride {
            provider: Some(ProviderKey::CustomLb),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    assert_eq!(view.header_trust, "unverifiable");

    // The same provider with a manual range: the headers are verified.
    let view = provider_view_for(
        &app,
        global.clone(),
        SiteProviderOverride {
            provider: Some(ProviderKey::CustomLb),
            ..Default::default()
        },
        vec!["203.0.113.0/24".to_string()],
    )
    .await;
    assert_eq!(view.header_trust, "verified");

    // A publishing provider once its range table is in force: verified.
    let mut set = CidrSet::new();
    set.insert("173.245.48.0/20").unwrap();
    let mut table = kyno_core::provider::ProviderRanges::new();
    table.insert(ProviderKey::Cloudflare, Arc::new(set));
    app.provider_ranges.store(Arc::new(table));
    let view = provider_view_for(
        &app,
        global,
        SiteProviderOverride {
            provider: Some(ProviderKey::Cloudflare),
            ..Default::default()
        },
        Vec::new(),
    )
    .await;
    assert_eq!(view.header_trust, "verified");

    // The error re-render path recomputes the state from the parsed
    // override and manual ranges.
    let parsed = ParsedProvider {
        over: Some(SiteProviderOverride {
            provider: Some(ProviderKey::CustomLb),
            ..Default::default()
        }),
        manual_ranges: vec!["203.0.113.0/24".to_string()],
        error: None,
        present: true,
        origin_allow_present: true,
        submitted: SubmittedProvider::default(),
    };
    let view = provider_view_from_submitted(&app, None, &parsed).await;
    assert_eq!(view.header_trust, "verified");
    assert!(
        !view.allowlist_empty,
        "the manual ranges are part of the effective allowlist"
    );
}

/// R10: the error re-render folds the submitted manual ranges even when
/// the form carries no provider override (`parsed.over == None`).
#[tokio::test]
async fn the_error_rerender_folds_submitted_manual_ranges_without_an_override() {
    let (_dir, app) = make_test_app();
    let mut cfg = (*app.system_config.load_full()).clone();
    cfg.provider = ProviderKey::CustomLb;
    app.system_config.store(Arc::new(cfg));

    let params = form(&[("origin_allow", "203.0.113.0/24\nnot-a-cidr")]);
    let parsed = parse_site_provider(&params, Lang::En);
    assert!(parsed.over.is_none(), "no provider override was submitted");
    assert!(parsed.error.is_some(), "the malformed CIDR is reported");
    assert!(parsed.origin_allow_present);

    let view = provider_view_from_submitted(&app, None, &parsed).await;
    assert_eq!(view.header_trust, "verified");
    assert!(
        !view.allowlist_empty,
        "the submitted manual ranges are part of the effective allowlist"
    );
    assert_eq!(view.manual_range_count, 1);
    assert_eq!(view.origin_allow, "203.0.113.0/24\nnot-a-cidr");
}

fn form(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(k, v)| (k.to_string(), v.to_string()))
        .collect()
}

#[test]
fn a_form_without_any_provider_field_is_ignored() {
    // An API client that predates the feature must keep working:
    // no field → the site's configuration is left alone.
    let params = form(&[("name", "site")]);
    let parsed = parse_site_provider(&params, Lang::En);
    assert!(!parsed.present);
    assert!(parsed.error.is_none());
    assert!(parsed.over.is_none());
}

#[test]
fn the_provider_select_is_parsed() {
    let params = form(&[("provider", "cloudflare")]);
    let parsed = parse_site_provider(&params, Lang::En);
    assert!(parsed.present);
    assert!(parsed.error.is_none());
    let over = parsed.over.expect("an override");
    assert_eq!(over.provider, Some(ProviderKey::Cloudflare));
    assert_eq!(over.origin_guard_enabled, None);
}

#[test]
fn an_empty_provider_means_inherit() {
    let params = form(&[("provider", "")]);
    let parsed = parse_site_provider(&params, Lang::En);
    assert!(parsed.error.is_none());
    // Nothing is overridden → no row is written.
    assert!(parsed.over.is_none());
}

#[test]
fn an_unknown_provider_is_reported_with_the_registry_list() {
    let params = form(&[("provider", "bogus")]);
    let parsed = parse_site_provider(&params, Lang::En);
    let err = parsed.error.expect("an error");
    assert!(err.message.contains("bogus"), "{err}");
    assert!(err.message.contains("direct"), "{err}");
    assert!(err.message.contains("cloudflare"), "{err}");
    // The published code and field travel with the message.
    assert_eq!(err.code, "provider_invalid");
    assert_eq!(err.field, "provider");
}

/// A provider of the registry is accepted — the list the error
/// message carries grew with the registry.
#[test]
fn every_registry_provider_is_accepted() {
    for key in ProviderKey::all() {
        let params = form(&[("provider", key.as_str())]);
        let parsed = parse_site_provider(&params, Lang::En);
        assert!(parsed.error.is_none(), "{key}: {:?}", parsed.error);
        assert_eq!(parsed.over.and_then(|o| o.provider), Some(*key));
    }
}

#[test]
fn the_guard_tri_state_is_parsed() {
    for (raw, expected) in [
        ("inherit", None),
        ("", None),
        ("off", Some(false)),
        ("on", Some(true)),
    ] {
        let params = form(&[("origin_guard", raw)]);
        let parsed = parse_site_provider(&params, Lang::En);
        assert!(parsed.error.is_none(), "{:?}", parsed.error);
        assert_eq!(
            parsed.over.and_then(|o| o.origin_guard_enabled),
            expected,
            "origin_guard={raw:?}"
        );
    }
}

#[test]
fn the_manual_ranges_are_normalised_and_a_malformed_one_is_reported() {
    let params = form(&[("origin_allow", "203.0.113.0/24\n\n10.0.0.1\n")]);
    let parsed = parse_site_provider(&params, Lang::En);
    assert!(parsed.error.is_none(), "{:?}", parsed.error);
    assert_eq!(
        parsed.manual_ranges,
        vec!["203.0.113.0/24".to_string(), "10.0.0.1".to_string()]
    );

    let params = form(&[("origin_allow", "not-a-cidr")]);
    let parsed = parse_site_provider(&params, Lang::En);
    let err = parsed.error.expect("an error");
    assert!(err.message.contains("not-a-cidr"), "{err}");
}

#[test]
fn the_guard_needs_an_allowlist() {
    // A provider that publishes no range list and a site with no
    // manual ranges → the guard would have nothing to work with.
    assert!(guard_can_be_enabled(ProviderKey::CustomLb, &[]).is_err());
    assert!(guard_can_be_enabled(ProviderKey::CustomLb, &["203.0.113.0/24".to_string()]).is_ok());
    // A provider that publishes ranges is always allowed.
    assert!(guard_can_be_enabled(ProviderKey::Cloudflare, &[]).is_ok());
}

/// A provider of the registry that publishes no range list needs the
/// site's manual ranges — the same rule as `custom_lb`.
#[test]
fn a_provider_without_published_ranges_needs_manual_ranges() {
    // The list comes from the registry, so a provider added without a
    // range source is covered here without touching this test.
    let without_ranges: Vec<ProviderKey> = ProviderKey::all()
        .iter()
        .copied()
        .filter(|key| {
            !matches!(key, ProviderKey::Direct | ProviderKey::CustomLb)
                && kyno_core::provider::spec(*key).ranges.is_none()
        })
        .collect();
    assert!(
        !without_ranges.is_empty(),
        "the registry must hold providers without a range source"
    );
    for key in without_ranges {
        assert!(
            guard_can_be_enabled(key, &[]).is_err(),
            "{key} may not be guarded without an allowlist"
        );
        assert!(
            guard_can_be_enabled(key, &["203.0.113.0/24".to_string()]).is_ok(),
            "{key} may be guarded with manual ranges"
        );
    }
}

/// A default route matches every address: it is not a range, and the
/// guard's allowlist must never hold one.
#[test]
fn a_default_route_is_refused_as_a_manual_range() {
    let params = form(&[("origin_allow", "0.0.0.0/24")]);
    let parsed = parse_site_provider(&params, Lang::En);
    assert!(parsed.error.is_none(), "{:?}", parsed.error);
    assert_eq!(parsed.manual_ranges, vec!["0.0.0.0/24".to_string()]);

    for value in ["0.0.0.0/0", "::/0"] {
        let params = form(&[("origin_allow", value)]);
        let parsed = parse_site_provider(&params, Lang::En);
        let err = parsed.error.expect("the default route must be refused");
        assert!(err.message.contains(value), "{err}");
        // The code is the one both write paths answer with; the field
        // names the input of the request that carried it.
        assert_eq!(err.code, "cidr_default_route");
        assert_eq!(err.field, "origin_allow");
        assert!(
            parsed.manual_ranges.is_empty(),
            "the default route must not be stored: {:?}",
            parsed.manual_ranges
        );
    }
}

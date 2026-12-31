use super::*;
use crate::bot::{BotCategory, BotIdentity};

fn cfg(provider: ProviderKey) -> SiteProviderConfig {
    SiteProviderConfig {
        provider,
        ..Default::default()
    }
}

fn headers(pairs: Vec<(&'static str, &'static str)>) -> impl Fn(&str) -> Option<&'static str> {
    move |name: &str| pairs.iter().find(|(k, _)| *k == name).map(|(_, v)| *v)
}

fn peer(a: u8, b: u8, c: u8, d: u8) -> Option<SocketAddr> {
    Some(SocketAddr::new(
        IpAddr::V4(std::net::Ipv4Addr::new(a, b, c, d)),
        0,
    ))
}

/// A table whose range set holds `1.2.3.0/24` for every provider, so
/// the existing header-reading tests exercise the trusted branch.
fn trusted_ranges() -> ProviderRanges {
    let mut table = ProviderRanges::new();
    for provider in ProviderKey::all() {
        let mut set = crate::cidr::CidrSet::new();
        set.insert("1.2.3.0/24").expect("valid test CIDR");
        table.insert(*provider, std::sync::Arc::new(set));
    }
    table
}

/// A table with one range for one provider.
fn ranges_with(provider: ProviderKey, cidr: &str) -> ProviderRanges {
    let mut set = crate::cidr::CidrSet::new();
    set.insert(cidr).expect("valid test CIDR");
    let mut table = ProviderRanges::new();
    table.insert(provider, std::sync::Arc::new(set));
    table
}

#[test]
fn direct_mode_fills_ip_and_leaves_geo_empty() {
    let h = resolve_headers(
        &cfg(ProviderKey::Direct),
        peer(203, 0, 113, 7),
        &trusted_ranges(),
        headers(vec![]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "203.0.113.7");
    assert_eq!(h.country_value(), "");
    assert_eq!(h.region_value(), "");
    assert_eq!(h.known_bot_value(), "");
}

#[test]
fn direct_mode_ignores_client_supplied_geo_headers() {
    let h = resolve_headers(
        &cfg(ProviderKey::Direct),
        peer(203, 0, 113, 7),
        &trusted_ranges(),
        headers(vec![("CF-IPCountry", "DE"), ("CF-Region-Code", "BE")]),
        None,
        None,
    );
    assert_eq!(h.country_value(), "");
    assert_eq!(h.region_value(), "");
}

#[test]
fn cloudflare_mode_reads_geo_headers() {
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![
            ("CF-Connecting-IP", "203.0.113.7"),
            ("CF-IPCountry", "DE"),
            ("CF-Region-Code", "BE"),
        ]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "203.0.113.7");
    assert_eq!(h.country_value(), "DE");
    assert_eq!(h.region_value(), "BE");
}

#[test]
fn cloudflare_region_falls_back_to_cf_region() {
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![("CF-Region", "BE")]),
        None,
        None,
    );
    assert_eq!(h.region_value(), "BE");
}

#[test]
fn cloudflare_region_code_wins_over_region() {
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![("CF-Region-Code", "BE"), ("CF-Region", "XX")]),
        None,
        None,
    );
    assert_eq!(h.region_value(), "BE");
}

#[test]
fn cloudflare_mode_ignores_the_configured_keys() {
    let mut c = cfg(ProviderKey::Cloudflare);
    c.client_ip_header = Some("X-Other-IP".into());
    c.country_header = Some("X-Other-Country".into());
    let h = resolve_headers(
        &c,
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![
            ("CF-Connecting-IP", "203.0.113.7"),
            ("X-Other-IP", "198.51.100.9"),
            ("X-Other-Country", "FR"),
        ]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "203.0.113.7");
    assert_eq!(h.country_value(), "");
}

/// A provider whose geo headers the registry names reads them — the
/// resolver has no per-provider branch.
#[test]
fn fastly_mode_reads_its_geo_headers() {
    let h = resolve_headers(
        &cfg(ProviderKey::Fastly),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![
            ("Fastly-Client-IP", "203.0.113.7"),
            ("Fastly-Geo-Country", "DE"),
            ("Fastly-Geo-Region", "BE"),
        ]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "203.0.113.7");
    assert_eq!(h.country_value(), "DE");
    assert_eq!(h.region_value(), "BE");
}

/// The CloudFront geo headers come from the AllViewer policy; when
/// the policy is off they are simply absent.
#[test]
fn cloudfront_mode_reads_its_geo_headers() {
    let h = resolve_headers(
        &cfg(ProviderKey::CloudFront),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![
            ("X-Forwarded-For", "198.51.100.1, 203.0.113.7"),
            ("CloudFront-Viewer-Country", "DE"),
            ("CloudFront-Viewer-Country-Region", "BE"),
        ]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "203.0.113.7");
    assert_eq!(h.country_value(), "DE");
    assert_eq!(h.region_value(), "BE");
}

/// A provider that publishes no geo header leaves both values empty.
#[test]
fn akamai_mode_leaves_the_geo_values_empty() {
    let h = resolve_headers(
        &cfg(ProviderKey::Akamai),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![("True-Client-IP", "203.0.113.7")]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "203.0.113.7");
    assert_eq!(h.country_value(), "");
    assert_eq!(h.region_value(), "");
}

#[test]
fn custom_lb_keys_are_independent() {
    let mut c = cfg(ProviderKey::CustomLb);
    c.country_header = Some("X-Country".into());
    let h = resolve_headers(
        &c,
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![("X-Country", "DE"), ("X-Client-IP", "198.51.100.9")]),
        None,
        None,
    );
    assert_eq!(h.country_value(), "DE");
    assert_eq!(h.client_ip_value(), "");
    assert_eq!(h.region_value(), "");
}

#[test]
fn custom_lb_reads_the_configured_ip_header() {
    let mut c = cfg(ProviderKey::CustomLb);
    c.client_ip_header = Some("X-Client-IP".into());
    let h = resolve_headers(
        &c,
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![("X-Client-IP", "198.51.100.9")]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "198.51.100.9");
}

#[test]
fn geo_values_are_trimmed() {
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![("CF-IPCountry", "  DE  ")]),
        None,
        None,
    );
    assert_eq!(h.country_value(), "DE");
}

#[test]
fn empty_geo_values_are_reported_as_empty() {
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![("CF-IPCountry", "   ")]),
        None,
        None,
    );
    assert_eq!(h.country_value(), "");
}

/// A knownbots-verified crawler must produce `Kyno-Known-Bot:
/// googlebot` — the registry id, not a boolean and not the raw
/// User-Agent.
///
/// The verifier is built without background workers
/// (`with_root`) so the test never touches the network: the
/// CIDR is seeded directly.
#[test]
fn verified_crawler_is_reported_as_a_known_bot() {
    let root = std::env::temp_dir().join("kynofront-knownbot-test");
    let validator = knownbots::Validator::with_root(&root).expect("validator");
    validator
        .seed_prefix("googlebot", "203.0.113.0/24")
        .expect("seed googlebot CIDR");
    let h = resolve_headers(
        &cfg(ProviderKey::Direct),
        peer(203, 0, 113, 7),
        &trusted_ranges(),
        headers(vec![]),
        Some("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"),
        Some(&validator),
    );
    assert_eq!(
        h.known_bot_value(),
        "googlebot",
        "a verified crawler must be reported under its registry id"
    );
}

/// A forged User-Agent with an unrelated IP must NOT be reported
/// as a known bot (fail closed).
#[test]
fn forged_user_agent_is_not_a_known_bot() {
    let root = std::env::temp_dir().join("kynofront-knownbot-test");
    let validator = knownbots::Validator::with_root(&root).expect("validator");
    validator
        .seed_prefix("googlebot", "203.0.113.0/24")
        .expect("seed googlebot CIDR");
    let h = resolve_headers(
        &cfg(ProviderKey::Direct),
        peer(198, 51, 100, 9),
        &trusted_ranges(),
        headers(vec![]),
        Some("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"),
        Some(&validator),
    );
    assert_eq!(
        h.known_bot_value(),
        "",
        "a forged User-Agent from an unrelated IP must not verify"
    );
}

#[test]
fn no_verifier_means_not_a_known_bot() {
    let h = resolve_headers(
        &cfg(ProviderKey::Direct),
        peer(203, 0, 113, 7),
        &trusted_ranges(),
        headers(vec![]),
        Some("Mozilla/5.0 (compatible; Googlebot/2.1)"),
        None,
    );
    assert_eq!(h.known_bot_value(), "");
}

#[test]
fn no_client_ip_means_not_a_known_bot() {
    // Cloudflare mode without CF-Connecting-IP: there is no IP
    // to verify against, so the header must be empty.
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(1, 2, 3, 4),
        &trusted_ranges(),
        headers(vec![]),
        Some("Mozilla/5.0 (compatible; Googlebot/2.1)"),
        None,
    );
    assert_eq!(h.known_bot_value(), "");
    assert_eq!(h.client_ip_value(), "");
}

// ── Header trust (issue #465) ───────────────────────────────

/// R2: when the peer is not in the site's verifiable allowlist no
/// provider header is read: the client IP is the peer, the geo stays
/// empty, and the known-bots verdict is computed against the peer (a
/// header that points at a seeded crawler range must not verify).
#[test]
fn untrusted_peer_ignores_provider_headers_geo_and_bot() {
    let root = std::env::temp_dir().join("kynofront-knownbot-test-untrusted-peer");
    let validator = knownbots::Validator::with_root(&root).expect("validator");
    validator
        .seed_prefix("googlebot", "203.0.113.0/24")
        .expect("seed googlebot CIDR");

    let table = ranges_with(ProviderKey::Cloudflare, "173.245.48.0/20");
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(198, 51, 100, 10),
        &table,
        headers(vec![
            ("CF-Connecting-IP", "203.0.113.9"),
            ("CF-IPCountry", "DE"),
            ("CF-Region-Code", "BE"),
        ]),
        Some("Mozilla/5.0 (compatible; Googlebot/2.1; +http://www.google.com/bot.html)"),
        Some(&validator),
    );
    assert_eq!(
        h.client_ip,
        Some("198.51.100.10".parse().expect("ip")),
        "an untrusted peer makes the TCP peer the visitor"
    );
    assert_eq!(h.country, None, "geo is not read from an untrusted peer");
    assert_eq!(h.region, None, "geo is not read from an untrusted peer");
    assert_eq!(
        h.bot, None,
        "the bot verdict is computed against the peer, not the forged header"
    );
    assert_eq!(h.known_bot_value(), "");

    // An empty table for a provider that publishes a list is the
    // same untrusted outcome.
    let empty = ProviderRanges::new();
    let h = resolve_headers(
        &cfg(ProviderKey::Cloudflare),
        peer(198, 51, 100, 10),
        &empty,
        headers(vec![
            ("CF-Connecting-IP", "203.0.113.9"),
            ("CF-IPCountry", "DE"),
            ("CF-Region-Code", "BE"),
        ]),
        None,
        None,
    );
    assert_eq!(h.client_ip, Some("198.51.100.10".parse().expect("ip")));
    assert_eq!(h.country, None);
    assert_eq!(h.region, None);
}

/// R3: a provider with no verifiable source keeps today's behaviour:
/// its client IP and geo headers are read from any peer.
#[test]
fn unverifiable_provider_reads_geo_headers_from_any_peer() {
    let mut c = cfg(ProviderKey::CustomLb);
    c.client_ip_header = Some("X-Client-IP".into());
    c.country_header = Some("X-Country".into());
    c.region_header = Some("X-Region".into());
    let empty = ProviderRanges::new();
    let h = resolve_headers(
        &c,
        peer(198, 51, 100, 1),
        &empty,
        headers(vec![
            ("X-Client-IP", "203.0.113.9"),
            ("X-Country", "DE"),
            ("X-Region", "BE"),
        ]),
        None,
        None,
    );
    assert_eq!(h.client_ip_value(), "203.0.113.9");
    assert_eq!(h.country_value(), "DE");
    assert_eq!(h.region_value(), "BE");
}

#[test]
fn pairs_carry_the_canonical_names() {
    let h = GatewayHeaders {
        bot: Some(BotIdentity {
            name: "googlebot".into(),
            vendor: "Google".into(),
            category: BotCategory::SearchEngine,
        }),
        client_ip: Some("203.0.113.7".parse().unwrap()),
        country: Some("DE"),
        region: Some("BE"),
    };
    let pairs = h.to_pairs();
    let names: Vec<&str> = pairs.iter().map(|(n, _)| *n).collect();
    assert_eq!(
        names,
        vec![
            "Kyno-Known-Bot",
            "Kyno-Client-Ip",
            "Kyno-Client-Country",
            "Kyno-Client-Region"
        ]
    );
    assert_eq!(pairs[0].1, "googlebot");
    assert_eq!(pairs[1].1, "203.0.113.7");
    assert_eq!(pairs[2].1, "DE");
    assert_eq!(pairs[3].1, "BE");
}

/// The `Kyno-Known-Bot` header is always written, even when there is
/// no verified bot — the value is empty, not absent. A consumer
/// therefore asks "is the value non-empty?", and the gateway's
/// write path never has to branch.
#[test]
fn the_known_bot_header_is_always_present() {
    let h = GatewayHeaders::default();
    let pairs = h.to_pairs();
    let known = pairs
        .iter()
        .find(|(n, _)| *n == HEADER_KNOWN_BOT)
        .expect("the Kyno-Known-Bot pair is always there");
    assert_eq!(known.1, "", "no verified bot → an empty value");
    assert_eq!(h.known_bot_value(), "");
}

/// A pending / failed verification is **not** a verified bot, so
/// the header stays empty — the value is the registry id of a
/// bot that actually verified.
#[test]
fn a_failed_verification_carries_no_bot_name() {
    let root = std::env::temp_dir().join("kynofront-knownbot-test");
    let validator = knownbots::Validator::with_root(&root).expect("validator");
    validator
        .seed_prefix("googlebot", "203.0.113.0/24")
        .expect("seed googlebot CIDR");
    // The UA claims Googlebot but the IP is outside the seeded
    // range → the verification fails closed.
    let h = resolve_headers(
        &cfg(ProviderKey::Direct),
        peer(198, 51, 100, 9),
        &trusted_ranges(),
        headers(vec![]),
        Some("Mozilla/5.0 (compatible; Googlebot/2.1)"),
        Some(&validator),
    );
    assert_eq!(h.known_bot_value(), "");
    assert_eq!(h.bot, None);
}

#[test]
fn first_level_headers_lists_the_consulted_names() {
    assert!(cfg(ProviderKey::Direct).first_level_headers().is_empty());
    let cf = cfg(ProviderKey::Cloudflare).first_level_headers();
    assert!(cf.iter().any(|n| n == "CF-Connecting-IP"));
    assert!(cf.iter().any(|n| n == "CF-IPCountry"));

    let mut lb = cfg(ProviderKey::CustomLb);
    lb.client_ip_header = Some("X-Client-IP".into());
    lb.region_header = Some("X-Region".into());
    let names = lb.first_level_headers();
    assert!(names.iter().any(|n| n == "X-Client-IP"));
    assert!(names.iter().any(|n| n == "X-Region"));
    assert!(!names.iter().any(|n| n == "X-Country"));
}

#[test]
fn retired_gateway_header_names_are_the_previous_p_star_set() {
    assert_eq!(
        RETIRED_GATEWAY_HEADER_NAMES,
        [
            "P-Known-Bot",
            "P-Client-Ip",
            "P-Client-Country",
            "P-Client-Region"
        ]
    );
}

#[test]
fn client_ip_normalizer_is_shared() {
    assert_eq!(
        crate::client_ip::normalize_ip("::ffff:203.0.113.7").map(|ip| ip.to_string()),
        Some("203.0.113.7".to_string())
    );
    assert_eq!(
        crate::client_ip::normalize_ip("203.0.113.7:80").map(|ip| ip.to_string()),
        Some("203.0.113.7".to_string())
    );
}

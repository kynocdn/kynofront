//! The DNS provider form's own tests (issue #432).
//!
//! The form's parser is shared by the admin UI and the management
//! API, so the merge rules it applies are the contract both surfaces
//! write by: a field a submission does not carry keeps the stored
//! value, and a credential that has none and gets none is refused.

use std::collections::HashMap;

use pangolin_core::DnsProviderKind;

use crate::i18n::Lang;

use super::mutate;

/// The parameters of a submitted form.
fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect()
}

/// The assembled credential blob, read back as JSON.
fn config_of(assembled: &str) -> serde_json::Value {
    serde_json::from_str(assembled).unwrap_or(serde_json::Value::Null)
}

/// A replacement keeps the stored access key id.
///
/// The fields belong to the credential, not to the submission: a write
/// that leaves one out must not clear it (issue #432, R4).
#[test]
fn a_replacement_keeps_the_stored_access_key_id() {
    let assembled = mutate::assemble_config(
        DnsProviderKind::Aliyun,
        &params(&[("access_key_secret", "the-secret")]),
        Some(
            r#"{"access_key_id":"the-id","access_key_secret":"the-old-secret","region":"cn-beijing"}"#,
        ),
        Lang::En,
    )
    .expect("the stored access key id is kept");
    let config = config_of(&assembled);
    assert_eq!(config["access_key_id"], "the-id");
    assert_eq!(config["access_key_secret"], "the-secret");
}

/// A replacement keeps the stored region.
#[test]
fn a_replacement_keeps_the_stored_region() {
    let assembled = mutate::assemble_config(
        DnsProviderKind::Aliyun,
        &params(&[
            ("access_key_id", "the-id"),
            ("access_key_secret", "the-secret"),
        ]),
        Some(
            r#"{"access_key_id":"the-id","access_key_secret":"the-secret","region":"cn-beijing"}"#,
        ),
        Lang::En,
    )
    .expect("the stored region is kept");
    assert_eq!(config_of(&assembled)["region"], "cn-beijing");
}

/// A credential without a stored region gets the documented default.
#[test]
fn a_credential_without_a_stored_region_gets_the_default() {
    let assembled = mutate::assemble_config(
        DnsProviderKind::Aliyun,
        &params(&[
            ("access_key_id", "the-id"),
            ("access_key_secret", "the-secret"),
        ]),
        None,
        Lang::En,
    )
    .expect("the region falls back to the default");
    assert_eq!(config_of(&assembled)["region"], "cn-hangzhou");
}

/// A replacement keeps the stored secret id.
#[test]
fn a_replacement_keeps_the_stored_secret_id() {
    let assembled = mutate::assemble_config(
        DnsProviderKind::Tencent,
        &params(&[("secret_key", "the-secret")]),
        Some(r#"{"secret_id":"the-id","secret_key":"the-old-secret"}"#),
        Lang::En,
    )
    .expect("the stored secret id is kept");
    let config = config_of(&assembled);
    assert_eq!(config["secret_id"], "the-id");
    assert_eq!(config["secret_key"], "the-secret");
}

/// A credential that has no access key id and gets none is refused.
#[test]
fn a_create_without_an_access_key_id_is_refused() {
    let err = mutate::assemble_config(
        DnsProviderKind::Aliyun,
        &params(&[("access_key_secret", "the-secret")]),
        None,
        Lang::En,
    )
    .expect_err("the create is refused");
    assert!(err.contains("Access Key ID"), "{err}");
}

/// A credential that has no secret id and gets none is refused.
#[test]
fn a_create_without_a_secret_id_is_refused() {
    let err = mutate::assemble_config(
        DnsProviderKind::Tencent,
        &params(&[("secret_key", "the-secret")]),
        None,
        Lang::En,
    )
    .expect_err("the create is refused");
    assert!(err.contains("Secret ID"), "{err}");
}

/// The mask the admin UI renders is not a secret: it keeps the stored
/// one.
#[test]
fn a_replacement_keeps_the_stored_secret_under_the_mask() {
    let assembled = mutate::assemble_config(
        DnsProviderKind::Cloudflare,
        &params(&[("api_token", "••••••••••••")]),
        Some(r#"{"api_token":"the-secret"}"#),
        Lang::En,
    )
    .expect("the stored secret is kept");
    assert_eq!(config_of(&assembled)["api_token"], "the-secret");
}

/// The message a refused form carries.
///
/// The form's own error is a `String`, and the parsed form is not
/// `Debug` — it holds the credential blob in cleartext, and a
/// `Debug` implementation would print it.
fn refusal(
    params: &HashMap<String, String>,
    name: &str,
    existing: Option<&pangolin_core::types::DnsProvider>,
) -> String {
    match mutate::parse_dns_provider_form(params, name, existing, Lang::En) {
        Ok(_) => panic!("the form is refused"),
        Err(message) => message,
    }
}

/// A write that changes the kind needs the credentials of the new
/// kind.
///
/// The stored blob belongs to the stored kind: a replacement that
/// switches kinds must not carry the old kind's secret over, and the
/// new kind's credentials are required instead (issue #432).
#[test]
fn a_write_that_changes_the_kind_needs_the_new_kinds_credentials() {
    let now = chrono::Utc::now();
    let existing = pangolin_core::types::DnsProvider {
        name: "cf".into(),
        kind: DnsProviderKind::Cloudflare,
        enabled: true,
        config: r#"{"api_token":"the-secret"}"#.into(),
        created_at: now,
        updated_at: now,
    };
    // The kind changes to Aliyun and the new kind's secret is
    // missing: the stored Cloudflare token does not fill the gap.
    let message = refusal(
        &params(&[("kind", "aliyun"), ("access_key_id", "the-id")]),
        "cf",
        Some(&existing),
    );
    assert!(message.contains("Access Key Secret"), "{message}");
}

/// A create without a kind is refused: the kind decides which
/// credentials the credential needs (issue #432, R5).
#[test]
fn a_create_without_a_kind_is_refused() {
    let message = refusal(&params(&[("api_token", "the-secret")]), "cf", None);
    assert!(message.contains("dns provider kind"), "{message}");
}

/// A create checks the name; a replacement does not — the name is the
/// stored one, and it was checked when the row was created.
#[test]
fn the_name_is_checked_when_the_credential_is_created() {
    let message = refusal(
        &params(&[("kind", "cloudflare"), ("api_token", "the-secret")]),
        "Not A Name",
        None,
    );
    assert!(message.contains("lowercase"), "{message}");
}

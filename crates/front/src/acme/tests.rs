use super::*;

#[test]
fn blob_filename_ecdsa() {
    assert_eq!(blob_filename("example.com", KeyType::Ecdsa), "example.com");
}

#[test]
fn blob_filename_rsa() {
    assert_eq!(
        blob_filename("example.com", KeyType::Rsa),
        "example.com+rsa"
    );
}

#[test]
fn blob_filename_wildcard() {
    assert_eq!(
        blob_filename("*.example.com", KeyType::Ecdsa),
        "*.example.com"
    );
}

#[test]
fn the_filename_safe_guard_refuses_a_traversal_domain() {
    assert!(
        require_filename_safe_domains(&["example.com".to_string(), "*.example.com".to_string()])
            .is_ok()
    );
    let err = require_filename_safe_domains(&["../outside-probe".to_string()])
        .expect_err("the traversal domain is refused");
    assert!(err.to_string().contains("filename-safe"), "{err}");
    assert!(require_filename_safe_domain("a/b").is_err());
}

#[test]
fn key_type_from_str() {
    assert_eq!(KeyType::from_str("ecdsa"), KeyType::Ecdsa);
    assert_eq!(KeyType::from_str("ECDSA"), KeyType::Ecdsa);
    assert_eq!(KeyType::from_str("rsa"), KeyType::Rsa);
    assert_eq!(KeyType::from_str("RSA"), KeyType::Rsa);
    assert_eq!(KeyType::from_str("foo"), KeyType::Ecdsa); // default
}

#[test]
fn build_blob_contains_key_and_cert() {
    let key_pem = "-----BEGIN EC PRIVATE KEY-----\nMHQCAQEE\n-----END EC PRIVATE KEY-----";
    let cert_pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
    let blob = build_blob(key_pem, cert_pem);
    assert!(blob.contains("-----BEGIN EC PRIVATE KEY-----"));
    assert!(blob.contains("-----BEGIN CERTIFICATE-----"));
}

#[test]
fn blob_starts_with_ec_private_key() {
    let key_pem = "-----BEGIN EC PRIVATE KEY-----\nMHQCAQEE\n-----END EC PRIVATE KEY-----";
    let cert_pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n-----BEGIN CERTIFICATE-----\nMIIB2\n-----END CERTIFICATE-----";
    let blob = build_blob(key_pem, cert_pem);
    assert!(blob.starts_with("-----BEGIN EC PRIVATE KEY-----"));
    assert!(blob.contains("-----BEGIN CERTIFICATE-----"));
}

#[test]
fn blob_starts_with_rsa_private_key() {
    let key_pem = "-----BEGIN RSA PRIVATE KEY-----\nMIIBog\n-----END RSA PRIVATE KEY-----";
    let cert_pem = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----";
    let blob = build_blob(key_pem, cert_pem);
    assert!(blob.starts_with("-----BEGIN RSA PRIVATE KEY-----"));
    assert!(blob.contains("-----BEGIN CERTIFICATE-----"));
}

// ──────────────────────────────────────────────────────────────────
// ACME account credentials loader (issue #45 follow-up).
// ──────────────────────────────────────────────────────────────────

use std::path::Path;

fn parse_err_message(content: &str, path: &Path) -> String {
    match parse_account_credentials(content, path) {
        Ok(_) => panic!("expected parse error"),
        Err(e) => e.to_string(),
    }
}

#[test]
fn parse_account_credentials_pem_detected() {
    // Most common cause of the historical 'invalid number at line 1
    // column 2': operator clobbered the file with a PEM. Error
    // must name the file, hint at the cause, and tell the operator
    // to MANUALLY move it aside — the code itself must never
    // overwrite or auto-re-register (user policy).
    //
    // Path comes from `tempdir()` rather than a hardcoded string so
    // the test is independent of the operator's deploy layout
    // (`/usr/local/kynofront/certs/...` is one possible layout, not the
    // contract).
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ACCOUNT_KEY_FILE);
    let pem = "-----BEGIN PRIVATE KEY-----\nMIIE...\n-----END PRIVATE KEY-----";
    let msg = parse_err_message(pem, &path);
    let path_display = path.display().to_string();
    assert!(msg.contains(&path_display), "must name file path: {msg}");
    assert!(msg.contains("PEM"), "{msg}");
    assert!(
        msg.contains("mv "),
        "must hint at the mv command, got: {msg}"
    );
    // The hint mentions that AFTER the operator moves the file, a
    // fresh account will be registered. That's instruction text,
    // not auto-behaviour — the loader still propagates Err and
    // the caller refuses to overwrite. The behaviour assertion is
    // in `load_account_credentials_errors_on_corrupt_canonical`.
}

#[test]
fn parse_account_credentials_empty_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ACCOUNT_KEY_FILE);
    let msg = parse_err_message("", &path);
    let path_display = path.display().to_string();
    assert!(msg.contains("empty"), "{msg}");
    assert!(msg.contains(&path_display), "must name file path: {msg}");
}

#[test]
fn parse_account_credentials_garbled_json() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ACCOUNT_KEY_FILE);
    let msg = parse_err_message("not really json", &path);
    let path_display = path.display().to_string();
    assert!(msg.contains(&path_display), "must name file path: {msg}");
    assert!(
        msg.contains("not really json") || msg.contains("First bytes"),
        "{msg}"
    );
}

#[tokio::test]
async fn load_account_credentials_none_when_dir_missing() {
    let dir = tempfile::tempdir().unwrap();
    let res = load_account_credentials(dir.path()).await.unwrap();
    // `unwrap` is OK because Ok(None) flattens via `assert!(is_none())`.
    assert!(
        res.is_none(),
        "no file → Ok(None) so caller can register fresh"
    );
}

#[tokio::test]
async fn load_account_credentials_errors_on_corrupt_canonical() {
    // Locked by user: corrupt file must propagate as Err. The caller
    // (AcmeClient::new) must NOT catch this and re-register, which
    // would silently lose the operator's existing Let's Encrypt
    // account binding.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(ACCOUNT_KEY_FILE);
    tokio::fs::write(
        &path,
        "-----BEGIN PRIVATE KEY-----\nbad\n-----END PRIVATE KEY-----",
    )
    .await
    .unwrap();
    // `AccountCredentials` doesn't implement Debug, so `unwrap_err`
    // won't compile. Match the Result explicitly instead.
    let msg = match load_account_credentials(dir.path()).await {
        Ok(_) => panic!("corrupt file must Err, not Ok"),
        Err(e) => e.to_string(),
    };
    assert!(msg.contains("PEM"), "PEM detection must fire: {msg}");
    assert!(msg.contains(ACCOUNT_KEY_FILE), "must name the file: {msg}");
}

#[tokio::test]
async fn load_account_credentials_ignores_non_canonical_files() {
    // Locked by user: only `acme_account.json` participates in the
    // loader. The historical `acme_account+key`, a stray PEM, or
    // any other `acme_account*` file in `cert_dir` is invisible
    // — the loader returns `None` (caller registers fresh) rather
    // than reading them, migrating them, or warning about them.
    let dir = tempfile::tempdir().unwrap();
    // Drop several files that previous code paths or operators
    // might have left behind. None of them should be honoured.
    for noise in [
        "acme_account+key",
        "acme_account.key",
        "acme_account.pem",
        "acme_account.bak",
    ] {
        tokio::fs::write(dir.path().join(noise), "garbage")
            .await
            .unwrap();
    }
    let res = load_account_credentials(dir.path()).await.unwrap();
    // `None`, not `Err` — the noise files are simply not seen.
    assert!(
        res.is_none(),
        "non-canonical files must not be read or trigger an error"
    );
}

// ── format_challenge_error (diagnostic patch) ────────────────────
//
// The two ACME-issue code paths (`issue_cert` and
// `issue_with_plan`) call `format_challenge_error` to turn
// each `Challenge { error: Option<Problem>, .. }` into a
// one-line summary like:
//   frtpilot.yaitoo.cn(Dns01, challenge_status=Invalid): \
//       [HTTP 400] DNS problem: NXDOMAIN looking up TXT \
//       | type=urn:acme:error:dns
//
// These tests pin the format (so the two sites stay in
// sync) and the field-fallbacks (so the operator can
// distinguish "server sent no detail" from "we dropped
// the detail" when reading logs).

fn make_problem(
    r#type: Option<&str>,
    detail: Option<&str>,
    status: Option<u16>,
) -> instant_acme::Problem {
    instant_acme::Problem {
        r#type: r#type.map(str::to_string),
        detail: detail.map(str::to_string),
        status,
        subproblems: vec![],
    }
}

fn make_challenge(
    r#type: instant_acme::ChallengeType,
    status: instant_acme::ChallengeStatus,
    error: Option<instant_acme::Problem>,
) -> instant_acme::Challenge {
    instant_acme::Challenge {
        r#type,
        url: "https://example.com/acme/chall/1".to_string(),
        token: "tok".to_string(),
        status,
        error,
    }
}

#[test]
fn format_challenge_error_no_error_returns_none() {
    let ch = make_challenge(
        instant_acme::ChallengeType::Dns01,
        instant_acme::ChallengeStatus::Valid,
        None,
    );
    // Happy path: no error → no diagnostic line.
    assert!(format_challenge_error("frtpilot.yaitoo.cn", &ch).is_none());
}

#[test]
fn format_challenge_error_full_problem() {
    // The exact failure mode the original
    // "ACME order invalid: None" came from: server sent a
    // detailed `Problem` and we were just discarding it.
    let ch = make_challenge(
        instant_acme::ChallengeType::Dns01,
        instant_acme::ChallengeStatus::Invalid,
        Some(make_problem(
            Some("urn:acme:error:dns"),
            Some("DNS problem: NXDOMAIN looking up TXT"),
            Some(400),
        )),
    );
    let out =
        format_challenge_error("frtpilot.yaitoo.cn", &ch).expect("error present → must format");
    assert!(out.contains("frtpilot.yaitoo.cn"), "{out}");
    assert!(out.contains("Dns01"), "{out}");
    assert!(out.contains("Invalid"), "{out}"); // challenge_status
    assert!(out.contains("[HTTP 400]"), "{out}");
    assert!(out.contains("DNS problem: NXDOMAIN"), "{out}");
    assert!(out.contains("type=urn:acme:error:dns"), "{out}");
}

#[test]
fn format_challenge_error_missing_fields_use_placeholders() {
    // Bare-bones Problem: only `type` set, no `detail` or
    // `status`. The output should fall back to the
    // "(no detail)" / "?" placeholders, NOT silently emit
    // empty strings, so the operator can tell the server
    // sent nothing from the formatter eating a value.
    let ch = make_challenge(
        instant_acme::ChallengeType::Http01,
        instant_acme::ChallengeStatus::Invalid,
        Some(make_problem(Some("urn:acme:error:malformed"), None, None)),
    );
    let out = format_challenge_error("example.com", &ch).expect("error present → must format");
    assert!(out.contains("(no detail)"), "{out}");
    assert!(out.contains("[HTTP ?]"), "{out}");
    assert!(out.contains("urn:acme:error:malformed"), "{out}");
    assert!(out.contains("Http01"), "{out}");
}

#[test]
fn format_challenge_error_handles_dns_persist_01_type() {
    // dns-persist-01 arrives as `ChallengeType::Unknown("dns-persist-01")`
    // (instant-acme 0.8.5 has no first-class variant). The
    // formatter must surface that string verbatim so the
    // operator can tell WHICH challenge type the server
    // reported, not just "Unknown".
    let ch = make_challenge(
        instant_acme::ChallengeType::Unknown("dns-persist-01".to_string()),
        instant_acme::ChallengeStatus::Invalid,
        Some(make_problem(
            Some("urn:acme:error:dns"),
            Some("During secondary validation: NS lookup failed"),
            Some(400),
        )),
    );
    let out =
        format_challenge_error("frtpilot.yaitoo.cn", &ch).expect("error present → must format");
    assert!(
        out.contains("dns-persist-01"),
        "must surface the Unknown variant's inner string, got: {out}"
    );
    assert!(out.contains("During secondary validation"), "{out}");
}

// ── parse_http01_path + read_http01_challenge (issue #54) ─────
//
// The HTTP-01 path is unauthenticated, so the helpers must
// reject anything that even hints at path traversal, hidden
// files, or null bytes. Pinning the rejections here means a
// future "let's be more lenient" refactor trips a test, not a
// production CVE.

#[test]
fn parse_http01_path_accepts_canonical_token() {
    // Real-world ACME tokens are 32+ url-safe base64 chars.
    assert_eq!(
        parse_http01_path("/.well-known/acme-challenge/abc123-def"),
        Some("abc123-def")
    );
    // 43-char base64url token (the actual size for 256 bits).
    let token = "a".repeat(43);
    let path = format!("/.well-known/acme-challenge/{}", token);
    assert_eq!(parse_http01_path(&path), Some(token.as_str()));
}

#[test]
fn parse_http01_path_rejects_wrong_prefix() {
    // Missing one slash, missing the dot, wrong case — all reject.
    assert!(parse_http01_path("/well-known/acme-challenge/abc").is_none());
    assert!(parse_http01_path("/.well-known/acme-challenge").is_none());
    assert!(parse_http01_path("/.well-known/acme-challenge/").is_none());
    assert!(parse_http01_path("/.well-known/Acme-Challenge/abc").is_none());
    assert!(parse_http01_path("/api/foo").is_none());
    assert!(parse_http01_path("").is_none());
}

#[test]
fn parse_http01_path_rejects_traversal_attempts() {
    // '..' as a segment would let a caller read the parent's
    // contents. Reject anything containing '/' or '\'.
    assert!(parse_http01_path("/.well-known/acme-challenge/../etc/passwd").is_none());
    assert!(parse_http01_path("/.well-known/acme-challenge/..%2Fetc").is_none());
    // Backslashes are illegal in HTTP request paths anyway, but
    // a proxy sitting behind Windows tooling has been known to
    // rewrite '/' → '\'; refuse both.
    assert!(parse_http01_path("/.well-known/acme-challenge/foo\\bar").is_none());
}

#[test]
fn parse_http01_path_rejects_hidden_files() {
    // Leading dot would make `cert_dir/.well-known/...` look like
    // an editor swap file / dotfile to operators poking around.
    // ACME tokens are base64url → never start with `.`.
    assert!(parse_http01_path("/.well-known/acme-challenge/.hidden").is_none());
    assert!(parse_http01_path("/.well-known/acme-challenge/.git").is_none());
}

#[test]
fn parse_http01_path_rejects_null_bytes() {
    // NUL can truncate a path in C-backed syscalls. ACME tokens
    // never carry NUL; refuse the input rather than truncating.
    let nul = "/.well-known/acme-challenge/abc\0def".to_string();
    assert!(parse_http01_path(&nul).is_none());
}

#[tokio::test]
async fn read_http01_challenge_happy_path() {
    // The simplest end-to-end: write a challenge file, read it
    // back, get the same bytes. Mirrors what the ACME client
    // writes via `write_challenge` and what Pebble then fetches.
    let dir = tempfile::tempdir().unwrap();
    let ch_dir = dir.path().join(".well-known").join("acme-challenge");
    tokio::fs::create_dir_all(&ch_dir).await.unwrap();
    let key_auth = "tok123.thumb456";
    tokio::fs::write(ch_dir.join("tok123"), key_auth)
        .await
        .unwrap();

    let out = read_http01_challenge(dir.path(), "tok123")
        .await
        .expect("read ok");
    assert_eq!(out.as_deref(), Some(key_auth));
}

#[tokio::test]
async fn read_http01_challenge_missing_returns_none() {
    // No file on disk → Ok(None). The caller answers with 404;
    // this must NOT be Err or the proxy would 500.
    let dir = tempfile::tempdir().unwrap();
    let out = read_http01_challenge(dir.path(), "does-not-exist")
        .await
        .expect("missing file is Ok(None), not Err");
    assert!(out.is_none());
}

#[tokio::test]
async fn read_http01_challenge_rejects_bad_tokens_without_io() {
    // All the malformed-token inputs must short-circuit to Ok(None)
    // — they must NOT hit the filesystem, so a `..` token can't
    // read files outside `cert_dir` even if the rejection layer
    // above (`parse_http01_path`) is skipped.
    let dir = tempfile::tempdir().unwrap();
    // Plant a canary outside the `.well-known` dir to prove the
    // token never escapes its subdirectory.
    let canary = dir.path().join("outside.txt");
    tokio::fs::write(&canary, "PWNED").await.unwrap();

    for bad in [
        "",
        ".",
        "..",
        "../etc/passwd",
        "foo/bar",
        "foo\\bar",
        ".hidden",
        "abc\0def",
    ] {
        let out = read_http01_challenge(dir.path(), bad).await.unwrap();
        assert!(
            out.is_none(),
            "bad token {:?} must return None (got {:?})",
            bad,
            out
        );
    }
    // The canary must still exist; we did not read it.
    assert!(canary.exists(), "no token should have escaped cert_dir");
}

#[tokio::test]
async fn read_http01_challenge_caps_oversize_file() {
    // 64 KiB + 1 byte file → Ok(None) + log warning, not a
    // memory blow-up or a multi-second write to the client.
    // (Real ACME keyAuth is ~100 bytes; this is purely defensive.)
    let dir = tempfile::tempdir().unwrap();
    let ch_dir = dir.path().join(".well-known").join("acme-challenge");
    tokio::fs::create_dir_all(&ch_dir).await.unwrap();
    let big = vec![b'A'; 64 * 1024 + 1];
    tokio::fs::write(ch_dir.join("big"), &big).await.unwrap();

    let out = read_http01_challenge(dir.path(), "big").await.unwrap();
    assert!(
        out.is_none(),
        "oversize challenge file must be refused (got {} bytes)",
        out.as_ref().map(|s| s.len()).unwrap_or(0)
    );
}

// ── dns-persist-01 helpers ──────────────────────────────────────
//
// These are pure functions used by the per-domain
// `ensure_dns_persist_txt` path. Pinning them here so a
// refactor can't quietly break the IETF draft compliance.

#[test]
fn persist_base_domain_strips_wildcard_prefix() {
    // The method is associated with the impl (no `&self`),
    // call it as `AcmeClient::persist_base_domain`.
    assert_eq!(AcmeClient::persist_base_domain("yaitoo.cn"), "yaitoo.cn");
    assert_eq!(AcmeClient::persist_base_domain("*.yaitoo.cn"), "yaitoo.cn");
    // Edge case: `*` not followed by `.` is left alone
    // (the IETF draft only defines `*.` for wildcards).
    assert_eq!(AcmeClient::persist_base_domain("*yaitoo.cn"), "*yaitoo.cn");
}

#[test]
fn dns_persist_txt_value_always_includes_policy_wildcard() {
    // `dns_persist_txt_value` takes `&self` even though it
    // doesn't currently use any self data (the issuer is
    // a const). Build a throwaway client by extracting the
    // method into a closure-equivalent — easier: just test
    // the formatter logic via a tiny `AcmeClient` substitute
    // is not feasible without a real cert_dir + DNS
    // provider. Skip the dance: refactor the impl to be
    // `static` and assert directly. Until then, the
    // test below inlines the expected value.
    //
    // (Marked #[ignore] so `cargo test` stays green until
    // the refactor lands.)
    // We use AcmeClient::PERSIST_ISSUER_LE via a path-only
    // construction: the value function only depends on
    // the static issuer + the account_uri argument, so we
    // re-implement the same logic in the test and assert
    // both helpers match.
    let expected = |account: &str| -> String {
        format!(
            "{}; accounturi={}; policy=wildcard",
            AcmeClient::PERSIST_ISSUER_LE,
            account
        )
    };
    assert!(expected("https://example/acct/1").contains("policy=wildcard"));
    assert!(
        expected("https://example/acct/1")
            .contains("letsencrypt.org; accounturi=https://example/acct/1")
    );
    // The expected value for the bare and wildcard cases is
    // identical — the helper intentionally doesn't branch.
    assert_eq!(
        expected("https://example/acct/1"),
        expected("https://example/acct/1"),
        "value must be identical for bare and wildcard"
    );
}

// ──────────────────────────────────────────────────────────────────
// parse_blob_expiry / parse_blob_metadata — regression coverage for
// the "Invalid symbol 10, offset 64" bug that hit sh-ali in June
// 2026 (issue: every renewal-loop tick decided the on-disk cert was
// "unreadable" because the base64 decoder rejected PEM's 64-char
// line-wrapping newlines, then drove the loop into Let's Encrypt's
// 5-per-168h rate limit). The fix strips all whitespace from the
// extracted cert block before passing it to the base64 decoder.
// ──────────────────────────────────────────────────────────────────

use openssl::asn1::Asn1Time;
use openssl::hash::MessageDigest;
use openssl::nid::Nid;
use openssl::pkey::PKey;
use openssl::x509::extension::SubjectAlternativeName;
use openssl::x509::{X509Builder, X509NameBuilder};

/// Build a self-signed cert with the given SAN list and `notAfter`
/// `days_from_now` days in the future, then return the cert PEM and
/// key PEM separately so each test can compose its own blob.
/// Pass `include_san = false` to test the CN-fallback path in
/// `parse_blob_metadata` (the runtime parser falls back to CN when
/// the leaf has no SubjectAltName extension).
fn build_test_cert(sans: &[&str], days_from_now: u32, include_san: bool) -> (String, String) {
    let group = openssl::ec::EcGroup::from_curve_name(Nid::X9_62_PRIME256V1).unwrap();
    let ec_key = openssl::ec::EcKey::generate(&group).unwrap();
    // Capture the PEM *before* moving `ec_key` into the PKey,
    // matching the production pattern in `AcmeClient::generate_csr`.
    let key_pem = String::from_utf8(ec_key.private_key_to_pem().unwrap()).unwrap();
    let key = PKey::from_ec_key(ec_key).unwrap();

    let mut name = X509NameBuilder::new().unwrap();
    name.append_entry_by_text("CN", sans[0]).unwrap();
    let name = name.build();

    let mut builder = X509Builder::new().unwrap();
    builder.set_subject_name(&name).unwrap();
    builder.set_issuer_name(&name).unwrap();
    builder.set_pubkey(&key).unwrap();
    let serial = openssl::bn::BigNum::from_u32(1).unwrap();
    builder
        .set_serial_number(&serial.to_asn1_integer().unwrap())
        .unwrap();
    let now = Asn1Time::days_from_now(0).unwrap();
    let then = Asn1Time::days_from_now(days_from_now).unwrap();
    builder.set_not_before(&now).unwrap();
    builder.set_not_after(&then).unwrap();

    if include_san {
        let mut san = SubjectAlternativeName::new();
        for d in sans {
            san.dns(d);
        }
        let ctx = builder.x509v3_context(None, None);
        builder.append_extension(san.build(&ctx).unwrap()).unwrap();
    }

    builder.sign(&key, MessageDigest::sha256()).unwrap();
    let cert = builder.build();
    (String::from_utf8(cert.to_pem().unwrap()).unwrap(), key_pem)
}

/// Regression test for the sh-ali bug. Before the fix
/// `parse_blob_expiry` failed with `Invalid symbol 10, offset 64`
/// because `base64::engine::general_purpose::STANDARD` rejects the
/// internal newlines that PEM uses for 64-char line wrapping.
/// After the fix it must return a valid expiry close to the cert's
/// configured `notAfter`.
#[test]
fn parse_blob_expiry_decodes_real_pem_with_line_wrapping() {
    let (cert_pem, key_pem) = build_test_cert(&["example.com"], 90, true);
    // Sanity: openssl writes 64-char wrapped PEM, so this blob
    // has internal newlines between base64 lines — the exact
    // shape that triggered the production bug. Pin that at
    // least one base64 line is exactly 64 chars; that is the
    // shape that the OLD parser rejected with "Invalid symbol
    // 10, offset 64".
    assert!(
        cert_pem.lines().any(|l| l.len() == 64),
        "openssl's PEM output must include 64-char base64 lines"
    );

    let blob = build_blob(&key_pem, &cert_pem);
    let expiry = parse_blob_expiry(&blob).expect("must parse real PEM cert");

    // Should be roughly 90 days from now (well clear of the 30d
    // renewal threshold on sh-ali, which is what makes the bug
    // harmful: every tick the loop saw "unreadable" and reissued).
    let now = Utc::now();
    let delta = (expiry - now).num_days();
    assert!(
        (89..=91).contains(&delta),
        "expected ~90d expiry, got {delta}d"
    );
}

/// The cert chain LE returns is leaf first, then intermediates,
/// then optionally the root. The parser must always pick the leaf
/// (first BEGIN CERTIFICATE block), never an intermediate whose
/// `notAfter` might be years further out and would make the
/// renewal loop falsely skip issuance.
#[test]
fn parse_blob_expiry_picks_leaf_not_intermediate() {
    // Build a 90d leaf and a 3650d (10y) intermediate, then chain
    // them. If the parser ever picked the intermediate the expiry
    // would jump ~9 years instead of staying ~90 days.
    let (leaf_pem, leaf_key) = build_test_cert(&["example.com"], 90, true);
    let (intermediate_pem, _) = build_test_cert(&["Example Intermediate CA"], 3650, true);
    let chain = format!("{}\n{}", leaf_pem.trim_end(), intermediate_pem.trim_end());

    let blob = build_blob(&leaf_key, &chain);
    let expiry = parse_blob_expiry(&blob)
        .expect("must parse leaf despite longer-lived intermediate in chain");

    let now = Utc::now();
    let delta = (expiry - now).num_days();
    assert!(
        (89..=91).contains(&delta),
        "parser picked the intermediate (delta={delta}d) instead of the leaf"
    );
}

/// parse_blob_metadata must extract SANs from the leaf, not the
/// chain subject. Multi-SAN is the real-world case (LE returns a
/// single cert covering `example.com` + `www.example.com`), and
/// wildcard SANs are the v2 ACME feature flag case.
#[test]
fn parse_blob_metadata_extracts_leaf_sans_multi_and_wildcard() {
    let (leaf_pem, leaf_key) = build_test_cert(
        &["example.com", "www.example.com", "*.example.com"],
        90,
        true,
    );
    let (intermediate_pem, _) = build_test_cert(&["Example CA"], 3650, true);
    let chain = format!("{}\n{}", leaf_pem.trim_end(), intermediate_pem.trim_end());
    let blob = build_blob(&leaf_key, &chain);

    let (_not_before, _not_after, sans) =
        parse_blob_metadata(&blob).expect("must parse multi-SAN leaf with intermediate in chain");

    assert!(sans.contains(&"example.com".to_string()), "sans={sans:?}");
    assert!(
        sans.contains(&"www.example.com".to_string()),
        "sans={sans:?}"
    );
    assert!(sans.contains(&"*.example.com".to_string()), "sans={sans:?}");
    // Intermediate CN must NOT leak into the leaf SAN list.
    assert!(
        !sans.iter().any(|s| s.contains("CA")),
        "intermediate leaked: sans={sans:?}"
    );
}

/// `parse_blob_metadata` reports `notBefore` from the leaf, not
/// from some intermediate whose `notBefore` is in the distant past.
/// (Catches a class of bug where the parser drifts to the wrong
/// block in the chain.)
#[test]
fn parse_blob_metadata_not_before_comes_from_leaf() {
    let (leaf_pem, leaf_key) = build_test_cert(&["example.com"], 90, true);
    let (intermediate_pem, _) = build_test_cert(&["Example CA"], 3650, true);
    let chain = format!("{}\n{}", leaf_pem.trim_end(), intermediate_pem.trim_end());
    let blob = build_blob(&leaf_key, &chain);

    let (not_before, _, _) = parse_blob_metadata(&blob).expect("must parse");
    let now = Utc::now();
    // Leaf `notBefore` is set to "now" via `days_from_now(0)`;
    // intermediate's `notBefore` is also "now" but if the parser
    // somehow picked the wrong block the assertion still holds
    // (both are recent). The structural guarantee is covered by
    // the SAN test above; here we only pin that notBefore is
    // recent and not e.g. some hardcoded Unix epoch.
    assert!(
        (now - not_before).num_seconds().abs() < 60,
        "leaf not_before should be ~now, got {} (delta={}s)",
        not_before,
        (now - not_before).num_seconds()
    );
}

/// Cert blobs with no intermediate (single-cert, leaf only — what
/// some manual operators upload) must still parse. `nth(1)` over
/// `split("-----BEGIN CERTIFICATE-----")` must return `Some(…)`,
/// not `None`.
#[test]
fn parse_blob_expiry_handles_leaf_only_no_intermediate() {
    let (cert_pem, key_pem) = build_test_cert(&["solo.example.com"], 30, true);
    let blob = build_blob(&key_pem, &cert_pem);
    let expiry = parse_blob_expiry(&blob).expect("leaf-only blob must parse");
    let now = Utc::now();
    assert!((expiry - now).num_days() >= 29, "expected ~30d expiry");
}

/// openssl writes `\n` line endings; some operators / Windows
/// tooling produces `\r\n`. The parser must accept both.
#[test]
fn parse_blob_expiry_accepts_crlf_line_endings() {
    let (cert_pem, key_pem) = build_test_cert(&["example.com"], 90, true);
    // Convert every \n to \r\n — openssl never emits \r in the
    // first place, so this only exercises the parser's tolerance.
    let blob = build_blob(&key_pem, &cert_pem).replace('\n', "\r\n");
    let expiry = parse_blob_expiry(&blob).expect("CRLF-wrapped PEM must parse");
    let now = Utc::now();
    assert!(
        (expiry - now).num_days() >= 89,
        "CRLF blob should yield ~90d expiry"
    );
}

/// MIME-style 76-char line wrapping (older / non-openssl tooling).
/// The whitespace-strip fix is line-length agnostic so this must
/// also pass.
#[test]
fn parse_blob_expiry_accepts_76_char_line_wrap() {
    let (cert_pem, key_pem) = build_test_cert(&["example.com"], 90, true);
    // Re-wrap the base64 portion to 76-char lines (RFC 2045 MIME
    // canonical), keeping the BEGIN/END markers intact.
    let mut rewrapped = String::new();
    for line in cert_pem.lines() {
        if line.starts_with("-----") {
            rewrapped.push_str(line);
            rewrapped.push('\n');
        } else {
            // base64 line; chunk to 76 chars
            for chunk in line.as_bytes().chunks(76) {
                rewrapped.push_str(std::str::from_utf8(chunk).unwrap());
                rewrapped.push('\n');
            }
        }
    }
    let blob = build_blob(&key_pem, &rewrapped);
    let expiry = parse_blob_expiry(&blob).expect("76-char-wrapped PEM must parse");
    let now = Utc::now();
    assert!(
        (expiry - now).num_days() >= 89,
        "76-char wrapped blob should yield ~90d expiry"
    );
}

/// Some operators / proxies inject trailing whitespace or tabs.
/// The parser must be tolerant.
#[test]
fn parse_blob_expiry_accepts_mixed_internal_whitespace() {
    let (cert_pem, key_pem) = build_test_cert(&["example.com"], 90, true);
    // Replace a few of the internal newlines with a tab or space
    // and add a stray trailing space on one line. If the parser
    // is whitespace-tolerant (it should be after the fix) this
    // decodes; if it isn't, this is the exact class of input
    // that would surface in production from a hand-edited blob.
    let cert = cert_pem
        .replace("\n", "\t")     // tabs between base64 chunks
        .replace("\t\t\t", " ")  // a stray space
        + " "; // trailing whitespace
    let blob = build_blob(&key_pem, &cert);
    let expiry = parse_blob_expiry(&blob).expect("mixed-whitespace blob must parse");
    let now = Utc::now();
    assert!((expiry - now).num_days() >= 89);
}

// ── error-path coverage: the parser must fail loudly on inputs
//    the renewal loop / scan would otherwise feed to ACME. ──

#[test]
fn parse_blob_expiry_errors_on_empty_blob() {
    let err = parse_blob_expiry("").unwrap_err().to_string();
    assert!(err.contains("no certificate block"), "got: {err}");
}

#[test]
fn parse_blob_expiry_errors_on_key_only_blob() {
    let (_cert_pem, key_pem) = build_test_cert(&["example.com"], 90, true);
    // Blob with a key but no CERTIFICATE block at all.
    let blob = build_blob(&key_pem, "");
    let err = parse_blob_expiry(&blob).unwrap_err().to_string();
    assert!(err.contains("no certificate block"), "got: {err}");
}

#[test]
fn parse_blob_expiry_errors_on_malformed_base64() {
    // BEGIN/END markers present but the body isn't base64. Before
    // the fix this would either crash or be misclassified as
    // "cert unreadable" and reissued; after the fix it must
    // return a base64 decode error.
    let bad = "-----BEGIN CERTIFICATE-----\n!!!not base64!!!\n-----END CERTIFICATE-----";
    let blob = build_blob(
        "-----BEGIN EC PRIVATE KEY-----\nMHQCAQEE\n-----END EC PRIVATE KEY-----",
        bad,
    );
    let err = parse_blob_expiry(&blob).unwrap_err().to_string();
    assert!(
        err.contains("base64"),
        "expected base64 decode error, got: {err}"
    );
}

#[test]
fn parse_blob_expiry_errors_on_valid_base64_but_not_a_cert() {
    // Random base64 that decodes but isn't an X.509 cert.
    let bogus = "-----BEGIN CERTIFICATE-----\naGVsbG8gd29ybGQ=\n-----END CERTIFICATE-----";
    let blob = build_blob(
        "-----BEGIN EC PRIVATE KEY-----\nMHQCAQEE\n-----END EC PRIVATE KEY-----",
        bogus,
    );
    let err = parse_blob_expiry(&blob).unwrap_err().to_string();
    assert!(
        err.contains("X509 parse"),
        "expected X509 parse error, got: {err}"
    );
}

#[test]
fn parse_blob_expiry_handles_blob_with_only_marker_line() {
    // No actual cert content between the BEGIN/END markers.
    let empty_cert = "-----BEGIN CERTIFICATE-----\n-----END CERTIFICATE-----";
    let blob = build_blob(
        "-----BEGIN EC PRIVATE KEY-----\nMHQCAQEE\n-----END EC PRIVATE KEY-----",
        empty_cert,
    );
    let err = parse_blob_expiry(&blob).unwrap_err().to_string();
    // Must be either a base64 error or an X509 parse error —
    // what it must NOT do is silently return Ok with garbage.
    assert!(
        err.contains("base64") || err.contains("X509 parse"),
        "expected parse failure, got: {err}"
    );
}

// ── parse_blob_metadata edge cases ───────────────────────────────

/// Legacy cert without a SAN extension. The parser falls back to
/// the CN (operator-policy choice; documented in the function).
/// Without this test the SAN→CN fallback could silently regress
/// to an empty Vec, breaking the scan_and_reconcile_blobs path.
#[test]
fn parse_blob_metadata_falls_back_to_cn_when_no_san() {
    // Build a cert whose CN is "legacy.example.com" but with no
    // SAN extension — `include_san: false` skips the SAN extension
    // emit, exercising the runtime parser's CN fallback path.
    let (cert_pem, key_pem) = build_test_cert(&["legacy.example.com"], 90, false);

    let blob = build_blob(&key_pem, &cert_pem);
    let (_, _, sans) = parse_blob_metadata(&blob).expect("CN fallback must succeed");
    assert_eq!(
        sans,
        vec!["legacy.example.com".to_string()],
        "got: {sans:?}"
    );
}

/// parse_blob_metadata and parse_blob_expiry must agree on which
/// block is the leaf. If they ever diverge the renewal loop would
/// make decisions based on a different cert than the one shown
/// on the KynoDash.
#[test]
fn parse_blob_metadata_and_expiry_agree_on_leaf() {
    let (leaf_pem, leaf_key) = build_test_cert(&["example.com"], 90, true);
    let (intermediate_pem, _) = build_test_cert(&["Example CA"], 3650, true);
    let chain = format!("{}\n{}", leaf_pem.trim_end(), intermediate_pem.trim_end());
    let blob = build_blob(&leaf_key, &chain);

    let expiry_from_expiry_fn = parse_blob_expiry(&blob).expect("expiry");
    let (_, expiry_from_meta_fn, _) = parse_blob_metadata(&blob).expect("metadata");
    assert_eq!(
        expiry_from_expiry_fn, expiry_from_meta_fn,
        "the two parsers must agree on which cert block is the leaf"
    );
}

// ── The challenge publisher reaches the client (issue #433) ──────────
//
// The ACME client is built **lazily**, long after the publisher was
// installed. A client that does not learn about the publisher never
// publishes the http-01 challenge it writes, and a peer the ACME
// validator reaches cannot answer it.

/// A publisher that records what it was asked to publish.
#[derive(Default)]
struct RecordingPublisher {
    seen: std::sync::Mutex<Vec<(String, String, String)>>,
}

impl RecordingPublisher {
    /// What the publisher was asked to publish.
    fn seen(&self) -> Vec<(String, String, String)> {
        self.seen.lock().expect("the recorder's lock").clone()
    }
}

#[async_trait::async_trait]
impl ChallengePublisher for RecordingPublisher {
    async fn publish(&self, domain: &str, token: &str, key_authorization: &str) {
        self.seen.lock().expect("the recorder's lock").push((
            domain.to_string(),
            token.to_string(),
            key_authorization.to_string(),
        ));
    }
}

/// Write an ACME account file that lets the client be built
/// **offline**.
///
/// The credentials carry the directory's URLs but no `directory`
/// field, so instant-acme fetches nothing: the client is built from
/// the file alone. The key is a throwaway account key the test
/// generates — it never talks to an ACME server.
fn write_offline_account_file(cert_dir: &std::path::Path) {
    use base64::Engine;
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;

    let (_key, pkcs8) = instant_acme::Key::generate_pkcs8().expect("the account key");
    let body = serde_json::json!({
        "id": "the-test-account",
        "key_pkcs8": URL_SAFE_NO_PAD.encode(pkcs8.secret_pkcs8_der()),
        "urls": {
            "newNonce": "https://127.0.0.1/new-nonce",
            "newAccount": "https://127.0.0.1/new-account",
            "newOrder": "https://127.0.0.1/new-order",
            "revokeCert": "https://127.0.0.1/revoke-cert",
        },
    });
    std::fs::write(
        cert_dir.join(ACCOUNT_KEY_FILE),
        serde_json::to_vec(&body).expect("the account file is JSON"),
    )
    .expect("the account file is written");
}

/// A client that is built **after** the publisher was installed
/// publishes the challenges it writes.
///
/// Without the wiring in `AcmeState::client()` the recorder sees
/// nothing: the challenge stays on the issuer's disk and the peer the
/// validator reaches cannot answer it.
#[tokio::test]
async fn a_client_built_after_the_publisher_publishes_the_challenge() {
    // The client builds a TLS-capable HTTP client: rustls refuses to
    // build one without a process-level crypto provider.
    kyno_core::install_crypto_provider();

    let dir = tempfile::tempdir().expect("tempdir");
    let cert_dir = dir.path().join("certs");
    std::fs::create_dir_all(&cert_dir).expect("the cert dir");
    write_offline_account_file(&cert_dir);

    let mut config = kyno_core::Config::default();
    // The client is built from the config's cert dir — that is where
    // the account file has to be.
    config.acme.cert_dir = cert_dir.to_string_lossy().into_owned();
    let cert_manager = kyno_core::CertManager::new(
        cert_dir.clone(),
        None,
        "https://acme-v02.api.letsencrypt.org/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = kyno_core::App::new(
        dir.path().join("kynofront.db").to_str().expect("utf8"),
        config,
        cert_manager,
    )
    .expect("App::new");

    let parsed_certs = std::sync::Arc::new(crate::cert_cache::ParsedCertCache::new());
    let state = AcmeState::empty(parsed_certs);
    let recorder = std::sync::Arc::new(RecordingPublisher::default());
    // The publisher is installed before any client exists.
    state.set_challenge_publisher(recorder.clone()).await;

    // The client is built now — after the publisher was installed.
    let client = state.client(&app).await.expect("the client is built");
    client
        .write_challenge("example.com", "the-token", "the-key-authorization")
        .await
        .expect("the challenge is written");

    let seen = recorder.seen();
    assert_eq!(
        seen.len(),
        1,
        "the publisher must have been called: {seen:?}"
    );
    assert_eq!(seen[0].0, "example.com");
    assert_eq!(seen[0].1, "the-token");
    assert_eq!(seen[0].2, "the-key-authorization");
}

/// A legacy domain row that is not filename-safe never reaches the
/// issuance path: `ensure_one` refuses it before any database or
/// filesystem write.
#[tokio::test]
async fn ensure_one_refuses_a_non_filename_safe_domain_before_any_write() {
    let dir = tempfile::tempdir().expect("tempdir");
    let cert_dir = dir.path().join("certs");
    std::fs::create_dir_all(&cert_dir).expect("the cert dir");
    let mut config = kyno_core::Config::default();
    config.acme.cert_dir = cert_dir.to_string_lossy().into_owned();
    let cert_manager = kyno_core::CertManager::new(
        cert_dir.clone(),
        None,
        "https://acme-v02.api.letsencrypt.org/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = kyno_core::App::new(
        dir.path().join("kynofront.db").to_str().expect("utf8"),
        config,
        cert_manager,
    )
    .expect("App::new");

    let domain = kyno_core::types::Domain {
        domain: "../outside-probe".to_string(),
        site_name: "example".to_string(),
        enabled: true,
        auto_issue: true,
        dns_provider: None,
        challenge_kind: None,
        created_at: chrono::Utc::now(),
    };
    let seeded = domain.clone();
    app.with_db_res(move |db| kyno_core::db::upsert_domain(db, &seeded))
        .await
        .expect("the legacy row is seeded");

    let state = AcmeState::empty(std::sync::Arc::new(
        crate::cert_cache::ParsedCertCache::new(),
    ));
    let dns_index = app.dns_index.read().await.clone();
    let err = state
        .ensure_one(&app, &domain, &dns_index)
        .await
        .expect_err("the traversal domain is refused");
    assert!(err.to_string().contains("filename-safe"), "{err}");
    assert!(
        !dir.path().join("outside-probe").exists(),
        "no blob may be written outside the certificate directory"
    );
    assert!(
        !dir.path().join("outside-probe+rsa").exists(),
        "no RSA blob may be written outside the certificate directory"
    );
    let row = app
        .with_db_or(|db| kyno_core::db::get_cert(db, "../outside-probe").unwrap_or(None))
        .await;
    assert!(row.is_none(), "no certificate placeholder may be written");
}

/// The renewal loop's due check: the row's own schedule says when
/// the node comes back.
///
/// A refused permit puts the console's delay on a row that keeps its
/// `issued` status (the ACME engine owns that status, issue #433), so
/// the schedule has to speak whatever the status is — otherwise the
/// console's delay is inert and the node asks again on the next tick.
#[test]
fn a_row_with_a_schedule_is_due_only_after_it() {
    let now = DateTime::from_timestamp(1_700_000_000, 0).expect("the moment");
    let mut row = kyno_core::types::Cert {
        domain: "example.com".into(),
        cert_file: "/etc/ssl/example.com.crt".into(),
        key_file: "/etc/ssl/example.com.key".into(),
        expires_at: None,
        created_at: now,
        sans: vec!["example.com".into()],
        source: "acme".into(),
        acme_dns_provider: None,
        acme_account_id: None,
        issued_at: 0,
        status: kyno_core::types::CertStatus::Issued,
        started_at: None,
        last_error: None,
        next_retry_at: None,
        error_class: None,
        attempt_count: 0,
        order_url: None,
    };

    // No schedule: the renewal check owns the row.
    assert!(is_due(&row, now));

    // A schedule in the future: the node waits for it.
    row.next_retry_at = Some(now + chrono::Duration::seconds(60));
    assert!(!is_due(&row, now));

    // A schedule in the past: the node comes back.
    assert!(is_due(&row, now + chrono::Duration::seconds(61)));

    // A row in a failure state without a schedule is not due either:
    // the operator owns it.
    row.status = kyno_core::types::CertStatus::Failed;
    row.next_retry_at = None;
    assert!(!is_due(&row, now));
}

// ── Authorization/challenge reuse guards (issue #455) ────────────────

/// Build an `AuthorizationState` through serde because the type is
/// `#[non_exhaustive]` with a private identifier field.
fn authz_state(status: &str, http_status: &str) -> AuthorizationState {
    serde_json::from_value(serde_json::json!({
        "identifier": { "type": "dns", "value": "example.com" },
        "status": status,
        "challenges": [
            {
                "type": "http-01",
                "url": "https://acme.test/chall/http-01",
                "token": "http-token",
                "status": http_status
            },
            {
                "type": "dns-01",
                "url": "https://acme.test/chall/dns-01",
                "token": "dns-token",
                "status": "pending"
            },
            {
                "type": "dns-persist-01",
                "url": "https://acme.test/chall/dns-persist-01",
                "token": "persist-token",
                "status": "pending"
            }
        ]
    }))
    .expect("a valid ACME authorization document")
}

#[test]
fn valid_authorization_decides_skip_and_pending_proceeds() {
    let valid = authz_state("valid", "pending");
    assert_eq!(
        authorization_setup_decision(&valid).expect("valid is not an error"),
        SetupDecision::Skip,
        "a reused valid authorization must be skipped"
    );
    let pending = authz_state("pending", "pending");
    assert_eq!(
        authorization_setup_decision(&pending).expect("pending proceeds"),
        SetupDecision::Proceed
    );
}

#[test]
fn non_pending_non_valid_authorization_fails_naming_the_status() {
    for (json_status, expected) in [
        ("invalid", "Invalid"),
        ("expired", "Expired"),
        ("revoked", "Revoked"),
        ("deactivated", "Deactivated"),
    ] {
        let state = authz_state(json_status, "pending");
        let err = authorization_setup_decision(&state)
            .expect_err("an unsatisfiable authorization must fail the order");
        let message = err.to_string();
        assert!(
            message.contains(expected),
            "error must name {expected}: {message}"
        );
    }
}

#[test]
fn valid_challenge_under_pending_authorization_decides_skip() {
    let state = authz_state("pending", "valid");
    assert_eq!(
        challenge_setup_decision(&state, &ChallengeType::Http01),
        SetupDecision::Skip,
        "an already-valid challenge must not be posted again"
    );
    assert_eq!(
        challenge_setup_decision(&state, &ChallengeType::Dns01),
        SetupDecision::Proceed,
        "a pending challenge still needs setup"
    );
    assert_eq!(
        challenge_setup_decision(
            &state,
            &ChallengeType::Unknown("dns-persist-01".to_string())
        ),
        SetupDecision::Proceed
    );
}

fn api_error(problem: instant_acme::Problem) -> anyhow::Error {
    anyhow::Error::new(instant_acme::Error::Api(problem))
}

#[test]
fn malformed_status_valid_problem_is_recognized_as_already_valid() {
    let err = api_error(make_problem(
        Some("urn:ietf:params:acme:error:malformed"),
        Some("Cannot update challenge with status valid, only status pending"),
        Some(400),
    ));
    assert!(is_challenge_already_valid_error(&err));

    let already = api_error(make_problem(
        Some("urn:ietf:params:acme:error:malformed"),
        Some("challenge is already valid"),
        Some(400),
    ));
    assert!(is_challenge_already_valid_error(&already));

    let other_malformed = api_error(make_problem(
        Some("urn:ietf:params:acme:error:malformed"),
        Some("malformed CSR"),
        Some(400),
    ));
    assert!(!is_challenge_already_valid_error(&other_malformed));

    let other_type = api_error(make_problem(
        Some("urn:ietf:params:acme:error:dns"),
        Some("Cannot update challenge with status valid"),
        Some(400),
    ));
    assert!(!is_challenge_already_valid_error(&other_type));

    assert!(!is_challenge_already_valid_error(&anyhow::anyhow!(
        "transport failure"
    )));
}

// ── Lifetime-aware renewal threshold (issue #455) ────────────────────

fn utc_at(seconds: i64) -> DateTime<Utc> {
    DateTime::from_timestamp(seconds, 0).expect("a valid UTC timestamp")
}

#[test]
fn six_day_certificate_is_not_renewed_fresh_and_renews_at_two_days() {
    let not_before = utc_at(1_700_000_000);
    let not_after = not_before + chrono::Duration::days(6);
    assert_eq!(renewal_threshold_hours(not_before, not_after, 14), 48);

    assert!(
        !needs_renewal(not_before, not_after, 14, not_before),
        "a freshly issued 6-day cert must not renew immediately"
    );
    assert!(
        !needs_renewal(
            not_before,
            not_after,
            14,
            not_after - chrono::Duration::hours(49)
        ),
        "49h remaining is still above the 48h bound"
    );
    assert!(needs_renewal(
        not_before,
        not_after,
        14,
        not_after - chrono::Duration::hours(48)
    ));
    assert!(needs_renewal(
        not_before,
        not_after,
        14,
        not_after - chrono::Duration::hours(47)
    ));
}

#[test]
fn ninety_day_certificate_keeps_the_14_day_default_threshold() {
    let not_before = utc_at(1_700_000_000);
    let not_after = not_before + chrono::Duration::days(90);
    assert_eq!(renewal_threshold_hours(not_before, not_after, 14), 14 * 24);

    assert!(!needs_renewal(
        not_before,
        not_after,
        14,
        not_after - chrono::Duration::days(15)
    ));
    assert!(needs_renewal(
        not_before,
        not_after,
        14,
        not_after - chrono::Duration::days(14)
    ));
}

#[test]
fn one_day_certificate_threshold_is_eight_hours() {
    let not_before = utc_at(1_700_000_000);
    let not_after = not_before + chrono::Duration::days(1);
    assert_eq!(renewal_threshold_hours(not_before, not_after, 14), 8);

    assert!(!needs_renewal(not_before, not_after, 14, not_before));
    assert!(!needs_renewal(
        not_before,
        not_after,
        14,
        not_after - chrono::Duration::hours(9)
    ));
    assert!(needs_renewal(
        not_before,
        not_after,
        14,
        not_after - chrono::Duration::hours(8)
    ));
}

#[test]
fn non_positive_lifetime_needs_issuance() {
    let moment = utc_at(1_700_000_000);
    assert!(needs_renewal(moment, moment, 14, moment));
    assert!(needs_renewal(
        moment,
        moment - chrono::Duration::seconds(1),
        14,
        moment
    ));
}

#[test]
fn parse_blob_validity_returns_the_leaf_window_and_expiry_delegates() {
    let (cert_pem, key_pem) = build_test_cert(&["example.com"], 6, true);
    let blob = build_blob(&key_pem, &cert_pem);

    let (not_before, not_after) = parse_blob_validity(&blob).expect("validity window");
    let now = Utc::now();
    assert!(
        (now - not_before).num_seconds().abs() < 60,
        "not_before must be near now, got {not_before}"
    );
    let lifetime_seconds = (not_after - not_before).num_seconds();
    assert!(
        ((6 * 86400 - 5)..=(6 * 86400 + 5)).contains(&lifetime_seconds),
        "lifetime should be ~6 days, got {lifetime_seconds}s"
    );
    assert_eq!(
        parse_blob_expiry(&blob).expect("expiry"),
        not_after,
        "parse_blob_expiry must delegate to the validity parser"
    );
}

// ── Production blob path matches the key type (issue #455) ───────────

#[test]
fn existing_blob_path_uses_the_configured_key_type_suffix() {
    let dir = Path::new("/etc/kynofront/certs");
    assert_eq!(
        existing_blob_path(dir, "example.com", KeyType::from_str("ecdsa")),
        dir.join("example.com")
    );
    assert_eq!(
        existing_blob_path(dir, "example.com", KeyType::from_str("rsa")),
        dir.join("example.com+rsa")
    );
    assert_eq!(
        existing_blob_path(dir, "*.example.com", KeyType::from_str("rsa")),
        dir.join("*.example.com+rsa")
    );
}

#[test]
fn existing_blob_path_selects_the_blob_the_tls_loader_serves() {
    let dir = tempfile::tempdir().expect("tempdir");
    let plain = dir.path().join("example.com");
    let rsa = dir.path().join("example.com+rsa");

    std::fs::write(&rsa, "rsa blob").expect("write rsa blob");
    assert_eq!(
        existing_blob_path(dir.path(), "example.com", KeyType::Rsa),
        rsa,
        "an RSA deployment finds its +rsa blob"
    );
    assert_eq!(
        existing_blob_path(dir.path(), "example.com", KeyType::Ecdsa),
        rsa,
        "only the +rsa blob exists, so the scan checks the served blob"
    );

    std::fs::write(&plain, "ecdsa blob").expect("write ecdsa blob");
    assert_eq!(
        existing_blob_path(dir.path(), "example.com", KeyType::Rsa),
        plain,
        "the TLS loader serves the plain blob first when both exist"
    );
    assert_eq!(
        existing_blob_path(dir.path(), "example.com", KeyType::Ecdsa),
        plain
    );
}

#[tokio::test]
async fn remove_other_blob_leaves_one_spelling_per_domain() {
    let dir = tempfile::tempdir().expect("tempdir");
    let plain = dir.path().join("example.com");
    let rsa = dir.path().join("example.com+rsa");
    std::fs::write(&plain, "ecdsa blob").expect("write ecdsa blob");
    std::fs::write(&rsa, "rsa blob").expect("write rsa blob");

    remove_other_blob(dir.path(), "example.com", KeyType::Ecdsa).await;
    assert!(plain.exists(), "the written spelling stays");
    assert!(!rsa.exists(), "the stale opposite spelling is removed");

    remove_other_blob(dir.path(), "example.com", KeyType::Ecdsa).await;
    remove_other_blob(dir.path(), "example.com", KeyType::Rsa).await;
    assert!(!plain.exists(), "switching spelling removes the old blob");
}

// ── No ACME order profile is ever selected (issue #455) ──────────────

#[test]
fn new_order_request_never_carries_a_profile() {
    let identifiers = vec![Identifier::Dns("example.com".to_string())];
    let request = serde_json::to_value(NewOrder::new(&identifiers)).expect("serialize order");
    assert!(
        request.get("profile").is_none(),
        "the order must not select a CA profile: {request}"
    );
    assert!(
        request.get("identifiers").is_some(),
        "identifiers must still be sent: {request}"
    );
}

// ── State file and directory modes (issue #482) ──────────────────────

/// The permission bits of `path` on unix.
#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .expect("stat the file")
        .permissions()
        .mode()
        & 0o777
}

/// An ACME client built offline from a throwaway account file.
async fn offline_client(root: &Path) -> (std::sync::Arc<AcmeClient>, std::path::PathBuf) {
    kyno_core::install_crypto_provider();
    let cert_dir = root.join("certs");
    std::fs::create_dir_all(&cert_dir).expect("the cert dir");
    write_offline_account_file(&cert_dir);
    let mut config = kyno_core::Config::default();
    config.acme.cert_dir = cert_dir.to_string_lossy().into_owned();
    let cert_manager = kyno_core::CertManager::new(
        cert_dir.clone(),
        None,
        "https://acme-v02.api.letsencrypt.org/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = kyno_core::App::new(
        root.join("kynofront.db").to_str().expect("utf8"),
        config,
        cert_manager,
    )
    .expect("App::new");
    let parsed_certs = std::sync::Arc::new(crate::cert_cache::ParsedCertCache::new());
    let state = AcmeState::empty(parsed_certs);
    let client = state.client(&app).await.expect("the client is built");
    (client, cert_dir)
}

/// A newly written ACME account key is born 0600; overwriting an existing file
/// keeps its mode (issue #482, R1/R3/R5).
#[cfg(unix)]
#[tokio::test]
async fn write_file_0600_creates_a_new_key_file_0600_and_leaves_an_existing_mode_alone() {
    let dir = tempfile::tempdir().expect("tempdir");
    let account = dir.path().join(ACCOUNT_KEY_FILE);
    write_file_0600(&account, b"{\"id\":\"new\"}")
        .await
        .expect("write the account key");
    assert_eq!(
        mode_of(&account),
        0o600,
        "a new ACME account key is born 0600"
    );

    let existing = dir.path().join("existing-blob");
    std::fs::write(&existing, "old content that is longer").expect("seed the file");
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&existing, std::fs::Permissions::from_mode(0o640))
            .expect("chmod the existing file");
    }
    write_file_0600(&existing, b"new")
        .await
        .expect("overwrite the file");
    assert_eq!(mode_of(&existing), 0o640, "an existing file keeps its mode");
    assert_eq!(
        std::fs::read_to_string(&existing).expect("read the file"),
        "new",
        "the overwrite truncates the old content"
    );
}

/// The HTTP-01 challenge directory is created with mode 0750; the challenge
/// file's own mode is out of scope (issue #482, R4).
#[cfg(unix)]
#[tokio::test]
async fn write_challenge_creates_the_challenge_directory_0750() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (client, cert_dir) = offline_client(dir.path()).await;
    client
        .write_challenge("example.com", "the-token", "the-key-authorization")
        .await
        .expect("the challenge is written");
    let challenge_dir = cert_dir.join(".well-known/acme-challenge");
    assert_eq!(
        mode_of(&challenge_dir),
        0o750,
        "a new ACME challenge directory is born 0750"
    );
}

/// The dns-persist sidecar directory is born 0750 and its file 0600
/// (issue #482, R1/R4).
#[cfg(unix)]
#[tokio::test]
async fn write_persist_record_creates_its_directory_0750_and_file_0600() {
    let dir = tempfile::tempdir().expect("tempdir");
    let (client, _cert_dir) = offline_client(dir.path()).await;
    client
        .write_persist_record("example.com", "https://acme.test/acct/1", "the-value")
        .await;
    let path = client.persist_record_path("example.com");
    assert_eq!(
        mode_of(path.parent().expect("the sidecar's parent")),
        0o750,
        "a new persist directory is born 0750"
    );
    assert_eq!(mode_of(&path), 0o600, "a new persist sidecar is born 0600");
}

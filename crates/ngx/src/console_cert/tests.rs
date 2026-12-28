use super::*;

/// A granted permit says so, and carries the KynoCDN Console's handle.
#[test]
fn a_granted_permit_is_read() {
    let answer: PermitAnswer = serde_json::from_str(
        r#"{"granted": true, "permit_id": "p-42", "expires_at": "2026-12-20T12:30:00Z"}"#,
    )
    .expect("the answer is understood");
    assert!(answer.granted);
    assert_eq!(answer.permit_id.as_deref(), Some("p-42"));
    assert_eq!(answer.expires_at.as_deref(), Some("2026-12-20T12:30:00Z"));
}

/// A refused permit names the holder — the operator has to know who
/// is signing the certificate.
#[test]
fn a_refused_permit_names_the_holder() {
    let answer: PermitAnswer = serde_json::from_str(
        r#"{"granted": false, "reason": "held_by_other", "holder": "gw-02", "retry_after_secs": 60}"#,
    )
    .expect("the answer is understood");
    assert!(!answer.granted);
    assert_eq!(answer.retry_after_secs, Some(60));
    let reason = answer.refusal();
    assert!(reason.contains("gw-02"), "{reason}");
}

/// A refusal without a reason still reads as a refusal.
#[test]
fn a_refusal_without_a_reason_reads_as_a_refusal() {
    let answer = PermitAnswer {
        granted: false,
        permit_id: None,
        expires_at: None,
        reason: None,
        holder: None,
        retry_after_secs: None,
    };
    assert_eq!(answer.refusal(), "the permit was refused");
}

/// The two refusals the node acts on differently say what they mean.
#[test]
fn the_two_refusals_say_what_they_mean() {
    let covered = PermitAnswer {
        granted: false,
        permit_id: None,
        expires_at: None,
        reason: Some("covered".to_string()),
        holder: None,
        retry_after_secs: None,
    };
    assert!(
        covered.refusal().contains("central store"),
        "{}",
        covered.refusal()
    );

    let not_issuer = PermitAnswer {
        granted: false,
        permit_id: None,
        expires_at: None,
        reason: Some("not_issuer".to_string()),
        holder: None,
        retry_after_secs: None,
    };
    assert!(
        not_issuer.refusal().contains("no domain row"),
        "{}",
        not_issuer.refusal()
    );
}

/// The console's own "this node is not part of the coordination"
/// refusal says what it means.
///
/// The reason names the two causes the console knows: a node that is
/// not in cluster mode, and a node that does not offer the `certs`
/// capability.
#[test]
fn the_not_eligible_refusal_says_what_it_means() {
    let answer = PermitAnswer {
        granted: false,
        permit_id: None,
        expires_at: None,
        reason: Some("not_eligible".to_string()),
        holder: None,
        retry_after_secs: None,
    };
    assert_eq!(
        answer.refusal(),
        "the KynoCDN Console does not coordinate this node's certificates — \
         the node is not in cluster mode, or it does not offer the 'certs' \
         capability"
    );
}

/// The console's own hint decides when the node asks again.
///
/// The hint wins over the table, and it is clamped: a console cannot
/// make the node hammer it, and it cannot park the node for longer
/// than the renewal tick.
#[test]
fn the_retry_delay_follows_the_console() {
    let answer = PermitAnswer {
        granted: false,
        permit_id: None,
        expires_at: None,
        reason: Some("held_by_other".to_string()),
        holder: Some("gw-02".to_string()),
        retry_after_secs: Some(60),
    };
    assert_eq!(answer.retry_after(6 * 3600), 60);

    // A hint of zero is no hint at all: the table answers.
    let mut zero = answer.clone();
    zero.retry_after_secs = Some(0);
    assert_eq!(zero.retry_after(6 * 3600), 60);

    // An absurd hint is clamped to the renewal tick.
    let mut huge = answer;
    huge.retry_after_secs = Some(86_400 * 7);
    assert_eq!(huge.retry_after(6 * 3600), 6 * 3600);
}

/// A refusal the console gives no time for falls back to the table.
#[test]
fn a_refusal_without_a_hint_uses_the_table() {
    let mut answer = PermitAnswer {
        granted: false,
        permit_id: None,
        expires_at: None,
        reason: Some("covered".to_string()),
        holder: None,
        retry_after_secs: None,
    };
    assert_eq!(answer.retry_after(6 * 3600), 300);

    answer.reason = Some("not_issuer".to_string());
    assert_eq!(answer.retry_after(6 * 3600), 900);

    answer.reason = Some("not_eligible".to_string());
    assert_eq!(answer.retry_after(6 * 3600), 900);

    // A reason the node does not know: come back in five minutes.
    answer.reason = Some("something-new".to_string());
    assert_eq!(answer.retry_after(6 * 3600), 300);
}

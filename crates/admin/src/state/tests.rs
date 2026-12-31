use super::*;

/// The session and CSRF cookies carry `Secure` only when the terminator
/// said https.
///
/// Without the attribute a browser sends the session cookie over a
/// plain-HTTP request to the same host, which is enough for someone
/// who can inject one to capture it (issue #468).
#[test]
fn the_session_and_csrf_cookies_are_secure_only_over_https() {
    let session = make_session_cookie("abc123", true);
    assert!(session.contains("; Secure"), "{session}");
    let session_plain = make_session_cookie("abc123", false);
    assert!(!session_plain.contains("Secure"), "{session_plain}");

    let csrf = make_csrf_cookie("def456", true);
    assert!(csrf.contains("; Secure"), "{csrf}");
    let csrf_plain = make_csrf_cookie("def456", false);
    assert!(!csrf_plain.contains("Secure"), "{csrf_plain}");
}

/// The expiring cookies follow the same rule as the ones they clear.
#[test]
fn the_logout_cookies_are_secure_only_over_https() {
    let session = make_logout_cookie(true);
    assert!(session.contains("; Secure"), "{session}");
    let session_plain = make_logout_cookie(false);
    assert!(!session_plain.contains("Secure"), "{session_plain}");

    let csrf = make_logout_csrf_cookie(true);
    assert!(csrf.contains("; Secure"), "{csrf}");
    let csrf_plain = make_logout_csrf_cookie(false);
    assert!(!csrf_plain.contains("Secure"), "{csrf_plain}");
}

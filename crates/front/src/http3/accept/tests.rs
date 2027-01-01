use super::*;

/// Build an HTTP/3 request whose header list is exactly `headers`.
fn request_with_headers(headers: &[(&str, &str)]) -> http::Request<()> {
    let mut builder = http::Request::builder()
        .method("POST")
        .uri("https://app.example.com/upload");
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(()).expect("the request builds")
}

/// Two identical `Content-Length` fields are redundant, not ambiguous:
/// they stay accepted (issue #472).
#[test]
fn identical_content_length_headers_are_accepted() {
    let request = request_with_headers(&[("content-length", "5"), ("content-length", "5")]);
    assert!(malformed_framing(&request).is_none());
}

/// Two differing `Content-Length` fields cannot both frame the body.
#[test]
fn conflicting_content_length_headers_are_refused() {
    let request = request_with_headers(&[("content-length", "4"), ("content-length", "8")]);
    let reason = malformed_framing(&request).expect("conflicting Content-Length is refused");
    assert!(
        reason.contains("Conflicting Content-Length"),
        "got {reason:?}"
    );
}

/// RFC 9114 §4.2 forbids `Transfer-Encoding` on an HTTP/3 request.
#[test]
fn transfer_encoding_is_refused() {
    let request = request_with_headers(&[("transfer-encoding", "chunked")]);
    let reason = malformed_framing(&request).expect("Transfer-Encoding is refused");
    assert!(reason.contains("Transfer-Encoding"), "got {reason:?}");
}

/// A `Content-Length` that is not a non-negative decimal integer is
/// refused, whatever its spelling — including surrounding whitespace
/// and a numeral that overflows `u64`.
#[test]
fn invalid_content_length_values_are_refused() {
    for value in ["abc", "-1", "1.5", " 5", "5 ", "18446744073709551616"] {
        let request = request_with_headers(&[("content-length", value)]);
        let reason =
            malformed_framing(&request).expect("an invalid Content-Length must be refused");
        assert!(
            reason.contains("Content-Length"),
            "value {value:?}, got {reason:?}"
        );
    }
}

/// A request with no `Content-Length` or a valid one has no malformed
/// framing.
#[test]
fn a_valid_request_has_no_malformed_framing() {
    assert!(malformed_framing(&request_with_headers(&[])).is_none());
    assert!(malformed_framing(&request_with_headers(&[("content-length", "42")])).is_none());
}

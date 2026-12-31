use std::sync::Arc;

use bytes::Bytes;
use kyno_core::CertManager;
use kyno_core::config::{AdminConfig, Config};
use tempfile::TempDir;

use super::*;
use crate::i18n::Lang;

fn make_test_app(admin_password: &str) -> (TempDir, Arc<App>) {
    let dir = TempDir::new().expect("tempdir");
    let db_path = dir.path().join("test.db");
    let config = Config {
        admin: AdminConfig {
            password: admin_password.to_string(),
            ..Default::default()
        },
        ..Default::default()
    };
    let app = Arc::new(
        App::new(
            db_path.to_str().expect("utf8"),
            config,
            CertManager::default(),
        )
        .expect("App::new"),
    );
    (dir, app)
}

/// The body of a rendered response.
async fn body_of(response: http::Response<Full<Buf>>) -> String {
    let bytes = http_body_util::BodyExt::collect(response.into_body())
        .await
        .expect("body")
        .to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The login page carries the language of the request in its
/// `<html lang>` attribute.
#[tokio::test]
async fn the_login_page_declares_its_language() {
    let html = body_of(render_login(None, Lang::En).await.expect("render")).await;
    assert!(html.contains(r#"<html lang="en">"#), "{html}");

    let html = body_of(render_login(None, Lang::ZhCn).await.expect("render")).await;
    assert!(html.contains(r#"<html lang="zh-CN">"#), "{html}");
}

/// An empty configured password refuses every login, whatever
/// username and password are submitted (issue #467).
#[tokio::test]
async fn an_empty_configured_password_refuses_every_login() {
    let (_dir, app) = make_test_app("");
    let sessions = SessionStore::default();

    for lang in Lang::ALL {
        for body in [
            b"username=admin&password=".as_slice(),
            b"username=admin&password=admin".as_slice(),
        ] {
            let resp = handle_login(&app, &sessions, body, lang, false)
                .await
                .expect("login answers");
            assert_eq!(
                resp.status(),
                StatusCode::OK,
                "the refusal must be the invalid-credentials page"
            );
            assert!(
                !resp.headers().contains_key(http::header::SET_COOKIE),
                "a refused login must not set a session cookie"
            );
            let html = body_of(resp).await;
            let error = lang.t("login.error.invalid_credentials");
            assert!(
                html.contains(error.as_ref()),
                "the page must carry {error:?}: {html}"
            );
        }
    }
}

/// A non-empty configured password keeps the existing login flow
/// (issue #467).
#[tokio::test]
async fn a_configured_password_still_guards_login() {
    let (_dir, app) = make_test_app("admin");
    let sessions = SessionStore::default();

    let resp = handle_login(
        &app,
        &sessions,
        b"username=admin&password=admin",
        Lang::En,
        false,
    )
    .await
    .expect("login answers");
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(
        resp.headers()
            .get(http::header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some("/")
    );
    assert_eq!(
        resp.headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .count(),
        2,
        "the login must set the session and CSRF cookies"
    );

    let resp = handle_login(
        &app,
        &sessions,
        b"username=admin&password=wrong",
        Lang::En,
        false,
    )
    .await
    .expect("login answers");
    assert_eq!(resp.status(), StatusCode::OK);
    assert!(
        !resp.headers().contains_key(http::header::SET_COOKIE),
        "a wrong password must not set a session cookie"
    );
    let html = body_of(resp).await;
    let error = Lang::En.t("login.error.invalid_credentials");
    assert!(
        html.contains(error.as_ref()),
        "the page must carry {error:?}: {html}"
    );
}

/// "Empty" means the empty string, not blank: a whitespace-only
/// configured password is compared as-is (issue #467).
#[tokio::test]
async fn a_whitespace_password_is_not_treated_as_empty() {
    let (_dir, app) = make_test_app(" ");
    let sessions = SessionStore::default();

    let resp = handle_login(
        &app,
        &sessions,
        b"username=admin&password=%20",
        Lang::En,
        false,
    )
    .await
    .expect("login answers");
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(
        resp.headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .count(),
        2,
        "the matching whitespace password logs in"
    );
}

/// The hidden `next` field carries only a same-site absolute path, and
/// an absent or empty target keeps the field out of the page.
#[tokio::test]
async fn the_login_form_carries_the_sanitized_next_target() {
    let html = body_of(
        render_login(Some("/sites"), Lang::En)
            .await
            .expect("render"),
    )
    .await;
    assert!(html.contains(r#"name="next" value="/sites""#), "{html}");

    let html = body_of(
        render_login(Some("//evil.example/"), Lang::En)
            .await
            .expect("render"),
    )
    .await;
    assert!(html.contains(r#"name="next" value="/""#), "{html}");
    assert!(!html.contains("evil.example"), "{html}");

    let html = body_of(render_login(None, Lang::En).await.expect("render")).await;
    assert!(!html.contains(r#"name="next""#), "{html}");

    let html = body_of(render_login(Some(""), Lang::En).await.expect("render")).await;
    assert!(!html.contains(r#"name="next""#), "{html}");
}

/// The post-login redirect stays on this site and never panics the
/// handler: a scheme-relative target and a CRLF in `next` both fall
/// back to `/` (issue #468).
#[tokio::test]
async fn the_login_redirect_stays_on_this_site() {
    let (_dir, app) = make_test_app("admin");
    let sessions = SessionStore::default();

    let body = b"username=admin&password=admin&next=//evil.example/";
    let resp = handle_login(&app, &sessions, body, Lang::En, false)
        .await
        .expect("login answers");
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(
        resp.headers()
            .get(http::header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some("/")
    );

    let body = b"username=admin&password=admin&next=/sites";
    let resp = handle_login(&app, &sessions, body, Lang::En, false)
        .await
        .expect("login answers");
    assert_eq!(
        resp.headers()
            .get(http::header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some("/sites")
    );

    let body = b"username=admin&password=admin&next=%0d%0aSet-Cookie%3A+x%3D1";
    let resp = handle_login(&app, &sessions, body, Lang::En, false)
        .await
        .expect("login must answer instead of panicking");
    assert_eq!(resp.status(), StatusCode::FOUND);
    assert_eq!(
        resp.headers()
            .get(http::header::LOCATION)
            .and_then(|value| value.to_str().ok()),
        Some("/")
    );
    assert_eq!(
        resp.headers()
            .get_all(http::header::SET_COOKIE)
            .iter()
            .count(),
        2,
        "only the session and CSRF cookies may be set"
    );
}

/// The credential comparison covers equal inputs, different inputs of
/// equal length and inputs of different length, without leaking the
/// configured password's length through an early return (issue #468).
#[test]
fn the_secret_comparison_handles_equal_unequal_and_uneven_lengths() {
    assert!(secret_eq("correct-horse", "correct-horse"));
    assert!(!secret_eq("correct-horse", "correct-house"));
    assert!(!secret_eq("correct-horse", "correct-horse-battery"));
    assert!(!secret_eq("correct-horse-battery", "correct-horse"));
    assert!(!secret_eq("", "x"));
    assert!(secret_eq("", ""));
}

/// The forwarded protocol decides whether the login cookies carry
/// `Secure`.
#[tokio::test]
async fn a_https_terminator_marks_the_login_cookies_secure() {
    let (_dir, app) = make_test_app("admin");
    let sessions = SessionStore::default();
    let form = || Bytes::from_static(b"username=admin&password=admin");

    let resp = crate::handle(
        app.clone(),
        &sessions,
        "/login",
        "POST",
        None,
        None,
        Some("https"),
        Bytes::new(),
        form(),
    )
    .await
    .expect("login answers");
    let cookies: Vec<_> = resp
        .headers()
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(cookies.len(), 2, "{cookies:?}");
    assert!(
        cookies.iter().all(|cookie| cookie.contains("; Secure")),
        "{cookies:?}"
    );

    let resp = crate::handle(
        app,
        &sessions,
        "/login",
        "POST",
        None,
        None,
        None,
        Bytes::new(),
        form(),
    )
    .await
    .expect("login answers");
    let cookies: Vec<_> = resp
        .headers()
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(cookies.len(), 2, "{cookies:?}");
    assert!(
        cookies.iter().all(|cookie| !cookie.contains("Secure")),
        "{cookies:?}"
    );
}

/// Logout expires the two cookies with the same `Secure` rule as login.
#[tokio::test]
async fn the_logout_cookies_keep_the_secure_rule() {
    let sessions = SessionStore::default();
    let (token, _csrf) = sessions.create_session("admin").await;
    let resp = handle_logout(&sessions, &token, b"", true)
        .await
        .expect("logout answers");
    let cookies: Vec<_> = resp
        .headers()
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(cookies.len(), 2, "{cookies:?}");
    assert!(
        cookies.iter().all(|cookie| cookie.contains("; Secure")),
        "{cookies:?}"
    );

    let (token, _csrf) = sessions.create_session("admin").await;
    let resp = handle_logout(&sessions, &token, b"", false)
        .await
        .expect("logout answers");
    let cookies: Vec<_> = resp
        .headers()
        .get_all(http::header::SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .collect();
    assert_eq!(cookies.len(), 2, "{cookies:?}");
    assert!(
        cookies.iter().all(|cookie| !cookie.contains("Secure")),
        "{cookies:?}"
    );
}

use std::sync::Arc;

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
            let resp = handle_login(&app, &sessions, body, lang)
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

    let resp = handle_login(&app, &sessions, b"username=admin&password=admin", Lang::En)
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

    let resp = handle_login(&app, &sessions, b"username=admin&password=wrong", Lang::En)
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

    let resp = handle_login(&app, &sessions, b"username=admin&password=%20", Lang::En)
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

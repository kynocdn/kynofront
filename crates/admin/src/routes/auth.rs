//! Auth: login / logout handlers.
//!
//! Sessions are in-memory in `SessionStore`. Cookie is `HttpOnly; SameSite=Strict`.

use askama::Template;
use bytes::Bytes as Buf;
use http::{Response, StatusCode, header};
use http_body_util::Full;
use sha2::{Digest, Sha256};

use crate::App;
use crate::i18n::{self, Lang};
use crate::state::{
    SessionStore, make_csrf_cookie, make_logout_cookie, make_logout_csrf_cookie,
    make_session_cookie,
};
use crate::templates::LoginTemplate;

/// Serve the login page HTML.
///
/// The hidden `next` field carries only a same-site absolute path: the
/// value comes from the request and is submitted back after login. An
/// absent or empty value leaves the field out of the page.
pub async fn render_login(next: Option<&str>, lang: Lang) -> http::Result<Response<Full<Buf>>> {
    let next = match next {
        Some(value) if !value.is_empty() => i18n::sanitize_next(Some(value)),
        _ => "",
    };
    let tmpl = LoginTemplate {
        next,
        error: "",
        lang,
    };
    let html = tmpl
        .render()
        .unwrap_or_else(|e| format!("Template error: {}", e));
    crate::ok_html_with_csrf(html, "")
}

/// Whether `a` and `b` are the same secret, without revealing where they
/// differ.
///
/// Both sides are hashed so the fold always runs over 32 bytes, with no
/// length comparison or short-circuit (issue #468). Hashing itself still
/// costs one block per 64 bytes of each input.
fn secret_eq(a: &str, b: &str) -> bool {
    let da = Sha256::digest(a.as_bytes());
    let db = Sha256::digest(b.as_bytes());
    let mut diff = 0u8;
    for (x, y) in da.iter().zip(db.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

/// Handle POST /admin/login form submission.
///
/// An empty configured password refuses every login: the form's empty
/// password would otherwise compare equal to it and open a session
/// with no credential configured.
pub async fn handle_login(
    app: &App,
    sessions: &SessionStore,
    body: &[u8],
    lang: Lang,
    secure: bool,
) -> http::Result<Response<Full<Buf>>> {
    let body_str = std::str::from_utf8(body).unwrap_or("");
    let mut form_username = String::new();
    let mut form_password = String::new();
    let mut form_next = String::new();

    for pair in body_str.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            match k {
                "username" => {
                    form_username = urlencoding::decode(v).unwrap_or_default().to_string()
                }
                "password" => {
                    form_password = urlencoding::decode(v).unwrap_or_default().to_string()
                }
                "next" => form_next = urlencoding::decode(v).unwrap_or_default().to_string(),
                _ => {}
            }
        }
    }

    let configured = app.config.admin.password.as_str();
    let password_configured = !configured.is_empty();
    let username_ok = secret_eq(&form_username, &app.config.admin.username);
    let password_ok = secret_eq(&form_password, configured);
    let credentials_ok = password_configured & username_ok & password_ok;
    if credentials_ok {
        let (token, csrf) = sessions.create_session(&form_username).await;
        let redirect_to = i18n::sanitize_next(Some(&form_next));
        let mut resp = Response::new(Full::new(Buf::from("Redirecting...")));
        *resp.status_mut() = StatusCode::FOUND;
        let location = match header::HeaderValue::from_str(redirect_to) {
            Ok(value) => value,
            Err(_) => header::HeaderValue::from_static("/"),
        };
        resp.headers_mut().insert(header::LOCATION, location);
        for cookie in [
            make_session_cookie(&token, secure),
            make_csrf_cookie(&csrf, secure),
        ] {
            if let Ok(value) = header::HeaderValue::from_str(&cookie) {
                resp.headers_mut().append(header::SET_COOKIE, value);
            }
        }
        return Ok(resp);
    }

    let error = lang.t("login.error.invalid_credentials");
    let tmpl = LoginTemplate {
        next: "",
        error: &error,
        lang,
    };
    let html = tmpl
        .render()
        .unwrap_or_else(|e| format!("Template error: {}", e));
    crate::ok_html_with_csrf(html, "")
}

/// Handle POST /admin/logout.
pub async fn handle_logout(
    sessions: &SessionStore,
    token: &str,
    _body: &[u8],
    secure: bool,
) -> http::Result<Response<Full<Buf>>> {
    sessions.destroy(token).await;
    let mut resp = Response::new(Full::new(Buf::from("Redirecting...")));
    *resp.status_mut() = StatusCode::FOUND;
    resp.headers_mut()
        .insert(header::LOCATION, header::HeaderValue::from_static("/login"));
    for cookie in [make_logout_cookie(secure), make_logout_csrf_cookie(secure)] {
        if let Ok(value) = header::HeaderValue::from_str(&cookie) {
            resp.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    Ok(resp)
}

#[cfg(test)]
mod tests;

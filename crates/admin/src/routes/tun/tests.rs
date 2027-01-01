use super::*;

use std::sync::Arc;

use bytes::Bytes;
use http_body_util::{BodyExt, Full};
use kyno_core::CertManager;
use kyno_core::config::Config;
use kyno_core::db::TunAuthState;
use kyno_core::types::Tun;
use tempfile::TempDir;

use crate::App;
use crate::i18n::Lang;

/// The operator's action is parsed out of the path
/// (issue #291, R15).
#[test]
fn the_session_route_is_parsed() {
    let (name, id, action) =
        parse_session_route("office/sessions/7/activate").expect("the route parses");
    assert_eq!(name, "office");
    assert_eq!(id, 7);
    assert_eq!(action, SessionAction::Activate);

    let (_, _, action) =
        parse_session_route("office/sessions/7/disconnect").expect("the route parses");
    assert_eq!(action, SessionAction::Disconnect);
}

/// A path nobody serves is not a route: an empty name, an id that
/// is not a number, an action nobody knows (issue #291, R15).
#[test]
fn a_path_nobody_serves_is_not_a_route() {
    assert!(parse_session_route("/sessions/7/activate").is_none());
    assert!(parse_session_route("office/sessions/x/activate").is_none());
    assert!(parse_session_route("office/sessions/7/drop").is_none());
    assert!(parse_session_route("office/sessions/7").is_none());
    assert!(parse_session_route("office").is_none());
}

/// A gateway behind a throwaway database.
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

/// The body of a response, as text.
async fn body_of(resp: http::Response<Full<Bytes>>) -> String {
    let bytes = resp
        .into_body()
        .collect()
        .await
        .expect("the body")
        .to_bytes();
    String::from_utf8_lossy(&bytes).into_owned()
}

/// The opening tag of the element that carries `needle`.
fn tag_of<'a>(html: &'a str, needle: &str) -> &'a str {
    let at = html
        .find(needle)
        .unwrap_or_else(|| panic!("the element carrying {needle} is on the page: {html}"));
    let start = html[..at].rfind('<').expect("the tag opens");
    let end = html[at..].find('>').expect("the tag closes") + at;
    &html[start..end]
}

/// Store a tunnel row in the gateway's database.
async fn store_tun(app: &Arc<App>, name: &str, token: Option<&str>) {
    let tun = Tun {
        name: name.to_string(),
        token: token.map(str::to_string),
        token_hash: None,
        enabled: true,
        online: false,
        registered_at: None,
        last_seen_at: None,
        expires_at: None,
        last_error: None,
        last_error_kind: None,
        last_error_at: None,
        last_error_transport: None,
    };
    app.with_db_res(move |db| kyno_core::db::upsert_tun(db, &tun))
        .await
        .expect("the tun is stored");
}

/// Rotate a stored tunnel's token, the way the management API does:
/// replace the cleartext token and drop the digest so the next write
/// derives the new one.
async fn rotate_tun(app: &Arc<App>, name: &str, token: &str) {
    let mut tun = stored_tun(app, name).await;
    tun.token = Some(token.to_string());
    tun.token_hash = None;
    app.with_db_res(move |db| kyno_core::db::upsert_tun(db, &tun))
        .await
        .expect("the token is rotated");
}

/// The stored tunnel row.
async fn stored_tun(app: &Arc<App>, name: &str) -> Tun {
    let name = name.to_string();
    app.with_db(move |db| kyno_core::db::get_tun(db, &name))
        .await
        .expect("the query ran")
        .expect("the read succeeded")
        .expect("the tun exists")
}

/// What the gateway's authentication path answers for a proof of
/// possession over `token` (issue #486).
async fn auth_state(app: &Arc<App>, name: &str, token: &str) -> TunAuthState {
    const TS: &str = "1700000000";
    const NONCE: &str = "00112233445566778899aabbccddeeff";
    let name = name.to_string();
    let proof = pangolin_tun::proof_for(token, TS, NONCE);
    app.with_db(move |db| kyno_core::db::tun_auth_state(db, &name, TS, NONCE, &proof))
        .await
        .expect("the query ran")
        .expect("the auth state is read")
}

/// Every render site of a tunnel token uses the shared masked field,
/// and the desktop cell and mobile card carry distinct ids
/// (issue #481, R1).
#[tokio::test]
async fn the_list_page_masks_the_tunnel_token_in_both_layouts() {
    let (_dir, app) = make_test_app();
    store_tun(&app, "office", Some("the-tunnel-token")).await;
    store_tun(&app, "empty", None).await;

    let html = body_of(
        pages::render(&app, "csrf", Lang::En)
            .await
            .expect("the list page renders"),
    )
    .await;

    for (suffix, layout) in [("table", "desktop cell"), ("card", "mobile card")] {
        let id = format!("tun-token-office-{suffix}");
        let reveal = format!("tun-token-reveal-office-{suffix}");
        let input = tag_of(&html, &format!(r#"id="{id}""#));
        assert!(
            input.contains(r#"type="password""#),
            "the {layout} input is masked: {input}"
        );
        assert!(
            input.contains(r#"value="the-tunnel-token""#),
            "the {layout} input carries the token: {input}"
        );
        assert!(
            input.contains(r#"autocomplete="new-password""#),
            "the {layout} input opts out of the password manager: {input}"
        );
        assert!(
            input.contains(r#"aria-label="Token for office""#),
            "the {layout} input names its node for assistive technology: {input}"
        );
        assert!(
            !input.contains(r#"name="#),
            "the {layout} cell is not a form field: {input}"
        );
        let eye = tag_of(&html, &format!(r#"data-testid="{reveal}""#));
        assert!(
            eye.contains(&format!(r#"data-toggle-password="{id}""#)),
            "the {layout} eye reveals its own field: {eye}"
        );
        assert!(
            eye.contains(r#"aria-label="Show or hide the token of office""#),
            "the {layout} eye names its node for assistive technology: {eye}"
        );
    }

    let table_id = tag_of(&html, r#"id="tun-token-office-table""#);
    let card_id = tag_of(&html, r#"id="tun-token-office-card""#);
    assert_ne!(
        table_id, card_id,
        "the desktop and mobile inputs must not share an id"
    );

    // The token is not printed as visible page text, and it appears
    // only as the two input values.
    assert_eq!(
        html.matches("the-tunnel-token").count(),
        2,
        "the token appears in the two masked inputs only: {html}"
    );
    for (start, _) in html.match_indices("<code") {
        let rest = &html[start..];
        let open_end = rest.find('>').expect("the code tag opens");
        let close = rest[open_end..]
            .find("</code>")
            .expect("the code tag closes");
        assert!(
            !rest[open_end + 1..open_end + close].contains("the-tunnel-token"),
            "the token must not be printed in a <code> element: {rest}"
        );
    }

    // A node without a token keeps the placeholder and gets no input
    // and no eye.
    assert!(
        !html.contains("tun-token-empty-"),
        "a node without a token gets neither input nor eye: {html}"
    );
}

/// The edit form masks the token and carries the value the page
/// rendered in the hidden marker (issue #481, R3).
#[tokio::test]
async fn the_edit_form_masks_the_token_and_carries_the_rendered_marker() {
    let (_dir, app) = make_test_app();
    store_tun(&app, "office", Some("T1")).await;

    let html = body_of(
        pages::render_edit_page(&app, Some("office".into()), "csrf", Lang::En)
            .await
            .expect("the edit page renders"),
    )
    .await;

    let input = tag_of(&html, r#"id="tun-token""#);
    assert!(input.contains(r#"type="password""#), "{input}");
    assert!(input.contains(r#"name="token""#), "{input}");
    assert!(input.contains(r#"value="T1""#), "{input}");
    assert!(input.contains(r#"autocomplete="new-password""#), "{input}");
    assert!(input.contains("data-secret-field"), "{input}");
    assert!(
        html.contains(r#"name="token_rendered" value="T1""#),
        "the edit form carries the rendered token: {html}"
    );
    assert!(
        html.contains(r#"data-toggle-password="tun-token""#),
        "the edit token carries the shared eye: {html}"
    );
    assert!(
        html.contains(r#"data-testid="tun-token-reveal""#),
        "the edit token eye has a test id: {html}"
    );
}

/// The create page renders the masked field but no marker: there is
/// nothing to compare against and an empty field generates a token
/// (issue #481, R3).
#[tokio::test]
async fn the_create_form_masks_the_token_without_a_rendered_marker() {
    let html = body_of(
        pages::render_create_page("csrf", Lang::En)
            .await
            .expect("the create page renders"),
    )
    .await;

    let input = tag_of(&html, r#"id="tun-token""#);
    assert!(input.contains(r#"type="password""#), "{input}");
    assert!(input.contains(r#"name="token""#), "{input}");
    assert!(input.contains(r#"autocomplete="new-password""#), "{input}");
    assert!(
        html.contains(r#"data-toggle-password="tun-token""#),
        "the create token carries the shared eye: {html}"
    );
    assert!(
        !html.contains(r#"name="token_rendered""#),
        "the create form must not carry a rendered marker: {html}"
    );
}

/// An untouched edit page does not write its old token back over one
/// rotated elsewhere while the page was open (issue #481, R3).
#[tokio::test]
async fn an_untouched_stale_edit_does_not_revert_a_rotated_token() {
    let (_dir, app) = make_test_app();
    store_tun(&app, "office", Some("T1")).await;

    // The operator opens the edit page while the node holds T1.
    let edit = body_of(
        pages::render_edit_page(&app, Some("office".into()), "csrf", Lang::En)
            .await
            .expect("the edit page renders"),
    )
    .await;
    assert!(
        edit.contains(r#"name="token_rendered" value="T1""#),
        "the page carries the rendered token: {edit}"
    );

    // The management API rotates the node to T2 in the meantime.
    rotate_tun(&app, "office", "T2").await;

    // The operator submits the untouched form on the stale page.
    let resp = handle_update(
        &app,
        Some("office".into()),
        b"enabled=1&token=T1&token_rendered=T1",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the update is handled");
    assert_eq!(resp.status().as_u16(), 302, "the save redirects");

    assert_eq!(
        auth_state(&app, "office", "T2").await,
        TunAuthState::Authenticated,
        "the rotated token keeps working"
    );
    assert_eq!(
        auth_state(&app, "office", "T1").await,
        TunAuthState::TokenMismatch,
        "the old token must not be written back"
    );
}

/// A submission without the rendered marker has nothing to compare
/// against, so a non-empty posted token still rotates the node — a
/// hand-written form post or an older client keeps working
/// (issue #481, R3).
#[tokio::test]
async fn an_edit_without_the_rendered_marker_still_rotates_the_token() {
    let (_dir, app) = make_test_app();
    store_tun(&app, "office", Some("T1")).await;

    let resp = handle_update(
        &app,
        Some("office".into()),
        b"enabled=1&token=T2",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the update is handled");
    assert_eq!(resp.status().as_u16(), 302, "the save redirects");

    assert_eq!(
        auth_state(&app, "office", "T2").await,
        TunAuthState::Authenticated,
        "the posted token replaces the stored one"
    );
    assert_eq!(
        auth_state(&app, "office", "T1").await,
        TunAuthState::TokenMismatch,
        "the old token no longer authenticates"
    );
}

/// A different token in the form rotates the node (issue #481, R3).
#[tokio::test]
async fn an_edit_with_a_new_token_rotates_it() {
    let (_dir, app) = make_test_app();
    store_tun(&app, "office", Some("T1")).await;

    let resp = handle_update(
        &app,
        Some("office".into()),
        b"enabled=1&token=T2&token_rendered=T1",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the update is handled");
    assert_eq!(resp.status().as_u16(), 302, "the save redirects");

    assert_eq!(
        auth_state(&app, "office", "T2").await,
        TunAuthState::Authenticated,
        "the new token authenticates"
    );
    assert_eq!(
        auth_state(&app, "office", "T1").await,
        TunAuthState::TokenMismatch,
        "the old token no longer authenticates"
    );
}

/// An empty token field keeps the current digest (issue #481, R3).
#[tokio::test]
async fn an_edit_with_an_empty_token_keeps_the_digest() {
    let (_dir, app) = make_test_app();
    store_tun(&app, "office", Some("T1")).await;
    let before = stored_tun(&app, "office").await.token_hash;

    let resp = handle_update(
        &app,
        Some("office".into()),
        b"enabled=1&token=&token_rendered=T1",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the update is handled");
    assert_eq!(resp.status().as_u16(), 302, "the save redirects");

    let after = stored_tun(&app, "office").await.token_hash;
    assert_eq!(after, before, "the stored digest is unchanged");
    assert_eq!(
        auth_state(&app, "office", "T1").await,
        TunAuthState::Authenticated,
        "the stored token still authenticates"
    );
}

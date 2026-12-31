use super::*;
use http_body_util::BodyExt;

/// A gateway with an empty database.
async fn start() -> (Arc<App>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let db_path = dir.path().join("test.db");
    let app = Arc::new(
        App::new(
            db_path.to_str().expect("utf8"),
            kyno_core::Config::default(),
            kyno_core::CertManager::default(),
        )
        .expect("App::new"),
    );
    (app, dir)
}

/// A non-filename-safe domain is refused with the invalid-format message,
/// the create page re-renders and no row is written.
#[tokio::test]
async fn create_refuses_a_traversal_domain() {
    let (app, _dir) = start().await;
    let resp = handle_create(
        &app,
        b"domain=../../etc/passwd&site_name=example",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the form is handled");
    assert_eq!(resp.status().as_u16(), 200);

    let body = resp.into_body().collect().await.expect("body").to_bytes();
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("Enter a domain such as example.com, without a URL scheme."),
        "the invalid-format message must be on the page: {body}"
    );
    assert!(
        body.contains("action=\"/domains/new\""),
        "the create page must re-render: {body}"
    );

    let stored = app
        .with_db_or(|db| kyno_core::db::get_domain(db, "../../etc/passwd").unwrap_or(None))
        .await;
    assert!(stored.is_none(), "no row may be written");
}

/// An update refuses a stored domain that is not filename-safe; the
/// check is not limited to creates.
#[tokio::test]
async fn update_refuses_a_non_filename_safe_domain() {
    let (app, _dir) = start().await;
    let existing = kyno_core::types::Domain {
        domain: "../../etc/passwd".into(),
        site_name: "example".into(),
        enabled: true,
        auto_issue: false,
        dns_provider: None,
        challenge_kind: None,
        created_at: chrono::Utc::now(),
    };
    app.with_db_res(move |db| kyno_core::db::upsert_domain(db, &existing))
        .await
        .expect("the legacy row is seeded");

    let resp = handle_update(
        &app,
        Some("../../etc/passwd".to_string()),
        b"site_name=example",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the form is handled");
    assert_eq!(resp.status().as_u16(), 200);
    let body = resp.into_body().collect().await.expect("body").to_bytes();
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("This stored domain is invalid. Delete it and create it again."),
        "the stored-domain message must be on the page: {body}"
    );
    assert!(
        !body.contains("Enter a domain such as example.com, without a URL scheme."),
        "the create-form wording must not be shown on an update: {body}"
    );
}

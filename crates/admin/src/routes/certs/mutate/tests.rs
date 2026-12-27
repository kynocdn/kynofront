use super::*;
use http_body_util::BodyExt;

/// A gateway with an empty database.
async fn start() -> (Arc<App>, tempfile::TempDir) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let db_path = dir.path().join("test.db");
    let app = Arc::new(
        App::new(
            db_path.to_str().expect("utf8"),
            pangolin_core::Config::default(),
            pangolin_core::CertManager::default(),
        )
        .expect("App::new"),
    );
    (app, dir)
}

/// Put the node under the console's management (issue #371).
async fn set_console_managed(app: &Arc<App>, console_enabled: bool) {
    app.with_db_res(move |db| {
        pangolin_core::db::ensure_api_config(db)?;
        pangolin_core::db::update_api_settings(db, None, None, None, Some(console_enabled))?;
        Ok(())
    })
    .await
    .expect("the console state is written");
}

/// A node the console manages refuses a hand-uploaded certificate.
///
/// The console manages the certificates centrally: it hands them down
/// and the node installs them. A manual upload would replace a
/// certificate the whole fleet shares with one only this node knows
/// (issue #371, R11; renamed by issue #423).
#[tokio::test]
async fn a_managed_node_refuses_a_manually_uploaded_cert() {
    let (app, _dir) = start().await;
    set_console_managed(&app, true).await;

    let resp = handle_create(
        &app,
        b"domain=example.com&cert_file=/tmp/cert.pem&key_file=/tmp/key.pem",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the form is handled");
    assert_eq!(
        resp.status().as_u16(),
        409,
        "the console refuses the upload"
    );
    let body = resp
        .into_body()
        .collect()
        .await
        .expect("the body")
        .to_bytes();
    let body = String::from_utf8_lossy(&body);
    assert!(
        body.contains("KynoCDN Console"),
        "the reason must be on the page: {body}"
    );
}

/// A node the console does not manage still accepts a hand-uploaded
/// certificate.
///
/// The console's management is the only thing that refuses it — an
/// unmanaged node's behaviour does not change (issue #371, R11).
#[tokio::test]
async fn an_unmanaged_node_accepts_a_manually_uploaded_cert() {
    let (app, _dir) = start().await;
    set_console_managed(&app, false).await;

    let resp = handle_create(
        &app,
        b"domain=example.com&cert_file=/tmp/cert.pem&key_file=/tmp/key.pem",
        "csrf",
        Lang::En,
    )
    .await
    .expect("the form is handled");
    assert_eq!(
        resp.status().as_u16(),
        302,
        "the upload is accepted: the form redirects to the list"
    );
}

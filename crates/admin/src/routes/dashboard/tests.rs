use super::*;
use pangolin_core::CertManager;
use pangolin_core::config::Config;
use tempfile::TempDir;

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

/// Wait until the limiter's published snapshot carries the client.
///
/// The snapshot is published by the limiter's publisher thread — its
/// tick is a second — so a test that reads the rows right after a
/// rejection has to wait for it.
async fn wait_for_published(app: &Arc<App>, ip: &str) {
    for _ in 0..50 {
        if app.ratelimit_snapshot().blocked.iter().any(|c| c.ip == ip) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("the rejected client never reached the published snapshot");
}

#[tokio::test]
async fn the_dashboard_shows_the_blocked_clients_panel() {
    let (_dir, app) = make_test_app();
    let resp = render(&app, "csrf", Lang::En).await.expect("render");
    assert_eq!(resp.status(), 200);
    let body = resp.into_body();
    let bytes = http_body_util::BodyExt::collect(body)
        .await
        .expect("body")
        .to_bytes();
    let html = String::from_utf8_lossy(&bytes).into_owned();
    assert!(html.contains("Blocked clients"), "{html}");
    assert!(html.contains("/api/ratelimit/blocked"), "{html}");
    assert!(
        html.contains(Lang::En.t("dashboard.blocked.empty").as_ref()),
        "the empty state must be rendered: {html}"
    );
}

#[tokio::test]
async fn the_blocked_clients_table_names_the_source_of_every_block() {
    // Issue #437: an operator who sees a client rejected with no
    // explanation has no way to act. The row names the source of the
    // block — the local limiter or a peer — and the wording comes
    // from the language catalog.
    let (_dir, app) = make_test_app();
    let policy = pangolin_core::ratelimit::RateLimitPolicy {
        enabled: true,
        req_limit: 1,
        req_window_secs: 60,
        page_limit: 0,
        page_window_secs: 3600,
        ip_capacity: 64,
        throttle_capacity: 64,
        throttle_secs: 600,
        custom_429_body: None,
        custom_403_body: None,
    };
    {
        // The writes run on the blocking pool, under one connection
        // (issue #254) — a test must not take the database lock on an
        // async worker either.
        app.with_db_res(move |db| {
            pangolin_core::db::upsert_site(
                db,
                &pangolin_core::types::Site {
                    name: "example".into(),
                    backend: "http://127.0.0.1:8080".into(),
                    enabled: true,
                    created_at: chrono::Utc::now(),
                    updated_at: chrono::Utc::now(),
                    host_mode: pangolin_core::types::HostMode::Passthrough,
                    host_custom: None,
                    domain_count: 0,
                },
            )?;
            pangolin_core::db::upsert_site_rate_limit(db, "example", &policy)?;
            Ok(())
        })
        .await
        .expect("the seed write ran");
    }
    app.reload_indexes().await;
    let cfg = app
        .indexes
        .load()
        .limits
        .get("example")
        .cloned()
        .expect("the site's limits are published");

    // A client the local limiter rejected.
    let local: std::net::IpAddr = "203.0.113.7".parse().expect("an address");
    for _ in 0..3 {
        app.rate_limiter.check(
            "example",
            &cfg,
            Some(local),
            None,
            Some("/"),
            pangolin_core::ratelimit::ClientGeo::default(),
        );
    }

    // A client a peer block caught.
    let peer: std::net::IpAddr = "203.0.113.8".parse().expect("an address");
    app.rate_limiter.peer_blocks().push(
        peer,
        "example".into(),
        chrono::Utc::now() + chrono::Duration::seconds(600),
        429,
        Some("gw-02".into()),
    );
    app.rate_limiter.check(
        "example",
        &cfg,
        Some(peer),
        None,
        Some("/"),
        pangolin_core::ratelimit::ClientGeo::default(),
    );

    // The snapshot is published by the limiter's publisher thread,
    // so the rows show up on its tick.
    wait_for_published(&app, &local.to_string()).await;
    wait_for_published(&app, &peer.to_string()).await;

    let rows = blocked_rows(&app, Lang::En);
    assert_eq!(rows.len(), 2, "{rows:?}");
    let local_row = rows
        .iter()
        .find(|r| r.ip == local.to_string())
        .expect("the locally blocked client is listed");
    assert_eq!(local_row.source_key, "local");
    assert_eq!(
        local_row.source,
        Lang::En.t("dashboard.blocked.source_local").as_ref(),
        "the wording comes from the catalog"
    );
    let peer_row = rows
        .iter()
        .find(|r| r.ip == peer.to_string())
        .expect("the peer-blocked client is listed");
    assert_eq!(peer_row.source_key, "peer");
    assert_eq!(
        peer_row.source,
        Lang::En.t("dashboard.blocked.source_peer").as_ref(),
        "the wording comes from the catalog"
    );

    // The rendered page names the source of every row.
    let resp = render(&app, "csrf", Lang::En).await.expect("render");
    let body = resp.into_body();
    let bytes = http_body_util::BodyExt::collect(body)
        .await
        .expect("body")
        .to_bytes();
    let html = String::from_utf8_lossy(&bytes).into_owned();
    assert!(
        html.contains(Lang::En.t("dashboard.blocked.source").as_ref()),
        "the column has a heading: {html}"
    );
    assert!(
        html.contains("data-source=\"local\""),
        "the local block names its source: {html}"
    );
    assert!(
        html.contains("data-source=\"peer\""),
        "the peer block names its source: {html}"
    );
}

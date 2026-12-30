//! The block reporter — the console's answer and what the node does
//! with it (issue #437).
//!
//! A console that does not implement the report endpoint is a
//! **permanent** failure: the reporter stops and says so once. A
//! console that is merely busy is a transient one: the report is
//! retried after a backoff.

use super::*;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use http_body_util::Full;
use hyper_util::rt::TokioIo;

/// A console that answers every request with `status` and counts
/// them.
async fn start_console(status: u16) -> (String, Arc<AtomicUsize>) {
    let requests = Arc::new(AtomicUsize::new(0));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the console");
    let port = listener.local_addr().expect("the address").port();
    let counter = Arc::clone(&requests);
    tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                break;
            };
            let counter = Arc::clone(&counter);
            tokio::spawn(async move {
                let io = TokioIo::new(stream);
                let service = hyper::service::service_fn(move |_req| {
                    let counter = Arc::clone(&counter);
                    async move {
                        counter.fetch_add(1, Ordering::SeqCst);
                        Ok::<_, std::convert::Infallible>(
                            hyper::Response::builder()
                                .status(status)
                                .body(Full::new(Bytes::from_static(b"no such endpoint")))
                                .expect("the response builds"),
                        )
                    }
                });
                let _ = hyper::server::conn::http1::Builder::new()
                    .serve_connection(io, service)
                    .await;
            });
        }
    });
    (format!("http://127.0.0.1:{port}/api/v1/"), requests)
}

/// A gateway the console manages, with a site whose limiter rejected
/// a client.
///
/// The client is rejected **before** the reporter starts, so the
/// reporter has something to report on its first tick.
async fn node_with_a_blocked_client(
    console_api: &str,
    console_enabled: bool,
) -> (Arc<pangolin_core::App>, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let db_path = dir.path().join("pangolin.db");
    let mut config = pangolin_core::Config::default();
    config.log.bot.dir = dir.path().join("logs/bots");
    config.log.bot.cache_dir = dir.path().join("logs/bots/cache");
    config.log.referer.dir = dir.path().join("logs/referers");
    config.acme.cert_dir = dir.path().join("certs").to_string_lossy().into_owned();
    let cert_manager = pangolin_core::CertManager::new(
        dir.path().join("certs"),
        None,
        "https://acme-v02.api.letsencrypt.org/directory".to_string(),
        14,
        6,
        "ecdsa".to_string(),
    );
    let app = Arc::new(
        pangolin_core::App::new(db_path.to_str().expect("utf8"), config, cert_manager)
            .expect("App::new"),
    );
    {
        // The writes run on the blocking pool, under one connection
        // (issue #254) — a test must not take the database lock on an
        // async worker either.
        let console_api = console_api.to_string();
        app.with_db_res(move |db| {
            pangolin_core::db::upsert_api_config(
                db,
                &pangolin_core::db::ApiConfigRow {
                    id: 1,
                    node_key: "the-node-key".into(),
                    access_token: String::new(),
                    console_api,
                    console_enabled,
                    sync_epoch: String::new(),
                    sync_version: String::new(),
                    updated_at: chrono::Utc::now().to_rfc3339(),
                },
            )?;
            let site = pangolin_core::types::Site {
                name: "example".into(),
                backend: "http://127.0.0.1:8080".into(),
                enabled: true,
                created_at: chrono::Utc::now(),
                updated_at: chrono::Utc::now(),
                host_mode: pangolin_core::types::HostMode::Passthrough,
                host_custom: None,
                domain_count: 0,
            };
            pangolin_core::db::upsert_site(db, &site)?;
            pangolin_core::db::upsert_site_rate_limit(
                db,
                "example",
                &pangolin_core::ratelimit::RateLimitPolicy {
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
                },
            )?;
            Ok(())
        })
        .await
        .expect("the seed write ran");
    }
    app.reload_indexes().await;

    // The client trips the site's request limit.
    let cfg = app
        .indexes
        .load()
        .limits
        .get("example")
        .cloned()
        .expect("the site's limits are published");
    let client: IpAddr = "203.0.113.7".parse().expect("an address");
    for _ in 0..2 {
        app.rate_limiter.check(
            "example",
            &cfg,
            Some(client),
            None,
            Some("/"),
            pangolin_core::ratelimit::ClientGeo::default(),
        );
    }

    (app, dir)
}

/// Wait until the console has seen `n` requests, or give up.
async fn wait_for_requests(requests: &AtomicUsize, n: usize, within: Duration) -> bool {
    let deadline = tokio::time::Instant::now() + within;
    while tokio::time::Instant::now() < deadline {
        if requests.load(Ordering::SeqCst) >= n {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    false
}

#[test]
fn a_console_that_does_not_implement_the_endpoint_is_a_permanent_failure() {
    // R6: the reporter stops — it will never be taken.
    for status in [
        reqwest::StatusCode::NOT_FOUND,
        reqwest::StatusCode::METHOD_NOT_ALLOWED,
    ] {
        assert!(
            matches!(classify(status), Err(Failure::Permanent(_))),
            "{status} is a permanent failure"
        );
    }
}

#[test]
fn a_refused_credential_is_a_permanent_failure() {
    for status in [
        reqwest::StatusCode::UNAUTHORIZED,
        reqwest::StatusCode::FORBIDDEN,
    ] {
        assert!(
            matches!(classify(status), Err(Failure::Permanent(_))),
            "{status} is a permanent failure"
        );
    }
}

#[test]
fn a_console_that_is_busy_is_a_transient_failure() {
    for status in [
        reqwest::StatusCode::REQUEST_TIMEOUT,
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        reqwest::StatusCode::INTERNAL_SERVER_ERROR,
        reqwest::StatusCode::BAD_GATEWAY,
    ] {
        assert!(
            matches!(classify(status), Err(Failure::Transient(_))),
            "{status} is a transient failure"
        );
    }
}

#[test]
fn another_refusal_is_not_a_failure_of_the_endpoint() {
    // A console that refuses the **batch** is not a refusal of the
    // endpoint: the reporter goes on, and the batch is offered again
    // rather than dropped for ever.
    for status in [
        reqwest::StatusCode::BAD_REQUEST,
        reqwest::StatusCode::PAYLOAD_TOO_LARGE,
    ] {
        assert!(
            matches!(classify(status), Err(Failure::Refused(_))),
            "{status} only refuses the batch"
        );
    }
}

#[test]
fn a_console_that_took_the_report_is_no_failure() {
    for status in [
        reqwest::StatusCode::OK,
        reqwest::StatusCode::ACCEPTED,
        reqwest::StatusCode::NO_CONTENT,
    ] {
        assert!(classify(status).is_ok(), "{status} is no failure");
    }
}

#[tokio::test]
async fn a_console_that_does_not_implement_the_endpoint_stops_the_reporter() {
    // R6: the reporter sends the report, is refused, and stops. No
    // further request goes out — and the one line that names the
    // refusal is the only line there is, because the path that
    // writes it runs once.
    let (console_api, requests) = start_console(404).await;
    let (app, _dir) = node_with_a_blocked_client(&console_api, true).await;

    let service = ConsoleBlockService::new(app.clone()).expect("the reporter");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { service.run_reporter(shutdown).await })
    };

    assert!(
        wait_for_requests(&requests, 1, Duration::from_secs(20)).await,
        "the reporter sends the report"
    );
    // Several ticks pass — the reporter does not send another one.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "the reporter stops after a permanent refusal"
    );

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn a_console_that_is_busy_is_retried() {
    // A transient failure is retried: the report is not lost.
    let (console_api, requests) = start_console(503).await;
    let (app, _dir) = node_with_a_blocked_client(&console_api, true).await;

    let service = ConsoleBlockService::new(app.clone()).expect("the reporter");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { service.run_reporter(shutdown).await })
    };

    assert!(
        wait_for_requests(&requests, 2, Duration::from_secs(30)).await,
        "the reporter retries the report"
    );

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn a_node_the_console_does_not_manage_never_dials() {
    // R20: a node the console does not manage never dials — it has no
    // fleet to share the report with.
    let (console_api, requests) = start_console(200).await;
    let (app, _dir) = node_with_a_blocked_client(&console_api, false).await;

    let service = ConsoleBlockService::new(app.clone()).expect("the reporter");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { service.run_reporter(shutdown).await })
    };

    // Several ticks pass without a single request.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        0,
        "a node the console does not manage never dials"
    );

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn a_refused_batch_is_offered_again() {
    // A console that refuses the batch — a schema drift, a field it
    // rejects — is refusing **this** body, not the endpoint. The
    // evidence of the episode must survive it: a console that is
    // upgraded accepts the body afterwards, and the reporter has to
    // offer it again.
    let (console_api, requests) = start_console(400).await;
    let (app, _dir) = node_with_a_blocked_client(&console_api, true).await;

    let service = ConsoleBlockService::new(app.clone()).expect("the reporter");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { service.run_reporter(shutdown).await })
    };

    assert!(
        wait_for_requests(&requests, 2, Duration::from_secs(40)).await,
        "the reporter offers the refused batch again"
    );

    shutdown.cancel();
    let _ = handle.await;
}

#[tokio::test]
async fn a_rotated_node_key_restarts_a_stopped_reporter() {
    // A console that refuses the credentials stops the reporter — but
    // a **rotated** node key is a new credential, and the reporter has
    // to try again with it.
    let (console_api, requests) = start_console(403).await;
    let (app, _dir) = node_with_a_blocked_client(&console_api, true).await;

    let service = ConsoleBlockService::new(app.clone()).expect("the reporter");
    let shutdown = CancellationToken::new();
    let handle = {
        let shutdown = shutdown.clone();
        tokio::spawn(async move { service.run_reporter(shutdown).await })
    };

    assert!(
        wait_for_requests(&requests, 1, Duration::from_secs(20)).await,
        "the reporter sends the report"
    );
    // The console refuses the credentials: the reporter stops.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(
        requests.load(Ordering::SeqCst),
        1,
        "the reporter stops after a permanent refusal"
    );

    // The operator rotates the node key. The console still refuses it
    // — the test console answers 403 to everything — but the reporter
    // has to try again with the new credential.
    let console_api = console_api.to_string();
    app.with_db_res(move |db| {
        pangolin_core::db::upsert_api_config(
            db,
            &pangolin_core::db::ApiConfigRow {
                id: 1,
                node_key: "a-rotated-node-key".into(),
                access_token: String::new(),
                console_api: console_api.clone(),
                console_enabled: true,
                sync_epoch: String::new(),
                sync_version: String::new(),
                updated_at: chrono::Utc::now().to_rfc3339(),
            },
        )
    })
    .await
    .expect("the key is rotated");

    assert!(
        wait_for_requests(&requests, 2, Duration::from_secs(20)).await,
        "the reporter tries again with the rotated key"
    );

    shutdown.cancel();
    let _ = handle.await;
}

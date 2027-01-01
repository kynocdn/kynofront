use super::*;

/// A tun that speaks the gateway's protocol version is accepted.
#[test]
fn a_matching_protocol_version_is_accepted() {
    assert!(check_protocol_version(Some(TUNNEL_PROTOCOL_VERSION)).is_ok());
}

/// A tun that speaks a different version is refused, and the
/// refusal names **both** versions.
#[test]
fn a_mismatched_protocol_version_is_refused_with_both_versions() {
    let err = check_protocol_version(Some(TUNNEL_PROTOCOL_VERSION + 1)).unwrap_err();
    assert!(
        err.contains(&format!("v{}", TUNNEL_PROTOCOL_VERSION)),
        "{err}"
    );
    assert!(
        err.contains(&format!("v{}", TUNNEL_PROTOCOL_VERSION + 1)),
        "{err}"
    );
}

/// A tun that sends no version header predates issue #153 and
/// speaks the frame protocol — it is refused too.
#[test]
fn a_missing_protocol_version_is_refused() {
    let err = check_protocol_version(None).unwrap_err();
    assert!(err.contains(TUNNEL_VERSION_HEADER), "{err}");
}

// ──────────────────────────────────────────────────────────────────
// The tun row's last connection error (issue #285).
//
// Every test uses a **name of its own**: the throttle that keeps a
// failing tun from being written on every attempt is process-wide
// and keyed by name.
// ──────────────────────────────────────────────────────────────────

use kyno_core::CertManager;
use kyno_core::config::Config;
use kyno_core::types::Tun;
use pangolin_tun::{
    PinStore, QuicClientTransport, SessionOutcome, TransportSelector, TunSettings, TunnelClient,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// The lock the tests that read or write the process-global drain
/// flag take.
///
/// The flag decides whether a tun that goes offline may be written
/// as "offline" (issue #285), so a test that leaves it set would
/// decide the outcome of every test that runs after it.
fn drain_test_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    &LOCK
}

/// The QUIC transport registers its sessions the way the
/// WebSocket/TCP transport does: the first session of a node is
/// the Active one and a second session under the same name is a
/// Standby (issue #291, R19).
#[tokio::test]
async fn a_second_quic_session_under_the_same_name_becomes_a_standby() {
    let (dir, app) = test_app().await;
    seed_tun(&app, "office-quic-two", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let service =
        quic::QuicService::new(addr.parse().expect("socket addr"), dir.path().join("certs"));
    let ctx = crate::runtime::ServiceContext::new(app.clone(), shutdown.clone());
    tokio::spawn(async move {
        let _ = crate::runtime::Service::run(&service, ctx).await;
    });
    wait_until_udp_bound(&addr).await;

    let first = tun_client(
        dir.path(),
        &addr,
        "office-quic-two",
        "the-right-token",
        false,
    );
    let first = tokio::spawn(async move { first.connect_once().await });
    let ids = wait_for_session_count(&app, "office-quic-two", 1).await;
    let first_id = ids[0];

    let second = tun_client(
        dir.path(),
        &addr,
        "office-quic-two",
        "the-right-token",
        false,
    );
    let second = tokio::spawn(async move { second.connect_once().await });
    let ids = wait_for_session_count(&app, "office-quic-two", 2).await;
    let second_id = ids
        .iter()
        .copied()
        .find(|id| *id != first_id)
        .expect("the second session has its own identity");

    let sessions = app.tun_sessions.sessions("office-quic-two");
    assert_eq!(sessions.len(), 2);
    assert_eq!(
        sessions[0].id, first_id,
        "the first session is the active one"
    );
    assert_eq!(sessions[1].id, second_id);
    assert_eq!(sessions[0].transport, TransportKind::Quic);
    assert_eq!(
        app.tun_sessions
            .active_session("office-quic-two")
            .map(|s| s.id),
        Some(first_id)
    );
    // The second session is not a failure.
    assert_eq!(
        read_tun(&app, "office-quic-two").await.last_error_kind,
        None
    );

    first.abort();
    second.abort();
    shutdown.cancel();
}

/// A gateway behind a throwaway database.
async fn test_app() -> (tempfile::TempDir, Arc<App>) {
    let dir = tempfile::TempDir::new().expect("tempdir");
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

/// An enabled tun row that authenticates with `token`.
async fn seed_tun(app: &App, name: &str, token: &str) {
    let tun = Tun {
        name: name.into(),
        token: Some(token.into()),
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
        .expect("seed the tun");
}

/// The row as the database holds it now.
async fn read_tun(app: &App, name: &str) -> Tun {
    let key = name.to_string();
    app.with_db(move |db| kyno_core::db::get_tun(db, &key))
        .await
        .expect("the read did not panic")
        .expect("the read succeeded")
        .expect("the row exists")
}

/// A port nothing listens on yet.
fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("local addr").port()
}

/// Wait until `addr` is taken — the tunnel listener bound it.
///
/// A plain bind fails with `AddrInUse` once the listener holds the
/// port, so this probes readiness without opening a connection the
/// gateway would then sit waiting on.
async fn wait_until_tcp_bound(addr: &str) {
    for _ in 0..200 {
        if std::net::TcpListener::bind(addr).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the tunnel listener never bound {addr}");
}

/// The same wait for the QUIC endpoint's UDP socket.
async fn wait_until_udp_bound(addr: &str) {
    for _ in 0..200 {
        if std::net::UdpSocket::bind(addr).is_err() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the QUIC endpoint never bound {addr}");
}

/// The published tun client, pointed at a local gateway.
fn tun_client(
    dir: &std::path::Path,
    addr: &str,
    name: &str,
    token: &str,
    tcp: bool,
) -> TunnelClient {
    TunnelClient::new(TunSettings {
        server: addr.to_string(),
        token: token.to_string(),
        name: name.to_string(),
        transport: if tcp {
            TransportSelector::Tcp
        } else {
            TransportSelector::Quic
        },
        pin_path: dir.join(format!("{name}.pins")),
        quic_failure_path: dir.join(format!("{name}.quic-fail")),
    })
}

/// A tun whose token does not match the row is refused with 401, and
/// the row says so — over the WebSocket/TCP transport (issue #285, R6).
#[tokio::test]
async fn tun_auth_failure_records_the_reason_on_the_row() {
    let (dir, app) = test_app().await;
    seed_tun(&app, "office-tcp", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    let outcome = tun_client(dir.path(), &addr, "office-tcp", "the-wrong-token", true)
        .connect_once()
        .await;
    assert!(
        matches!(
            outcome,
            SessionOutcome::NotConnected {
                transport: Some(TransportKind::Tcp),
                ..
            }
        ),
        "{outcome:?}"
    );

    let row = read_tun(&app, "office-tcp").await;
    assert_eq!(row.last_error_kind.as_deref(), Some("token_mismatch"));
    assert_eq!(row.last_error_transport.as_deref(), Some("tcp"));
    assert!(!row.online);
    shutdown.cancel();
}

/// The same refusal over QUIC records `quic` — the transport is part
/// of the clue (issue #285, R6).
#[tokio::test]
async fn tun_auth_failure_records_the_reason_on_the_row_over_quic() {
    let (dir, app) = test_app().await;
    seed_tun(&app, "office-quic", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let service =
        quic::QuicService::new(addr.parse().expect("socket addr"), dir.path().join("certs"));
    let ctx = crate::runtime::ServiceContext::new(app.clone(), shutdown.clone());
    tokio::spawn(async move {
        let _ = crate::runtime::Service::run(&service, ctx).await;
    });
    wait_until_udp_bound(&addr).await;

    let outcome = tun_client(dir.path(), &addr, "office-quic", "the-wrong-token", false)
        .connect_once()
        .await;
    assert!(
        matches!(
            outcome,
            SessionOutcome::NotConnected {
                transport: Some(TransportKind::Quic),
                ..
            }
        ),
        "{outcome:?}"
    );

    let row = read_tun(&app, "office-quic").await;
    assert_eq!(row.last_error_kind.as_deref(), Some("token_mismatch"));
    assert_eq!(row.last_error_transport.as_deref(), Some("quic"));
    shutdown.cancel();
}

/// A tun that speaks another protocol version is refused before the
/// token is even looked at, and the row says why (issue #285, R4).
#[tokio::test]
async fn a_protocol_mismatch_is_recorded_on_the_row() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-version", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    // A raw upgrade request: the published client's version is
    // compiled in, so only a hand-written one can mismatch.
    let mut stream = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect");
    let request = format!(
        "GET /tunnel?name=office-version HTTP/1.1\r\nHost: {addr}\r\n\
             Authorization: Bearer the-right-token\r\n\
             {TUNNEL_VERSION_HEADER}: {}\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
        TUNNEL_PROTOCOL_VERSION + 1
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.starts_with("HTTP/1.1 400"), "{answer}");

    // The write happens on the connection's task, so wait for it.
    let mut row = read_tun(&app, "office-version").await;
    for _ in 0..200 {
        if row.last_error_kind.is_some() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
        row = read_tun(&app, "office-version").await;
    }
    assert_eq!(row.last_error_kind.as_deref(), Some("protocol_version"));
    assert_eq!(row.last_error_transport.as_deref(), Some("tcp"));
    shutdown.cancel();
}

/// A raw tunnel client that owns its socket.
///
/// The published tun client keeps a background task alive when
/// the caller drops it, so a test that has to **end** a session
/// cannot use it: this client owns the socket, and dropping it
/// closes the connection — which is what the gateway sees when a
/// tun disconnects.
struct RawTunnelClient {
    /// The socket. It is never read — it is **held**: dropping
    /// the client is what ends the session.
    #[allow(dead_code)]
    stream: tokio::net::TcpStream,
}

impl RawTunnelClient {
    /// Connect and complete the upgrade handshake.
    ///
    /// The client reports the diagnostics the tun reports — its
    /// process id and its host name — so the gateway has
    /// something to record.
    async fn connect(
        addr: &str,
        name: &str,
        token: &str,
        pid: Option<u32>,
        hostname: Option<&str>,
    ) -> Self {
        let mut stream = tokio::net::TcpStream::connect(addr)
            .await
            .expect("connect to the tunnel listener");
        let mut request = format!(
            "GET /tunnel?name={name} HTTP/1.1\r\nHost: {addr}\r\n\
                 Authorization: Bearer {token}\r\n\
                 {TUNNEL_VERSION_HEADER}: {TUNNEL_PROTOCOL_VERSION}\r\n"
        );
        if let Some(pid) = pid {
            request.push_str(&format!("{TUNNEL_PID_HEADER}: {pid}\r\n"));
        }
        if let Some(hostname) = hostname {
            request.push_str(&format!("{TUNNEL_HOSTNAME_HEADER}: {hostname}\r\n"));
        }
        request.push_str(
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
                 Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n",
        );
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write the upgrade request");

        // The gateway answers with the 101 and then starts
        // speaking the WebSocket frame protocol; the handshake is
        // over at the end of the response head.
        let mut head = Vec::new();
        loop {
            let mut chunk = [0u8; 512];
            let n = stream.read(&mut chunk).await.expect("read the answer");
            if n == 0 {
                break;
            }
            head.extend_from_slice(&chunk[..n]);
            if head.windows(4).any(|window| window == b"\r\n\r\n") {
                break;
            }
        }
        let head = String::from_utf8_lossy(&head);
        assert!(head.starts_with("HTTP/1.1 101"), "{head}");
        Self { stream }
    }
}

/// Send an upgrade request and then reset the connection.
///
/// A reset (rather than a close) makes the gateway's write of the
/// upgrade response fail — the path a client that vanishes
/// mid-handshake takes.
async fn reset_after_upgrade_request(addr: &str, name: &str, token: &str) {
    let mut stream = tokio::net::TcpStream::connect(addr)
        .await
        .expect("connect to the tunnel listener");
    let request = format!(
        "GET /tunnel?name={name} HTTP/1.1\r\nHost: {addr}\r\n\
             Authorization: Bearer {token}\r\n\
             {TUNNEL_VERSION_HEADER}: {TUNNEL_PROTOCOL_VERSION}\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    );
    stream
        .write_all(request.as_bytes())
        .await
        .expect("write the request");
    // `SO_LINGER` with a zero timeout turns the close into a
    // reset.
    let linger = libc::linger {
        l_onoff: 1,
        l_linger: 0,
    };
    let rc = unsafe {
        libc::setsockopt(
            std::os::fd::AsRawFd::as_raw_fd(&stream),
            libc::SOL_SOCKET,
            libc::SO_LINGER,
            (&linger as *const libc::linger).cast(),
            std::mem::size_of::<libc::linger>() as libc::socklen_t,
        )
    };
    assert_eq!(rc, 0, "SO_LINGER");
    drop(stream);
}

/// Wait until the node holds exactly `count` sessions.
///
/// The registry is process-local and the handshake is
/// asynchronous, so the test waits for the state it expects
/// instead of assuming it. The count is **exact**: a test that
/// waits for one session left has to see the count fall to one,
/// not merely stay at two.
async fn wait_for_session_count(app: &App, name: &str, count: usize) -> Vec<u64> {
    for _ in 0..500 {
        let sessions = app.tun_sessions.sessions(name);
        if sessions.len() == count {
            return sessions.into_iter().map(|session| session.id).collect();
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "the tunnel node {name} never held {count} session(s) — it holds {}",
        app.tun_sessions.sessions(name).len()
    );
}

/// Wait until the row's `online` flag reaches `expected`.
///
/// The registry and the row are written in that order: a session
/// joins the registry **before** the client is told the upgrade
/// succeeded (issue #291, R8), and the row follows a moment
/// later. A test that reads the row as soon as the registry shows
/// the session would read the older value — and fail on a busy
/// machine, where the write lands after the read.
async fn wait_for_tun_online(app: &App, name: &str, expected: bool) {
    for _ in 0..500 {
        if read_tun(app, name).await.online == expected {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "the tunnel node {name} never became {} — the row says online: {}",
        if expected { "online" } else { "offline" },
        read_tun(app, name).await.online
    );
}

/// A second session under a name that is already registered is
/// **not** refused any more: the node holds both, the first one
/// stays the Active session and the second one is a Standby
/// (issue #291, R2, R4).
#[tokio::test]
async fn a_second_session_under_the_same_name_becomes_a_standby() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-dup", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    let first = RawTunnelClient::connect(&addr, "office-dup", "the-right-token", None, None).await;
    let ids = wait_for_session_count(&app, "office-dup", 1).await;
    let first_id = ids[0];

    // The second connection under the same name is a Standby — the
    // gateway does not refuse it any more.
    let second = RawTunnelClient::connect(&addr, "office-dup", "the-right-token", None, None).await;
    let ids = wait_for_session_count(&app, "office-dup", 2).await;
    let second_id = ids
        .iter()
        .copied()
        .find(|id| *id != first_id)
        .expect("the second session has its own identity");

    let sessions = app.tun_sessions.sessions("office-dup");
    assert_eq!(sessions.len(), 2);
    // The Active session is the first one: a session that arrives
    // late does not take the traffic away (issue #291, R4).
    assert_eq!(sessions[0].id, first_id);
    assert_eq!(sessions[1].id, second_id);
    assert_eq!(
        app.tun_sessions.active_session("office-dup").map(|s| s.id),
        Some(first_id)
    );

    // The second session is not a failure: the row carries no
    // error and the node is online (issue #291, R2).
    wait_for_tun_online(&app, "office-dup", true).await;
    let row = read_tun(&app, "office-dup").await;
    assert_eq!(row.last_error_kind, None);
    assert!(row.online);
    drop(first);
    drop(second);
    shutdown.cancel();
}

/// Closing a WebSocket session takes it out of the registry.
///
/// The closer aborts the tunnel's bridge task, and the abort
/// skips the end-of-session notification that task would have
/// fired itself — so the closer has to wake the waiter. Without
/// that, the session stayed registered forever: the operator's
/// "disconnect" left a session that could no longer carry
/// traffic, and the node was blackholed (issue #291).
#[tokio::test]
async fn closing_a_websocket_session_takes_it_out_of_the_registry() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-close", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    let client =
        RawTunnelClient::connect(&addr, "office-close", "the-right-token", None, None).await;
    let ids = wait_for_session_count(&app, "office-close", 1).await;
    let id = ids[0];

    // The operator disconnects the session.
    let closer = app
        .tun_sessions
        .take_closer(id)
        .expect("the closer is there");
    closer();

    // The session leaves the registry — the node is free again.
    wait_for_session_count(&app, "office-close", 0).await;
    assert!(app.tun_sessions.active_session("office-close").is_none());

    drop(client);
    shutdown.cancel();
}

/// A client that vanishes mid-handshake leaves no session behind
/// (issue #291).
///
/// The session is registered **before** the upgrade response is
/// written, so the handshake has to take it out again when it
/// does not get that far — a session with no transport and no
/// closer would hold the node's Active slot and blackhole it
/// until the process restarts.
#[tokio::test]
async fn a_client_that_vanishes_mid_handshake_leaves_no_session_behind() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-reset", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    // The client sends the upgrade request and then resets the
    // connection: the gateway's write of the upgrade response
    // fails, which is the path this test needs.
    reset_after_upgrade_request(&addr, "office-reset", "the-right-token").await;

    // No session is left behind.
    wait_for_session_count(&app, "office-reset", 0).await;
    assert!(app.tun_sessions.active_session("office-reset").is_none());

    shutdown.cancel();
}

/// The Active session dies: a Standby takes over and the node
/// stays online (issue #291, R5, R13).
#[tokio::test]
async fn the_active_session_fails_over_to_the_standby() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-failover", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    let first =
        RawTunnelClient::connect(&addr, "office-failover", "the-right-token", None, None).await;
    let ids = wait_for_session_count(&app, "office-failover", 1).await;
    let first_id = ids[0];

    let second =
        RawTunnelClient::connect(&addr, "office-failover", "the-right-token", None, None).await;
    let ids = wait_for_session_count(&app, "office-failover", 2).await;
    let second_id = ids
        .iter()
        .copied()
        .find(|id| *id != first_id)
        .expect("the second session has its own identity");

    // The Active session dies: the socket is closed.
    drop(first);
    let ids = wait_for_session_count(&app, "office-failover", 1).await;
    assert_eq!(ids, vec![second_id], "the standby is left");

    // The standby took over, and the node is still online: it
    // holds a live session (issue #291, R5, R13).
    assert_eq!(
        app.tun_sessions
            .active_session("office-failover")
            .map(|s| s.id),
        Some(second_id),
        "the standby took over"
    );
    wait_for_tun_online(&app, "office-failover", true).await;
    assert!(read_tun(&app, "office-failover").await.online);

    // The late cleanup of the dead session must not take the
    // takeover back (issue #291, R6): the node keeps its session
    // and stays online.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(app.tun_sessions.sessions("office-failover").len(), 1);
    assert_eq!(
        app.tun_sessions
            .active_session("office-failover")
            .map(|s| s.id),
        Some(second_id)
    );
    assert!(read_tun(&app, "office-failover").await.online);

    drop(second);
    shutdown.cancel();
}

/// The last session of a node ends: the node is offline
/// (issue #291, R13).
///
/// The drain flag is process-global, so the test takes the lock
/// the other tests that read it take — and clears the flag, so a
/// test that ran before it cannot decide the outcome.
#[tokio::test]
async fn the_last_session_ending_takes_the_node_offline() {
    let _guard = drain_test_lock().lock().await;
    crate::runtime::tests::set_draining(false);
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-last", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    let only = RawTunnelClient::connect(&addr, "office-last", "the-right-token", None, None).await;
    wait_for_session_count(&app, "office-last", 1).await;
    wait_for_tun_online(&app, "office-last", true).await;
    assert!(read_tun(&app, "office-last").await.online);

    drop(only);
    wait_for_tun_online(&app, "office-last", false).await;
    let row = read_tun(&app, "office-last").await;
    assert!(
        !row.online,
        "the node is offline once its last session ended"
    );
    assert!(app.tun_sessions.sessions("office-last").is_empty());
    shutdown.cancel();
}

/// The gateway records the diagnostics the tun reported — its
/// process id and its host name — and the address it saw the
/// session come from (issue #291, R9, R10).
#[tokio::test]
async fn the_session_records_the_diagnostics_the_tun_reported() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-meta", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    let client = RawTunnelClient::connect(
        &addr,
        "office-meta",
        "the-right-token",
        Some(4242),
        Some("office.example.com"),
    )
    .await;
    wait_for_session_count(&app, "office-meta", 1).await;

    let session = app
        .tun_sessions
        .sessions("office-meta")
        .into_iter()
        .next()
        .expect("the session is registered");
    assert_eq!(session.client_pid, Some(4242));
    assert_eq!(
        session.client_hostname.as_deref(),
        Some("office.example.com")
    );
    // The remote address is the one the gateway accepted — the
    // client is on the loopback interface.
    assert!(session.remote.ip().is_loopback(), "{:?}", session.remote);

    drop(client);
    shutdown.cancel();
}

/// A host name the tun reported is cleaned by the gateway: only
/// `[A-Za-z0-9._-]` survives, and the result is cut at 64
/// characters (issue #291, R9).
#[tokio::test]
async fn a_reported_host_name_is_cleaned_by_the_gateway() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-dirty", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    let long = "a".repeat(200);
    let client = RawTunnelClient::connect(
        &addr,
        "office-dirty",
        "the-right-token",
        None,
        Some(&format!("bad/host name {}", long)),
    )
    .await;
    wait_for_session_count(&app, "office-dirty", 1).await;

    let session = app
        .tun_sessions
        .sessions("office-dirty")
        .into_iter()
        .next()
        .expect("the session is registered");
    let hostname = session
        .client_hostname
        .as_deref()
        .expect("the host name survived the cleaning");
    assert!(hostname.len() <= 64, "{hostname}");
    assert!(
        hostname
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-')),
        "{hostname}"
    );
    assert!(hostname.starts_with("badhostname"), "{hostname}");

    drop(client);
    shutdown.cancel();
}

/// A connection the gateway refuses never carries a success
/// answer: the client sees an HTTP error, never the `101` that
/// says "the tunnel is up" (issue #291, R8).
#[tokio::test]
async fn a_refused_connection_never_answers_with_a_success() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-refused", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server(server, &listen, stop).await;
    });
    wait_until_tcp_bound(&addr).await;

    // The token does not match: the gateway refuses the session.
    let mut stream = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect");
    let request = format!(
        "GET /tunnel?name=office-refused HTTP/1.1\r\nHost: {addr}\r\n\
             Authorization: Bearer the-wrong-token\r\n\
             {TUNNEL_VERSION_HEADER}: {TUNNEL_PROTOCOL_VERSION}\r\n\
             Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
             Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.expect("write");
    let mut answer = Vec::new();
    let _ = stream.read_to_end(&mut answer).await;
    let answer = String::from_utf8_lossy(&answer);
    assert!(answer.starts_with("HTTP/1.1 401"), "{answer}");
    assert!(
        !answer.contains("101 Switching Protocols"),
        "a refused connection must not carry the success answer: {answer}"
    );
    // And no session was registered for it.
    assert!(app.tun_sessions.sessions("office-refused").is_empty());

    shutdown.cancel();
}

/// An expired token is a different operator problem from a wrong
/// one, and the row says which (issue #285, R4 and R5).
#[tokio::test]
async fn an_expired_token_records_expired() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-expired", "the-right-token").await;
    app.with_db_res(|db| {
        db.execute(
            "UPDATE tun SET expires_at = '2000-01-01T00:00:00+00:00' WHERE name = 'office-expired'",
            [],
        )
    })
    .await
    .expect("expire the token");

    let failure = authenticate(
        &app,
        "the-right-token",
        "office-expired",
        TransportKind::Quic,
    )
    .await
    .expect_err("an expired token is refused");
    assert_eq!(
        failure.status, 401,
        "the tun is told what it was told before"
    );

    let row = read_tun(&app, "office-expired").await;
    assert_eq!(row.last_error_kind.as_deref(), Some("expired"));
}

/// A disabled tun is refused with 403 and the row says `disabled`
/// (issue #285, R4 and R5).
#[tokio::test]
async fn a_disabled_tun_records_disabled() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-disabled", "the-right-token").await;
    app.with_db_res(|db| {
        db.execute(
            "UPDATE tun SET enabled = 0 WHERE name = 'office-disabled'",
            [],
        )
    })
    .await
    .expect("disable the tun");

    let failure = authenticate(
        &app,
        "the-right-token",
        "office-disabled",
        TransportKind::Tcp,
    )
    .await
    .expect_err("a disabled tun is refused");
    assert_eq!(failure.status, 403);

    let row = read_tun(&app, "office-disabled").await;
    assert_eq!(row.last_error_kind.as_deref(), Some("disabled"));
}

/// A name the table does not hold is refused and nothing is written
/// — no row appears, and no recorded error is touched (issue #285, R6).
#[tokio::test]
async fn an_unknown_name_records_nothing() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-known", "the-right-token").await;

    let failure = authenticate(&app, "anything", "ghost", TransportKind::Tcp)
        .await
        .expect_err("an unknown name is refused");
    assert_eq!(failure.status, 401);
    assert!(failure.kind.is_none(), "there is no row to attribute it to");

    let tuns = app
        .with_db(kyno_core::db::list_tuns)
        .await
        .expect("the read did not panic")
        .expect("the read succeeded");
    assert_eq!(tuns.len(), 1);
    assert_eq!(tuns[0].name, "office-known");
    assert_eq!(tuns[0].last_error, None);
}

/// The recorded text never carries the token or its sha256 — neither
/// on the row nor in the KynoDash's view (issue #285, R7).
#[tokio::test]
async fn last_error_never_contains_the_token() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-leak", "the-right-token").await;
    let presented = "s3cr3t-presented-token";

    let failure = authenticate(&app, presented, "office-leak", TransportKind::Quic)
        .await
        .expect_err("the token does not match");
    assert_eq!(failure.status, 401);

    let row = read_tun(&app, "office-leak").await;
    let text = row.last_error.clone().expect("the reason is recorded");
    for secret in [
        presented.to_string(),
        kyno_core::db::sha256_hex(presented),
        kyno_core::db::sha256_hex("the-right-token"),
    ] {
        assert!(!text.contains(&secret), "{text}");
        let view = serde_json::to_string(&api::dto::views::TunView::of(&row)).expect("json");
        assert!(!view.contains(&secret), "{view}");
    }
}

/// A tun that comes back forgets the error it had, and is online
/// (issue #285, R9).
#[tokio::test]
async fn tun_success_clears_the_last_error() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-back", "the-right-token").await;
    record_tun_error(
        &app,
        "office-back",
        TunErrorKind::TokenMismatch,
        "the tunnel node presented a token that does not match the stored one",
        TransportKind::Quic,
    )
    .await;
    assert!(read_tun(&app, "office-back").await.last_error.is_some());

    authenticate(&app, "the-right-token", "office-back", TransportKind::Quic)
        .await
        .expect("the tun authenticates");
    mark_tun_online(&app, "office-back").await;

    let row = read_tun(&app, "office-back").await;
    assert_eq!(row.last_error, None);
    assert_eq!(row.last_error_kind, None);
    assert_eq!(row.last_error_at, None);
    assert_eq!(row.last_error_transport, None);
    assert!(row.online);
}

/// A name that fails again within ten seconds keeps the error it has
/// — the tunnel port is public, and every attempt must not be a
/// write (issue #285, R8).
#[tokio::test]
async fn tun_error_write_is_throttled_per_name() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-throttled", "the-right-token").await;
    seed_tun(&app, "office-other", "the-right-token").await;

    record_tun_error(
        &app,
        "office-throttled",
        TunErrorKind::TokenMismatch,
        "the first reason",
        TransportKind::Tcp,
    )
    .await;
    let first = read_tun(&app, "office-throttled").await;

    record_tun_error(
        &app,
        "office-throttled",
        TunErrorKind::Expired,
        "the second reason",
        TransportKind::Quic,
    )
    .await;
    let second = read_tun(&app, "office-throttled").await;

    assert_eq!(second.last_error, first.last_error);
    assert_eq!(second.last_error_kind, first.last_error_kind);
    assert_eq!(second.last_error_at, first.last_error_at);
    assert_eq!(second.last_error_transport, first.last_error_transport);

    // Another name is not throttled by the first one's failure.
    record_tun_error(
        &app,
        "office-other",
        TunErrorKind::Expired,
        "the second reason",
        TransportKind::Quic,
    )
    .await;
    assert_eq!(
        read_tun(&app, "office-other")
            .await
            .last_error_kind
            .as_deref(),
        Some("expired")
    );
}

/// A generation that starts owns no session, so no tun is left
/// "online" by the run before it (issue #285, R10).
#[tokio::test]
async fn generation_start_marks_every_tun_offline() {
    let (_dir, app) = test_app().await;
    for name in ["office-a", "office-b"] {
        seed_tun(&app, name, "the-right-token").await;
        let key = name.to_string();
        app.with_db_res(move |db| kyno_core::db::set_tun_online(db, &key, true))
            .await
            .expect("mark online");
    }

    mark_every_tun_offline(&app).await;

    for name in ["office-a", "office-b"] {
        assert!(!read_tun(&app, name).await.online, "{name} is still online");
    }
}

/// A draining generation hands its sessions to the incoming one, so
/// it must not write "offline" over the incoming generation's
/// "online" (issue #285, R11).
///
/// The drain flag is process-global, so the test takes the lock
/// the other tests that read it take: without it, this test would
/// decide the outcome of every test that runs after it.
#[tokio::test]
async fn draining_generation_does_not_mark_a_tun_offline() {
    let _guard = drain_test_lock().lock().await;
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-draining", "the-right-token").await;
    app.with_db_res(|db| kyno_core::db::set_tun_online(db, "office-draining", true))
        .await
        .expect("mark online");

    crate::runtime::mark_draining();
    mark_tun_offline(&app, "office-draining").await;

    assert!(read_tun(&app, "office-draining").await.online);
    crate::runtime::tests::set_draining(false);
}

// ── The tun log's mirror of the handshake failures (issue #293) ────

/// A refused handshake that reached the `tun` row is mirrored into
/// the live stream, with the reason the row carries.
///
/// The mirror is what lets the operator see "why can't the tun
/// connect?" in the browser and not only on the row.
#[tokio::test]
async fn a_recorded_handshake_failure_is_mirrored_into_the_tun_log() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-mirror", "the-right-token").await;

    record_tun_error(
        &app,
        "office-mirror",
        TunErrorKind::TokenMismatch,
        "the tunnel node presented a token that does not match the stored one",
        TransportKind::Quic,
    )
    .await;

    let rows = app.recent_tun_log();
    assert_eq!(rows.len(), 1, "the failure must leave one row");
    let row = &rows[0];
    assert_eq!(row.kind, TunLogKind::Error);
    assert_eq!(row.tun, "office-mirror");
    assert_eq!(row.error_kind.as_deref(), Some("token_mismatch"));
    assert_eq!(row.transport.as_deref(), Some("quic"));
    assert_eq!(
        row.error.as_deref(),
        Some("the tunnel node presented a token that does not match the stored one"),
        "the mirror carries the reason the row carries"
    );
    assert!(
        row.method.is_none() && row.path.is_none() && row.status.is_none(),
        "a handshake failure has no request behind it"
    );
}

/// The mirror inherits the write's throttle: a name that is
/// already failing keeps the error it has, so the second attempt
/// inside the window leaves no second row.
#[tokio::test]
async fn a_throttled_handshake_failure_leaves_no_second_row() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-throttled", "the-right-token").await;

    for _ in 0..2 {
        record_tun_error(
            &app,
            "office-throttled",
            TunErrorKind::Expired,
            "the tunnel node's token has expired",
            TransportKind::Tcp,
        )
        .await;
    }

    let rows = app.recent_tun_log();
    assert_eq!(
        rows.len(),
        1,
        "the second attempt is throttled, so it leaves no row: {rows:?}"
    );
}

/// An attempt against a name with **no row** leaves no row in the
/// tun log either: the tunnel port is public, and an unconfigured
/// name must not be able to fill the ring buffer.
#[tokio::test]
async fn an_unknown_tun_name_leaves_no_tun_log_row() {
    let (_dir, app) = test_app().await;

    record_tun_error(
        &app,
        "ghost",
        TunErrorKind::TokenMismatch,
        "the tunnel node presented a token that does not match the stored one",
        TransportKind::Tcp,
    )
    .await;

    assert!(
        app.recent_tun_log().is_empty(),
        "an unknown name must not produce a row"
    );
}

/// The tunnel's lifecycle is on the same timeline as its traffic.
#[tokio::test]
async fn a_tun_event_is_recorded_with_its_transport() {
    let (_dir, app) = test_app().await;

    record_tun_event(&app, "office-event", "connected", TransportKind::Quic);

    let rows = app.recent_tun_log();
    assert_eq!(rows.len(), 1);
    let row = &rows[0];
    assert_eq!(row.kind, TunLogKind::Event);
    assert_eq!(row.tun, "office-event");
    assert_eq!(row.event.as_deref(), Some("connected"));
    assert_eq!(row.transport.as_deref(), Some("quic"));
    assert!(row.method.is_none() && row.error_kind.is_none());
}

/// A raw upgrade request for a tun node, with the protocol version and
/// the WebSocket headers the gateway requires.
fn raw_upgrade_request(addr: &str, name: &str, token: &str) -> String {
    format!(
        "GET /tunnel?name={name} HTTP/1.1\r\nHost: {addr}\r\n\
         Authorization: Bearer {token}\r\n\
         {TUNNEL_VERSION_HEADER}: {TUNNEL_PROTOCOL_VERSION}\r\n\
         Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\
         Connection: Upgrade\r\nUpgrade: websocket\r\n\r\n"
    )
}

/// A client that opens a connection and sends nothing is closed at the
/// handshake deadline (issue #471, R1).
#[tokio::test]
async fn a_silent_connection_is_closed_at_the_handshake_deadline() {
    let (_dir, app) = test_app().await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ =
            start_tunnel_server_with_bounds(server, &listen, stop, 8, Duration::from_millis(150))
                .await;
    });
    wait_until_tcp_bound(&addr).await;

    let mut stream = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect to the tunnel listener");
    let mut buf = [0u8; 16];
    match tokio::time::timeout(Duration::from_millis(800), stream.read(&mut buf)).await {
        Ok(Ok(0)) | Ok(Err(_)) => {}
        Ok(Ok(n)) => panic!("the silent connection received {n} byte(s) instead of closing"),
        Err(_) => panic!("the silent connection was not closed at the handshake deadline"),
    }
    shutdown.cancel();
}

/// A client that sends half an upgrade request is closed at the
/// handshake deadline too (issue #471, R1).
#[tokio::test]
async fn a_partial_upgrade_request_is_closed_at_the_handshake_deadline() {
    let (_dir, app) = test_app().await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ =
            start_tunnel_server_with_bounds(server, &listen, stop, 8, Duration::from_millis(150))
                .await;
    });
    wait_until_tcp_bound(&addr).await;

    let mut stream = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect to the tunnel listener");
    stream
        .write_all(b"GET /tunnel HTTP/1.1\r\n")
        .await
        .expect("write the partial upgrade request");
    let mut buf = [0u8; 16];
    match tokio::time::timeout(Duration::from_millis(800), stream.read(&mut buf)).await {
        Ok(Ok(0)) | Ok(Err(_)) => {}
        Ok(Ok(n)) => panic!("the partial request received {n} byte(s) instead of closing"),
        Err(_) => panic!("the partial upgrade request was not closed at the handshake deadline"),
    }
    shutdown.cancel();
}

/// Connections beyond the handshake-slot cap wait in the kernel's
/// accept backlog instead of being refused or spawned for (issue #471,
/// R3).
#[tokio::test]
async fn connections_beyond_the_handshake_cap_wait_in_the_accept_backlog() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-cap-backlog", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server_with_bounds(server, &listen, stop, 2, Duration::from_secs(10))
            .await;
    });
    wait_until_tcp_bound(&addr).await;

    // Two silent connections fill both slots.
    let first = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect the first silent client");
    let second = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect the second silent client");

    // The third sends a valid upgrade request while both slots are
    // held. It must not receive a response yet, and it must not be
    // closed either.
    let mut third = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect the third client");
    third
        .write_all(raw_upgrade_request(&addr, "office-cap-backlog", "the-right-token").as_bytes())
        .await
        .expect("write the upgrade request");
    let mut chunk = [0u8; 512];
    let blocked = tokio::time::timeout(Duration::from_millis(250), third.read(&mut chunk)).await;
    assert!(
        blocked.is_err(),
        "the third connection got an answer while both slots were held: {blocked:?}"
    );

    // Releasing one slot lets the third connection complete its
    // handshake.
    drop(first);
    let mut head = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    loop {
        let n = tokio::time::timeout_at(deadline, third.read(&mut chunk))
            .await
            .expect("the third connection did not complete the handshake")
            .expect("read the upgrade answer");
        assert!(n > 0, "the third connection closed before the handshake");
        head.extend_from_slice(&chunk[..n]);
        if head.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    let head = String::from_utf8_lossy(&head);
    assert!(head.starts_with("HTTP/1.1 101"), "{head}");

    drop(second);
    drop(third);
    shutdown.cancel();
}

/// A session releases its slot when the pre-auth phase ends, so a
/// third handshake succeeds while two established sessions stay up
/// (issue #471, R4).
#[tokio::test]
async fn an_established_session_does_not_hold_a_handshake_slot() {
    let (_dir, app) = test_app().await;
    seed_tun(&app, "office-cap-release", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    tokio::spawn(async move {
        let _ = start_tunnel_server_with_bounds(server, &listen, stop, 2, Duration::from_secs(10))
            .await;
    });
    wait_until_tcp_bound(&addr).await;

    let first = tokio::time::timeout(
        Duration::from_secs(2),
        RawTunnelClient::connect(&addr, "office-cap-release", "the-right-token", None, None),
    )
    .await
    .expect("the first handshake did not complete");
    let second = tokio::time::timeout(
        Duration::from_secs(2),
        RawTunnelClient::connect(&addr, "office-cap-release", "the-right-token", None, None),
    )
    .await
    .expect("the second handshake did not complete");
    wait_for_session_count(&app, "office-cap-release", 2).await;

    let third = tokio::time::timeout(
        Duration::from_secs(2),
        RawTunnelClient::connect(&addr, "office-cap-release", "the-right-token", None, None),
    )
    .await
    .expect("the third handshake did not complete while both sessions were established");
    wait_for_session_count(&app, "office-cap-release", 3).await;
    assert_eq!(app.tun_sessions.sessions("office-cap-release").len(), 3);

    drop(third);
    drop(second);
    drop(first);
    shutdown.cancel();
}

/// Shutdown is observed while the accept loop waits for a handshake
/// slot (issue #471, R5).
#[tokio::test]
async fn shutdown_wakes_the_accept_loop_waiting_for_a_handshake_slot() {
    let (_dir, app) = test_app().await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    let listener_task = tokio::spawn(async move {
        start_tunnel_server_with_bounds(server, &listen, stop, 1, Duration::from_secs(10)).await
    });
    wait_until_tcp_bound(&addr).await;

    // Fill the only slot with a silent connection, and prove the slot
    // is held by opening a second client that cannot be answered while
    // the slot is occupied.
    let _silent = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect the silent client");
    let mut queued = tokio::net::TcpStream::connect(&addr)
        .await
        .expect("connect the queued client");
    queued
        .write_all(b"GET /tunnel HTTP/1.1\r\n")
        .await
        .expect("write the partial request");
    let mut buf = [0u8; 16];
    let blocked = tokio::time::timeout(Duration::from_millis(150), queued.read(&mut buf)).await;
    assert!(
        blocked.is_err(),
        "the queued connection was answered before the only slot was released: {blocked:?}"
    );

    shutdown.cancel();
    let result = tokio::time::timeout(Duration::from_secs(1), listener_task)
        .await
        .expect("the accept loop did not return within a second of shutdown")
        .expect("the listener task panicked");
    assert!(result.is_ok(), "the listener failed: {result:?}");

    drop(queued);
}

/// The QUIC listener caps connections in the pre-auth phase: a second
/// tun receives no AUTH reply while the first connection holds the
/// only slot, and receives it once the first is closed (issue #471,
/// R2).
#[tokio::test]
async fn a_second_quic_tun_waits_for_a_handshake_slot() {
    let (dir, app) = test_app().await;
    seed_tun(&app, "office-quic-slot", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    let cert_dir = dir.path().join("certs");
    tokio::spawn(async move {
        let _ = quic::start_quic_server_with_bounds(
            server,
            listen.parse().expect("socket addr"),
            cert_dir,
            stop,
            1,
            Duration::from_secs(30),
            false,
        )
        .await;
    });
    wait_until_udp_bound(&addr).await;

    // The first connection completes the QUIC handshake but never
    // opens a control stream, so it stays in the pre-auth phase and
    // holds the only slot.
    let pins = PinStore::open(dir.path().join("holder.pins")).expect("open the pin store");
    let holder =
        QuicClientTransport::connect(addr.parse().expect("socket addr"), "127.0.0.1", &pins)
            .await
            .expect("the holder connects")
            .0;

    // The second tun must not authenticate while the slot is held, so
    // no session is registered for it.
    let second = tun_client(
        dir.path(),
        &addr,
        "office-quic-slot",
        "the-right-token",
        false,
    );
    let second = tokio::spawn(async move { second.connect_once().await });
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert!(
        app.tun_sessions.sessions("office-quic-slot").is_empty(),
        "the second tun authenticated while the only handshake slot was held"
    );

    // Closing the first connection ends its pre-auth phase and frees
    // the slot; the second tun now receives its AUTH reply.
    holder.connection().close(0u32.into(), b"release the slot");
    drop(holder);
    tokio::time::timeout(
        Duration::from_secs(5),
        wait_for_session_count(&app, "office-quic-slot", 1),
    )
    .await
    .expect("the second tun did not authenticate after the slot was released");

    second.abort();
    shutdown.cancel();
}

/// A QUIC handshake that never finishes is dropped at the handshake
/// deadline and releases its slot (issue #471, R2).
#[tokio::test]
async fn a_stalled_quic_handshake_releases_its_slot_at_the_deadline() {
    let (dir, app) = test_app().await;
    seed_tun(&app, "office-quic-stalled", "the-right-token").await;
    let addr = format!("127.0.0.1:{}", free_port());
    let server_addr: std::net::SocketAddr = addr.parse().expect("socket addr");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let server = app.clone();
    let listen = addr.clone();
    let stop = shutdown.clone();
    let cert_dir = dir.path().join("certs");
    tokio::spawn(async move {
        let _ = quic::start_quic_server_with_bounds(
            server,
            listen.parse().expect("socket addr"),
            cert_dir,
            stop,
            1,
            Duration::from_millis(200),
            false,
        )
        .await;
    });
    wait_until_udp_bound(&addr).await;

    // A one-way UDP relay: the client's Initial packets reach the
    // gateway, but the gateway's replies never reach the client, so
    // the QUIC handshake stays pending.
    let relay = tokio::net::UdpSocket::bind("127.0.0.1:0")
        .await
        .expect("bind the relay socket");
    let relay_addr = relay.local_addr().expect("relay local addr");
    let forwarder = tokio::spawn(async move {
        let mut buf = [0u8; 2048];
        while let Ok((n, _)) = relay.recv_from(&mut buf).await {
            let _ = relay.send_to(&buf[..n], server_addr).await;
        }
    });

    let pins = PinStore::open(dir.path().join("stalled.pins")).expect("open the pin store");
    let stalled = tokio::spawn(async move {
        let _ = QuicClientTransport::connect(relay_addr, "127.0.0.1", &pins).await;
    });
    // Give the Initial time to reach the gateway and occupy the only
    // handshake slot.
    tokio::time::sleep(Duration::from_millis(50)).await;

    // After the handshake deadline the slot returns, so a legitimate
    // tun can authenticate.
    let tun = tun_client(
        dir.path(),
        &addr,
        "office-quic-stalled",
        "the-right-token",
        false,
    );
    let tun = tokio::spawn(async move { tun.connect_once().await });
    tokio::time::timeout(
        Duration::from_secs(5),
        wait_for_session_count(&app, "office-quic-stalled", 1),
    )
    .await
    .expect("the stalled handshake never released its slot");

    tun.abort();
    stalled.abort();
    forwarder.abort();
    shutdown.cancel();
}

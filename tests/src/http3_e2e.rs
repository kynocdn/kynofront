//! E2E tests for HTTP/3 on the public edge (issue #377).
//!
//! The gateway terminates HTTP/3 itself and hands the request back to
//! pingora through its public custom-session seam, so an h3 request
//! has to come out of the **same** forwarding path as an h1 one: the
//! same status code, the same gateway headers, the same body.
//!
//! The client is an in-process h3 client (`h3` + `h3-quinn` + quinn),
//! because `curl --http3` is not available everywhere and the test
//! has to assert on the negotiated protocol and on the exact bytes.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use bytes::Buf;
use chrono::Utc;
use rusqlite::Connection;
use rustls::pki_types::CertificateDer;

use crate::harness::{
    FrontProcess, InspectingBackend, TunProcess, init_kynofront_db, raw_request_raw,
};

/// Insert a site row.
fn seed_site(conn: &Connection, name: &str, backend: &str) {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO sites (name, backend, enabled, host_mode, host_custom, created_at, updated_at) \
         VALUES (?1, ?2, 1, 'passthrough', NULL, ?3, ?3)",
        rusqlite::params![name, backend, now],
    )
    .expect("insert site");
}

/// Insert a domain row.
fn seed_domain(conn: &Connection, domain: &str, site_name: &str) {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT INTO domains (domain, site_name, enabled, created_at) VALUES (?1, ?2, 1, ?3)",
        rusqlite::params![domain, site_name, now],
    )
    .expect("insert domain");
}

/// Insert a `certs` row so the SNI callback has a link for the
/// domain.
fn seed_cert(conn: &Connection, domain: &str) {
    let now = Utc::now().to_rfc3339();
    let sans_json = serde_json::to_string(&vec![domain.to_string()]).expect("serialize sans");
    conn.execute(
        "INSERT INTO certs (domain, cert_file, key_file, created_at, sans, source, status)
         VALUES (?1, '/dev/null', '/dev/null', ?2, ?3, 'manual', 'issued')",
        rusqlite::params![domain, now, sans_json],
    )
    .expect("insert cert");
}

/// Insert the per-site provider override — the front CDN the site
/// sits behind.
fn seed_site_provider(conn: &Connection, site_name: &str, provider: &str) {
    let now = Utc::now().to_rfc3339();
    conn.execute(
        "INSERT OR REPLACE INTO site_providers (
            site_name, provider, client_ip_header, country_header,
            region_header, origin_guard_enabled, updated_at)
         VALUES (?1, ?2, NULL, NULL, NULL, NULL, ?3)",
        rusqlite::params![site_name, provider, now],
    )
    .expect("insert site provider");
}

/// Write the self-signed certificate the gateway presents for `host`
/// and hand back its DER — the client trusts exactly that one.
fn write_self_signed(cert_dir: &std::path::Path, host: &str) -> CertificateDer<'static> {
    let cert_key = rcgen::generate_simple_self_signed(vec![host.to_string()])
        .expect("generate the self-signed certificate");
    let cert_pem = cert_key.cert.pem();
    let key_pem = cert_key.signing_key.serialize_pem();
    // The autocert DirCache blob: the key PEM first, then the chain.
    std::fs::write(
        cert_dir.join(host),
        format!("{}\n{}\n", key_pem.trim_end(), cert_pem.trim_end()),
    )
    .expect("write the certificate blob");
    cert_key.cert.der().clone()
}

/// The answer to one HTTP/3 request.
struct H3Response {
    status: u16,
    headers: http::HeaderMap,
    body: Vec<u8>,
}

impl H3Response {
    /// The value of the header called `name` (case-insensitive).
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).and_then(|v| v.to_str().ok())
    }
}

/// Open a QUIC connection to the gateway and speak HTTP/3 on it.
///
/// `cert` is the DER of the certificate the gateway presents: the
/// client trusts exactly that one, the way a browser trusts a pinned
/// certificate.
async fn h3_request(
    addr: SocketAddr,
    host: &str,
    method: &str,
    path: &str,
    cert: CertificateDer<'static>,
    extra_headers: &[(&str, &str)],
) -> Result<H3Response, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(cert)
        .map_err(|e| format!("trust the gateway's certificate: {e}"))?;
    let mut config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h3".to_vec()];
    let quic_config = quinn::crypto::rustls::QuicClientConfig::try_from(config)
        .map_err(|e| format!("the quic client configuration: {e}"))?;
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().expect("the client address"))
        .map_err(|e| format!("the client endpoint: {e}"))?;
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quic_config)));

    let connecting = endpoint
        .connect(addr, host)
        .map_err(|e| format!("connect to the gateway: {e}"))?;
    let connection = connecting
        .await
        .map_err(|e| format!("the quic handshake failed: {e}"))?;

    let (_conn, mut sender) = h3::client::builder()
        .build::<h3_quinn::Connection, h3_quinn::OpenStreams, bytes::Bytes>(
            h3_quinn::Connection::new(connection),
        )
        .await
        .map_err(|e| format!("the h3 connection: {e}"))?;

    let mut builder = http::Request::builder()
        .method(method)
        .uri(format!("https://{host}{path}"));
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(()).map_err(|e| format!("the request: {e}"))?;

    let mut stream = sender
        .send_request(request)
        .await
        .map_err(|e| format!("send the request: {e}"))?;
    let response = stream
        .recv_response()
        .await
        .map_err(|e| format!("read the response: {e}"))?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let mut body = Vec::new();
    while let Some(mut chunk) = stream
        .recv_data()
        .await
        .map_err(|e| format!("read the body: {e}"))?
    {
        body.extend_from_slice(chunk.chunk());
    }

    Ok(H3Response {
        status,
        headers,
        body,
    })
}

/// Wait until the gateway's HTTP/3 endpoint answers a handshake.
///
/// The endpoint is bound by a service of the data-plane runtime,
/// which starts next to the proxy: the test cannot assume it is up
/// the moment the HTTP port accepts.
async fn wait_for_h3(
    addr: SocketAddr,
    host: &str,
    cert: CertificateDer<'static>,
) -> Result<(), String> {
    let mut last = String::new();
    for _ in 0..100 {
        match h3_request(addr, host, "GET", "/", cert.clone(), &[]).await {
            Ok(_) => return Ok(()),
            Err(e) => last = e,
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err(format!("the HTTP/3 endpoint did not come up: {last}"))
}

/// An HTTP/3 request travels the same forwarding path as an HTTP/1.1
/// one: the direct backend answers it exactly as it answers the h1
/// request (issue #377, R1).
#[tokio::test]
async fn real_e2e_http3_request_through_direct_backend() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
        seed_domain(&conn, "direct.test", "direct-site");
        seed_cert(&conn, "direct.test");
    })
    .await;

    let der = write_self_signed(&front.cert_dir(), "direct.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");
    wait_for_h3(addr, "direct.test", der.clone())
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    // The readiness probe is a request too: clear it before the
    // backend's request count is asserted.
    backend.reset().await;

    let response = h3_request(addr, "direct.test", "GET", "/api/profile?id=42", der, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    assert_eq!(
        response.status,
        200,
        "the h3 request must be forwarded to the backend (body={:?})",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(
        response.body, b"{}",
        "the body is the backend's body, byte for byte"
    );

    // The backend saw the request — and it saw it as HTTP/1.1: the
    // upstream stays HTTP/1.1 (issue #377, R7). An HTTP/1.1 request
    // carries a `Host` header; an HTTP/2 one carries the authority
    // in the `:authority` pseudo-header instead.
    let seen = backend.seen().await;
    assert_eq!(seen.len(), 1, "the backend saw exactly one request");
    assert_eq!(seen[0].method, "GET", "the method survives");
    assert_eq!(seen[0].path, "/api/profile", "the path survives");
    assert_eq!(seen[0].query, "id=42", "the query survives");
    assert!(
        seen[0].header("host").is_some(),
        "the upstream request is an HTTP/1.1 request — it carries a Host header"
    );
}

/// The same request over HTTP/3 and over HTTP/1.1 comes out of the
/// gateway the same way: the same status code, the same body and the
/// same gateway headers.
///
/// The `Kyno-*` family is the gateway's own contract with the operator
/// (see `docs/design/gateway-headers.md`); it has to be identical on
/// both paths. The transport headers (`Content-Length` against
/// `Transfer-Encoding`, `Date`) are the transport's business and are
/// not compared.
#[tokio::test]
async fn real_e2e_http3_matches_the_h1_response() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
        seed_domain(&conn, "direct.test", "direct-site");
        seed_cert(&conn, "direct.test");
    })
    .await;

    let der = write_self_signed(&front.cert_dir(), "direct.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");
    wait_for_h3(addr, "direct.test", der.clone())
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    let h3_response = h3_request(addr, "direct.test", "GET", "/api/profile?id=42", der, &[])
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    let h1 = raw_request_raw(
        &format!("127.0.0.1:{}", front.http_port),
        "direct.test",
        "GET",
        "/api/profile?id=42",
        b"",
        &[],
    )
    .await;

    assert_eq!(
        h3_response.status, h1.status,
        "the status code is the same on both paths"
    );
    assert_eq!(
        h3_response.body, h1.body,
        "the body is the same on both paths"
    );
    for name in [
        "Kyno-Client-Ip",
        "Kyno-Client-Ip-Source",
        "Kyno-Forwarded-For",
        "Kyno-Forwarded-Proto",
        "Kyno-Host",
    ] {
        assert_eq!(
            h3_response.header(name),
            h1.header(name),
            "the gateway header {name} is the same on both paths"
        );
    }
}

/// A site behind a front CDN never sees HTTP/3: the CDN terminates
/// the client's connection itself. The gateway refuses the QUIC
/// handshake for it, and the same host keeps working over TCP
/// (issue #377, R3).
#[tokio::test]
async fn real_e2e_http3_front_cdn_site_is_refused() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_site(&conn, "cdn-site", &format!("http://{backend_addr}"));
        seed_domain(&conn, "cdn.test", "cdn-site");
        seed_cert(&conn, "cdn.test");
        // The site sits behind Cloudflare.
        seed_site_provider(&conn, "cdn-site", "cloudflare");
    })
    .await;

    let der = write_self_signed(&front.cert_dir(), "cdn.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");

    // The endpoint itself is up: the refusal is the provider gate,
    // not a missing listener.
    wait_for_h3(addr, "cdn.test", der.clone())
        .await
        .expect_err("the handshake of a front-CDN site must be refused");

    // The same host over TCP still works.
    let h1 = raw_request_raw(
        &format!("127.0.0.1:{}", front.http_port),
        "cdn.test",
        "GET",
        "/api/profile",
        b"",
        &[],
    )
    .await;
    assert_eq!(h1.status, 200, "the same host over TCP is served normally");
}

/// A WebSocket upgrade over HTTP/3 is refused with a `400` and a body
/// that says why: RFC 9220 is out of scope, and the same site still
/// upgrades over HTTP/1.1 (issue #377, R9).
#[tokio::test]
async fn real_e2e_http3_websocket_upgrade_is_refused() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
        seed_domain(&conn, "direct.test", "direct-site");
        seed_cert(&conn, "direct.test");
    })
    .await;

    let der = write_self_signed(&front.cert_dir(), "direct.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");
    wait_for_h3(addr, "direct.test", der.clone())
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    let response = h3_request(
        addr,
        "direct.test",
        "GET",
        "/ws",
        der,
        &[
            ("upgrade", "websocket"),
            ("connection", "upgrade"),
            ("sec-websocket-version", "13"),
            ("sec-websocket-key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ],
    )
    .await
    .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    assert_eq!(
        response.status, 400,
        "a websocket upgrade over HTTP/3 is refused"
    );
    let body = String::from_utf8_lossy(&response.body);
    assert!(
        body.contains("WebSocket over HTTP/3"),
        "the body says why, got {body:?}"
    );
}

/// An HTTP/3 request travels the tunnel as HTTP/1.1 bytes: the
/// tunnel is a byte splice and the upstream stays HTTP/1.1 (issue
/// #377, R7).
#[tokio::test]
async fn real_e2e_http3_request_through_tunnel() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_tun(&conn, "office");
        seed_site(
            &conn,
            "office-site",
            &format!("office:http://{backend_addr}"),
        );
        seed_domain(&conn, "office.test", "office-site");
        seed_cert(&conn, "office.test");
    })
    .await;

    let tun = TunProcess::start_with_transport(&front, "office", "test-token", "quic").await;

    let der = write_self_signed(&front.cert_dir(), "office.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");
    wait_for_h3(addr, "office.test", der.clone())
        .await
        .unwrap_or_else(|e| {
            panic!(
                "{e}\ngateway log:\n{}\ntun log:\n{}",
                front.log_string(),
                tun.log_string()
            )
        });
    // The readiness probe is a request too: clear it before the
    // backend's request count is asserted.
    backend.reset().await;

    let response = h3_request(addr, "office.test", "GET", "/api/profile?id=42", der, &[])
        .await
        .unwrap_or_else(|e| {
            panic!(
                "{e}\ngateway log:\n{}\ntun log:\n{}",
                front.log_string(),
                tun.log_string()
            )
        });

    assert_eq!(
        response.status,
        200,
        "the h3 request must reach the backend through the tunnel (body={:?})",
        String::from_utf8_lossy(&response.body)
    );

    // The bytes in the tunnel are HTTP/1.1: the tunnel is a byte
    // splice and the upstream never speaks HTTP/3. An HTTP/1.1
    // request carries a `Host` header; an HTTP/2 one carries the
    // authority in the `:authority` pseudo-header instead.
    let seen = backend.seen().await;
    assert_eq!(seen.len(), 1, "the backend saw exactly one request");
    assert_eq!(seen[0].method, "GET", "the method survives");
    assert_eq!(seen[0].path, "/api/profile", "the path survives");
    assert_eq!(seen[0].query, "id=42", "the query survives");
    assert!(
        seen[0].header("host").is_some(),
        "the tunnel carries HTTP/1.1 bytes — the request has a Host header"
    );
}

/// Insert a tun row.
fn seed_tun(conn: &Connection, name: &str) {
    let now = Utc::now().to_rfc3339();
    // The bearer is stored as a hash: the tunnel hashes the inbound
    // token and matches against the hash.
    let hash = kyno_core::db::sha256_hex("test-token");
    conn.execute(
        "INSERT INTO tun (name, token, token_hash, enabled, online, registered_at, last_seen_at, expires_at)
         VALUES (?1, 'test-token', ?2, 1, 0, ?3, ?3, NULL)",
        rusqlite::params![name, hash, now],
    )
    .expect("insert tun");
}

/// The `Alt-Svc` header is advertised when the operator says which
/// UDP port the client reaches — and only then (issue #377, R6).
///
/// The gateway cannot know the port the client sees, so the header
/// is not advertised by default: a client that tries a dead port
/// pays for it on every connection.
#[tokio::test]
async fn real_e2e_http3_alt_svc_is_advertised_when_the_port_is_set() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start_with_config(
        move |db_path| {
            init_kynofront_db(db_path);
            let conn = Connection::open(db_path).expect("open db");
            seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
            seed_domain(&conn, "direct.test", "direct-site");
            seed_cert(&conn, "direct.test");
        },
        "tls:\n  alt_svc_port: 443\n",
    )
    .await;

    let response = raw_request_raw(
        &format!("127.0.0.1:{}", front.http_port),
        "direct.test",
        "GET",
        "/api/profile",
        b"",
        &[],
    )
    .await;

    assert_eq!(response.status, 200, "the request is served");
    assert_eq!(
        response.header("Alt-Svc"),
        Some("h3=\":443\"; ma=300"),
        "the response advertises the HTTP/3 endpoint"
    );
}

/// Without `tls.alt_svc_port` the gateway advertises **no** `Alt-Svc`
/// header at all: the client keeps using HTTP/1.1 and HTTP/2, and
/// nothing is tried and failed on every connection.
#[tokio::test]
async fn real_e2e_http3_alt_svc_is_absent_by_default() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
        seed_domain(&conn, "direct.test", "direct-site");
        seed_cert(&conn, "direct.test");
    })
    .await;

    let response = raw_request_raw(
        &format!("127.0.0.1:{}", front.http_port),
        "direct.test",
        "GET",
        "/api/profile",
        b"",
        &[],
    )
    .await;

    assert_eq!(response.status, 200, "the request is served");
    assert_eq!(
        response.header("Alt-Svc"),
        None,
        "no Alt-Svc header without an operator's port"
    );
}

/// `tls.enable_h3: false` keeps UDP off the public edge: the
/// endpoint is not bound, the gateway says so, and a QUIC handshake
/// finds nobody (issue #377, R4).
#[tokio::test]
async fn real_e2e_http3_is_off_when_the_operator_turns_it_off() {
    let backend = InspectingBackend::start().await;
    let backend_addr = backend.addr().to_string();

    let front = FrontProcess::start_with_config(
        move |db_path| {
            init_kynofront_db(db_path);
            let conn = Connection::open(db_path).expect("open db");
            seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
            seed_domain(&conn, "direct.test", "direct-site");
            seed_cert(&conn, "direct.test");
        },
        "tls:\n  enable_h3: false\n",
    )
    .await;

    let log = front.log_string();
    assert!(
        log.contains("h3: HTTP/3 is off"),
        "the gateway says that the endpoint is off:\n{log}"
    );

    // The handshake finds nobody: the UDP socket was never bound.
    let der = write_self_signed(&front.cert_dir(), "direct.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");
    let result = h3_request(addr, "direct.test", "GET", "/", der, &[]).await;
    assert!(
        result.is_err(),
        "no QUIC handshake may succeed when HTTP/3 is off"
    );
}

/// One HTTP/3 request that carries a body **without** a
/// `Content-Length`.
///
/// RFC 9114 §4.1 makes the header optional: the body is delimited
/// by the DATA frames. A client that streams an upload does exactly
/// that — and the gateway must forward the bytes, not drop them
/// (issue #377).
async fn h3_post_streamed(
    addr: SocketAddr,
    host: &str,
    path: &str,
    body: &'static [u8],
    cert: CertificateDer<'static>,
) -> Result<H3Response, String> {
    h3_post_streamed_with_headers(addr, host, path, &[], body, cert).await
}

/// A streamed HTTP/3 `POST` with extra request headers.
///
/// The header builder **appends**: calling `.header("content-length", ...)`
/// twice sends two `Content-Length` fields, which is what the framing
/// measurements need to reproduce (issue #472).
async fn h3_post_streamed_with_headers(
    addr: SocketAddr,
    host: &str,
    path: &str,
    extra_headers: &[(&str, &str)],
    body: &'static [u8],
    cert: CertificateDer<'static>,
) -> Result<H3Response, String> {
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(cert)
        .map_err(|e| format!("trust the gateway's certificate: {e}"))?;
    let mut config = rustls::ClientConfig::builder()
        .with_root_certificates(roots)
        .with_no_client_auth();
    config.alpn_protocols = vec![b"h3".to_vec()];
    let quic_config = quinn::crypto::rustls::QuicClientConfig::try_from(config)
        .map_err(|e| format!("the quic client configuration: {e}"))?;
    let mut endpoint = quinn::Endpoint::client("127.0.0.1:0".parse().expect("the client address"))
        .map_err(|e| format!("the client endpoint: {e}"))?;
    endpoint.set_default_client_config(quinn::ClientConfig::new(Arc::new(quic_config)));

    let connecting = endpoint
        .connect(addr, host)
        .map_err(|e| format!("connect to the gateway: {e}"))?;
    let connection = connecting
        .await
        .map_err(|e| format!("the quic handshake failed: {e}"))?;
    let (_conn, mut sender) = h3::client::builder()
        .build::<h3_quinn::Connection, h3_quinn::OpenStreams, bytes::Bytes>(
            h3_quinn::Connection::new(connection),
        )
        .await
        .map_err(|e| format!("the h3 connection: {e}"))?;

    // The body is delimited by the DATA frames. Extra headers (including
    // a `Content-Length` or duplicate `Content-Length` fields) are
    // appended in the order the caller gives them.
    let mut builder = http::Request::builder()
        .method("POST")
        .uri(format!("https://{host}{path}"));
    for (name, value) in extra_headers {
        builder = builder.header(*name, *value);
    }
    let request = builder.body(()).map_err(|e| format!("the request: {e}"))?;
    let mut stream = sender
        .send_request(request)
        .await
        .map_err(|e| format!("send the request: {e}"))?;
    stream
        .send_data(bytes::Bytes::from_static(body))
        .await
        .map_err(|e| format!("send the body: {e}"))?;
    stream
        .finish()
        .await
        .map_err(|e| format!("finish the request: {e}"))?;

    let response = stream
        .recv_response()
        .await
        .map_err(|e| format!("read the response: {e}"))?;
    let status = response.status().as_u16();
    let headers = response.headers().clone();
    let mut answer = Vec::new();
    while let Some(mut chunk) = stream
        .recv_data()
        .await
        .map_err(|e| format!("read the body: {e}"))?
    {
        answer.extend_from_slice(chunk.chunk());
    }
    Ok(H3Response {
        status,
        headers,
        body: answer,
    })
}

/// A backend that records the **raw** bytes that follow the request
/// head.
///
/// It does not parse the body: the point of the test is that the
/// bytes are there at all, not how they are framed.
async fn start_raw_backend() -> (String, Arc<tokio::sync::Mutex<Vec<u8>>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind backend");
    let addr = listener.local_addr().expect("backend addr").to_string();
    let seen = Arc::new(tokio::sync::Mutex::new(Vec::new()));
    let seen_for_task = seen.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let seen = seen_for_task.clone();
            tokio::spawn(async move {
                use tokio::io::{AsyncReadExt, AsyncWriteExt};
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                let head_end = loop {
                    match stream.read(&mut tmp).await {
                        Ok(0) => return,
                        Ok(n) => {
                            buf.extend_from_slice(&tmp[..n]);
                            if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                                break pos;
                            }
                        }
                        Err(_) => return,
                    }
                };
                // Everything after the head is the body, however it is
                // framed.
                seen.lock().await.extend_from_slice(&buf[head_end + 4..]);
                // Read whatever else arrives, so a body that comes
                // in a second packet is caught too.  The reads are
                // bounded: the gateway keeps the connection in its
                // keepalive pool, so an unbounded read would wait for
                // ever.
                for _ in 0..8 {
                    match tokio::time::timeout(
                        std::time::Duration::from_millis(500),
                        stream.read(&mut tmp),
                    )
                    .await
                    {
                        Ok(Ok(0)) => break,
                        Ok(Ok(n)) => seen.lock().await.extend_from_slice(&tmp[..n]),
                        Ok(Err(_)) => break,
                        Err(_) => break,
                    }
                }
                let body = b"ok";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
                let _ = stream.write_all(body).await;
            });
        }
    });
    (addr, seen)
}

/// An HTTP/3 request whose body is streamed — no `Content-Length`.
///
/// The body must reach the backend: RFC 9114 §4.1 makes the length
/// header optional, and a request that is treated as bodyless would
/// drop the upload silently (issue #377).
#[tokio::test]
async fn real_e2e_http3_streams_a_request_body_without_a_content_length() {
    let (backend_addr, seen) = start_raw_backend().await;

    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
        seed_domain(&conn, "direct.test", "direct-site");
        seed_cert(&conn, "direct.test");
    })
    .await;

    let der = write_self_signed(&front.cert_dir(), "direct.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");
    wait_for_h3(addr, "direct.test", der.clone())
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    seen.lock().await.clear();

    let response = h3_post_streamed(addr, "direct.test", "/upload", b"streamed-payload", der)
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    assert_eq!(
        response.status,
        200,
        "the request is forwarded (body={:?})",
        String::from_utf8_lossy(&response.body)
    );

    let body = seen.lock().await.clone();
    assert!(
        body.windows(b"streamed-payload".len())
            .any(|w| w == b"streamed-payload"),
        "the streamed body must reach the backend, got {:?}",
        String::from_utf8_lossy(&body)
    );
}

// ---------------------------------------------------------------------------
// Request-framing measurement backend (issue #472).
// ---------------------------------------------------------------------------

/// One request the recording backend read from a backend connection.
///
/// `head` is the exact request head the backend received, including the
/// terminating CRLFCRLF; `body` is the bytes that followed it under the
/// backend's own framing (Content-Length, chunked, or zero for a
/// malformed/conflicting length). `connection` identifies the accepted
/// TCP connection, so a test can tell whether a follow-up request rode
/// the same pooled connection or a fresh one.
#[derive(Debug, Clone)]
struct RecordingBackendRequest {
    connection: usize,
    head: String,
    method: String,
    path: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl RecordingBackendRequest {
    /// Every value of header `name`, in the order it was received.
    fn header_values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
            .collect()
    }
}

/// A backend that records each HTTP/1.1 request head and body and keeps
/// its connection open for the next request.
///
/// The keep-alive response is the point: a backend that closed after
/// the first request could not show whether a second request sent
/// afterwards on the pooled upstream connection is read as its own
/// request or swallowed as body bytes of the first (issue #472).
struct RecordingBackend {
    addr: String,
    requests: Arc<tokio::sync::Mutex<Vec<RecordingBackendRequest>>>,
    handle: tokio::task::JoinHandle<()>,
}

impl RecordingBackend {
    async fn start() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind recording backend");
        let addr = listener.local_addr().expect("backend addr").to_string();
        let requests = Arc::new(tokio::sync::Mutex::new(Vec::new()));
        let requests_for_task = requests.clone();
        let next_connection = Arc::new(AtomicUsize::new(0));
        let handle = tokio::spawn(async move {
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let connection = next_connection.fetch_add(1, Ordering::SeqCst);
                let requests = requests_for_task.clone();
                tokio::spawn(async move {
                    serve_recorded_connection(&mut stream, connection, requests).await;
                });
            }
        });
        Self {
            addr,
            requests,
            handle,
        }
    }

    fn addr(&self) -> &str {
        &self.addr
    }

    async fn reset(&self) {
        self.requests.lock().await.clear();
    }

    async fn seen(&self) -> Vec<RecordingBackendRequest> {
        self.requests.lock().await.clone()
    }
}

/// Find the end of an HTTP/1.1 request head (the CRLFCRLF).
fn find_double_crlf(buf: &[u8]) -> Option<usize> {
    buf.windows(4).position(|w| w == b"\r\n\r\n")
}

/// Parse a request head into method, path and header pairs.
fn parse_recorded_head(head: &str) -> (String, String, Vec<(String, String)>) {
    let mut lines = head.split("\r\n");
    let request_line = lines.next().unwrap_or("");
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let target = parts.next().unwrap_or("");
    let path = target.split('?').next().unwrap_or(target).to_string();
    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((key, value)) = line.split_once(':') {
            headers.push((key.trim().to_string(), value.trim().to_string()));
        }
    }
    (method, path, headers)
}

/// Read the next request head from `stream`, keeping any bytes already
/// buffered in `buf`.
async fn read_recorded_head(
    stream: &mut tokio::net::TcpStream,
    buf: &mut Vec<u8>,
) -> Option<String> {
    use tokio::io::AsyncReadExt;

    let mut tmp = [0u8; 4096];
    loop {
        if let Some(pos) = find_double_crlf(buf) {
            let raw: Vec<u8> = buf.drain(..pos + 4).collect();
            return Some(String::from_utf8_lossy(&raw).into_owned());
        }
        match stream.read(&mut tmp).await {
            Ok(0) => return None,
            Ok(n) => {
                if buf.len() + n > 64 * 1024 {
                    return None;
                }
                buf.extend_from_slice(&tmp[..n]);
            }
            Err(_) => return None,
        }
    }
}

/// Read one CRLF-terminated line from `stream`, buffering any extra bytes.
async fn read_recorded_line(
    stream: &mut tokio::net::TcpStream,
    buf: &mut Vec<u8>,
) -> Option<String> {
    use tokio::io::AsyncReadExt;

    let mut tmp = [0u8; 1024];
    loop {
        if let Some(pos) = buf.windows(2).position(|w| w == b"\r\n") {
            let line: Vec<u8> = buf.drain(..pos + 2).collect();
            return Some(String::from_utf8_lossy(&line[..pos]).into_owned());
        }
        match tokio::time::timeout(Duration::from_secs(1), stream.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => return None,
            Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
        }
    }
}

/// The body length a backend would read from its headers.
///
/// A conflicting or invalid Content-Length is treated as zero bytes so
/// the recording backend can still record the head and answer; the
/// test itself asserts on the head that arrived.
fn recorded_content_length(headers: &[(String, String)]) -> usize {
    let mut values: Vec<&str> = Vec::new();
    for (key, value) in headers {
        if key.eq_ignore_ascii_case("content-length") {
            values.push(value);
        }
    }
    if values.is_empty() {
        return 0;
    }
    let mut length: Option<usize> = None;
    for value in values {
        let Ok(parsed) = value.parse::<usize>() else {
            return 0;
        };
        match length {
            None => length = Some(parsed),
            Some(previous) if previous != parsed => return 0,
            Some(_) => {}
        }
    }
    length.unwrap_or(0)
}

/// Read a chunked request body (the framing an HTTP/1.1 upgrade path
/// would send after the hop-by-hop stripping in pingora).
async fn read_recorded_chunked_body(
    stream: &mut tokio::net::TcpStream,
    buf: &mut Vec<u8>,
) -> Vec<u8> {
    use tokio::io::AsyncReadExt;

    let mut body = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        let Some(line) = read_recorded_line(stream, buf).await else {
            break;
        };
        let size_text = line.split(';').next().unwrap_or("").trim();
        let Ok(size) = usize::from_str_radix(size_text, 16) else {
            break;
        };
        if size == 0 {
            loop {
                let Some(trailer) = read_recorded_line(stream, buf).await else {
                    break;
                };
                if trailer.is_empty() {
                    break;
                }
            }
            break;
        }
        while buf.len() < size + 2 {
            match tokio::time::timeout(Duration::from_secs(1), stream.read(&mut tmp)).await {
                Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
                Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
            }
        }
        let available = size.min(buf.len());
        let chunk: Vec<u8> = buf.drain(..available).collect();
        body.extend_from_slice(&chunk);
        if buf.len() >= 2 && &buf[..2] == b"\r\n" {
            buf.drain(..2);
        }
        if available < size {
            break;
        }
    }
    body
}

/// Read the body of one recorded request according to its headers.
async fn read_recorded_body(
    stream: &mut tokio::net::TcpStream,
    buf: &mut Vec<u8>,
    headers: &[(String, String)],
) -> Vec<u8> {
    use tokio::io::AsyncReadExt;

    let chunked = headers
        .iter()
        .filter(|(key, _)| key.eq_ignore_ascii_case("transfer-encoding"))
        .last()
        .is_some_and(|(_, value)| {
            value
                .split(',')
                .next_back()
                .map(|token| token.trim().eq_ignore_ascii_case("chunked"))
                .unwrap_or(false)
        });
    if chunked {
        return read_recorded_chunked_body(stream, buf).await;
    }
    let expected = recorded_content_length(headers);
    let mut tmp = [0u8; 4096];
    while buf.len() < expected {
        match tokio::time::timeout(Duration::from_secs(2), stream.read(&mut tmp)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => break,
            Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
        }
    }
    let take = expected.min(buf.len());
    buf.drain(..take).collect()
}

/// Serve one recorded backend connection, request after request.
async fn serve_recorded_connection(
    stream: &mut tokio::net::TcpStream,
    connection: usize,
    requests: Arc<tokio::sync::Mutex<Vec<RecordingBackendRequest>>>,
) {
    use tokio::io::AsyncWriteExt;

    let mut buf = Vec::new();
    loop {
        let Some(head) = read_recorded_head(stream, &mut buf).await else {
            return;
        };
        let (method, path, headers) = parse_recorded_head(&head);
        let body = read_recorded_body(stream, &mut buf, &headers).await;
        requests.lock().await.push(RecordingBackendRequest {
            connection,
            head,
            method,
            path,
            headers,
            body,
        });
        let response =
            b"HTTP/1.1 200 OK\r\nContent-Type: text/plain\r\nContent-Length: 2\r\n\r\nok";
        if stream.write_all(response).await.is_err() || stream.flush().await.is_err() {
            return;
        }
    }
}

/// Start a direct-site gateway in front of `backend_addr` and wait for
/// its HTTP/3 endpoint.
async fn start_h3_site_with_backend(
    backend_addr: String,
) -> (FrontProcess, SocketAddr, CertificateDer<'static>) {
    let front = FrontProcess::start(move |db_path| {
        init_kynofront_db(db_path);
        let conn = Connection::open(db_path).expect("open db");
        seed_site(&conn, "direct-site", &format!("http://{backend_addr}"));
        seed_domain(&conn, "direct.test", "direct-site");
        seed_cert(&conn, "direct.test");
    })
    .await;
    let der = write_self_signed(&front.cert_dir(), "direct.test");
    let addr: SocketAddr = format!("127.0.0.1:{}", front.tls_port)
        .parse()
        .expect("the address");
    wait_for_h3(addr, "direct.test", der.clone())
        .await
        .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    (front, addr, der)
}

/// Describe the backend's recorded requests for assertion messages.
fn describe_recorded(seen: &[RecordingBackendRequest]) -> String {
    if seen.is_empty() {
        return "<no request>".to_string();
    }
    seen.iter()
        .map(|request| {
            format!(
                "conn={} {} {} head={:?} body_bytes={} body={:?}",
                request.connection,
                request.method,
                request.path,
                request.head,
                request.body.len(),
                String::from_utf8_lossy(&request.body)
            )
        })
        .collect::<Vec<_>>()
        .join(" | ")
}

/// Send a framing probe and then an ordinary request, returning both
/// responses and the requests the recording backend observed.
async fn send_probe_and_followup(
    backend: &RecordingBackend,
    addr: SocketAddr,
    host: &str,
    probe_path: &str,
    extra_headers: &[(&str, &str)],
    body: &'static [u8],
    cert: CertificateDer<'static>,
) -> (
    Result<H3Response, String>,
    Result<H3Response, String>,
    Vec<RecordingBackendRequest>,
) {
    let probe = tokio::time::timeout(
        Duration::from_secs(8),
        h3_post_streamed_with_headers(addr, host, probe_path, extra_headers, body, cert.clone()),
    )
    .await
    .unwrap_or_else(|_| Err("the probe request timed out".to_string()));
    let followup = tokio::time::timeout(
        Duration::from_secs(8),
        h3_request(addr, host, "GET", "/framing/second", cert, &[]),
    )
    .await
    .unwrap_or_else(|_| Err("the follow-up request timed out".to_string()));
    let seen = backend.seen().await;
    (probe, followup, seen)
}

// ---------------------------------------------------------------------------
// The five framing cases (issue #472).
// ---------------------------------------------------------------------------

/// Assert the refusal has the shape of the WebSocket refusal: `400`, a
/// `text/plain; charset=utf-8` body, and a reason that names the
/// framing fault.
fn assert_framing_refusal(response: &H3Response, reason: &str) {
    assert_eq!(
        response.status,
        400,
        "malformed framing must be refused at the HTTP/3 edge (body={:?})",
        String::from_utf8_lossy(&response.body)
    );
    assert_eq!(
        response.header("content-type"),
        Some("text/plain; charset=utf-8"),
        "the refusal names its content type"
    );
    let body = String::from_utf8_lossy(&response.body);
    assert!(
        body.contains(reason),
        "the refusal body names the reason; expected {reason:?}, got {body:?}"
    );
}

/// A refused probe never reaches the backend; the follow-up request is
/// read as its own request, not as body bytes of the first.
fn assert_refused_probe_absent(seen: &[RecordingBackendRequest], probe_path: &str) {
    assert!(
        !seen.iter().any(|request| request.path == probe_path),
        "the refused request must not reach the backend: {}",
        describe_recorded(seen)
    );
    assert_eq!(
        seen.len(),
        1,
        "the backend must record only the follow-up request: {}",
        describe_recorded(seen)
    );
    let followup = &seen[0];
    assert_eq!(
        followup.method,
        "GET",
        "the follow-up is read as its own request: {}",
        describe_recorded(seen)
    );
    assert_eq!(
        followup.path,
        "/framing/second",
        "the follow-up is read as its own request: {}",
        describe_recorded(seen)
    );
    assert_eq!(
        followup.body.len(),
        0,
        "the follow-up has no body: {}",
        describe_recorded(seen)
    );
    let exact_head = followup.head.to_ascii_lowercase();
    assert!(
        exact_head.starts_with("get /framing/second http/1.1\r\n"),
        "the follow-up head arrives as its own request: {:?}",
        followup.head
    );
}

/// Case a: two differing `Content-Length` headers.
///
/// Baseline measurement: the backend received both fields as sent
/// (`Content-Length: 4` and `Content-Length: 8`) and zero body bytes.
/// A backend reading the second value would disagree with the gateway
/// about the request boundary, so the edge refuses the request.
#[tokio::test]
async fn real_e2e_http3_conflicting_content_length_headers_are_refused() {
    let backend = RecordingBackend::start().await;
    let (front, addr, der) = start_h3_site_with_backend(backend.addr().to_string()).await;
    backend.reset().await;

    let (probe, followup, seen) = send_probe_and_followup(
        &backend,
        addr,
        "direct.test",
        "/framing/a",
        &[("content-length", "4"), ("content-length", "8")],
        b"test",
        der,
    )
    .await;
    let probe = probe.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_framing_refusal(&probe, "Conflicting Content-Length");
    let followup = followup.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_eq!(followup.status, 200, "the follow-up request is served");
    assert_refused_probe_absent(&seen, "/framing/a");
}

/// Case b: a `Content-Length` larger than the DATA sent, then FIN.
///
/// Baseline measurement: the backend received the head and only the
/// five bytes the client sent (`short`) of the declared sixteen. The
/// gateway's upstream body writer rejects the premature end and
/// discards the connection; the follow-up request opens a new backend
/// connection and is read as its own request, never as body bytes of
/// the first. Contained; no refusal is added.
#[tokio::test]
async fn real_e2e_http3_content_length_larger_than_body_is_contained() {
    let backend = RecordingBackend::start().await;
    let (front, addr, der) = start_h3_site_with_backend(backend.addr().to_string()).await;
    backend.reset().await;

    let (probe, followup, seen) = send_probe_and_followup(
        &backend,
        addr,
        "direct.test",
        "/framing/b",
        &[("content-length", "16")],
        b"short",
        der,
    )
    .await;
    let probe = probe.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_eq!(probe.status, 200, "the probe completes");
    let followup = followup.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_eq!(followup.status, 200, "the follow-up request is served");

    assert_eq!(
        seen.len(),
        2,
        "the backend saw the probe and the follow-up: {}",
        describe_recorded(&seen)
    );
    let first = seen
        .iter()
        .find(|request| request.path == "/framing/b")
        .unwrap_or_else(|| {
            panic!(
                "the probe must reach the backend: {}",
                describe_recorded(&seen)
            )
        });
    let second = seen
        .iter()
        .find(|request| request.path == "/framing/second")
        .unwrap_or_else(|| {
            panic!(
                "the follow-up must reach the backend: {}",
                describe_recorded(&seen)
            )
        });

    assert_eq!(first.method, "POST");
    assert_eq!(first.header_values("content-length"), vec!["16"]);
    assert!(
        first
            .head
            .to_ascii_lowercase()
            .contains("content-length: 16\r\n"),
        "the exact probe head carries the declared length: {:?}",
        first.head
    );
    assert_eq!(
        first.body.len(),
        5,
        "the backend received only the DATA sent before FIN: {}",
        describe_recorded(&seen)
    );
    assert_eq!(first.body, b"short");
    assert_ne!(
        second.connection,
        first.connection,
        "the upstream connection is discarded so the follow-up cannot be read as body of the first: {}",
        describe_recorded(&seen)
    );
    assert_eq!(second.method, "GET");
    assert_eq!(second.body.len(), 0);
    assert!(
        !first
            .body
            .windows(b"/framing/second".len())
            .any(|window| window == b"/framing/second"),
        "the follow-up request bytes must not be swallowed as the first body: {}",
        describe_recorded(&seen)
    );
}

/// Case c: a `Content-Length` smaller than the DATA sent.
///
/// Baseline measurement: the backend received exactly the four
/// declared bytes (`0123`) of the ten sent; the surplus DATA is not
/// forwarded. The connection stays framed and the follow-up request
/// rides the same backend connection as its own request. Contained; no
/// refusal is added.
#[tokio::test]
async fn real_e2e_http3_content_length_smaller_than_body_is_contained() {
    let backend = RecordingBackend::start().await;
    let (front, addr, der) = start_h3_site_with_backend(backend.addr().to_string()).await;
    backend.reset().await;

    let (probe, followup, seen) = send_probe_and_followup(
        &backend,
        addr,
        "direct.test",
        "/framing/c",
        &[("content-length", "4")],
        b"0123456789",
        der,
    )
    .await;
    let probe = probe.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_eq!(probe.status, 200, "the probe completes");
    let followup = followup.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_eq!(followup.status, 200, "the follow-up request is served");

    assert_eq!(
        seen.len(),
        2,
        "the backend saw the probe and the follow-up: {}",
        describe_recorded(&seen)
    );
    let first = seen
        .iter()
        .find(|request| request.path == "/framing/c")
        .unwrap_or_else(|| {
            panic!(
                "the probe must reach the backend: {}",
                describe_recorded(&seen)
            )
        });
    let second = seen
        .iter()
        .find(|request| request.path == "/framing/second")
        .unwrap_or_else(|| {
            panic!(
                "the follow-up must reach the backend: {}",
                describe_recorded(&seen)
            )
        });

    assert_eq!(first.method, "POST");
    assert_eq!(first.header_values("content-length"), vec!["4"]);
    assert!(
        first
            .head
            .to_ascii_lowercase()
            .contains("content-length: 4\r\n"),
        "the exact probe head carries the declared length: {:?}",
        first.head
    );
    assert_eq!(
        first.body.len(),
        4,
        "the backend received exactly the declared length (4 of 10 sent): {}",
        describe_recorded(&seen)
    );
    assert_eq!(first.body, b"0123", "the surplus DATA is not forwarded");
    assert_eq!(
        second.connection,
        first.connection,
        "the connection stays framed and the follow-up reuses it: {}",
        describe_recorded(&seen)
    );
    assert_eq!(second.method, "GET");
    assert_eq!(second.path, "/framing/second");
    assert_eq!(second.body.len(), 0);
    assert!(
        !first
            .body
            .windows(b"/framing/second".len())
            .any(|window| window == b"/framing/second"),
        "the follow-up request is read as its own request: {}",
        describe_recorded(&seen)
    );
}

/// Case d: a `Transfer-Encoding` header, which RFC 9114 §4.2 forbids
/// on an HTTP/3 request.
///
/// Baseline measurement: the backend received
/// `Transfer-Encoding: chunked` with the 15-byte body. The edge refuses
/// the request before it can reach any upstream.
#[tokio::test]
async fn real_e2e_http3_transfer_encoding_header_is_refused() {
    let backend = RecordingBackend::start().await;
    let (front, addr, der) = start_h3_site_with_backend(backend.addr().to_string()).await;
    backend.reset().await;

    let (probe, followup, seen) = send_probe_and_followup(
        &backend,
        addr,
        "direct.test",
        "/framing/d",
        &[("transfer-encoding", "chunked")],
        b"chunked-payload",
        der,
    )
    .await;
    let probe = probe.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_framing_refusal(&probe, "Transfer-Encoding is not allowed");
    let followup = followup.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
    assert_eq!(followup.status, 200, "the follow-up request is served");
    assert_refused_probe_absent(&seen, "/framing/d");
}

/// Case e: a `Content-Length` that is not a non-negative decimal
/// integer (`abc`, `-1`, `1.5`).
///
/// Baseline measurement: the backend received `Content-Length: abc`
/// verbatim and zero body bytes; the edge refuses each spelling before
/// it can reach any upstream.
#[tokio::test]
async fn real_e2e_http3_invalid_content_length_value_is_refused() {
    let backend = RecordingBackend::start().await;
    let (front, addr, der) = start_h3_site_with_backend(backend.addr().to_string()).await;

    for value in ["abc", "-1", "1.5"] {
        backend.reset().await;
        let (probe, followup, seen) = send_probe_and_followup(
            &backend,
            addr,
            "direct.test",
            "/framing/e",
            &[("content-length", value)],
            b"payload",
            der.clone(),
        )
        .await;
        let probe = probe.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
        assert_framing_refusal(
            &probe,
            "Content-Length must be a non-negative decimal integer",
        );
        let followup =
            followup.unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));
        assert_eq!(
            followup.status, 200,
            "the follow-up request is served after {value:?}"
        );
        assert_refused_probe_absent(&seen, "/framing/e");
    }
}

/// A matching `Content-Length` is forwarded byte for byte: the body
/// arrives at the backend with exactly the declared length and bytes
/// (issue #472, R3).
#[tokio::test]
async fn real_e2e_http3_matching_content_length_is_forwarded_byte_for_byte() {
    let backend = RecordingBackend::start().await;
    let (front, addr, der) = start_h3_site_with_backend(backend.addr().to_string()).await;
    backend.reset().await;

    let response = tokio::time::timeout(
        Duration::from_secs(8),
        h3_post_streamed_with_headers(
            addr,
            "direct.test",
            "/framing/matching",
            &[("content-length", "5")],
            b"hello",
            der,
        ),
    )
    .await
    .expect("the matching-length request completes")
    .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    assert_eq!(
        response.status,
        200,
        "a matching Content-Length is forwarded (body={:?})",
        String::from_utf8_lossy(&response.body)
    );

    let seen = backend.seen().await;
    assert_eq!(
        seen.len(),
        1,
        "the backend saw exactly one request: {}",
        describe_recorded(&seen)
    );
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/framing/matching");
    assert_eq!(request.header_values("content-length"), vec!["5"]);
    assert!(
        request
            .head
            .to_ascii_lowercase()
            .contains("content-length: 5\r\n"),
        "the exact request head carries the declared length: {:?}",
        request.head
    );
    assert_eq!(
        request.body.len(),
        5,
        "the backend received the declared body bytes: {}",
        describe_recorded(&seen)
    );
    assert_eq!(
        request.body, b"hello",
        "the body is forwarded byte for byte"
    );
}

/// Two identical `Content-Length` headers are accepted and still frame
/// a body: the gateway treats the request as having a body from either
/// occurrence, and the backend receives the declared bytes (issue #472,
/// R4).
#[tokio::test]
async fn real_e2e_http3_duplicate_identical_content_length_is_accepted() {
    let backend = RecordingBackend::start().await;
    let (front, addr, der) = start_h3_site_with_backend(backend.addr().to_string()).await;
    backend.reset().await;

    let response = tokio::time::timeout(
        Duration::from_secs(8),
        h3_post_streamed_with_headers(
            addr,
            "direct.test",
            "/framing/duplicate",
            &[("content-length", "5"), ("content-length", "5")],
            b"hello",
            der,
        ),
    )
    .await
    .expect("the duplicate identical Content-Length request completes")
    .unwrap_or_else(|e| panic!("{e}\ngateway log:\n{}", front.log_string()));

    assert_eq!(
        response.status,
        200,
        "two identical Content-Length headers are accepted (body={:?})",
        String::from_utf8_lossy(&response.body)
    );

    let seen = backend.seen().await;
    assert_eq!(
        seen.len(),
        1,
        "the backend saw exactly one request: {}",
        describe_recorded(&seen)
    );
    let request = &seen[0];
    assert_eq!(request.method, "POST");
    assert_eq!(request.path, "/framing/duplicate");
    assert_eq!(
        request.header_values("content-length"),
        vec!["5", "5"],
        "both identical Content-Length fields are forwarded: {}",
        describe_recorded(&seen)
    );
    assert_eq!(
        request.body.len(),
        5,
        "the declared body is forwarded: {}",
        describe_recorded(&seen)
    );
    assert_eq!(request.body, b"hello");
}

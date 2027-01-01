//! Tunnel auth integration tests.
//!
//! The handshake does not compare a digest or an in-memory token index:
//! it looks the row up by name and verifies a proof of possession
//! against the stored token through `db::tun_auth_state` (issue #486).
//! These tests pin that path: a verified proof, mismatched token,
//! mismatched name, disabled row, empty token and empty table.

use rusqlite::Connection;
use tempfile::TempDir;

use kyno_core::db::{self, TunAuthState};
use kyno_core::types::Tun;

const TS: &str = "1700000000";
const NONCE: &str = "00112233445566778899aabbccddeeff";

fn fresh() -> (TempDir, Connection) {
    let dir = tempfile::tempdir().expect("tempdir");
    let conn = db::open(dir.path().join("t.sqlite")).expect("open");
    let mut c = conn;
    db::migrate(&mut c).expect("migrate");
    (dir, c)
}

fn insert(conn: &Connection, name: &str, token: &str, enabled: bool) {
    db::upsert_tun(
        conn,
        &Tun {
            name: name.into(),
            token: Some(token.into()),
            token_hash: None,
            enabled,
            online: false,
            registered_at: None,
            last_seen_at: None,
            expires_at: None,
            last_error: None,
            last_error_kind: None,
            last_error_at: None,
            last_error_transport: None,
        },
    )
    .expect("upsert_tun");
}

fn proof(token: &str) -> String {
    pangolin_tun::proof_for(token, TS, NONCE)
}

/// auth_proves_possession — a proof over the stored token authenticates.
#[test]
fn auth_match() {
    let (_d, c) = fresh();
    insert(&c, "office", "tok-abc", true);
    assert_eq!(
        db::tun_auth_state(&c, "office", TS, NONCE, &proof("tok-abc")).unwrap(),
        TunAuthState::Authenticated
    );
}

/// auth_wrong_token — a proof over another token is a mismatch.
#[test]
fn auth_wrong_token() {
    let (_d, c) = fresh();
    insert(&c, "office", "tok-abc", true);
    assert_eq!(
        db::tun_auth_state(&c, "office", TS, NONCE, &proof("wrong")).unwrap(),
        TunAuthState::TokenMismatch
    );
}

/// auth_wrong_name — an unknown name has no row to verify against.
#[test]
fn auth_wrong_name() {
    let (_d, c) = fresh();
    insert(&c, "office", "tok-abc", true);
    assert_eq!(
        db::tun_auth_state(&c, "nope", TS, NONCE, &proof("tok-abc")).unwrap(),
        TunAuthState::UnknownName
    );
}

/// auth_disabled_row — the proof verifies but the operator disabled
/// the row, so the handshake refuses it as disabled.
#[test]
fn auth_disabled_row() {
    let (_d, c) = fresh();
    insert(&c, "office", "tok-abc", false);
    assert_eq!(
        db::tun_auth_state(&c, "office", TS, NONCE, &proof("tok-abc")).unwrap(),
        TunAuthState::Disabled
    );
}

/// auth_empty_table — no rows at all → UnknownName.
#[test]
fn auth_empty_table() {
    let (_d, c) = fresh();
    assert_eq!(
        db::tun_auth_state(&c, "office", TS, NONCE, &proof("tok-abc")).unwrap(),
        TunAuthState::UnknownName
    );
}

/// auth_empty_stored_token — a proof computed for the empty token
/// (which anyone can compute) never authenticates (issue #486, R5).
#[test]
fn auth_empty_stored_token() {
    let (_d, c) = fresh();
    insert(&c, "office", "", true);
    assert_eq!(
        db::tun_auth_state(&c, "office", TS, NONCE, &proof("")).unwrap(),
        TunAuthState::TokenMismatch
    );
}

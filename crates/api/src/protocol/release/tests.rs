//! The tests of the managed-release contract (issue #441).
//!
//! The contract is a **value**: every test drives it with the state in
//! and reads the state out, and the restart test round-trips the state
//! through JSON to show that a node which restarts in the middle of a
//! release carries on.

use super::*;

use base64::Engine;
use base64::engine::general_purpose::STANDARD as BASE64;

// ── The fixtures ────────────────────────────────────────────────────────

const PAYLOAD_FULL: &str = include_str!("fixtures/payload_full.json");
const PAYLOAD_DELTA: &str = include_str!("fixtures/payload_delta.json");
const BIND: &str = include_str!("fixtures/bind.json");
const BEGIN_FULL: &str = include_str!("fixtures/begin_full.json");
const BEGIN_DELTA: &str = include_str!("fixtures/begin_delta.json");
const CHUNK: &str = include_str!("fixtures/chunk.json");
const AUTHORIZE: &str = include_str!("fixtures/authorize.json");
const CANCEL: &str = include_str!("fixtures/cancel.json");
const STATUS: &str = include_str!("fixtures/status.json");
const SNAPSHOT: &str = include_str!("fixtures/snapshot.json");

/// The moment the tests pretend it is.
const NOW: i64 = 1_796_000_000;

/// The peer that declares the capability.
fn peer() -> Peer {
    peer_from_header(Some("managed_release/1"))
}

/// The peer that declares nothing.
fn silent_peer() -> Peer {
    peer_from_header(None)
}

/// A node that has taken the takeover.
fn bound_state() -> ReleaseState {
    let request: BindRequest = serde_json::from_str(BIND).expect("the bind fixture parses");
    let outcome = bind(&ReleaseState::default(), &request, &peer());
    assert!(outcome.error.is_none(), "the bind is accepted");
    outcome.state
}

/// The code of the failure a frame answered with.
fn code_of(outcome: &Outcome) -> Option<&str> {
    outcome.error.as_ref().map(|error| error.code.as_str())
}

/// The canonical bytes of a payload — the bytes the console sends.
fn canonical_payload_value(payload: &ReleasePayload) -> Vec<u8> {
    let value = serde_json::to_value(payload).expect("the payload is a value");
    canonical_json(&value)
        .expect("the payload is canonical")
        .into_bytes()
}

/// The canonical bytes of a payload fixture.
fn canonical_payload(text: &str) -> Vec<u8> {
    let payload: ReleasePayload = serde_json::from_str(text).expect("the payload fixture parses");
    canonical_payload_value(&payload)
}

/// The chunks a payload is split into.
fn chunks_of(text: &str, release_id: &str, epoch: u64, count: u32) -> Vec<ReleaseChunk> {
    let bytes = canonical_payload(text);
    let size = bytes.len().div_ceil(count as usize).max(1);
    bytes
        .chunks(size)
        .enumerate()
        .map(|(index, chunk)| ReleaseChunk {
            contract: CONTRACT.to_string(),
            epoch,
            release_id: release_id.to_string(),
            index: index as u32,
            chunk_count: count,
            digest: digest_of(chunk),
            payload: BASE64.encode(chunk),
        })
        .collect()
}

/// A begin frame for a payload.
///
/// The manifest is built from the payload, so the digests are the ones
/// the payload's resources really have.
fn begin_for(
    payload: &ReleasePayload,
    release_id: &str,
    target_version: &str,
    base_version: Option<&str>,
    epoch: u64,
) -> BeginRelease {
    let manifest: Vec<ManifestEntry> = payload
        .entries
        .iter()
        .map(|entry| ManifestEntry {
            kind: entry.kind.clone(),
            key: entry.key.clone(),
            op: entry.op,
            digest: match &entry.resource {
                Some(resource) => digest_of_value(resource).expect("the resource is canonical"),
                None => digest_of_absent(),
            },
        })
        .collect();
    let bytes = canonical_payload_value(payload);
    BeginRelease {
        contract: CONTRACT.to_string(),
        epoch,
        release_id: release_id.to_string(),
        target_version: target_version.to_string(),
        base_version: base_version.map(|version| version.to_string()),
        chunk_count: 1,
        payload_bytes: bytes.len() as u64,
        payload_digest: digest_of(&bytes),
        manifest,
        timeouts: Timeouts::default(),
    }
}

/// The inventory of a node that holds the site and the provider.
fn inventory() -> Inventory {
    [
        ResourceKey::new("site", "example"),
        ResourceKey::new("dns_provider", "cloudflare-main"),
    ]
    .into_iter()
    .collect()
}

// ── The round trip ──────────────────────────────────────────────────────

#[test]
fn release_contract_round_trips_full_delta_and_status() {
    let limits = Limits::default();
    let state = bound_state();
    assert_eq!(state.binding.epoch, 1);
    assert_eq!(state.binding.state, BindingState::Bound);

    // ── The full release ────────────────────────────────────────────
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    assert!(outcome.error.is_none(), "the full release starts");
    let state = outcome.state;

    let candidate = state.candidate.as_ref().expect("there is a candidate");
    assert_eq!(candidate.phase, Phase::Staging);
    assert_eq!(candidate.chunk_count, 1);
    assert_eq!(candidate.base_version, None);
    assert_eq!(
        candidate.manifest_digest,
        "sha256:ff16ee3c1dec2715d3113019b842f23e0f8a42fac6e1f6fbff0e54b6b7b455d3"
    );

    // The status answers before a single chunk arrived.
    let answer = status(&state, &peer(), &limits, NOW);
    assert_eq!(answer.contract, CONTRACT);
    assert_eq!(answer.current_version, None);
    let candidate = answer
        .candidate
        .as_ref()
        .expect("the status names the candidate");
    assert_eq!(candidate.phase, Phase::Staging);
    assert_eq!(candidate.missing_chunks, vec![0]);
    assert!(!candidate.authorized);

    // The chunk arrives.
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the chunk is accepted");
    let state = outcome.state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged),
        "the payload checks out"
    );

    // The same chunk again is the same chunk.
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the same chunk is accepted again");
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged)
    );

    // The authorization starts the release — there is no local
    // approval and no second confirmation.
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");
    let outcome = authorize(&state, &authorization, &peer(), NOW);
    assert!(outcome.error.is_none(), "the authorization is accepted");
    let state = outcome.state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Applying),
        "the release applies itself"
    );

    // The same authorization again is a fact query — never a second
    // release.
    let outcome = authorize(&state, &authorization, &peer(), NOW);
    assert!(
        outcome.error.is_none(),
        "the same authorization is accepted"
    );
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Applying)
    );

    // The switch runs and the verification passes.
    let state = begin_verify(&state);
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Verifying)
    );
    let state = complete(&state);
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Applied)
    );
    assert_eq!(state.current_version.as_deref(), Some("2026-12-28.1"));
    assert_eq!(
        state.last_known_good_version.as_deref(),
        Some("2026-12-28.1")
    );

    // ── The delta ───────────────────────────────────────────────────
    let request: BeginRelease =
        serde_json::from_str(BEGIN_DELTA).expect("the delta fixture parses");
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    assert!(outcome.error.is_none(), "the delta starts");
    let state = outcome.state;

    // The chunk of the fixture — the same bytes the console sends.
    let chunk: ReleaseChunk = serde_json::from_str(CHUNK).expect("the chunk fixture parses");
    let outcome = accept_chunk(&state, &chunk, &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the chunk is accepted");
    let state = outcome.state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged),
        "the delta's payload checks out"
    );

    // The delta is authorized and applied.
    let authorization = ReleaseAuthorization {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-delta-2".to_string(),
        target_version: "2026-12-28.2".to_string(),
        manifest_digest: "sha256:afd499a90d815106da324b10bdbd08d7e8e33421731a802771173e94fa06828c"
            .to_string(),
        issued_at: NOW,
        expires_at: NOW + 600,
    };
    let outcome = authorize(&state, &authorization, &peer(), NOW);
    assert!(outcome.error.is_none(), "the delta is authorized");
    let state = outcome.state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Applying)
    );
    // Only a candidate that is being verified may complete.
    let state = begin_verify(&state);
    let state = complete(&state);
    assert_eq!(state.current_version.as_deref(), Some("2026-12-28.2"));
    assert_eq!(
        state.last_known_good_version.as_deref(),
        Some("2026-12-28.2")
    );

    // ── The status ──────────────────────────────────────────────────
    let answer = status(&state, &peer(), &limits, NOW);
    assert_eq!(answer.current_version.as_deref(), Some("2026-12-28.2"));
    assert_eq!(
        answer.last_known_good_version.as_deref(),
        Some("2026-12-28.2")
    );
    assert_eq!(answer.binding.epoch, 1);
    assert_eq!(answer.peer.contract.as_deref(), Some(CONTRACT));
    assert_eq!(answer.limits, Limits::default());
    let candidate = answer
        .candidate
        .as_ref()
        .expect("the status names the candidate");
    assert_eq!(candidate.phase, Phase::Applied);
    assert_eq!(candidate.chunks_received, 1);
    assert!(candidate.missing_chunks.is_empty());
    assert!(candidate.authorized);

    // ── The same release again ──────────────────────────────────────
    // The console resends the begin frame because its answer was
    // lost: the facts, never a second release.
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    assert!(outcome.error.is_none(), "the same release is accepted");
    assert_eq!(
        outcome.state.current_version.as_deref(),
        Some("2026-12-28.2"),
        "the resend did not publish anything"
    );
}

#[test]
fn release_contract_rejects_wrong_epoch_or_base() {
    let limits = Limits::default();
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");

    // An epoch the node does not hold.
    let mut stale = request.clone();
    stale.epoch = 0;
    let outcome = begin(&state, &stale, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::BINDING_EPOCH_MISMATCH));
    assert_eq!(
        outcome.state.binding.epoch, 1,
        "a refused frame changes nothing"
    );

    // An epoch from the future.
    let mut ahead = request.clone();
    ahead.epoch = 2;
    let outcome = begin(&state, &ahead, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::BINDING_EPOCH_MISMATCH));

    // A delta that builds on another version.
    let mut running = state.clone();
    running.current_version = Some("2026-12-28.1".to_string());
    let mut wrong_base = request.clone();
    wrong_base.base_version = Some("2026-12-27.4".to_string());
    let outcome = begin(&running, &wrong_base, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::BASE_MISMATCH));

    // A delta on a node that runs no version.
    let outcome = begin(&state, &wrong_base, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::DELTA_WITHOUT_BASELINE));

    // The frames of a node that is not bound are refused.
    let mut unbound = ReleaseState::default();
    unbound.binding.epoch = 1;
    let outcome = begin(&unbound, &request, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::NOT_BOUND));
}

// ── The failures ────────────────────────────────────────────────────────

#[test]
fn release_contract_rejects_a_chunk_that_conflicts() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    request.chunk_count = 2;
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    let state = outcome.state;

    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 2);
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the first chunk is accepted");
    let state = outcome.state;

    // A different chunk at the same index.
    let other = ReleaseChunk {
        payload: BASE64.encode(b"a different chunk"),
        digest: digest_of(b"a different chunk"),
        ..chunks[0].clone()
    };
    let outcome = accept_chunk(&state, &other, &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::CHUNK_CONFLICT));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staging),
        "the candidate does not move"
    );

    // A chunk whose bytes do not match its digest is not stored.
    let broken = ReleaseChunk {
        digest: digest_of(b"something else"),
        ..chunks[1].clone()
    };
    let outcome = accept_chunk(&state, &broken, &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::CHUNK_DIGEST_MISMATCH));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.chunks.len()),
        Some(1),
        "the broken chunk was not stored"
    );

    // A chunk outside the release.
    let outside = ReleaseChunk {
        index: 7,
        ..chunks[1].clone()
    };
    let outcome = accept_chunk(&state, &outside, &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::CHUNK_INDEX_OUT_OF_RANGE));
}

#[test]
fn release_contract_rejects_a_manifest_that_disagrees_with_the_payload() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    // The manifest promises another body than the payload carries.
    request.manifest[0].digest = digest_of(b"something else");
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    let state = outcome.state;

    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::MANIFEST_DIGEST_MISMATCH));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected),
        "the candidate is rejected"
    );
    assert_eq!(
        outcome.state.current_version, None,
        "the version in force is not touched"
    );
}

#[test]
fn release_contract_rejects_a_chunk_count_that_disagrees() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    request.chunk_count = 4;
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    let state = outcome.state;

    // A chunk that claims another count.
    let mut chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    chunks[0].chunk_count = 2;
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::CHUNK_COUNT_MISMATCH));

    // A payload whose size does not fit the declaration. It is
    // another release — on another node, because the first one is
    // still going on here.
    let fresh = bound_state();
    let mut wrong_size = request.clone();
    wrong_size.release_id = "r-wrong-size".to_string();
    wrong_size.payload_bytes = 12;
    let outcome = begin(&fresh, &wrong_size, &peer(), &limits, NOW);
    let mut state = outcome.state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-wrong-size", 1, 4);
    let mut failure = None;
    for chunk in &chunks {
        let outcome = accept_chunk(&state, chunk, &peer(), &limits, &inventory(), NOW);
        failure = outcome.error.clone();
        state = outcome.state;
    }
    assert_eq!(
        failure.as_ref().map(|error| error.code.as_str()),
        Some(codes::CHUNK_COUNT_MISMATCH)
    );
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected),
        "the candidate is rejected"
    );
}

#[test]
fn release_contract_rejects_an_expired_authorization() {
    let limits = Limits::default();
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    let state = outcome.state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    let state = outcome.state;

    // An authorization that ran out.
    let authorization = ReleaseAuthorization {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-full-1".to_string(),
        target_version: "2026-12-28.1".to_string(),
        manifest_digest: "sha256:ff16ee3c1dec2715d3113019b842f23e0f8a42fac6e1f6fbff0e54b6b7b455d3"
            .to_string(),
        issued_at: NOW - 7200,
        expires_at: NOW - 3600,
    };
    let outcome = authorize(&state, &authorization, &peer(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::AUTHORIZATION_EXPIRED));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged),
        "the candidate waits for another authorization"
    );

    // An authorization that binds another manifest.
    let other = ReleaseAuthorization {
        manifest_digest: digest_of(b"another manifest"),
        ..authorization.clone()
    };
    let outcome = authorize(&state, &other, &peer(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::AUTHORIZATION_MISMATCH));

    // An authorization that binds another version.
    let other = ReleaseAuthorization {
        target_version: "2026-12-28.9".to_string(),
        ..authorization
    };
    let outcome = authorize(&state, &other, &peer(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::AUTHORIZATION_MISMATCH));
}

#[test]
fn release_contract_cancels_only_what_has_not_taken_effect() {
    let limits = Limits::default();
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    let state = outcome.state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    let state = outcome.state;
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");
    let cancellation: CancelRelease =
        serde_json::from_str(CANCEL).expect("the cancel fixture parses");

    // A release that is being switched in cannot be called back.
    let applying = authorize(&state, &authorization, &peer(), NOW).state;
    let outcome = cancel(&applying, "r-full-1", &cancellation, &peer());
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_NOT_CANCELLABLE));

    // A release that is still staging can.
    let outcome = cancel(&state, "r-full-1", &cancellation, &peer());
    assert!(outcome.error.is_none(), "the release is cancelled");
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Cancelled)
    );
    let state = outcome.state;

    // The cancel again is the same cancel.
    let outcome = cancel(&state, "r-full-1", &cancellation, &peer());
    assert!(outcome.error.is_none(), "the cancel is idempotent");

    // A chunk for a cancelled release is refused.
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_CANCELLED));

    // A release the node does not know.
    let outcome = cancel(&state, "r-other", &cancellation, &peer());
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_UNKNOWN));
}

#[test]
fn release_contract_refuses_a_peer_without_the_capability() {
    let limits = Limits::default();
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");

    // The frames of a peer that declares nothing are refused.
    let outcome = begin(&state, &request, &silent_peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::PEER_CAPABILITY_MISSING));
    assert_eq!(outcome.state.candidate, None, "no candidate was started");

    // The bind of such a peer is refused too.
    let bind_request: BindRequest = serde_json::from_str(BIND).expect("the bind fixture parses");
    let outcome = bind(&ReleaseState::default(), &bind_request, &silent_peer());
    assert_eq!(code_of(&outcome), Some(codes::PEER_CAPABILITY_MISSING));

    // A peer that declares another version of the contract has it
    // not.
    let other = peer_from_header(Some("managed_release/2"));
    assert!(!other.supports_managed_release());
    let outcome = begin(&state, &request, &other, &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::PEER_CAPABILITY_MISSING));

    // A release that is already authorized and complete carries on
    // even when the peer stops declaring the capability.
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    let state = outcome.state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    let state = outcome.state;
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");
    let state = authorize(&state, &authorization, &peer(), NOW).state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Applying)
    );
    let answer = status(&state, &silent_peer(), &limits, NOW);
    assert_eq!(
        answer.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Applying),
        "the release carries on"
    );
    let outcome = accept_chunk(
        &state,
        &chunks[0],
        &silent_peer(),
        &limits,
        &inventory(),
        NOW,
    );
    assert_eq!(code_of(&outcome), Some(codes::PEER_CAPABILITY_MISSING));
}

#[test]
fn release_contract_answers_the_status_while_a_release_is_applying() {
    let limits = Limits::default();
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");
    let state = authorize(&state, &authorization, &peer(), NOW).state;

    // The status is answerable while the release is being switched
    // in — it is the only authoritative answer about the node.
    let answer = status(&state, &peer(), &limits, NOW);
    assert_eq!(
        answer.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Applying)
    );
    assert!(answer.size_in_bytes() < MAX_STATUS_BYTES);
}

#[test]
fn release_contract_takes_the_chunks_in_any_order() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    request.chunk_count = 2;
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 2);

    // The chunks are a set: the second one may arrive first.
    let outcome = accept_chunk(&state, &chunks[1], &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the chunk is accepted");
    let state = outcome.state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staging),
        "the release waits for the rest"
    );

    // The status says which one is missing.
    let answer = status(&state, &peer(), &limits, NOW);
    let candidate = answer
        .candidate
        .as_ref()
        .expect("the status names the candidate");
    assert_eq!(candidate.missing_chunks, vec![0]);
    assert_eq!(candidate.chunks_received, 1);

    // And the first one completes it.
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the chunk is accepted");
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged)
    );
    let answer = status(&outcome.state, &peer(), &limits, NOW);
    let candidate = answer
        .candidate
        .as_ref()
        .expect("the status names the candidate");
    assert!(candidate.missing_chunks.is_empty());
}

#[test]
fn release_contract_survives_a_restart() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    request.chunk_count = 2;
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 2);
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;

    // The process restarts: the state goes through JSON and comes
    // back.
    let serialized = serde_json::to_string(&state).expect("the state is serializable");
    let restarted: ReleaseState = serde_json::from_str(&serialized).expect("the state comes back");
    assert_eq!(restarted, state, "the facts are the facts");

    // The status answers the same after the restart.
    let before = status(&state, &peer(), &limits, NOW);
    let after = status(&restarted, &peer(), &limits, NOW);
    assert_eq!(before, after);

    // The chunk that was lost arrives again — it is the same chunk.
    let outcome = accept_chunk(&restarted, &chunks[1], &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the chunk is accepted");
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged)
    );
    // And the chunk that arrived before the restart is still there.
    let outcome = accept_chunk(
        &outcome.state,
        &chunks[0],
        &peer(),
        &limits,
        &inventory(),
        NOW,
    );
    assert!(outcome.error.is_none(), "the same chunk is accepted again");
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.chunks.len()),
        Some(2),
        "the chunks are not stored twice"
    );
}

#[test]
fn release_contract_takes_over_an_existing_node() {
    let limits = Limits::default();
    // A node that has business of its own and was never bound.
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");

    // The first release has to be a full one — there is no baseline
    // to build a delta on.
    let mut delta = request.clone();
    delta.base_version = Some("2026-12-28.1".to_string());
    let outcome = begin(&state, &delta, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::DELTA_WITHOUT_BASELINE));

    // A full release may leave the credentials out: the node keeps
    // its own material.
    let mut payload: ReleasePayload =
        serde_json::from_str(PAYLOAD_FULL).expect("the payload fixture parses");
    for entry in &mut payload.entries {
        entry.secrets.clear();
    }
    let request = begin_for(&payload, "r-full-1", "2026-12-28.1", None, 1);

    // The full release is taken.
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    assert!(outcome.error.is_none(), "the full release starts");
    let state = outcome.state;
    let bytes = canonical_payload_value(&payload);
    let chunk = ReleaseChunk {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-full-1".to_string(),
        index: 0,
        chunk_count: 1,
        digest: digest_of(&bytes),
        payload: BASE64.encode(&bytes),
    };
    let outcome = accept_chunk(&state, &chunk, &peer(), &limits, &inventory(), NOW);
    assert!(
        outcome.error.is_none(),
        "the release without credentials is accepted"
    );
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged),
        "the credentials are not part of the completeness rule"
    );
    assert_eq!(
        SecretDirective::default_for_absent(),
        SecretDirective::Keep,
        "a credential the release does not mention is kept"
    );
}

#[test]
fn release_contract_refuses_an_incomplete_full_release() {
    let limits = Limits::default();
    let state = bound_state();

    // The payload leaves a managed field out.
    let mut payload: ReleasePayload =
        serde_json::from_str(PAYLOAD_FULL).expect("the payload fixture parses");
    let entry = payload
        .entries
        .iter_mut()
        .find(|entry| entry.kind == "site")
        .expect("the payload carries a site");
    let object = entry
        .resource
        .as_mut()
        .and_then(|resource| resource.as_object_mut())
        .expect("the site carries a body");
    object.remove("host_mode");

    let request = begin_for(&payload, "r-full-1", "2026-12-28.1", None, 1);
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let bytes = canonical_payload_value(&payload);
    let chunk = ReleaseChunk {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-full-1".to_string(),
        index: 0,
        chunk_count: 1,
        digest: digest_of(&bytes),
        payload: BASE64.encode(&bytes),
    };
    let outcome = accept_chunk(&state, &chunk, &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::MANIFEST_INCOMPLETE));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected)
    );
}

#[test]
fn release_contract_refuses_a_release_that_points_at_nothing() {
    let limits = Limits::default();
    let state = bound_state();

    // The domain points at a site the release does not carry and
    // the node does not have either.
    let mut payload: ReleasePayload =
        serde_json::from_str(PAYLOAD_FULL).expect("the payload fixture parses");
    let entry = payload
        .entries
        .iter_mut()
        .find(|entry| entry.kind == "domain")
        .expect("the payload carries a domain");
    let object = entry
        .resource
        .as_mut()
        .and_then(|resource| resource.as_object_mut())
        .expect("the domain carries a body");
    object.insert(
        "site_name".to_string(),
        Value::String("nowhere".to_string()),
    );

    let request = begin_for(&payload, "r-full-1", "2026-12-28.1", None, 1);
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let bytes = canonical_payload_value(&payload);
    let chunk = ReleaseChunk {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-full-1".to_string(),
        index: 0,
        chunk_count: 1,
        digest: digest_of(&bytes),
        payload: BASE64.encode(&bytes),
    };
    let outcome = accept_chunk(&state, &chunk, &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::MISSING_REFERENCE));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected)
    );
}

#[test]
fn release_contract_refuses_a_payload_that_does_not_match_the_manifest() {
    let limits = Limits::default();
    let state = bound_state();

    // The payload names one resource twice and leaves another out.
    let payload: ReleasePayload =
        serde_json::from_str(PAYLOAD_FULL).expect("the payload fixture parses");
    let mut doubled = payload.clone();
    doubled.entries.push(doubled.entries[0].clone());

    // The manifest names the resources once; the payload carries one
    // of them twice.
    let request = begin_for(&payload, "r-full-1", "2026-12-28.1", None, 1);
    let bytes = canonical_payload_value(&doubled);
    let mut request = request;
    request.payload_bytes = bytes.len() as u64;
    request.payload_digest = digest_of(&bytes);
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let chunk = ReleaseChunk {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-full-1".to_string(),
        index: 0,
        chunk_count: 1,
        digest: digest_of(&bytes),
        payload: BASE64.encode(&bytes),
    };
    let outcome = accept_chunk(&state, &chunk, &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::CANDIDATE_INVALID));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected)
    );
}

#[test]
fn release_contract_refuses_what_the_node_cannot_hold() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");

    // A release that is too large for the node.
    let mut too_large = request.clone();
    too_large.payload_bytes = limits.max_release_bytes + 1;
    let outcome = begin(&state, &too_large, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_TOO_LARGE));

    // A release with more chunks than the node accepts.
    let mut too_many = request.clone();
    too_many.chunk_count = limits.max_chunk_count + 1;
    let outcome = begin(&state, &too_many, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_TOO_LARGE));

    // A kind of resource the node does not manage.
    let mut unknown = request.clone();
    unknown.manifest[0].kind = "certificate".to_string();
    let outcome = begin(&state, &unknown, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::UNKNOWN_RESOURCE_KIND));

    // A full release that removes a resource.
    let mut removal = request.clone();
    removal.manifest[0].op = Op::Delete;
    let outcome = begin(&state, &removal, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::CANDIDATE_INVALID));

    // A chunk that is larger than the node accepts.
    request.chunk_count = 1;
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let big = ReleaseChunk {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-full-1".to_string(),
        index: 0,
        chunk_count: 1,
        digest: digest_of(&vec![0u8; 1024]),
        payload: BASE64.encode(vec![0u8; 1024]),
    };
    let small = Limits {
        max_chunk_bytes: 512,
        ..Limits::default()
    };
    let outcome = accept_chunk(&state, &big, &peer(), &small, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::CHUNK_TOO_LARGE));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staging),
        "the candidate does not move"
    );
}

// ── The published protocol ──────────────────────────────────────────────

#[test]
fn release_contract_leaves_the_published_protocol_alone() {
    // The canonical prefix does not move: the managed release is
    // additive.
    assert_eq!(
        crate::protocol::canonical::CANONICAL_PREFIX,
        "PANGOLIN-API-V4"
    );
    assert!(
        crate::protocol::canonical::canonical_string(
            &crate::protocol::canonical::CanonicalRequest {
                method: "get",
                path: "/api/v1/sites",
                ts: 1_700_000_000,
                nonce: "0123456789abcdef0123456789abcdef",
                bearer: "s3cr3t",
                body: b"",
            },
        )
        .starts_with("PANGOLIN-API-V4\n")
    );

    // The error envelope is the one the API has always answered with.
    let error = ApiError::unprocessable(codes::CANDIDATE_INVALID, "no", Some("field"));
    let body = crate::protocol::error::error_body(&error);
    let value: Value = serde_json::from_slice(&body).expect("the envelope is JSON");
    assert_eq!(value["error"]["code"], codes::CANDIDATE_INVALID);
    assert_eq!(value["error"]["field"], "field");
    assert!(
        value.get("category").is_none(),
        "the envelope carries no category key"
    );

    // The capabilities the node advertises do not name the managed
    // release yet: the node's endpoints land in issue #442.
    assert!(
        !crate::server::CAPABILITIES.contains(&CAPABILITY),
        "the managed release is not in the capabilities yet"
    );
}

#[test]
fn release_contract_keeps_the_status_under_a_megabyte() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    request.chunk_count = limits.max_chunk_count;
    let state = begin(&state, &request, &peer(), &limits, NOW).state;

    // The worst case: every chunk is missing, so the answer carries
    // the whole index array.
    let answer = status(&state, &peer(), &limits, NOW);
    let candidate = answer
        .candidate
        .as_ref()
        .expect("the status names the candidate");
    assert_eq!(
        candidate.missing_chunks.len(),
        limits.max_chunk_count as usize
    );
    assert!(
        answer.size_in_bytes() < MAX_STATUS_BYTES,
        "the status answer is {} bytes",
        answer.size_in_bytes()
    );
}

// ── The fixtures ────────────────────────────────────────────────────────

#[test]
fn release_contract_fixtures_parse_and_round_trip() {
    // Every fixture parses into its type.
    let bind: BindRequest = serde_json::from_str(BIND).expect("the bind fixture parses");
    assert_eq!(bind.contract, CONTRACT);
    let begin: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    assert_eq!(begin.contract, CONTRACT);
    let chunk: ReleaseChunk = serde_json::from_str(CHUNK).expect("the chunk fixture parses");
    assert_eq!(chunk.contract, CONTRACT);
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");
    assert_eq!(authorization.contract, CONTRACT);
    let cancellation: CancelRelease =
        serde_json::from_str(CANCEL).expect("the cancel fixture parses");
    assert_eq!(cancellation.contract, CONTRACT);
    let status: ReleaseStatus = serde_json::from_str(STATUS).expect("the status fixture parses");
    assert_eq!(status.contract, CONTRACT);
    let snapshot: Snapshot = serde_json::from_str(SNAPSHOT).expect("the snapshot fixture parses");
    assert_eq!(snapshot.contract, CONTRACT);
    let payload: ReleasePayload =
        serde_json::from_str(PAYLOAD_FULL).expect("the payload fixture parses");
    assert_eq!(payload.contract, CONTRACT);
    let delta: ReleasePayload =
        serde_json::from_str(PAYLOAD_DELTA).expect("the delta fixture parses");
    assert_eq!(delta.contract, CONTRACT);

    // And every fixture holds the same values after a round trip.
    for (text, expected) in [
        (BIND, serde_json::to_value(&bind).expect("a value")),
        (BEGIN_FULL, serde_json::to_value(&begin).expect("a value")),
        (CHUNK, serde_json::to_value(&chunk).expect("a value")),
        (
            AUTHORIZE,
            serde_json::to_value(&authorization).expect("a value"),
        ),
        (
            CANCEL,
            serde_json::to_value(&cancellation).expect("a value"),
        ),
        (STATUS, serde_json::to_value(&status).expect("a value")),
        (SNAPSHOT, serde_json::to_value(&snapshot).expect("a value")),
        (
            PAYLOAD_FULL,
            serde_json::to_value(&payload).expect("a value"),
        ),
        (
            PAYLOAD_DELTA,
            serde_json::to_value(&delta).expect("a value"),
        ),
    ] {
        let parsed: Value = serde_json::from_str(text).expect("the fixture is JSON");
        assert_eq!(parsed, expected, "the fixture holds the same values");
        let text = serde_json::to_string(&parsed).expect("the value is a value");
        let again: Value = serde_json::from_str(&text).expect("the value comes back");
        assert_eq!(again, parsed, "the fixture round trips");
    }

    // The fixtures carry no credential: the secrets of the fixtures
    // are directives, not values.
    for entry in payload.entries.iter().chain(delta.entries.iter()) {
        for directive in entry.secrets.values() {
            assert!(
                matches!(directive, SecretDirective::Keep | SecretDirective::Clear),
                "the fixture carries no credential value"
            );
        }
    }
}

// ── The findings of the review ──────────────────────────────────────────

#[test]
fn release_contract_refuses_a_resend_that_replans_the_release() {
    let limits = Limits::default();
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let state = begin(&state, &request, &peer(), &limits, NOW).state;

    // The same release id with another plan: the node keeps the plan
    // it has, so the console has to hear about the conflict instead
    // of a resend.
    let mut replanned = request.clone();
    replanned.chunk_count = 4;
    let outcome = begin(&state, &replanned, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_ID_CONFLICT));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.chunk_count),
        Some(1),
        "the candidate keeps its plan"
    );

    // The same frame again is the facts.
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    assert!(outcome.error.is_none(), "the same release is accepted");
}

#[test]
fn release_contract_expires_a_candidate_whose_staging_window_ran_out() {
    let limits = Limits::default();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let late = NOW + request.timeouts.chunk_idle_secs as i64 + 1;

    // A chunk that arrives after the window does not revive the
    // release.
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), late);
    assert_eq!(code_of(&outcome), Some(codes::STEP_TIMEOUT));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Expired)
    );

    // A candidate that is staged and not authorized waits for the
    // window to run out.
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged)
    );

    // An authorization that arrives after the window does not apply.
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");
    let outcome = authorize(&state, &authorization, &peer(), late);
    assert_eq!(code_of(&outcome), Some(codes::STEP_TIMEOUT));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Expired)
    );

    // And the expired candidate does not refuse the next release.
    let mut next = request.clone();
    next.release_id = "r-full-2".to_string();
    let outcome = begin(&outcome.state, &next, &peer(), &limits, late);
    assert!(outcome.error.is_none(), "the next release starts");

    // A candidate that no frame has touched since its window ran out
    // is expired as well: the status is the authority, and it does
    // not refuse the next release either.
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let answer = status(&state, &peer(), &limits, late);
    assert_eq!(
        answer.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Expired),
        "the status says the candidate is expired"
    );
    let mut next = request.clone();
    next.release_id = "r-full-3".to_string();
    let outcome = begin(&state, &next, &peer(), &limits, late);
    assert!(outcome.error.is_none(), "the next release starts");
}

#[test]
fn release_contract_refuses_a_delta_that_points_at_a_deleted_resource() {
    let limits = Limits::default();
    let mut state = bound_state();
    state.current_version = Some("2026-12-28.1".to_string());

    // A delta that removes a site and sets the rate limit of that
    // very site: the reference points at nothing after the switch.
    let payload = ReleasePayload {
        contract: CONTRACT.to_string(),
        entries: vec![
            PayloadEntry {
                kind: "site".to_string(),
                key: "example".to_string(),
                op: Op::Delete,
                resource: None,
                secrets: BTreeMap::new(),
            },
            PayloadEntry {
                kind: "site_rate_limit".to_string(),
                key: "example".to_string(),
                op: Op::Set,
                resource: Some(serde_json::json!({ "enabled": true })),
                secrets: BTreeMap::new(),
            },
        ],
    };
    let request = begin_for(
        &payload,
        "r-delta-1",
        "2026-12-28.2",
        Some("2026-12-28.1"),
        1,
    );
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let bytes = canonical_payload_value(&payload);
    let chunk = ReleaseChunk {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-delta-1".to_string(),
        index: 0,
        chunk_count: 1,
        digest: digest_of(&bytes),
        payload: BASE64.encode(&bytes),
    };
    let outcome = accept_chunk(&state, &chunk, &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::MISSING_REFERENCE));
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected),
        "the candidate is rejected"
    );
    assert_eq!(
        outcome.state.current_version.as_deref(),
        Some("2026-12-28.1"),
        "the version in force is not touched"
    );
}

#[test]
fn release_contract_does_not_complete_a_release_that_never_applied() {
    let limits = Limits::default();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");

    // A candidate that is still staging never publishes a version.
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let state = complete(&state);
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staging),
        "the candidate does not move"
    );
    assert_eq!(state.current_version, None, "no version is published");

    // A candidate that was refused does not either.
    let mut broken = request.clone();
    broken.manifest[0].digest = digest_of(b"something else");
    let state = begin(&bound_state(), &broken, &peer(), &limits, NOW).state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected)
    );
    let state = complete(&state);
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected),
        "the candidate does not move"
    );
    assert_eq!(state.current_version, None, "no version is published");
}

#[test]
fn release_contract_voids_the_candidate_when_the_node_is_taken_over() {
    let limits = Limits::default();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");
    let state = authorize(&state, &authorization, &peer(), NOW).state;

    // A takeover voids the candidate of the takeover before it: its
    // authorization belongs to the old epoch.
    let takeover = BindRequest {
        contract: CONTRACT.to_string(),
        epoch: 1,
    };
    let outcome = bind(&state, &takeover, &peer());
    assert!(outcome.error.is_none(), "the takeover is accepted");
    assert_eq!(outcome.state.candidate, None, "the candidate is void");
    assert_eq!(outcome.state.binding.epoch, 2, "the epoch moved on");
    assert_eq!(
        outcome.state.binding.state,
        BindingState::Bound,
        "the node is bound"
    );
}

#[test]
fn release_contract_does_not_apply_without_a_valid_authorization() {
    let limits = Limits::default();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged)
    );

    // A candidate without an authorization does not go in.
    let state = begin_apply(&state, NOW);
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged),
        "the candidate waits for an authorization"
    );
    assert_eq!(state.current_version, None, "no version is published");

    // An authorization that ran out does not go in either.
    let mut state = state;
    let authorization = ReleaseAuthorization {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-full-1".to_string(),
        target_version: "2026-12-28.1".to_string(),
        manifest_digest: "sha256:ff16ee3c1dec2715d3113019b842f23e0f8a42fac6e1f6fbff0e54b6b7b455d3"
            .to_string(),
        issued_at: NOW - 7200,
        expires_at: NOW - 3600,
    };
    if let Some(candidate) = state.candidate.as_mut() {
        candidate.authorization = Some(authorization);
    }
    let state = begin_apply(&state, NOW);
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged),
        "the expired authorization does not apply"
    );
    assert_eq!(state.current_version, None, "no version is published");
}

#[test]
fn release_contract_reports_the_terminal_phases() {
    let limits = Limits::default();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");

    // A release that is in force says so.
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    let state = authorize(&state, &authorization, &peer(), NOW).state;
    let state = complete(&begin_verify(&state));
    let outcome = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_APPLIED));

    // A release that was refused says so.
    let mut broken = request.clone();
    broken.manifest[0].digest = digest_of(b"something else");
    let rejected = begin(&bound_state(), &broken, &peer(), &limits, NOW).state;
    let rejected = accept_chunk(&rejected, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    assert_eq!(
        rejected.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Rejected)
    );
    let outcome = accept_chunk(&rejected, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_REJECTED));
    let outcome = authorize(&rejected, &authorization, &peer(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_REJECTED));

    // A release that failed says so.
    let applying = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let applying = accept_chunk(&applying, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    let applying = authorize(&applying, &authorization, &peer(), NOW).state;
    let failed = fail(
        &applying,
        StatusError {
            code: "apply_failed".to_string(),
            message: "the switch failed".to_string(),
            field: None,
        },
    );
    assert_eq!(
        failed.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Failed)
    );
    let outcome = accept_chunk(&failed, &chunks[0], &peer(), &limits, &inventory(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_FAILED));
    let outcome = authorize(&failed, &authorization, &peer(), NOW);
    assert_eq!(code_of(&outcome), Some(codes::RELEASE_FAILED));
}

#[test]
fn release_contract_rolls_back_to_the_last_known_good_version() {
    let limits = Limits::default();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");
    let chunks = chunks_of(PAYLOAD_FULL, "r-full-1", 1, 1);
    let authorization: ReleaseAuthorization =
        serde_json::from_str(AUTHORIZE).expect("the authorization fixture parses");

    // The first release goes through.
    let state = begin(&bound_state(), &request, &peer(), &limits, NOW).state;
    let state = accept_chunk(&state, &chunks[0], &peer(), &limits, &inventory(), NOW).state;
    let state = authorize(&state, &authorization, &peer(), NOW).state;
    assert_eq!(
        state.current_version.as_deref(),
        Some("2026-12-28.1"),
        "the version that is being put in force is reported"
    );
    let state = complete(&begin_verify(&state));
    assert_eq!(
        state.last_known_good_version.as_deref(),
        Some("2026-12-28.1")
    );

    // The second release fails: the version in force falls back to
    // the last known good one.
    let mut second = request.clone();
    second.release_id = "r-full-2".to_string();
    second.target_version = "2026-12-28.2".to_string();
    second.base_version = Some("2026-12-28.1".to_string());
    let second_chunks = chunks_of(PAYLOAD_FULL, "r-full-2", 1, 1);
    let second_authorization = ReleaseAuthorization {
        release_id: "r-full-2".to_string(),
        target_version: "2026-12-28.2".to_string(),
        ..authorization.clone()
    };
    let state = begin(&state, &second, &peer(), &limits, NOW).state;
    let state = accept_chunk(
        &state,
        &second_chunks[0],
        &peer(),
        &limits,
        &inventory(),
        NOW,
    )
    .state;
    let state = authorize(&state, &second_authorization, &peer(), NOW).state;
    assert_eq!(
        state.current_version.as_deref(),
        Some("2026-12-28.2"),
        "the version that is being put in force is reported"
    );
    let state = fail(
        &begin_verify(&state),
        StatusError {
            code: "verify_failed".to_string(),
            message: "the verification failed".to_string(),
            field: None,
        },
    );
    assert_eq!(
        state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Failed)
    );
    assert_eq!(
        state.current_version.as_deref(),
        Some("2026-12-28.1"),
        "the version in force fell back to the last known good one"
    );
    assert_eq!(
        state.last_known_good_version.as_deref(),
        Some("2026-12-28.1")
    );
}

#[test]
fn release_contract_can_set_a_credential_to_keep() {
    // The bare string "keep" is the directive to keep the node's own
    // material, so a value that reads "keep" needs the object form.
    let directive: SecretDirective =
        serde_json::from_str("{\"replace\": \"keep\"}").expect("the directive parses");
    assert_eq!(directive, SecretDirective::Replace("keep".to_string()));

    // And it survives the round trip.
    let text = serde_json::to_string(&directive).expect("the directive is a value");
    let again: SecretDirective = serde_json::from_str(&text).expect("the directive comes back");
    assert_eq!(again, directive);

    // The plain forms still mean what they mean.
    let keep: SecretDirective = serde_json::from_str("\"keep\"").expect("the directive parses");
    assert_eq!(keep, SecretDirective::Keep);
    let clear: SecretDirective = serde_json::from_str("null").expect("the directive parses");
    assert_eq!(clear, SecretDirective::Clear);
    let value: SecretDirective = serde_json::from_str("\"s3cr3t\"").expect("the directive parses");
    assert_eq!(value, SecretDirective::Replace("s3cr3t".to_string()));
}

#[test]
fn release_contract_bounds_the_ids_of_a_release() {
    let limits = Limits::default();
    let state = bound_state();
    let request: BeginRelease = serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");

    // A release id that is too long for the status answer.
    let mut long = request.clone();
    long.release_id = "r".repeat(MAX_ID_LEN + 1);
    let outcome = begin(&state, &long, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::CANDIDATE_INVALID));

    // A version that carries a control character.
    let mut control = request.clone();
    control.target_version = "2026-12-28.1\n".to_string();
    let outcome = begin(&state, &control, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::CANDIDATE_INVALID));

    // The longest id the node accepts still leaves the status answer
    // under a megabyte.
    let mut longest = request.clone();
    longest.release_id = "r".repeat(MAX_ID_LEN);
    longest.target_version = "v".repeat(MAX_ID_LEN);
    let outcome = begin(&state, &longest, &peer(), &limits, NOW);
    assert!(outcome.error.is_none(), "the longest id is accepted");
    let answer = status(&outcome.state, &peer(), &limits, NOW);
    assert!(
        answer.size_in_bytes() < MAX_STATUS_BYTES,
        "the status answer is {} bytes",
        answer.size_in_bytes()
    );
}

#[test]
fn release_contract_refuses_a_release_without_chunks() {
    let limits = Limits::default();
    let state = bound_state();
    let mut request: BeginRelease =
        serde_json::from_str(BEGIN_FULL).expect("the begin fixture parses");

    // A release of no chunks would sit in the staging window and
    // refuse every other release.
    request.chunk_count = 0;
    let outcome = begin(&state, &request, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::CANDIDATE_INVALID));
    assert_eq!(outcome.state.candidate, None, "no candidate was started");

    // And a payload that does not fit the chunks it declares.
    let mut too_much = request.clone();
    too_much.chunk_count = 1;
    too_much.payload_bytes = limits.max_chunk_bytes + 1;
    let outcome = begin(&state, &too_much, &peer(), &limits, NOW);
    assert_eq!(code_of(&outcome), Some(codes::CHUNK_COUNT_MISMATCH));
}

#[test]
fn release_contract_refuses_a_snapshot_chunk_size_of_zero() {
    let limits = Limits::default();
    let snapshot: Snapshot = serde_json::from_str(SNAPSHOT).expect("the snapshot fixture parses");

    // A chunk of zero is a pin the console can never fetch.
    let outcome = pin_snapshot(&snapshot, 0, &limits);
    assert!(outcome.is_err(), "the pin is refused");

    // A chunk bigger than the node accepts is clamped to the size the
    // node advertises.
    let (pin, chunks) = pin_snapshot(&snapshot, limits.max_chunk_bytes * 2, &limits)
        .expect("the snapshot is pinned");
    assert_eq!(pin.chunk_count as usize, chunks.len());
    assert!(
        chunks
            .iter()
            .all(|chunk| chunk.len() as u64 <= limits.max_chunk_bytes),
        "every chunk fits the limit the node advertises"
    );
}

#[test]
fn release_contract_reads_the_contract_version_from_the_contract() {
    // The version the node compares against is the one of the
    // contract, not a literal beside it.
    assert_eq!(contract_version(), "1");
    assert_eq!(CONTRACT, format!("{CAPABILITY}/{}", contract_version()));

    // A peer that declares the contract has it.
    let peer = peer_from_header(Some(CONTRACT));
    assert!(peer.supports_managed_release());
    // A peer that declares another version of it does not.
    let other = peer_from_header(Some("managed_release/2"));
    assert!(!other.supports_managed_release());
}

#[test]
fn release_contract_checks_a_release_with_many_resources() {
    let limits = Limits::default();
    let mut state = bound_state();
    state.current_version = Some("2026-12-28.1".to_string());

    // A release of many resources: the manifest is looked up by key
    // and not scanned.
    let entries: Vec<PayloadEntry> = (0..300)
        .map(|index| PayloadEntry {
            kind: "site".to_string(),
            key: format!("site-{index}"),
            op: Op::Set,
            resource: Some(serde_json::json!({
                "backend": "http://127.0.0.1:3000",
                "enabled": true
            })),
            secrets: BTreeMap::new(),
        })
        .collect();
    let payload = ReleasePayload {
        contract: CONTRACT.to_string(),
        entries,
    };
    let request = begin_for(
        &payload,
        "r-many-1",
        "2026-12-28.2",
        Some("2026-12-28.1"),
        1,
    );
    let state = begin(&state, &request, &peer(), &limits, NOW).state;
    let bytes = canonical_payload_value(&payload);
    let chunk = ReleaseChunk {
        contract: CONTRACT.to_string(),
        epoch: 1,
        release_id: "r-many-1".to_string(),
        index: 0,
        chunk_count: 1,
        digest: digest_of(&bytes),
        payload: BASE64.encode(&bytes),
    };
    let outcome = accept_chunk(&state, &chunk, &peer(), &limits, &inventory(), NOW);
    assert!(outcome.error.is_none(), "the release checks out");
    assert_eq!(
        outcome.state.candidate.as_ref().map(|c| c.phase),
        Some(Phase::Staged)
    );
}

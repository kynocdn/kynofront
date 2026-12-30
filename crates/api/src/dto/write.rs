//! The write DTOs — the JSON bodies of the API's write endpoints.
//!
//! The content endpoints parse their bodies field by field in
//! `server::write` (issue #453), so the only DTOs left are the
//! peer-block batch, which is not part of a sync batch and keeps its
//! strict `deny_unknown_fields` schema.

use serde::Deserialize;

// ── Peer blocks (issue #437) ──────────────────────────────────────────────

/// The body of `POST /api/v1/peer_blocks` — a batch upsert.
///
/// The dispatch is **incremental**: only the entries in the body are
/// touched, and an entry the body omits is left alone. The body is
/// the whole set of *changes*, not the whole set of blocks.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerBlockBatchDto {
    /// The blocks to store.
    #[serde(default)]
    pub blocks: Vec<PeerBlockDto>,
}

/// One peer block the KynoCDN Console pushes down.
///
/// Every field is optional here and **validated by the handler**,
/// so a value that does not parse is a `422` naming the offending
/// entry (`blocks[<i>].<field>`) — not a `400` that names the
/// body as a whole. The handler requires the address and the end of
/// the lease; the verdict and the source node are informational.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PeerBlockDto {
    /// The client address.
    #[serde(default)]
    pub ip: Option<String>,
    /// The site the block applies to.
    #[serde(default)]
    pub site: Option<String>,
    /// The end of the lease, RFC-3339.
    #[serde(default)]
    pub expires_at: Option<String>,
    /// The verdict the reporting node gave — informational.
    #[serde(default)]
    pub status: Option<u16>,
    /// The node that reported the block — shown to the operator.
    #[serde(default)]
    pub source_node: Option<String>,
}

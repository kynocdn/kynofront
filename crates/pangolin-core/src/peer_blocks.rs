//! The peer blocks the KynoCDN Console handed down (issue #437).
//!
//! A **peer block** is a block the KynoCDN Console pushed down the
//! channel: "this client address is blocked on this site until this
//! moment". It is a fleet decision, not a local policy — the node
//! that produced the evidence is somewhere else in the fleet.
//!
//! The store is **in memory** and the lease is **clamped**: a block
//! lives for at most [`MAX_PEER_BLOCK_LEASE`] from the moment the node
//! received it, whatever the console asked for. A console must not be
//! able to pin a client address on a node for ever.
//!
//! ## The shape of the store
//!
//! The map is keyed by **site first, address second** — two levels
//! instead of one flat `(site, address)` key. A flat key would have
//! to be *built* for every lookup, and building it allocates: the
//! request path cannot afford a heap allocation per request for a
//! lookup that almost always misses. Two levels let the request path
//! borrow the site's name straight out of the routing revision and
//! hash it — no allocation, one lock-free load and two hash lookups.
//!
//! ## Reads and writes
//!
//! * The request path **reads** with `ArcSwap::load()` — an atomic
//!   load and a hash lookup, no lock.
//! * A **write** clones the map and swaps it. Writes happen when the
//!   console pushes, which is rare, so the copy is worth the
//!   simplicity.
//!
//! The expiry is compared against a monotonic [`Instant`], so a
//! change of the wall clock can neither extend nor shorten a lease.
//!
//! See `docs/design/peer-blocks.md`.

use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use arc_swap::ArcSwap;

/// The longest lease a peer block may carry.
///
/// The console sets the lease; the node clamps it. A console that
/// picks a longer TTL silently gets the clamp — it has to renew
/// before the clamp bites.
pub const MAX_PEER_BLOCK_LEASE: Duration = Duration::from_secs(3600);

/// One peer block: "this client address is blocked on this site until
/// this moment".
#[derive(Clone, Debug)]
pub struct PeerBlock {
    /// The client address.
    pub ip: IpAddr,
    /// The site the block applies to.
    ///
    /// A block applies to **one** site: the evidence behind it is a
    /// per-site event, and a fleet-wide ban from one site's verdict
    /// would punish a legitimate client on every other site it visits.
    pub site: String,
    /// The end of the lease — monotonic, and the only value the
    /// request path consults.
    pub expires_at: Instant,
    /// The end of the lease as the wall clock sees it.
    ///
    /// The read-back answers the console with this value, so the
    /// console can reconcile what it pushed against what the node
    /// holds. The monotonic deadline above is the one that decides
    /// whether the block still applies.
    pub expires_at_wall: chrono::DateTime<chrono::Utc>,
    /// The node that reported the block — shown to the operator.
    pub source_node: Option<Arc<str>>,
    /// The reporting node's verdict.
    ///
    /// Informational only: the peer always answers `429`, whatever
    /// the reporting node answered.
    pub status: u16,
    /// When the node received the block — monotonic.
    pub reported_at: Instant,
    /// When the node received the block, as the wall clock sees it.
    pub reported_at_wall: chrono::DateTime<chrono::Utc>,
}

/// The peer blocks the KynoCDN Console handed down.
///
/// The store is shared: the request path reads it, the API writes it
/// and the limiter's publisher thread sweeps it.
#[derive(Default)]
pub struct PeerBlockList {
    /// site name → client address → the block.
    ///
    /// Two levels, so the request path can look a site up by borrowed
    /// name — see the module's documentation.
    inner: ArcSwap<HashMap<String, HashMap<IpAddr, PeerBlock>>>,
}

impl std::fmt::Debug for PeerBlockList {
    /// The dump carries the number of blocks, not the blocks
    /// themselves: a peer block holds a client address, and a debug
    /// dump of the store would put it into every log line that
    /// formats the state.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerBlockList")
            .field("blocks", &self.len())
            .finish()
    }
}

impl PeerBlockList {
    /// An empty store.
    pub fn new() -> Self {
        Self {
            inner: ArcSwap::from_pointee(HashMap::new()),
        }
    }

    /// The number of blocks the store holds.
    pub fn len(&self) -> usize {
        self.inner
            .load()
            .values()
            .map(|site| site.len())
            .sum::<usize>()
    }

    /// Whether the store holds no block at all.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Store a block the console pushed, clamping its lease.
    ///
    /// The lease is clamped to at most [`MAX_PEER_BLOCK_LEASE`] from
    /// now — the moment the node received the block. An expiry in the
    /// past is stored as it is: the block is kept, and it never
    /// applies.
    ///
    /// The push is an **upsert**: the second push of the same address
    /// on the same site overwrites the first one.
    pub fn push(
        &self,
        ip: IpAddr,
        site: String,
        expires_at: chrono::DateTime<chrono::Utc>,
        status: u16,
        source_node: Option<String>,
    ) -> PeerBlock {
        let now = Instant::now();
        let now_wall = chrono::Utc::now();
        let block = PeerBlock {
            ip,
            site: site.clone(),
            expires_at: lease_deadline(now, now_wall, expires_at),
            expires_at_wall: clamp_lease(now_wall, expires_at),
            source_node: source_node.map(Arc::from),
            status,
            reported_at: now,
            reported_at_wall: now_wall,
        };
        self.upsert(block.clone());
        block
    }

    /// Put a block into the store, replacing the one it shares a key
    /// with.
    pub fn upsert(&self, block: PeerBlock) {
        let mut map = (*self.inner.load_full()).clone();
        map.entry(block.site.clone())
            .or_default()
            .insert(block.ip, block);
        self.inner.store(Arc::new(map));
    }

    /// The block for `site` and `ip`, if the store holds one.
    ///
    /// The clone copies the block's own fields — the source node is
    /// `Arc`ed, so a copy does not copy that string.
    pub fn get(&self, site: &str, ip: IpAddr) -> Option<PeerBlock> {
        self.inner.load().get(site)?.get(&ip).cloned()
    }

    /// The remaining lease of the block for `site` and `ip`, in
    /// seconds.
    ///
    /// This is the **request path's** read: it answers the number of
    /// seconds a peer-blocked client has to wait, and it allocates
    /// nothing — the site's name is borrowed and the address is
    /// copied. An expired block answers `None`, so a block stops
    /// applying at its expiry even between two sweeps.
    ///
    /// The clock is read **only** when a block is there: a request
    /// that matches no block pays for a hash lookup and nothing
    /// else.
    pub fn retry_after(&self, site: &str, ip: IpAddr) -> Option<u64> {
        let map = self.inner.load();
        let block = map.get(site)?.get(&ip)?;
        remaining(block, Instant::now())
    }

    /// The remaining lease of the block for `site` and `ip`, in
    /// seconds, at the given moment.
    ///
    /// The same read as [`PeerBlockList::retry_after`] with the
    /// clock handed in — the tests move the clock forward instead of
    /// waiting for it.
    pub fn retry_after_at(&self, site: &str, ip: IpAddr, now: Instant) -> Option<u64> {
        let map = self.inner.load();
        let block = map.get(site)?.get(&ip)?;
        remaining(block, now)
    }

    /// Drop the block for `site` and `ip`.
    ///
    /// Reports whether a block was there — the revoke is idempotent:
    /// revoking a block the node does not hold changes nothing and
    /// answers `false`.
    pub fn remove(&self, site: &str, ip: IpAddr) -> bool {
        let mut map = (*self.inner.load_full()).clone();
        let removed = map
            .get_mut(site)
            .map(|blocks| blocks.remove(&ip).is_some())
            .unwrap_or(false);
        if removed {
            map.retain(|_, blocks| !blocks.is_empty());
            self.inner.store(Arc::new(map));
        }
        removed
    }

    /// Drop every block whose lease has ended.
    ///
    /// The sweep is the publisher thread's job (it ticks once a
    /// second): the request path must never walk the whole store. The
    /// request path treats an expired block as absent anyway, so the
    /// sweep only keeps the store tidy.
    ///
    /// Returns the number of blocks that were dropped.
    pub fn sweep(&self, now: Instant) -> usize {
        let mut map = (*self.inner.load_full()).clone();
        let mut dropped = 0;
        for blocks in map.values_mut() {
            let before = blocks.len();
            blocks.retain(|_, block| block.expires_at > now);
            dropped += before - blocks.len();
        }
        if dropped > 0 {
            map.retain(|_, blocks| !blocks.is_empty());
            self.inner.store(Arc::new(map));
        }
        dropped
    }

    /// Every block the store holds.
    ///
    /// The order is not defined — the store is a map, and the read
    /// back is a snapshot.
    pub fn list(&self) -> Vec<PeerBlock> {
        self.inner
            .load()
            .values()
            .flat_map(|blocks| blocks.values().cloned())
            .collect()
    }
}

/// The seconds a client has to wait, if the block is still in force.
///
/// `None` for an expired block: a block stops applying at its
/// expiry, even between two sweeps.
fn remaining(block: &PeerBlock, now: Instant) -> Option<u64> {
    if block.expires_at <= now {
        return None;
    }
    // A lease that is about to end still answers at least one second:
    // a `Retry-After: 0` tells the client to come back at once.
    Some((block.expires_at - now).as_secs().max(1))
}

/// The wall-clock end of a lease, clamped to the maximum.
///
/// An expiry in the past is kept: the block is stored, and it never
/// applies.
fn clamp_lease(
    now: chrono::DateTime<chrono::Utc>,
    expires_at: chrono::DateTime<chrono::Utc>,
) -> chrono::DateTime<chrono::Utc> {
    let latest = now
        + chrono::Duration::from_std(MAX_PEER_BLOCK_LEASE)
            .unwrap_or_else(|_| chrono::Duration::seconds(3600));
    if expires_at > latest {
        latest
    } else {
        expires_at
    }
}

/// The monotonic deadline of a lease.
///
/// It mirrors the clamped wall-clock lease, so the two agree at the
/// moment the block is stored. The monotonic value is the one the
/// request path consults, and a change of the wall clock can neither
/// extend nor shorten it.
fn lease_deadline(
    now: Instant,
    now_wall: chrono::DateTime<chrono::Utc>,
    expires_at: chrono::DateTime<chrono::Utc>,
) -> Instant {
    let wall = clamp_lease(now_wall, expires_at);
    let remaining_ms = (wall - now_wall).num_milliseconds();
    if remaining_ms <= 0 {
        // The lease has already ended: the block is stored, and it
        // never applies.
        return now.checked_sub(Duration::from_millis(1)).unwrap_or(now);
    }
    now + Duration::from_millis(remaining_ms as u64)
}

#[cfg(test)]
mod tests;

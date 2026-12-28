# Peer blocks — the fleet's rate-limit decisions

A gateway rejects clients with its per-site rate limiter, and the record
of those rejections lives only in that process's memory. In a fleet —
several gateways managed by one KynoCDN Console — an attacker who trips
the limit of site `example` on node `gw-01` is free to send the same
traffic to `gw-02`, which knows nothing about it. The nodes of one
organization and workspace defend each site independently, so one flood
is throttled once per node instead of once per fleet.

This document covers the peer blocks: the block the console hands down,
the report the node sends back, and the failure behaviour of both. The
per-site limits themselves are described in
[rate limiting](rate-limit.md); the wire contract is in
[the management API](../apis/dash.md#the-peer-blocks).

## Goals

- A client blocked on one node is blocked on the **peer** nodes too, for
  the **same site**, even though the peer's own counters never tripped.
- The decision is visible to the operator: a blocked client names the
  source of its block — the local limiter or a peer.
- The fleet's decision is **bounded**: a lease that ends, an explicit
  revoke, and a read-back that reconciles what the node holds.
- Nothing on the report path or the dispatch path may affect request
  forwarding.

## Non-goals

- The KynoCDN Console's own implementation: the organization and
  workspace topology, the fan-out policy, the lease TTL and the renewal
  cadence. This document specifies the contract the console implements.
- A durable (SQLite) peer-block store. The store is in memory; a
  durable one is a separate change.
- A fleet-wide ban. A block applies to one site.
- A console-side read-back of the node's local blocked list. The console
  uses the report stream instead.

## Glossary

| Term | Meaning |
| --- | --- |
| **peer block** | a block the KynoCDN Console handed down — "this client address is blocked on this site until this moment". A fleet decision, not a local policy. |
| **block report** | what a node sends the console — "I blocked this client on this site, here is the evidence". |
| **lease** | the lifetime of a peer block. The console sets `expires_at`; the node drops the block when it expires. |
| **blocked client** | a client address the local rate limiter rejected and remembered. The record is per site, in memory, capped at 1024 addresses per site, and ages out after 600 s without a rejection. |
| **episode** | one continuous spell during which a client stays in a site's blocked-clients table. The entry is refreshed on every rejection; the episode ends when the entry ages out. |
| **node** | a running Pangolin gateway that the KynoCDN Console manages. |
| **console** | the KynoCDN Console, the central fleet manager. The node dials it outbound; it never connects inbound. |
| **command frame** | a JSON object the console pushes down the node's SSE subscription, shaped `{"id": …, "method": …, "path": …, "body": …}`, executed by the node's own `/api/v1/` router. |

## The flow

```
A ->>A: limiter rejects a client on site "example"
A ->>A: client recorded in the site's blocked-clients table
A ->>C: POST {console_api}rate_limit/blocks
       {ip, site, status, counters, evidence}
C ->>C: aggregate per organization and workspace
C ->>B: command frame POST /api/v1/peer_blocks
       {blocks:[{ip, site, expires_at, …}]}
B ->>B: upsert into the in-memory peer-block store
B -->>C: result {status: 200, body: the node's peer blocks}
C ->>B: command frame (lease renewal before it expires)
B ->>B: the client is answered 429 + Retry-After
```

The console aggregates the reports per organization and workspace and
decides which nodes get which block. That half of the loop is the
console's own: this document and the API reference specify the contract
it implements.

## The report: node → console

The reporter lives in `crates/ngx/src/console_block.rs` and runs as a
service next to the console channel. Every 5 s it:

1. reads the per-site blocked records the limiter holds, and picks the
   entries it has not reported for this episode;
2. drops the entries whose episode ended — the client's row aged out of
   the blocked-clients table — so a later rejection of the same client is
   reported again;
3. posts one batch of at most 200 entries; the rest wait for the next
   tick.

The records it reads are the **local** ones: a block enforced because a
peer said so is not a record of this node's own limiter, and it is
never reported back.

The report carries the **per-site** record, not the merged cross-site
view: the evidence behind a block is a per-site event, and the merged
view names the site that rejected the client *last*. A report built from
it would blame the wrong site.

The credentials are the channel's — the node key as the bearer
credential, the timestamp and the nonce. The report carries no access
token and no hostname: the bearer credential *is* the node's identity,
and the console derives the organization from the node key. The body
carries no organization and no workspace field either — the node has no
such identity.

### The failure behaviour

| the console answers | the reporter |
| --- | --- |
| `200` | the report was taken; the episodes are remembered |
| `404`, `405` | **permanent** — the console does not implement the endpoint; the reporter stops and logs one line |
| `401`, `403` | **permanent** — the credentials are refused; the reporter stops and logs one line |
| `408`, `429`, `5xx` | transient — the report is retried after a backoff (1 s, doubling to 60 s, jittered) |
| a network failure | transient — the report is retried after a backoff |
| any other `4xx` | the console refused **this** batch. It is offered again after a backoff: a console that rejects a body today may accept it after an upgrade, so the evidence of the episode is not lost |

A permanent failure is permanent **for that credential**: the reporter
stops, and the node keeps serving. A rotated node key is a new
credential, and the reporter tries again with it. Nothing on the report
path touches the forwarding path (invariant 6).

A local misconfiguration — a console address or a node key the node
cannot use — is **not** a permanent failure: the operator can fix it in
the settings while the gateway runs, and the reporter picks the fix up
on the next tick.

The reporter only runs when the console **manages** the node: a node
whose console switch is off, or that has no node key, never dials.

## The dispatch: console → node

Three endpoints on the node's own router, reached through the command
frames the console pushes down the subscription:

| method | path | semantics |
| --- | --- | --- |
| `POST` | `/api/v1/peer_blocks` | batch upsert — only the entries in the body are touched |
| `GET` | `/api/v1/peer_blocks` | the node's current peer blocks, paged |
| `DELETE` | `/api/v1/peer_blocks/{site}/{ip}` | revoke one peer block, idempotent |

The dispatch is **incremental**: a push carries only what changed. The
drift a missed push can cause is bounded by three rules — every block
carries an `expires_at`, the delete revokes one block early, and the
read-back lets the console reconcile after a reconnect.

## The node's peer-block store

`crates/pangolin-core/src/peer_blocks.rs`:

```
pub struct PeerBlock {
    pub ip: IpAddr,
    pub site: String,
    pub expires_at: Instant,      // the end of the lease, monotonic
    pub expires_at_wall: DateTime<Utc>,   // the same, as the wall clock
    pub source_node: Option<Arc<str>>,
    pub status: u16,              // the reporting node's verdict
    pub reported_at: Instant,
    pub reported_at_wall: DateTime<Utc>,
}

pub struct PeerBlockList {
    inner: ArcSwap<HashMap<String, HashMap<IpAddr, PeerBlock>>>,
}
```

- The request path **reads** it with `ArcSwap::load()` — an atomic load
  and a hash lookup, no lock.
- A **write** clones the map and swaps it. Writes happen when the console
  pushes, which is rare.
- The **writers are serialised**. The store has three of them — the
  console's push, the console's revoke and the publisher's sweep — and
  a read-modify-write that is not atomic between them loses an update:
  a block the console just pushed disappears, and a block the console
  just revoked comes back for the rest of its lease. The read path
  never takes the write lock: that path is the request path.
- The expiry is compared against a monotonic `Instant`, so a clock
  change cannot extend or shorten a lease.
- The limiter's publisher thread (1 s tick) sweeps the expired entries
  out of the map. The request path additionally treats an expired entry
  as absent, so a block stops applying at its expiry even between two
  sweeps. The sweep only copies the map when something has actually
  expired.

The map is keyed by **site first, address second**. A flat
`(site, address)` key would have to be built for every lookup, and
building it allocates — the request path cannot afford a heap allocation
per request for a lookup that almost always misses. Two levels let the
request path borrow the site's name straight out of the routing revision
and hash it.

### The store is bounded

The lease bounds how **long** a block lives, not how many there are, so
the store needs a count bound of its own: without one a console could
grow it without limit inside a single lease window. The store keeps at
most 20 000 blocks, and the ones that go first are the ones whose
lease ends first — they are the least valuable, because they stop
applying on their own in a moment.

A single dispatch carries at most 4096 entries; a larger body is
refused with `422 peer_block_invalid`, so one frame cannot ask the
node to allocate an unbounded amount of memory.

### The lease is clamped

The console sets the lease; the node clamps it to at most **3600 s**
from the moment it received the block. A console must not be able to
pin a client address on a node for ever. A console that picks a longer
TTL silently gets the clamp — it has to renew before the clamp bites.

An expiry in the past is accepted and stored as already expired: the
block is kept, and it never applies.

### The store is in memory

A restart empties the store, and the node is unprotected until the
console pushes again. The console's obligation to re-push after a
reconnect is part of the protocol; `GET /api/v1/peer_blocks` is the
reconciliation point. If the console cannot meet that obligation, the
store has to become durable.

## The request path

`SiteRuntime::check` in `crates/pangolin-core/src/ratelimit.rs` has
one step more, between the operator's rules and the known-bot exemption:

```
1. whitelist match            → allow
2. blacklist rule match       → 403
3. peer block match           → 429, Retry-After = remaining lease seconds (min 1)
4. known bot, not bot-limited → allow
5. the site's limits are off  → allow
6. penalty box                → 429
7. request dimension          → count
8. page dimension             → count
9. the verdict                → 429
```

The place of the step is deliberate:

- The **whitelist** outranks a peer block: the operator's explicit
  exemption for an address is stronger than the fleet's decision.
- The **known-bot exemption** does not: the bot exemption is an automatic
  classification, and the origin node may have overridden it through its
  own bot-limited list.
- The **site's switch** does not disable it: the site did not ask for
  the block, the console did.

`LimitDecision` gains a `PeerBlocked { retry_after }` variant. The
proxy answers it with `429`, the `Retry-After` header and the site's
own `429` page — its custom page when the site has one
(`cfg.pages.custom_429`), the built-in default otherwise
(`pangolin_core::ratelimit::default_429_page_bytes`).

The peer-block rejection does **not** consult the reputation library:
that library exists for local decisions, and the fleet's decision is
already made — consulting it would spend the upstream quota on a
decision nobody is taking any more. It does **not** count against the
site's counters either: the request never reaches the counting steps.

## The source of a block

`BlockedIpStat` carries a `source` field — `local` or `peer`. The
most recent rejection wins, the same rule the bot name, the reputation
verdict and the user agent already follow.

The merged `BlockedClient` view carries the source of the most recent
observation, and the admin UI's "Blocked clients" table shows it. An
operator who sees a client rejected with no explanation has no way to
act.

The reporter uses the same field: a row whose source is `peer` is
never reported back to the console. A peer block reported back would be
dispatched again, and the fleet would keep re-blocking a client it has
already blocked.

## Edge cases and failure behaviour

| Scenario | Expected behaviour |
| --- | --- |
| The console is unreachable | The report is retried after a backoff. Forwarding is unaffected. |
| The console answers `404` or `405` to the report | The reporter stops reporting and logs one line. Forwarding is unaffected. |
| The console refuses the report with `401` | The reporter stops reporting and logs one line. Forwarding is unaffected. |
| The console pushes a peer block for a site the node does not serve | The block is stored and never matches, because no request reaches that site. If the site is created later, the block applies from then on. |
| The console pushes the same block twice | The upsert is idempotent — the second push overwrites the first. |
| The console pushes a block whose `expires_at` is in the past | Accepted and stored as expired; it never applies. |
| The console pushes a block whose `expires_at` is more than 3600 s away | The expiry is clamped to 3600 s. |
| The console pushes a body with one malformed address | The whole batch is refused with `422 peer_block_invalid`; no entry of the batch is applied. |
| The console revokes a block that the node does not hold | The delete answers `200`; nothing changes. |
| The lease expires | The block stops applying at its expiry; the publisher's next sweep removes it from the store. |
| A peer-blocked client matches the site's whitelist | The request is served — the operator's explicit exemption outranks the fleet's decision. |
| A peer-blocked client is a verified known bot | The request is answered `429` — the bot exemption does not override a peer block. |
| The site's own limits are disabled | A peer block still applies. |
| The node is not managed by the console | The reporter never dials, the node holds no peer blocks, and the local rate limiter behaves exactly as before. |
| The node restarts | The peer blocks are gone — they are in memory. The console re-pushes them after the node reconnects. |
| A client is blocked locally and the console is down | The local block stands; the report waits in the reporter's retry loop. |
| A site is flooded from more than 1024 distinct addresses | The limiter remembers the first 1024 per site. The others are rejected but not remembered, so they are not reported — the report carries the blocked-clients table, and that table is capped (see [rate limiting](rate-limit.md)). |
| The console refuses a batch with a `4xx` that is neither `401` nor `403` | The batch is offered again after a backoff, not dropped: the evidence of the episode survives a console that is upgraded later. |
| A client is blocked by a peer and the console is down | The peer block stands until its lease expires. |

## References

- [Rate limiting](rate-limit.md) — the per-site limits, the counters and
  the blocked-clients table.
- [The management API](../apis/dash.md#the-peer-blocks) — the wire
  contract of both directions.
- [The KynoCDN Console connection](dashboard-channel.md) — the outbound
  channel the report travels on.

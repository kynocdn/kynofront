# Managed release — the KynoCDN Console takes a node over

> **Status:** contract. This document specifies the model: who decides
> what, which phases a release goes through and what happens when one
> of them fails. The wire protocol is in
> [the management API](../apis/dash.md#the-managed-release); the node's
> endpoints land in issue #442 and the storage in issue #444.

A gateway that is managed by a KynoCDN Console is configured from two
sides at once: the operator writes the settings on the node, and the
console writes the fleet's decisions down the channel. As long as the
two only meet at the same rows, the result is a race nobody can
explain. The **managed release** replaces that race with a version: the
console publishes a version onto the node, the node applies it as a
whole and reports what happened.

## Goals

- The console's intent reaches the node as **one version**, not as a
  sequence of per-resource writes that are visible one by one.
- The node reports **facts**, not decisions: it applies what the
  console authorized, and the console learns the outcome from the
  status query.
- A lost answer never turns into a second write: the status query is
  the only authority, and every frame is idempotent.
- A node that restarts in the middle of a release **carries on**.
- The scope is bounded and stated: eleven kinds of business resource,
  everything else is the node's own.

## Non-goals

- The console's own product: the organization and workspace topology,
  the release cadence, the rollback policy and the operator's UI.
- The node's implementation of the contract (issue #442) and the
  storage of the release state (issue #444).
- The certificates. They are protected on their own (issue #445), and
  a release never touches them.
- The tun wire protocol. A release configures the tunnels; it does not
  change how a tunnel client speaks to the gateway.

## Glossary

| Term | Meaning |
| --- | --- |
| **binding** | the takeover: the node is bound to the console, and the console may publish versions onto it. |
| **binding epoch** | the node's own, monotonically increasing counter for the binding. Every bind and every unbind advances it. Only a frame that carries the current epoch is accepted. |
| **release** | one version the console publishes onto the node. It has an id (`release_id`), a target version and a manifest. |
| **target version** | the version the release publishes. An **opaque string**: the node compares it for equality and never orders it. |
| **baseline** | the version a **delta** builds on. It is the version in force, and it exists only after a release was applied and verified. |
| **candidate** | the release the node is holding right now — its chunks, its manifest, its authorization and its phase. |
| **phase** | where the candidate stands: `staging`, `staged`, `applying`, `verifying`, `applied`, `rejected`, `failed`, `cancelled`, `expired`. |
| **chunk** | a piece of the release payload. The chunks are assembled as a set; they may arrive in any order. |
| **manifest** | the list of the resources a release carries, with a digest for each of them. |
| **snapshot** | the node's current managed configuration, without the credentials. The console diffs against it. |

## Who decides what

The **node** is responsible for three things and no more:

- the first connection — the node dials out, so a node behind a NAT or
  on a private network is reachable;
- keeping that connection alive;
- the **explicit release** of the binding — an action of the operator
  on the node, not a command from the channel.

Everything else is the console operator's: the choice of a version, the
adjudication of a conflict, the confirmation, the publication, the
manual retry and the rollback. The node executes an **authorized**
version and reports the facts. It has **no local approval step** and it
waits for no second confirmation — the authorization the console sends
is the approval.

The automatic checks and the automatic recovery are **not** an
approval: a node that verifies a version and falls back to the last
good one is repairing itself, not deciding.

### What `console_enabled` means today

`console_enabled` says whether the node intends to be managed. It does
**not** say whether the node is bound, and it does not say whether the
node publishes anything. Today it also decides whether the certificate
issuance asks the console for a permit — a published field with a
published meaning, and changing that meaning is a change of a shipped
field, not a matter of this contract. The code that moves it lands in
issue #442 and issue #445.

Turning `console_enabled` **off** stops the dialing. It does **not**
release the binding, does **not** void a task and does **not** undo a
published version: a disconnection does not release the takeover
(issue #440).

## The managed scope

Eleven kinds of business resource are managed:

`sites`, `domains`, `dns_providers`, `tun`, `ip_rules`,
`site_rate_limits`, `site_rate_limit_bots`, `site_providers`,
`site_origin_allow`, `system_config`, `badbots_config`.

Everything else is the node's own and is **not** in a release:

| excluded | why |
| --- | --- |
| `certs` | the certificates are protected on their own (issue #445) |
| `peer_blocks` | a memory lease of the fleet's decisions, not a versioned business |
| `providers` | the provider registry is read-only |
| the logs | the node's own history |
| the channel credentials | the whole `api_config` table — the node key, the access token, the console address, `console_enabled` |
| the process configuration | `ngx.yml` |
| the sessions | the admin UI's sessions are the operator's |
| the statistics | the counters and the traffic numbers |

A release **does not** restart the process, does **not** rebuild the
admin's subscriptions, does **not** clear the running configuration,
does **not** write the live resources one by one, and does **not** cut
a session that did not change.

### The shape of a published resource

A published resource carries **configuration only** — its own shape,
not the view the console reads and not the write DTO. It carries no
runtime state (a tunnel's `online`, `last_seen_at` and `last_error*`),
no timestamp of the node's own and no id. A candidate has to be a pure
function of the console's intent: otherwise the digest of it would not
be stable, and a release could set a state it does not own.

### The four states of a field

| written | meaning |
| --- | --- |
| omitted | inherit the baseline — **a delta only**. A full release that leaves a managed field out is refused (`manifest_incomplete`). |
| `null` | explicitly empty — clear it, or fall back to the default |
| a value | replace it |
| `secrets: { "<field>": "keep" \| null \| "<value>" }` | keep the node's own material, clear it, or replace it. The default is **keep**. A value that reads `keep` itself is written `{"replace": "keep"}` — the bare string is the directive to keep. |

The credentials — the DNS provider's keys, the tunnel's token, the
reputation keys — travel in the `secrets` map. The console never reads
one back, and a snapshot reports only whether one is configured
(`has_*`). A full release may leave the credentials out: the node then
keeps its own material. The "a full release has to be complete" rule
therefore constrains the **non-credential** managed fields only.

The node checks the **references the release carries**: a resource of
the release that names a site, a tunnel or a DNS provider has to name
something that exists after the switch — a resource the release
carries, or one the node holds that the release does not remove. A
reference of a resource the release does **not** carry is the
console's own diff to make: the node holds the names of its resources,
not their bodies.

## The takeover

The **bind** is a frame on the channel, and it allocates a **new
binding epoch** on the node: the epoch is the node's own, it is
persisted, and the console learns it from the answer. A console that
binds with an epoch the node does not hold is refused — the takeover
needs both sides to agree on where they are.

Only the epoch the node is at is accepted afterwards. A frame of an
older epoch belongs to a takeover that is over; a frame of a newer one
belongs to a takeover the node does not know. Both are refused, and
neither changes anything.

A **takeover voids the candidate of the takeover before it**: the
authorization of that candidate belongs to the old epoch, and the new
epoch starts with nothing pending.

The **release of the binding** is a **local** action — the operator on
the node (issue #447). The channel offers no endpoint for it. Its
observable consequences are part of the contract:

- the epoch moves on by one;
- the node is unbound;
- the candidate is void;
- the last working business stays where it is;
- every frame of the old epoch is refused from then on.

## The phases of a release

```text
staging --> staged --> applying --> verifying --> applied
   |           |          |            |
   |           |          +--> failed  (the switch or the check failed)
   |           +--> rejected            (the checks did not pass)
   |           +--> expired             (the staging window ran out)
   +--> expired                         (the staging window ran out)
   +--> cancelled                       (the console withdrew it)
```

| phase | meaning |
| --- | --- |
| `staging` | the chunks are arriving. The console may send them in any order and may send one twice. |
| `staged` | every chunk arrived and the payload checks out against the manifest. |
| `applying` | the node is switching the version in. |
| `verifying` | the switch is done and the node checks the result. |
| `applied` | the version is in force. |
| `rejected` | the candidate did not pass the checks. **The version in force is not touched.** |
| `failed` | the switch or the verification failed. The version in force falls back to the last known good one. |
| `cancelled` | the console withdrew the release before it took effect. |
| `expired` | the staging window ran out — while the chunks were arriving or while the candidate waited for its authorization. The version in force is not touched. |

**Nothing waits for a local approval.** The last chunk is there and the
authorization is valid, and the release applies itself. The
authorization command answers with the facts at once — the phase is
`applying` — and the terminal state is observed through the status
query, because the command frames run one after another and the switch
does not fit into an answer.

The **baseline** — the version a delta may build on — is established
only after a release was applied **and** verified. A node that has
never had a release has no baseline, so its first release has to be a
full one.

The `current_version` of the status is the version that is **being put in
force** — the target version from the moment the switch starts. The
`last_known_good_version` is the last version that applied **and** verified. A
release that fails in the switch or in the verification falls back to
the last known good one, and the status says so.

## The failures and the recovery

| situation | what the node does |
| --- | --- |
| the same release arrives again, with the same manifest and the same plan | the facts. A resend never publishes twice. |
| the same release id with another manifest, another version or another plan | `409 release_id_conflict` |
| a chunk arrives twice, the same one | accepted — the chunks are a set |
| a chunk arrives that is not the one of the release | `409 chunk_conflict`, the candidate does not move |
| a chunk is missing | the candidate does not reach `staged`; the status reports which indices are missing; the staging window runs out and the candidate expires |
| the staging window runs out | the candidate `expired`; a chunk or an authorization that arrives afterwards is `409 step_timeout` |
| the epoch is stale or ahead | `409 binding_epoch_mismatch`, nothing changes |
| the node is not bound | `409 not_bound` |
| a delta without a baseline | `409 delta_without_baseline` |
| a delta on another version | `409 base_mismatch` |
| a release while one is going on | `409 release_in_progress` |
| an unknown release id | `404 release_unknown` |
| the authorization is missing, expired or binds another manifest | it does not execute — `409 authorization_expired` / `409 authorization_mismatch`; the candidate waits in `staged` for another authorization |
| the last chunk is there and the authorization is valid | **it applies itself** — no local approval, no second confirmation |
| a cancel while the release is applying | `409 release_not_cancellable`; the release carries on |
| a cancel that was accepted | the candidate is `cancelled`; a chunk that arrives afterwards is `409 release_cancelled` |
| a chunk or an authorization for a release that is in force, refused or failed | `409 release_applied` / `release_rejected` / `release_failed` |
| a missing reference, an unknown kind of resource, an illegal field | `422 missing_reference` / `unknown_resource_kind` / `candidate_invalid`; the candidate is `rejected` and the live resources are not written one by one |
| the switch or the verification fails | the candidate is `failed`, the version in force falls back to the last known good one, and only a safe error is reported |
| the connection drops and no new frame arrives | the binding and the candidate do not move; the console reads the status and continues with the missing chunks |
| the peer does not declare the capability | every release frame is refused with `409 peer_capability_missing`; a candidate that is already authorized and complete carries on |
| the operator releases the binding | the epoch moves on, the node is unbound, the candidate is void, the last working business stays |

## The limits

The node **advertises** its limits in the status answer, and the
console splits the payload according to what the node says. The initial
values:

| key | value | why |
| --- | --- | --- |
| `max_frame_bytes` | 1 MiB | the mirror of the node's own report limit: one frame in, one result out, both at most 1 MiB |
| `max_chunk_bytes` | 512 KiB of raw bytes | 699 051 bytes of base64, so the whole result of a chunk is about 683 KiB — two thirds of the frame limit, with room for long ids, the headers and the envelope. The theoretical maximum would be about 767 KiB, which would sit on the limit with nothing to spare. |
| `max_release_bytes` | 64 MiB | a budget of the node, not a constant of the protocol: the eleven kinds are small JSON, and ten thousand sites come to roughly 20 MB. |
| `max_chunk_count` | 4096 | the precedent of the peer-block batch limit. The `missing_chunks` array of the status is a list of indices; without the bound the status answer itself could grow past 1 MiB. |

The limits are **two levels**, and neither of them lets half a chunk
take effect:

| situation | what the node does |
| --- | --- |
| a chunk larger than `max_chunk_bytes` | `422 chunk_too_large`, the candidate does not move, the subscription carries on |
| a declared payload larger than `max_release_bytes` | `422 release_too_large` — the begin frame is refused |
| more chunks than `max_chunk_count` | `422 release_too_large` — the begin frame is refused |
| the declared chunk count or payload size does not fit what arrived | `422 chunk_count_mismatch` |
| a frame larger than `max_frame_bytes` | the node stops buffering, discards up to the end of that frame, **answers nothing**, and carries on. The `missing_chunks` do not change. |

The transport-level overflow answers nothing on purpose: an oversized
frame is not parsed in full — that is the very cost the limit exists
to avoid — so the node does not have the id to answer with. The console
treats "no answer" as "ask the facts".

The **rejected alternative** was to drop the subscription and
reconnect. That would close the only channel the facts travel on: the
console could not even ask which chunks are missing.

Only the snapshot chunks come close to the 1 MiB in the outbound
direction; the answer to a chunk in the other direction is the status
object, which is small. A snapshot chunk that does not fit uses the
existing `413 result_too_large`.

## The timeouts

| step | default | clamp |
| --- | --- | --- |
| `chunk_idle_secs` — the staging window | 300 s | 30–3600 s |
| the authorization's `expires_at` | the console's | at most 3600 s from the moment the node received it |
| `apply_secs` | 30 s | the node clamps it |
| `verify_secs` | 60 s | the node clamps it |

The console **proposes** the timeouts and the node **clamps them
silently** — the same rule the peer-block lease follows. An
authorization has to be valid at the moment the execution starts. An
expired one does not execute: the candidate stays `staged` until the
staging window runs out, and the console may authorize it again.

The **apply** and **verify** timeouts are the applier's to enforce
(issue #442) — the switch and the verification are its work, and the
contract only carries the clamped values.

## Where the pieces live

| piece | where |
| --- | --- |
| the contract — the frames, the state machine, the digests | `crates/api/src/protocol/release/mod.rs` |
| the tests and the fixtures | `crates/api/src/protocol/release/tests.rs`, `crates/api/src/protocol/release/fixtures/` |
| the wire protocol | [`../apis/dash.md`](../apis/dash.md#the-managed-release) |
| the channel | `crates/ngx/src/console_client.rs` |
| the inbound frames | `crates/ngx/src/sse_client.rs` |

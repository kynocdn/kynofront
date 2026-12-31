# The management API (`/api/v1/`)

The management API lets an optional KynoDash manage a fleet of
KynoFront gateways. It is separate from each gateway's local admin UI.

- **Direction:** The gateway opens an outbound subscription to the
  KynoDash and executes commands it receives on that subscription
  (issue #262). It exposes no management port and can connect from a
  private network or behind NAT.
- **Namespace:** `/api/v1/`. Commands outside this namespace return
  `404`; the admin UI's routes are not reachable through the channel.
- **Authentication:** Each side authenticates separately from the admin UI.
  The node presents its **node key** as the bearer credential, and the
  KynoDash signs every response with its Ed25519 key.
- **Transport:** With HTTPS, the node verifies the KynoDash's certificate
  against the system trust store. Verification cannot be disabled.
  The address may also use `http`; see
  [the channel](#the-channel).

This document is the KynoDash integration specification. The reference
client is in `crates/api/src/client.rs`. The end-to-end suite
(`tests/src/api_e2e.rs`) verifies the contract against a mock KynoDash.

**The protocol version is v5.** The v5 protocol is a **breaking
change**: the canonical prefix and the channel header names moved
with the KynoFront rebrand, and the `system_config` field
`pgl_headers_enabled` is now `kyno_headers_enabled`.
A v4 KynoDash and a v5 node do not interoperate — see
[the versions](#the-versions).

[The onboarding guide](#the-onboarding-guide) explains node enrollment,
response signing, and troubleshooting.

The [admin API reference](admin.md) covers the separate `/api/*`
endpoints on the admin listener.

## Contents

- [The channel](#the-channel)
- [The canonical string](#the-canonical-string)
- [The credentials](#the-credentials)
- [The handshake](#the-handshake)
- [The commands and the results](#the-commands-and-the-results)
- [The error envelope](#the-error-envelope)
- [The endpoints](#the-endpoints)
- [The peer blocks](#the-peer-blocks)
- [The resources](#the-resources)
- [The certificate extension](#the-certificate-extension)
- [The write semantics](#the-write-semantics)
- [The logs](#the-logs)
- [The limits](#the-limits)
- [Paging](#paging)
- [The runtime state](#the-runtime-state)
- [The versions](#the-versions)
- [The onboarding guide](#the-onboarding-guide)

## The channel

The channel uses two endpoints relative to the KynoDash API base
address, which defaults to `https://dash.kynocdn.com/api/v1/`:

| Endpoint | Direction | Purpose |
| --- | --- | --- |
| `GET {console_api}connect` | node → KynoDash | the **subscription**: an SSE stream of commands |
| `POST {console_api}result` | node → KynoDash | the **result** of one command |

The base address ends with a slash; a base without one is normalized
(`{base}/connect`, not `{base}connect` replacing the last segment).

The address must be an absolute `http` or `https` URL. HTTP is
supported for self-hosted deployments and test environments without TLS.
Other URL schemes are rejected.

**The cost of a plain-HTTP address**: the node key and the access
token travel in clear text on such a link, so a third party on the
path can read them and impersonate the node. **The command stream is
in clear text too**: the frames the KynoDash pushes down the
subscription carry no signature of their own — the handshake
authenticates the *answer's headers*, not the frames that follow — so
an on-path attacker can also inject commands and read every result
the node posts back. Production deployments should use HTTPS, or
terminate TLS in a reverse proxy in front of the KynoDash.

The admin UI warns when the KynoDash address uses HTTP and is not local.

The gateway does not listen for KynoDash connections. The command channel
does not share the admin UI's cookies, session, or CSRF tokens.

### The connect request

```http
GET /api/v1/connect HTTP/1.1
Authorization: Bearer <node key>
Kyno-Node-Ts: <unix seconds>
Kyno-Node-Nonce: <32 hex characters>
Kyno-Access-Token: <the organisation's access token>
Kyno-Node-Hostname: <the node's hostname>
Accept: text/event-stream
```

| header | value |
| --- | --- |
| `Authorization` | `Bearer` followed by the node's **node key**. The scheme is case-insensitive; the key must not be empty and must be visible ASCII — it travels in this header. |
| `Kyno-Node-Ts` | The request's Unix timestamp in seconds, decimal. |
| `Kyno-Node-Nonce` | 32 hex characters (16 random bytes). A nonce is used **once**. |
| `Kyno-Access-Token` | The organization's **enrollment token**. Optional: the node sends it on every connect request while it is configured. The KynoDash uses it only for unrecognized node keys. |
| `Kyno-Node-Hostname` | The node's hostname — readable information only. It takes part in no check. |
| `Accept` | `text/event-stream`. |

The node signs **nothing**: there is no signature header any more. The
node key travels in clear inside the bearer credential, so a signature
under the same key would say nothing the bearer does not.

### The result request

```http
POST /api/v1/result HTTP/1.1
Authorization: Bearer <node key>
Kyno-Node-Ts: <unix seconds>
Kyno-Node-Nonce: <32 hex characters>
Content-Type: application/json

{"id":"c-42","status":200,"headers":{"content-type":"application/json"},"body":"eyJ…"}
```

The three credentials are the same. The access token and the hostname
are **not** on the result request: the access token belongs to the
connect request, and the hostname is not a credential at all.

The KynoDash answers `200` when it has taken the result, and a
non-`2xx` status when it has not. A result the KynoDash refused stays
in the node's queue and is reported again after a backoff.

## The canonical string

The canonical string is the byte-level contract of the **KynoDash's**
signature. Every line is terminated by a `\n` — **the last one
included** — so no field can contain a newline and no two different
requests share a canonical string.

```text
KYNOFRONT-API-V5\n
{METHOD}\n
{PATH}\n
{TS}\n
{NONCE}\n
{sha256_hex(bearer)}\n
{sha256_hex(body)}\n
```

| field | definition |
| --- | --- |
| `METHOD` | The HTTP method, upper-cased. |
| `PATH` | The request target as sent — path **and** query string. Not percent-decoded. |
| `TS` | The timestamp, decimal Unix seconds. |
| `NONCE` | The nonce, verbatim. |
| `sha256_hex(bearer)` | The SHA-256 hex digest of the bearer credential — the node key — lower-case. |
| `sha256_hex(body)` | The SHA-256 hex digest of the raw request body, lower-case. |

A worked example — `GET /api/v1/connect` with the node key `secret`
and an empty body:

```text
KYNOFRONT-API-V5\n
GET\n
/api/v1/connect\n
1700000000\n
0123456789abcdef0123456789abcdef\n
2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b\n
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n
```

(The seven lines above are one line each; the example is wrapped for
readability.)

**The KynoDash signs its answers over the same string** — the method
and path of the request it is answering, its own timestamp, and the
node's nonce echoed back. The node verifies it.

## The credentials

There are **two** credentials on the node's side, and they have
different jobs:

| credential | who makes it | what it is |
| --- | --- | --- |
| **node key** | the **node** | the node's identity on the channel and its credential: 32 bytes of cryptographic randomness, base64url without padding (43 characters). It travels in the `Authorization` header of every request. The KynoDash only **records** it — it never generates it and never hands it down. |
| **access token** | the **KynoDash** | The organization's enrollment token. The node sends it on the connect request, and the KynoDash registers the node key from `Authorization`. |

Enrollment works as follows:

```
the node's connect request
├─ Bearer is a node key the KynoDash knows ──► an existing node: let it through
└─ Bearer is unknown
   ├─ Kyno-Access-Token present and equal to the organisation's token
   │  ──► register the Bearer as a new node key, let it through
   ├─ Kyno-Access-Token present but not equal ──► 401 invalid_access_token
   └─ no Kyno-Access-Token ──► 401 invalid_token
```

The node sends **both** on every connect request and keeps **no state**
about whether it is enrolled: the KynoDash decides. An already-enrolled
node does not depend on the access token any more — the organisation's
token may be rotated or revoked without affecting the nodes that are
already known.

The KynoDash's key is **compiled into the binary**
(`crates/api/src/dash.pub`). There is no runtime path that reads
a key file and no configuration knob that replaces it — changing the
the KynoDash's key means a new release. The node publishes the key's
fingerprint (the SHA-256 hex digest of the raw public key) in
`GET /api/v1/instance`, so an operator can see which key the node
trusts.

The KynoDash checks the node's request with four checks, cheapest
first:

| # | check | failure |
| --- | --- | --- |
| 1 | the three headers are present and well-formed | `400 malformed_request` |
| 2 | `\|now - ts\| ≤ 300` | `401 timestamp_out_of_window` |
| 3 | the node key is known — or the access token enrols it | `401 invalid_token` / `401 invalid_access_token` |
| 4 | the nonce was not used inside the window | `401 replayed_nonce` |

The node's own view of a refusal is written down in the node's log and
on the settings page in the **node's own words** — the KynoDash's
`message` is never echoed back, because it is third-party text and a
credential must not reach the log:

| `error.code` | what the node writes down |
| --- | --- |
| `invalid_access_token` | the KynoDash refused the access token — it was rotated, revoked or never valid; update it on the settings page |
| `invalid_token` | the KynoDash does not know this node key — the node was never enrolled, or its record was deleted |
| `timestamp_out_of_window` | the KynoDash refused the request: this machine's clock is more than five minutes off |
| anything else | the KynoDash refused the connect request: `{status} ({code})` |

## The handshake

The KynoDash answers the `connect` request with the three headers that
prove it holds the KynoDash's private key:

```http
HTTP/1.1 200 OK
Content-Type: text/event-stream
Kyno-Dash-Ts: <unix seconds>
Kyno-Dash-Nonce: <the node's nonce, echoed>
Kyno-Dash-Sig: <base64url(ed25519 signature)>
```

The node refuses the subscription unless **all** of the following
hold:

1. the echoed nonce is **the nonce the node just sent**;
2. the timestamp is inside the ±300 s window;
3. the signature verifies against the compiled-in key.

The signature covers the canonical string of the **connect request**,
with the KynoDash's own timestamp and the echoed nonce:

```text
KYNOFRONT-API-V5\n
GET\n
/api/v1/connect\n
{the console's ts}\n
{node's nonce}\n
{sha256_hex(node key)}\n
{sha256_hex("")}\n
```

The nonce is the replay protection: the node generates a **fresh** one
for every request, and the answer has to echo exactly that one — so a
captured answer from an earlier attempt cannot pass. The KynoDash
mirrors the rule on its side: it remembers the nonces it has already
answered and refuses a request that reuses one.

A refused handshake is not fatal: the node backs off and tries again.

## The commands and the results

The subscription is a plain [Server-Sent Events](https://html.spec.whatwg.org/multipage/server-sent-events.html)
stream. The KynoDash sends one `data:` frame per command:

```json
{ "id": "c-42", "method": "GET", "path": "/api/v1/sites", "body": null }
```

| field | meaning |
| --- | --- |
| `id` | The KynoDash's id for this command. The node carries it back verbatim. |
| `method` | The HTTP method, upper-case. |
| `path` | The request target — path **and** query string, as in today's REST API (`/api/v1/logs/bot/raw?date=2026-01-02`). |
| `body` | The request body as a JSON value. `null` or absent means "no body". The node serialises it compactly. |

The node executes the command with the very same router the REST API
used — the resource shapes, the error envelope, the write semantics
and the validators are **the ones this document describes**. A command
whose path is not inside `/api/v1/` is answered with the namespace's
`404`, and a command that fails is answered with its error envelope.
Neither ends the subscription.

The node reports the result with `POST {console_api}result`:

```json
{ "id": "c-42", "status": 200, "headers": { "content-type": "application/json" }, "body": "eyJ…" }
```

| field | meaning |
| --- | --- |
| `id` | The id of the command this result belongs to. |
| `status` | The HTTP status the command's request answered with. |
| `headers` | The response headers, as a map of lower-case names to values. |
| `body` | The response body, **base64**-encoded. Base64 and not text: the body of a raw-log command is arbitrary bytes, and the encoding has to survive the round trip unchanged. |

The KynoDash correlates the result with the command by `id`. A command
the KynoDash retried — because its answer did not arrive — is
executed **again**: a content write overwrites by natural key and answers
`2xx`, so the retry is idempotent and the first write is not undone.

## The error envelope

Every failure answers with the same shape:

```json
{ "error": { "code": "site_not_found", "message": "no site named 'x'", "field": null } }
```

- `code` is **stable** and machine-readable — a KynoDash branches on
  it, never on the message.
- `message` is for the operator's log.
- `field` names the offending input when there is one, `null`
  otherwise.

| code | HTTP | meaning |
| --- | --- | --- |
| `malformed_request` | 400 | a header is missing or malformed, the body is not valid JSON, or a domain is not filename-safe. On a content write this is the **only** `4xx` answer: an empty or non-JSON body or a non-filename-safe domain is a broken frame. |
| `unauthorized` | 401 | the catch-all for an authentication failure |
| `timestamp_out_of_window` | 401 | the timestamp is outside the ±300 s window |
| `invalid_token` | 401 | the node key is not known |
| `invalid_access_token` | 401 | the access token is not known, or was rotated or revoked |
| `replayed_nonce` | 401 | the nonce was already used inside the window |
| `not_found` | 404 | no such endpoint |
| `<resource>_not_found` | 404 | no such resource on a read (e.g. `site_not_found`). Content writes never answer it. |
| `peer_block_invalid` | 422 | a peer block entry failed validation (peer blocks only) |
| `cert_invalid` | 422 | the certificate material is not usable (certificate extension only) |
| `cert_mode_local`, `cert_mode_cluster` | 409 | the certificate mode refuses the write (certificate extension only) |
| `internal_error` | 500 | the write or read could not be produced or stored — e.g. a content write that is missing its natural key or a required field that has neither a stored value nor a default |

A successful response is the **resource itself** — a list is a JSON
array, a single resource is the object. There is no envelope around
it.

## The endpoints

### Reads

| method | path | answers | paging |
| --- | --- | --- | --- |
| `GET` | `/api/v1/instance` | what this node tells about itself | — |
| `GET` | `/api/v1/sites` | `Site[]` | yes |
| `GET` | `/api/v1/sites/{name}` | `Site` | — |
| `GET` | `/api/v1/domains` | `Domain[]` | yes |
| `GET` | `/api/v1/domains/{domain}` | `Domain` | — |
| `GET` | `/api/v1/dns_providers` | `DnsProviderView[]` | yes |
| `GET` | `/api/v1/dns_providers/{name}` | `DnsProviderView` | — |
| `GET` | `/api/v1/tun` | `TunView[]` | yes |
| `GET` | `/api/v1/tun/{name}` | `TunView` | — |
| `GET` | `/api/v1/ip_rules` | `IpRule[]` | yes |
| `GET` | `/api/v1/site_rate_limits` | `SiteRateLimitView[]` | yes |
| `GET` | `/api/v1/site_rate_limits/{site}` | `SiteRateLimitView` | — |
| `GET` | `/api/v1/site_rate_limit_bots` | `SiteRateLimitBotsView[]` | yes |
| `GET` | `/api/v1/site_rate_limit_bots/{site}` | `SiteRateLimitBotsView` | — |
| `GET` | `/api/v1/site_providers` | `SiteProviderView[]` | yes |
| `GET` | `/api/v1/site_providers/{site}` | `SiteProviderView` | — |
| `GET` | `/api/v1/site_origin_allow` | `SiteOriginAllowView[]` | yes |
| `GET` | `/api/v1/site_origin_allow/{site}` | `SiteOriginAllowView` | — |
| `GET` | `/api/v1/system_config` | `SystemConfig` | — |
| `GET` | `/api/v1/badbots_config` | `BadbotsSettingsView` | — |
| `GET` | `/api/v1/providers` | `ProvidersView` | — |
| `GET` | `/api/v1/certs` | `CertView[]` | yes |
| `GET` | `/api/v1/certs/{domain}` | `CertView` | — |
| `GET` | `/api/v1/certs/{domain}/blob` | the blob, `text/plain` | — |
| `GET` | `/api/v1/peer_blocks` | `PeerBlockView[]` | yes |

### Writes

| method | path | semantics |
| --- | --- | --- |
| `POST` | `/api/v1/sites` | **create or overwrite** by name; omitted or unusable fields keep the stored value |
| `PUT` | `/api/v1/sites/{name}` | **create or overwrite** by name; omitted or unusable fields keep the stored value |
| `DELETE` | `/api/v1/sites/{name}` | idempotent |
| `POST` | `/api/v1/domains` | **create or overwrite** by domain; omitted or unusable fields keep the stored value |
| `PUT` | `/api/v1/domains/{domain}` | **create or overwrite** by domain; omitted or unusable fields keep the stored value |
| `DELETE` | `/api/v1/domains/{domain}` | idempotent |
| `POST` | `/api/v1/dns_providers` | **create or replace**, keyed by the name |
| `PUT` | `/api/v1/dns_providers/{name}` | **create or replace**, keyed by the name |
| `DELETE` | `/api/v1/dns_providers/{name}` | idempotent (unlinks the domains) |
| `POST` | `/api/v1/tun` | **create or overwrite** by name; omitted or unusable fields keep the stored value |
| `PUT` | `/api/v1/tun/{name}` | **create or overwrite** by name; omitted or unusable fields keep the stored value |
| `DELETE` | `/api/v1/tun/{name}` | idempotent |
| `POST` | `/api/v1/ip_rules` | **create or overwrite** by natural key |
| `DELETE` | `/api/v1/ip_rules/{id}` | idempotent |
| `PUT` | `/api/v1/site_rate_limits/{site}` | **merge** — omitted or unusable fields keep the stored value |
| `DELETE` | `/api/v1/site_rate_limits/{site}` | idempotent |
| `PUT` | `/api/v1/site_rate_limit_bots/{site}` | **replace** the list when `bots` is present; absent keeps the stored list |
| `PUT` | `/api/v1/site_providers/{site}` | **merge** — omitted or unusable fields keep the stored value |
| `DELETE` | `/api/v1/site_providers/{site}` | idempotent |
| `PUT` | `/api/v1/site_origin_allow/{site}` | **replace** the list when `cidrs` is present; absent keeps the stored list |
| `PUT` | `/api/v1/system_config` | **merge** — omitted or unusable fields keep the stored value (issue #453) |
| `PUT` | `/api/v1/badbots_config` | **merge** — omitted or unusable fields keep the stored value (issue #453) |
| `PUT` | `/api/v1/sync_state` | **store** the console's `sync_epoch` and `sync_version` verbatim (issue #453) |
| `PUT` | `/api/v1/certs/{domain}` | install (overwrite) a certificate |
| `DELETE` | `/api/v1/certs/{domain}` | idempotent |
| `POST` | `/api/v1/peer_blocks` | **batch upsert** — only the entries in the body are touched |
| `DELETE` | `/api/v1/peer_blocks/{site}/{ip}` | idempotent |
| `POST` | `/api/v1/reload` | — |

Every write reloads the in-memory indexes, so the next proxied
request sees the change — exactly like the admin UI's form
submissions.

## The peer blocks

A **peer block** is a block the KynoDash handed down: "this
client address is blocked on this site until this moment". It is a
fleet decision, not a local policy — the node that produced the
evidence is somewhere else in the fleet.

The feature has two directions:

| direction | endpoint | what it carries |
| --- | --- | --- |
| node → console | `POST {console_api}rate_limit/blocks` | the clients the node's own limiter blocked |
| console → node | `POST /api/v1/peer_blocks` | the blocks the node has to enforce |

### The report (node → console)

```http
POST {console_api}rate_limit/blocks
Authorization: Bearer <node key>
Kyno-Node-Ts: <unix seconds>
Kyno-Node-Nonce: <32 hex characters>
Content-Type: application/json

{"blocks":[{"ip":"203.0.113.7","site":"example","status":429,"rule_blocks":0,"throttled":12,"first_blocked_at":"2026-12-28T01:20:11Z","country":"CN","region":null,"bot_name":null,"user_agent":"curl/8.5.0"}]}
```

The three credentials are the channel's — the same three every other
request on the channel carries. The report carries **no access token
and no hostname**: the bearer credential *is* the node's identity, and
the console derives the organisation and the workspace from the node
key. The body carries no organisation and no workspace field either.

| field | type | meaning |
| --- | --- | --- |
| `ip` | string | the client address |
| `site` | string | the site whose limiter rejected the client |
| `status` | integer | the verdict of the most recent rejection for that site: `429` over a limit, `403` a blacklist rule matched |
| `rule_blocks` | integer | how many `403` answers the site gave that client |
| `throttled` | integer | how many `429` answers the site gave that client |
| `first_blocked_at` | RFC-3339 string | the moment of the site's first rejection of that client |
| `country` / `region` | string or null | the client's geo, as the provider reported it |
| `bot_name` | string or null | the registry id of the verified known bot the client was identified as |
| `user_agent` | string or null | the user agent of the most recent rejection that carried one |

The report is **per site**: a client rejected on `a` and later on `b`
produces two entries, each with that site's own counters. The merged
cross-site view — the one the admin UI shows — names the site that
rejected the client *last*, and a report built from it would blame the
wrong site.

A client is reported **once per episode**, not once per rejection: an
episode is one continuous spell during which the client stays in the
site's blocked-clients table, and the entry is refreshed on every
rejection. When the entry ages out and the client is rejected again,
that is a new episode, and the console receives a new report.

Only **locally-produced** blocks are reported. A block enforced
because a peer said so is never reported back: it would be dispatched
again, and the fleet would keep re-blocking a client it has already
blocked.

The node sends one batch per tick, at most 200 entries; the rest wait
for the next one.

#### The console's answer

| answer | the node does |
| --- | --- |
| `200` | the report was taken |
| `404`, `405` | **permanent** — the console does not implement the endpoint; the reporter stops and says so once |
| `401`, `403` | **permanent** — the credentials are refused; the reporter stops and says so once |
| `408`, `429`, `5xx` | transient — the report is retried after a backoff |
| a network failure | transient — the report is retried after a backoff |
| any other `4xx` | the console refused **this** batch. It is offered again after a backoff — the evidence of the episode is not lost |

A console that does not implement the endpoint is a permanent
failure: the reporter stops reporting and writes **one** line naming
the refusal. Nothing else changes — the gateway keeps serving. The
stop is permanent **for that credential**: a rotated node key is a new
credential, and the reporter tries again with it.

A local misconfiguration — a console address or a node key the node
cannot use — is not a permanent failure. The operator can fix it in the
settings while the gateway runs, and the reporter picks the fix up on
the next tick.

### The dispatch (console → node)

#### `POST /api/v1/peer_blocks` — the batch upsert

```http
POST /api/v1/peer_blocks
{"blocks":[{"ip":"203.0.113.7","site":"example","expires_at":"2026-12-28T01:35:00Z","status":429,"source_node":"gw-02"}]}
```

The dispatch is **incremental**: only the entries in the body are
touched, and the node's other peer blocks are left alone. The answer
is the node's current peer blocks, in the same shape the `GET`
returns.

| field | required | meaning |
| --- | --- | --- |
| `ip` | yes | the client address |
| `site` | yes | the site the block applies to |
| `expires_at` | yes | the end of the lease, RFC-3339 |
| `status` | no | the verdict the reporting node gave — informational; the peer always answers `429` |
| `source_node` | no | the node that reported the block; shown to the operator |

The validation:

- An `ip` that does not parse refuses the **whole batch** with
  `422 peer_block_invalid`, and the error envelope's `field` names
  the offending entry (`blocks[0].ip`).
- A body with more than **4096** entries is refused with the same
  error, and its `field` is `blocks`: one frame must not be able to
  ask the node to allocate an unbounded amount of memory.
- An `expires_at` in the past is accepted and stored as already
  expired — it never applies.
- An `expires_at` more than 3600 s in the future is clamped to
  3600 s.
- A `site` the node does not serve is accepted and stored. The
  console's site set and the node's site set can differ, and a block
  that arrives before its site is created must apply once the site
  appears.

#### `GET /api/v1/peer_blocks` — the read-back

The node's current peer blocks, paged like the other list endpoints and
**ordered by site and address**. The order is stable: the console
reconciles against this list after a reconnect, and a list whose order
shifted when a block expired would make the console see duplicates and
misses.

#### `DELETE /api/v1/peer_blocks/{site}/{ip}` — the revoke

The revoke is **idempotent**: revoking a block the node does not hold
answers `200` and changes nothing.

### The lease

The console sets the lease; the node clamps it. Every lease is stored
with an expiry of at most **3600 s** from the moment the node received
the block, whatever the console asked for. A console that picks a
longer TTL silently gets the clamp — it has to **renew** before the
clamp bites.

The expiry is compared against a monotonic clock, so a change of the
node's wall clock can neither extend nor shorten a lease. The node
drops the block when its lease ends, and the request path treats an
expired block as absent even between two sweeps.

The store is **in memory**: a restart empties it, and the console has
to re-push the blocks after the node reconnects. `GET /api/v1/peer_blocks`
is the reconciliation point.

The lease bounds how long a block lives, not how many there are, so the
store is bounded too: it keeps at most **20 000** blocks, and the ones
that go first are the ones whose lease ends first.

### What a peer block does on the node

A peer block applies to **one** site, and a request from a
peer-blocked client for that site is answered `429` with a
`Retry-After` header carrying the remaining lease in seconds (at
least one) and the site's own `429` page.

The step sits in the request path **between** the operator's rules and
the known-bot exemption:

1. the whitelist wins — the operator's explicit exemption for an
   address outranks the fleet's decision;
2. a **local** blacklist rule still answers `403`;
3. a peer block answers `429` — the known-bot exemption does **not**
   override it, and the site's own switch does not disable it;
4. everything else follows as before.

The rejection does not consult the reputation library, and it does not
count against the site's counted, over-limit or throttled counters: the
fleet's decision is already made, and the request never reaches the
counting steps.

The client is recorded in the site's blocked-clients table with the
source `peer`, so the operator can tell a block this node produced
from a block the console handed down.

### The capability

`GET /api/v1/instance` advertises `peer_blocks` in `capabilities`. A
console that does not see the capability does not dispatch peer
blocks.

### The protocol version does not move

The peer blocks are **additive**: one new capability, three new
endpoints on the node, one new endpoint on the console side and one
new resource. No existing endpoint changes shape, no existing field
changes type or meaning, and the canonical prefix stays
`PANGOLIN-API-V4`. The protocol version does not move.

## The resources

### `Site`

```json
{
  "name": "example",
  "backend": "http://127.0.0.1:8080",
  "enabled": true,
  "created_at": "2026-01-01T00:00:00Z",
  "updated_at": "2026-01-01T00:00:00Z",
  "host_mode": "passthrough",
  "host_custom": null,
  "domain_count": 0
}
```

| field | type | meaning |
| --- | --- | --- |
| `name` | string | the site's name; its primary key |
| `backend` | string | `<url>` or `<tun>:<url>` |
| `enabled` | boolean | whether the site is served |
| `created_at` / `updated_at` | RFC-3339 string | |
| `host_mode` | `backend` \| `passthrough` \| `custom` | how the `Host` header is set |
| `host_custom` | string \| null | the custom `Host` value |
| `domain_count` | integer | the number of domains of the site |

**Write body** — every field is optional:

```json
{
  "name": "example",
  "backend": "http://127.0.0.1:8080",
  "enabled": true,
  "host_mode": "passthrough",
  "host_custom": null,
  "rate_limit": { "…": "…" },
  "rate_limit_bots": ["gptbot"],
  "provider": { "…": "…" }
}
```

The structured backend fields of the admin's form (`route_mode`,
`direct_protocol`, `direct_host`, `tun_name`, `tunnel_protocol`,
`tunnel_host`) are accepted too, and are consulted when `backend` is
empty.

A write resolves each field independently (issue #453): a usable value in
the body overwrites the stored one; an omitted field, or a value that
cannot be parsed or applied safely (an unknown `host_mode`, an invalid
`backend`, an unsafe bot id), keeps the stored value and logs a warning
naming the field; on a create an omitted field takes its default. An
unknown field is ignored with a warning. `host_custom: null` clears it.
`enabled` on create defaults to `true`.

`POST /api/v1/sites` with a `name` and `PUT /api/v1/sites/{name}` both
create (`201`) or overwrite (`200`) the site with that name; neither
answers `409` or `404`. A create without a `name` or a usable backend
answers `500`.

### `Domain`

```json
{
  "domain": "example.com",
  "site_name": "example",
  "enabled": true,
  "auto_issue": false,
  "dns_provider": null,
  "challenge_kind": null,
  "created_at": "2026-01-01T00:00:00Z"
}
```

`challenge_kind` is `null` (the planner picks) or one of `http-01`,
`dns-01`, `dns-persist-01`.

The write body carries `domain` (on `POST`; on `PUT` the path is the
name), `site_name`, `enabled`, `auto_issue`, `dns_provider` (name or
`null`) and `challenge_kind` (or `null`). `PUT /api/v1/domains/{domain}`
creates a missing domain (`201`) and `POST` overwrites by name (`200`);
an absent field keeps the stored value, `null` clears `dns_provider` /
`challenge_kind`, and an unusable value keeps the stored one with a
warning. Nothing refuses a reference to a site or DNS credential the
node does not hold. A `domain` that is not filename-safe — empty,
containing `/`, `\`, a control character, whitespace or `..`, or a
malformed wildcard — is refused with `400 malformed_request` on both
`POST` and `PUT`; no row is written.

### `DnsProviderView`

```json
{
  "name": "cf",
  "kind": "cloudflare",
  "enabled": true,
  "created_at": "2026-01-01T00:00:00Z",
  "updated_at": "2026-01-01T00:00:00Z",
  "has_api_token": true
}
```

`has_api_token` reports whether the provider's **secret** is
configured — the Cloudflare API token, the Aliyun access key secret
or the Tencent secret key, depending on the kind. The secret itself
is never part of any answer.

**Write body**:

```json
{
  "name": "cf",
  "kind": "cloudflare",
  "enabled": true,
  "api_token": "…"
}
```

The credential fields depend on the kind: `api_token` (Cloudflare),
`access_key_id` / `access_key_secret` / `region` (Aliyun),
`secret_id` / `secret_key` (Tencent).

**The name is the key.** A write matches the stored credential by the
name it carries — `POST` by the name in the body, `PUT` by the name in
the path (the body's `name` is ignored). There is no second identity
and no separate "is this a create or an update" question: the write
creates the credential when the name is not taken and replaces it when
it is.

| answer | when |
| --- | --- |
| `201` | the write created the credential |
| `200` | the write replaced the credential |

A create needs the `kind` and that kind's credentials; a replacement
keeps every field the body omits:

| field | the body omits it, on a create | on a replacement |
| --- | --- | --- |
| `kind` | `5xx` — the credential cannot be produced without it | the stored kind (an unknown kind keeps it with a warning) |
| `enabled` | `true` | the stored value |
| `api_token` (Cloudflare) | `5xx` | the stored secret |
| `access_key_id`, `access_key_secret` (Aliyun) | `5xx` | the stored values |
| `region` (Aliyun) | `cn-hangzhou` | the stored region |
| `secret_id`, `secret_key` (Tencent) | `5xx` | the stored values |

An empty string counts as an omitted field: it keeps the stored value.
A write that changes the `kind` needs the credentials of the **new**
kind — the stored blob belongs to the stored one. A malformed body is
`400 malformed_request`; a credential that cannot be produced or stored
is `5xx`. An unknown field is ignored with a warning.

The two writes never answer `409` and never `404`: a credential is
written by its name, and the name decides whether the write creates it
or replaces it. The read `GET /api/v1/dns_providers/{name}` still
answers `404 dns_provider_not_found` for a credential the node does not
hold.

A `DELETE` takes the credential **and** the domains that referenced it
with it, in one transaction: the name is the key, and a domain that
kept the name of a deleted credential would be picked up by the next
credential created under that name. The delete is idempotent — a
credential the node does not hold is still a `200`.

### `TunView`

```json
{
  "name": "office",
  "enabled": true,
  "online": false,
  "registered_at": null,
  "last_seen_at": null,
  "expires_at": null,
  "has_token": true,
  "last_error": "the tunnel node presented a token that does not match the stored one",
  "last_error_kind": "token_mismatch",
  "last_error_at": "2026-12-08T01:45:11Z",
  "last_error_transport": "quic"
}
```

The token is **never** part of a read answer. It is returned exactly
once — in the answer of the `POST` that created the tunnel, and in the
answer of the `PUT` that rotated it.

The four `last_error*` keys are **always present** and `null` for a tun
the gateway has never refused (issue #285). `last_error` is the
gateway's own technical wording and is not translated — `last_error_kind`
is the closed set to localise and aggregate on:

| `last_error_kind` | the gateway refused the connection because |
| --- | --- |
| `token_mismatch` | the presented token's sha256 is not the stored one |
| `expired` | the token's `expires_at` is in the past |
| `disabled` | the row is `enabled = 0` |
| `protocol_version` | the tun speaks a protocol version the gateway does not |

The `duplicate_name` kind is gone (issue #291): a tunnel node can hold
several sessions at once, so a second connection under the same name
is not a failure any more. A row that still carries the old value
shows it verbatim — it is an identifier outside the closed set — and
the gateway never writes it again.

`last_error_transport` is `quic` or `tcp`. The text never carries the
token or its sha256, and a successful connection clears all four — the
keys are an **additive** change: no existing key changed type or
meaning, so the API version does not move. See
[tunnel design](../design/tunnel.md) for when the gateway records an
error and when it does not.

**Write body**:

```json
{
  "name": "office",
  "token": "…",
  "enabled": true,
  "expires_at": "2026-06-01T00:00:00Z"
}
```

`expires_at` accepts RFC-3339 and the admin form's
`YYYY-MM-DDTHH:MM` (UTC); an unparseable value keeps the stored expiry
and logs a warning. A token the body omits keeps the stored one on an
overwrite and is generated on create. `PUT /api/v1/tun/{name}` creates a
missing tunnel (`201`) and `POST` overwrites by name (`200`); an
overwrite never generates a fresh token, so the tunnel's clients keep
their connection. Unknown fields are ignored with a warning.

### `IpRule`

```json
{
  "id": "global|whitelist|1.2.3.0/24",
  "scope": "global",
  "kind": "whitelist",
  "cidr": "1.2.3.0/24",
  "note": null,
  "created_at": "2026-01-01T00:00:00Z"
}
```

`scope` is `global` or the name of a site. `kind` is `whitelist` or
`blacklist`. The `id` is the rule's natural key
(`<scope>|<kind>|<cidr>`) and is what `DELETE
/api/v1/ip_rules/{id}` takes.

The id carries characters a request target may not (`|` and `/`), so
it is **percent-encoded** in the path — `global%7Cblacklist%7C10.0.0.0%2F8`
— and the router decodes the segments before it matches them.

**Write body**:

```json
{ "scope": "global", "kind": "whitelist", "cidr": "1.2.3.0/24", "note": null }
```

The natural key is `<scope>|<kind>|<cidr>`: a write creates the rule
(`201`) or overwrites it (`200`), and a dangling `scope` naming a site
the node does not hold is stored as given. A new rule that lacks
`kind`, `cidr` or a parseable `cidr` answers `5xx`; an absent
`scope` defaults to `global`. Unknown fields are ignored with a warning.

### `SiteRateLimitView`

```json
{ "site_name": "example", "policy": { "…": "…" } }
```

The `policy` is the rate-limit policy:

```json
{
  "enabled": true,
  "req_limit": 100,
  "req_window_secs": 60,
  "page_limit": 0,
  "page_window_secs": 3600,
  "ip_capacity": 16384,
  "throttle_capacity": 65536,
  "throttle_secs": 600,
  "custom_429_body": null,
  "custom_403_body": null
}
```

**Write body** — the same fields, all optional. A field the body
carries replaces the stored one; an omitted or unusable field keeps the
stored value and logs a warning naming the field (issue #453). Values
are parsed through the admin UI's own rate-limit parser.

### `SiteRateLimitBotsView`

```json
{ "site_name": "example", "bots": ["ccbot", "gptbot"] }
```

The bots are the known-bot ids that are **not** exempt from the
site's rate limits. The write body is `{ "bots": ["…"] }` — when the
list is present it is the site's list, so an entry the body omits is
**removed**. An absent `bots` keeps the stored list, and an unsafe bot
id keeps the stored list whole and answers `2xx` with a warning naming
the field (issue #453). The write does not require the site to exist.

### `SiteProviderView`

```json
{
  "site_name": "example",
  "provider": "cloudflare",
  "client_ip_header": "CF-Connecting-IP",
  "country_header": "CF-IPCountry",
  "region_header": null,
  "origin_guard_enabled": true
}
```

Every field but `site_name` is nullable: `null` means "inherit the
global default".

**Write body**:

```json
{
  "provider": "cloudflare",
  "client_ip_header": "CF-Connecting-IP",
  "country_header": "CF-IPCountry",
  "region_header": null,
  "origin_guard": "on",
  "origin_allow": ["1.2.3.0/24"]
}
```

`provider` is one of `direct`, `cloudflare`, `fastly`, `cloudfront`,
`bunny`, `akamai`, `azure_front_door`, `cdn77`, `aliyun`,
`aliyun_esa`, `tencent_cdn`, `edgeone`, `custom_lb`.
`origin_guard` is `inherit`, `off` or `on`. `origin_allow` is the
list of manual source ranges.

An absent field keeps the stored value; `null` means "inherit the
global default". An unknown `provider` or `origin_guard` keeps the
stored value and logs a warning naming the field. `origin_allow` is
replaced only when the body carries the list; an absent list keeps the
stored one. A value that cannot be applied safely — a **default route**
(`0.0.0.0/0` or `::/0`) or a range that is not a CIDR — keeps the
stored list whole and answers `2xx` with a warning naming the field
(issue #453). An `origin_guard` of `on` that the effective provider
and the site's manual ranges cannot support (the provider publishes no
ranges and the site has no manual ranges) keeps the stored guard and
logs a warning naming `origin_guard`; the same check applies to
`POST`/`PUT /api/v1/sites`. The write does not require the site to
exist. Unknown fields are ignored with a warning.

### `SiteOriginAllowView`

```json
{ "site_name": "example", "cidrs": ["1.2.3.0/24"] }
```

The write body is `{ "cidrs": ["…"] }` — when the list is present it
is the site's list, so an entry the body omits is **removed**. An
absent `cidrs` keeps the stored list. A **default route** —
`0.0.0.0/0` or `::/0` — or a range that is not a CIDR cannot be
applied safely: it keeps the stored list whole, logs a warning naming
the field and answers `2xx` (issue #453). The write does not require
the site to exist. Unknown fields are ignored with a warning.

### `SystemConfig`

```json
{
  "provider": "cloudflare",
  "kyno_headers_enabled": true,
  "client_ip_header": "CF-Connecting-IP",
  "client_country_header": null,
  "client_region_header": null,
  "origin_guard_enabled": false,
  "log_access_retention_days": 7,
  "log_bot_retention_days": 30,
  "log_referer_retention_days": 30,
  "log_process_retention_days": 30,
  "log_cleanup_interval_secs": 3600,
  "updated_at": "2026-01-01T00:00:00Z",
  "revision": 7,
  "synced_revision": 7
}
```

**Write body** — the write **merges** onto the stored configuration
(issue #453): a field the body carries replaces the stored one; a field
the body omits keeps the stored value. An **unknown field** is ignored
with a warning, and a **value that cannot be parsed or applied safely**
is treated like an omitted one — the stored value is kept, a warning
naming the field is logged, and the write still answers `2xx`. That
covers an unknown `provider`, a header name that is not a valid HTTP
header, a retention outside `0` … `3650` days, a cleanup interval
that is not `0` or `60` … `31536000` seconds, and enabling the
origin guard for a provider that publishes no source-IP ranges (or
switching to such a provider while the guard is on). A `provider` with
neither a stored value nor a default, or a row the database rejects,
answers `5xx`; a body that is not valid JSON answers `400
malformed_request`.

The five `log_*_retention*` fields carry the log retention (issue
#406, issue #424): how many days each of the three per-day JSONL
streams keeps (`0` = forever), how many days the gateway's own
process log (`log.file`) keeps its rolled files (`0` = forever) and
how often the cleanup worker sweeps them, in seconds (`0` = the
periodic sweep is off). They are ordinary content of the row: a
changed retention moves `revision` like any other change.

The bounds keep the values inside the `INTEGER` the row stores them in,
so a body can never write a row the node cannot read back.

**A KynoDash that does not send a field keeps the node's stored value.**
The console sends the ten fields it manages on every push and never
sends `log_process_retention_days`: that local field keeps its stored
value (say `5`) across every push instead of being reset to its default.
A console that predates issue #406 also leaves the retention fields
alone now — omitting a field no longer resets it. Unknown fields from a
newer console are ignored rather than refused, and an explicit `null`
header clears the stored header.

`revision` and `synced_revision` are the two version counters — see
[the versions](#v3--the-kynodash-owns-the-global-configuration-issue-273).

### `BadbotsSettingsView`

```json
{
  "enabled": true,
  "evidence_policy": "lenient",
  "has_abuseipdb_api_key": true,
  "has_crowdsec_api_key": false,
  "updated_at": "2026-01-01T00:00:00Z",
  "revision": 3,
  "synced_revision": 3
}
```

**Write body** — the write **merges** onto the stored configuration
(issue #453):

```json
{
  "enabled": true,
  "evidence_policy": "strict",
  "abuseipdb_api_key": "…",
  "crowdsec_api_key": null
}
```

A field the body omits keeps the stored value; an unknown
`evidence_policy` keeps the stored one and logs a warning naming the
field, and an unknown field is ignored with a warning. A credential is
`null` to **clear** it and a non-empty string to replace it; an
omitted credential — or an empty one — **keeps the stored one**. The
KynoDash cannot read a key back and could never restore one it
never saw, so `null` is the one explicit way to clear a credential. A
write that cannot produce or store the row answers `5xx`; a non-JSON
body answers `400 malformed_request`.

### `InstanceView`

```json
{
  "node_id": "gateway-01",
  "version": "0.1.0",
  "uptime_seconds": 3600,
  "dashboard_key_fingerprint": "…",
  "console_api": "https://dash.kynocdn.com/api/v1/",
  "console_enabled": true,
  "sync_epoch": "a1b2c3d4e5f60718293a4b5c6d7e8f90",
  "sync_version": "20261229-500",
  "tunnel_nodes": [
    { "name": "office", "online": true, "last_seen_at": "2026-01-01T00:00:00Z" }
  ],
  "capabilities": ["instance", "sites", "sync_state", "…"]
}
```

`node_id` is the machine's **hostname**, read at runtime (issue #364).
It replaced the `instance_id` field, which held a random value
generated on the first boot and stored in the database. The hostname
is cleaned with the tunnel's own rule — only `[A-Za-z0-9._-]`
survives, cut at 64 characters — so a node and its tun spell a host
the same way. A host that cannot name itself reports `unknown`.

The hostname **follows the machine**: a renamed host reports its new
name, and a container that is not given one reports its container id,
which changes on every restart. The KynoDash identifies a node by the
**bearer token**, not by this id — the id is what an operator reads
to tell two nodes apart, so a fleet that wants a stable name has to
set the hostname (a container's `--hostname`, a Kubernetes
`spec.hostname`).

`dashboard_key_fingerprint` is the SHA-256 hex digest of the public
key the node trusts — the KynoDash shows it so an operator can tell
at a glance which key the node has.

`console_api` is the KynoDash's API base address the node dials
out to. It replaced the old `dashboard` object: the node no longer
learns the console's address from an inbound call, and the console does
not need one — the node comes to it. It carries the built-in default
(`https://dash.kynocdn.com/api/v1/`) when the operator did not set one.

`console_enabled` says whether the **KynoDash manages this
node** (issue #423). `false` means the console is disabled: the node
issues its certificates itself and never dials the console. `true` means
the console is enabled: the node dials it, asks it for a permit before
every issuance and runs the commands it receives. The switch is not a
configuration key — the operator changes it on the node's settings
page.

`sync_epoch` and `sync_version` are the KynoDash's opaque
sync state (issue #453): the epoch (the console's 128-bit hexadecimal
database identity) and the version token (`<YYYYMMDD>-<seq>`) the node
last committed through `PUT /api/v1/sync_state`. Both are JSON strings
and are echoed **verbatim** — the node never parses, validates or
compares them. A node that holds no version reports empty strings. The
node stores both in the `api_config` singleton (`V26` migration), so
they survive a restart and a fresh database starts them empty.

**Write endpoint** — `PUT /api/v1/sync_state`:

```json
{ "sync_epoch": "a1b2c3…", "sync_version": "20261229-500" }
```

The handler reads `sync_epoch` and `sync_version` as strings, stores
them verbatim, seeds the `api_config` row when it does not exist yet,
and answers `200` with the stored pair. A missing field or non-string
value is stored as an empty string and still answers `200`; a body
that is not JSON answers `400 malformed_request`.

`capabilities` names what this node's API offers. `peer_blocks` is
among them when the node can enforce the fleet's blocks — see
[the peer blocks](#the-peer-blocks). `sync_state` is always listed:
the node accepts `PUT /api/v1/sync_state` (issue #453).

### `PeerBlockView`

One peer block the KynoDash handed down.

```json
{
  "ip": "203.0.113.7",
  "site": "example",
  "expires_at": "2026-12-28T01:35:00Z",
  "status": 429,
  "source_node": "gw-02",
  "reported_at": "2026-12-28T01:20:11Z"
}
```

| field | meaning |
| --- | --- |
| `ip` | the client address |
| `site` | the site the block applies to |
| `expires_at` | the end of the lease, RFC-3339 — never more than an hour after the node received the block |
| `status` | the verdict the reporting node gave — informational; the peer always answers `429` |
| `source_node` | the node that reported the block |
| `reported_at` | when the node received the block, RFC-3339 |

### `ProvidersView`

```json
{
  "providers": [
    {
      "key": "cloudflare",
      "label": "Cloudflare",
      "description": "…",
      "range_count": 15,
      "fetched_at": "2026-01-01T00:00:00Z",
      "status": "ok",
      "last_error": null,
      "stale": false,
      "rejections": 0
    }
  ],
  "total_guard_rejections": 0
}
```

## The certificate extension

A node the **console manages** shares its certificates with the fleet:
it asks the KynoDash for a **permit** before it issues, publishes the
result to the KynoDash's central store, and installs the certificates
the KynoDash hands down (issue #371). The node's side of it is in
[`../design/cert-central.md`](../design/cert-central.md).

The extension is **part of the protocol**: a KynoDash that serves a
cluster node implements it. The node does not negotiate it — there is
no capability handshake and no new header — so a KynoDash that does
not implement it simply refuses the endpoints below.

### The direction of the traffic

The node has **no inbound management port**. Everything the KynoDash
wants of the node travels down the existing subscription as a command
frame, and the node executes it with its own `/api/v1/` routes. The
node never serves an HTTP request from the KynoDash.

| direction | shape |
| --- | --- |
| KynoDash → node | a command frame: `PUT /api/v1/certs/{domain}` |
| node → KynoDash | an HTTP request the node makes: `POST {console_api}certs/permits` |

### The node's endpoints (the command frames' targets)

| method | path | semantics |
| --- | --- | --- |
| `GET` | `/api/v1/certs` | the certificates this node holds, paged |
| `GET` | `/api/v1/certs/{domain}` | one certificate's view |
| `GET` | `/api/v1/certs/{domain}/blob` | the blob, `text/plain` |
| `PUT` | `/api/v1/certs/{domain}` | install (overwrite) a certificate |
| `DELETE` | `/api/v1/certs/{domain}` | withdraw a certificate, idempotent |

A wildcard in the path is percent-encoded (`%2A.example.com`); the
node decodes it before it looks the certificate up. A `{domain}` that
is not filename-safe — empty, containing `/`, `\`, a control character,
whitespace or `..`, or a malformed wildcard — is refused with
`400 malformed_request` before any lookup or file access.

A certificate row stored before this rule can still be removed from the
admin UI's certificates page — that delete path removes the database row
directly — so the operator can clean up an unsafe legacy name.

`GET /api/v1/instance` reports the capability `"certs"` and the
node's `console_enabled` mode.

### `CertView`

```json
{
  "domain": "*.example.com",
  "sans": ["*.example.com", "example.com"],
  "status": "issued",
  "source": "central",
  "expires_at": "2026-12-20T12:00:00Z",
  "issued_at": 1795000000,
  "sha256": "…",
  "size": 3456
}
```

`sha256` is the digest of the blob the node holds and `size` its size
in bytes — the KynoDash compares them to tell whether the copy in its
central store is behind the one on the node. `sans`, `expires_at` and
`issued_at` are parsed by the node **out of the leaf certificate**: the
node does not take an external claim about them on trust.

`source` says where the blob came from: `acme` (the node signed it),
`manual` (the operator's own file) or `central` (the KynoDash handed
it down). It does **not** decide the renewal.

### Installing a certificate

The body of `PUT /api/v1/certs/{domain}` carries the **blob** and
nothing else:

```json
{ "blob": "-----BEGIN PRIVATE KEY-----\n…\n-----END CERTIFICATE-----" }
```

Everything else — the SAN list, the expiry, the issuance time — is
parsed out of the leaf certificate by the node.

The node validates the material before it stores anything:

| what | the answer |
| --- | --- |
| the domain is not filename-safe | `400 malformed_request` |
| the blob does not parse | `422 cert_invalid` |
| the private key does not belong to the leaf | `422 cert_invalid` |
| the leaf's SANs do not cover the name | `422 cert_invalid` |
| the certificate is expired | `422 cert_invalid` |
| the console does not manage the node | `409 cert_mode_local` |

A refused material changes **nothing** on the node: no blob, no row,
no cache invalidation. An accepted one overwrites the certificate the
node held — one fleet, one certificate — and the answer is the
certificate's view.

### The KynoDash's endpoints (the node calls them)

The node's requests carry the **same credentials** as every other
request on the channel: the node key as the bearer credential, the
timestamp and the nonce. There is no new authentication scheme.

| method | path | semantics |
| --- | --- | --- |
| `POST` | `{console_api}certs/permits` | ask for a permit to issue |
| `POST` | `{console_api}certs` | publish a signed certificate |
| `POST` | `{console_api}certs/challenges` | publish an http-01 challenge |
| `GET` | `{console_api}certs/challenges/{token}` | pull a challenge's key authorization |

#### The permit

```http
POST {console_api}certs/permits
{"domain": "*.example.com", "sha256": "9f86d0…", "expires_at": "2026-12-20T12:30:00Z"}

→ 200 {"granted": true, "permit_id": "p-42", "expires_at": "2026-12-20T12:30:00Z"}
→ 200 {"granted": false, "reason": "held_by_other", "holder": "gw-02", "retry_after_secs": 60}
```

A node that holds nothing for the identifier sends `{"domain": "*.example.com"}`
alone — the optional fields are left out, and no digest is invented.

| field | required | what it is |
| --- | --- | --- |
| `domain` | yes | the identifier the permit is asked for |
| `sha256` | no | the SHA-256 hex digest of the blob the node holds for the identifier |
| `expires_at` | no | when the leaf certificate the node holds expires, RFC-3339 |

The two optional fields describe the material the node **already holds**
for the identifier. The KynoDash compares them with its own copy
to tell a renewal from a first issuance: a node whose copy is not older
than the central one may re-issue. A node that holds nothing for the
identifier — a first issuance — sends neither field, and no digest is
ever invented.

The console does not take the node's word for it. The digest is checked
against the blob the console stores for the identifier, and `expires_at`
is only **advisory**: the console reads the expiry from its own copy of
the blob, not from the node's claim. A node that claims a far-future
expiry with a digest that does not match the central blob does not get
to decide the renewal — either its digest matches (it holds the central
material) or it does not (it holds something else, and the console
arbitrates the identifier as usual).

Both fields are **additive**: a console that ignores them behaves
exactly as before, and their absence means "the node holds nothing".

| reason | what it means |
| --- | --- |
| `held_by_other` | another node holds the permit for this identifier |
| `covered` | the central store already has a certificate that covers the name |
| `not_issuer` | the node has no `domains` row for the identifier, or the row has no `auto_issue` — it cannot sign it |
| `not_eligible` | the console does not coordinate this node — it is not in cluster mode, or it does not offer the `certs` capability |

The node checks its own rows **before** it asks, so `not_issuer` is
only reachable on a race: the console answers after the node has
already found out that it cannot sign the identifier.

The identifier is the certificate's **primary domain** — the
certificate that covers the name, not the name itself. Two nodes that
serve the same name therefore ask for the same identifier, and the
KynoDash hands out one permit. A node that does not hold the
certificate's own `domains` row cannot sign it: it does not ask for a
permit at all, and the node that does hold the row renews the
certificate.

The permit's TTL is the KynoDash's decision (an hour is a sensible
default). It exists so that an issuer that dies mid-flight does not
lock the identifier for ever — when it expires, the next applicant
takes over.

A refused permit is **not** an error: the node records it, shows it in
its activity feed and comes back on the console's own schedule — after
`retry_after_secs` when the answer carries one, and after the node's
own fallback otherwise. A node that holds a valid certificate for the
identifier is left alone: the refusal is normal operation there.

The node does not take the delay literally, so the console that writes
the answer has to know what the node does with it:

| the answer | the node comes back |
| --- | --- |
| `retry_after_secs: 60` | in 60 s |
| `retry_after_secs: 5` | in 60 s — never faster than the node's own floor |
| `retry_after_secs: 0` | after the fallback of the reason — zero is "no hint", not "come back now" |
| no `retry_after_secs` | after the fallback of the reason |
| a reason the node does not know | in 300 s |

The fallbacks are 60 s for `held_by_other`, 300 s for `covered`, 900 s
for `not_issuer` and `not_eligible`, and 300 s for a reason the node
does not know. The final delay is clamped into the node's renewal
interval: the console can neither make the node hammer it nor park it
for longer than the node's own tick.

#### The published certificate

```http
POST {console_api}certs
{"domain": "*.example.com", "blob": "<the private key PEM followed by the chain>"}
```

The KynoDash stores the blob, compares its digest with the copies the
nodes hold and hands it down to the nodes that serve the name.

#### The challenges

```http
POST {console_api}certs/challenges
{"domain": "example.com", "token": "…", "key_authorization": "…"}

GET {console_api}certs/challenges/{token}
→ 200 {"token": "…", "key_authorization": "…"}
```

An http-01 challenge has to be answered by whichever node the ACME
validator reaches. The issuer writes the challenge file **and**
publishes the challenge; a peer that has no copy of the file pulls the
answer from the KynoDash. The node looks at its **own** file first —
a hit costs no round trip and has no race.

### The new error codes

| code | HTTP | what it means |
| --- | --- | --- |
| `cert_not_found` | 404 | the node does not hold this certificate |
| `cert_invalid` | 422 | the material is not usable |
| `cert_mode_local` | 409 | the console does not manage the node and it refuses a pushed certificate |
| `cert_mode_cluster` | 409 | the console manages the node and it refuses a hand-uploaded certificate — the refusal is the admin UI's own upload form (`POST /certs/new`), not an `/api/v1/` endpoint |

## The write semantics

Every content write on the `/api/v1/` channel follows the Kyno
Console's staged sync write contract (issue #453). The console is the
single source of truth; a push is a per-node batch of content commands
that must never be refused on validation grounds. The rules:

- **Create or overwrite by natural key** — every content resource has a
  natural key: a site's `name`, a domain's `domain`, a DNS credential's
  `name`, a tunnel's `name`, an IP rule's `<scope>|<kind>|<cidr>`, and
  the site's `name` for the per-site sub-resources. A `POST` of a
  resource the node already holds overwrites it (`200`); a `PUT` of a
  resource the node does not hold creates it (`201`). A write never
  answers `409` and never `404` for existence or a missing target, and
  the per-site sub-resource writes do not require the site to exist.
- **Field resolution** — a field resolves in this order:
  1. the body carries a usable value → the stored value is overwritten;
  2. the body omits the field, or the value cannot be parsed or applied
     safely (an invalid CIDR, a default route in `origin_allow`, an
     unsafe bot id, an unparseable `expires_at`, an unknown `host_mode` /
     `provider` / `evidence_policy`, an origin guard without published or
     manual ranges, a wrong JSON type) → the stored
     value is kept and a warning naming the field is logged; a new
     resource uses the field's default;
  3. the resource as a whole cannot be produced or stored → `5xx`.
- **Unknown fields** — ignored with a warning naming the field.
- **Status codes** — a content write answers `2xx` or `5xx` only. The
  sole `4xx` is `400 malformed_request` for an empty or non-JSON body
  or a non-filename-safe domain name; `DELETE` stays idempotent and
  answers `2xx` even for a resource the node does not hold.
- **Explicit `null`** — keeps its meaning for the fields where `null`
  means "clear" or "inherit": `host_custom`, `dns_provider`,
  `challenge_kind`, the per-site provider fields, the system-config
  headers and the badbots credentials. Only an **absent** field keeps
  the stored value.
- **The two list endpoints** (`site_rate_limit_bots` and
  `site_origin_allow`) **replace** the list when the body carries it; an
  absent list keeps the stored one, and an unusable list (an unsafe bot
  id, a default route, an unparseable CIDR) keeps the stored list whole.
- **The DNS provider credentials** are keyed by their name: the name is
  the key, the write creates (`201`) or replaces (`200`), and a field
  the body omits keeps the stored value; a create needs the `kind` and
  that kind's credentials (issue #432).
- **The credentials** (`badbots_config`) — `null` clears one, a
  non-empty string replaces it, and an omitted or empty value keeps the
  stored one. A credential is write-only: the KynoDash only ever
  sees *whether* a key is configured.
- **References** — a write that names a site, DNS credential or scope
  the node does not hold is stored as given; the console orders a batch
  so the referenced resource is written first.
- **The version state** — `PUT /api/v1/sync_state` stores the console's
  epoch and version token verbatim and `GET /api/v1/instance` echoes
  them; the node never parses, validates, rewrites or compares them.

The admin UI's parsers stay the authority for what a usable value is —
`parse_site_form`, `parse_domain_form`, `parse_dns_provider_form`,
`parse_tun_form`, `parse_ip_rule_form`, `parse_policy`,
`parse_site_provider`, `parse_system_config_form_replaced`,
`parse_badbots_form_replaced`, `is_safe_bot_id`, `is_default_route` and
`normalize_cidr` — but their refusal no longer becomes a `4xx` on this
channel; it becomes "keep the stored value" (`2xx`) or, when nothing
can be written, a `5xx`. This supersedes the v3 **full replace**
semantics for writes that arrive on the `/api/v1/` channel: the console
does not send every field the node knows (for instance
`log_process_retention_days`), so an omitted field must keep the local
value instead of being reset to its default. The admin UI's own write
path is unchanged. Certificates and peer blocks keep their strict
validation and status codes: neither is part of a sync batch.

## The logs

The API returns raw log data. The KynoDash handles analysis.

| Method | Path | Response |
| --- | --- | --- |
| `GET` | `/api/v1/logs/bot/dates` | `["2026-01-02", "2026-01-01"]` — the dates a file exists for, newest first |
| `GET` | `/api/v1/logs/bot/raw?date=YYYY-MM-DD` | the raw `bot-YYYY-MM-DD.jsonl`, byte for byte, as `text/plain` |
| `GET` | `/api/v1/logs/referer/dates` | the dates with referral log files, newest first |
| `GET` | `/api/v1/logs/referer/raw?date=YYYY-MM-DD` | the raw `referer-YYYY-MM-DD.jsonl` |
| `GET` | `/api/v1/logs/access` | the in-memory access log, one JSON object per entry |
| `GET` | `/api/v1/logs/tun` | the in-memory tunnel log, one JSON object per entry, oldest first |

Each object of `/api/v1/logs/access` carries an optional `referer` key — the
`Referer` header the client sent, verbatim. The key is absent for a request
that carried no `Referer` header (issue #228). The value is the raw header,
so it may carry userinfo or query tokens: the payload is secret-bearing
material, like the rest of the access log.

Each object from `/api/v1/logs/tun` represents a tunneled request, a
tunnel-layer failure, or a tunnel node lifecycle event (issue #293).
`kind` is `request`, `error` or `event`; `error_kind` is the
machine-readable classification of a failure, and `error` is its reason. The
optional keys are **absent** when they do not apply — a lifecycle event
carries no request fields. The rows are volatile: a restart of the gateway
clears them. See [design/tun-log.md](../design/tun-log.md).

A `date` that is not `YYYY-MM-DD` is a `422 date_invalid`; a file
that does not exist is a `404 bot_log_not_found` (or
`referer_log_not_found`).

The channel treats raw log files as binary and base64-encodes them in
the result's `body` to preserve the original bytes.

## The limits

The **report** — the POST the node sends — is capped at **1 MiB**, the
same limit the inbound API put on a request body. The KynoDash
refuses a bigger one with a `413`.

A command whose **answer** is bigger than the limit — the raw log of a
busy day, say — is answered with an **error**: the node reports
`413 result_too_large` instead of the body. The KynoDash learns that
the command failed; it does not wait for an answer that never comes.
A resource that does not fit has to be fetched in pieces.

## Paging

A list that does not fit into one report has to be fetched in pieces
(see [The limits](#the-limits)). Every **list** endpoint therefore
takes two **optional** query parameters:

| parameter | meaning | accepted |
| --- | --- | --- |
| `limit` | the most entries this answer carries | a positive decimal integer |
| `offset` | the entries this answer skips | a non-negative decimal integer |

The two are independent:

```text
GET /api/v1/domains?limit=500&offset=0     → [ … 500 entries … ]
GET /api/v1/domains?limit=500&offset=500   → [ … 500 entries … ]
GET /api/v1/domains?limit=500&offset=1000  → [ … the rest … ]
GET /api/v1/domains                        → [ … all of them … ]
```

`limit` alone takes the first `limit` entries; `offset` alone skips
`offset` entries and takes the rest; together they take the entries
`offset + 1 … offset + limit`. Without either parameter the answer is
the whole list — the shape and the contents are exactly what they
were before the parameters existed.

The answer is still a **bare JSON array**: no envelope, no total, no
`Link` header. A client has read to the end when an answer carries
**fewer entries than the `limit` it asked for** — that is the only
end-of-list signal there is.

An `offset` past the end of the list is an **empty array** (`200`),
not an error: reading to the end is a normal path. A parameter that
is not a valid integer is a `422`:

| request | answer |
| --- | --- |
| `?limit=abc` | `422 limit_invalid` — `error.field` is `limit` |
| `?limit=0` | `422 limit_invalid` |
| `?limit=1.5` | `422 limit_invalid` |
| `?offset=-1` | `422 offset_invalid` — `error.field` is `offset` |

The endpoints that take the parameters are the nine list endpoints:
`/api/v1/sites`, `/api/v1/domains`, `/api/v1/dns_providers`,
`/api/v1/tun`, `/api/v1/ip_rules`, `/api/v1/site_rate_limits`,
`/api/v1/site_rate_limit_bots`, `/api/v1/site_providers` and
`/api/v1/site_origin_allow`. Every other endpoint ignores them — a
single resource is not paged, and a write does not read them.

**The order is stable.** The pages of a list follow one order, and it
is the order an unpaged read answers in:

| list | order |
| --- | --- |
| `/api/v1/sites` | `name` |
| `/api/v1/domains` | `domain` |
| `/api/v1/dns_providers` | `name` |
| `/api/v1/tun` | `name` |
| `/api/v1/ip_rules` | `scope`, `kind`, `cidr` |
| `/api/v1/site_rate_limits` | `site_name` |
| `/api/v1/site_rate_limit_bots` | `site_name`, `bot_name` |
| `/api/v1/site_providers` | `site_name` |
| `/api/v1/site_origin_allow` | `site_name` |

The orders of the first five come with the node's own query. The
per-site lists are read out of a map, so the API settles their order
by the site name before it cuts a page; the bots of a site keep the
order the node stores them in.

The order is a property of the node's **live** data: a list that
changes while it is being read is read as it is. A mirror of the node
is the state the KynoDash saw, not a snapshot.

## The runtime state

The channel's settings live in the `api_config` table, not in
`front.yml`:

| column | meaning |
| --- | --- |
| `id` | Always 1 — the table is a singleton. |
| `node_key` | The node's own key, **in cleartext**. Empty means "the node has no key yet". |
| `access_token` | The organization's enrollment token, **in cleartext**. Empty means "not configured". |
| `console_api` | The KynoDash's API base address. The column never holds an empty value: it carries the built-in default until the operator changes it (issue #423). |
| `console_enabled` | Whether the KynoDash manages this node: `0` means it does not, `1` means it does (issue #423). |
| `updated_at` | RFC-3339 timestamp of the last change. |

The id this node is known by is **not** a column: since issue #364 it
is the machine's hostname, read at runtime.

The operator sets the console switch, the access token, and the console
API address on the node's `/settings` page (the "KynoDash" tab).
The page also
shows the node id and the two credentials — **masked**: the operator
has to be able to read the node's identity and the token the
KynoDash handed them, but they must not sit on the screen for
anybody else. The mask is a display concern: the field carries the
true value and submits the true value. The page is served with
`Cache-Control: no-store`. The card also shows the state of the
connection (`Connecting`, `Online` or `Offline`, the last handshake
and the last error), and it refreshes that state on its own.

Both credential fields behave like this (issue #371):

| field | empty field | absent field |
| --- | --- | --- |
| the node key | **clears** the stored key | keeps it |
| the access token | **clears** the stored token | keeps it |

A field that carries a value replaces what is stored. The rule is the
same for both credentials: what the form says is what is stored.

**The node key's entropy is the node's own business.** The gateway
generates the key the first time the channel needs it — 32 bytes of
cryptographic randomness, base64url without padding — and keeps it.
The operator may **replace** it in the settings page, and the panel
carries a **rotate** button for the common case. A rotation needs an
access token: the KynoDash enrols the new key with it, and without
one the node would be locked out of its own channel with no way back.

A node key that is **cleared** is not filled in again behind the
operator's back: the channel generates the next one when it dials, and
it enrols itself with the access token under the same hostname — so
the KynoDash sees a new node identity.

**The console switch decides whether the node dials at all.** A node
the console does not manage (`console_enabled = 0`) never dials it, not
even with credentials in its row: it issues its certificates itself and
has no fleet to share them with. A node the console manages
(`console_enabled = 1`) dials and needs an access token — it is the
enrolment credential, and a node without one cannot register itself.

The lifecycle of the key — and of the channel itself — is in
[`../design/dashboard-channel.md`](../design/dashboard-channel.md).

**The access token's entropy is the KynoDash's responsibility.** It
must be at least 128 bits of random data, generated by the KynoDash
for the organisation and handed to the operator.

Both are stored in cleartext because the node has to present them, and
they travel in request headers — so a database dump carries live
credentials.

There is **no switch**: the API is always on. The channel dials when
the console manages the node and there is an access token **or** a node
key; a node with neither simply does not dial the console, and the
gateway serves the traffic as usual. A node the console does not
manage never dials, whatever its row carries.

## The versions

### v1 — the inbound listener (issue #185, superseded)

The first version of the API was an **inbound** HTTP listener
(`api.listen` in `front.yml`, default `0.0.0.0:9443`) that the KynoDash
called with `GET /api/v1/…`. Every request carried a bearer token, a
timestamp, a nonce and an **Ed25519** signature over the canonical
string, and the node verified it against the compiled-in key.

That model does not work for the fleet this project serves: a gateway
behind a NAT — or on a private network — is not reachable on a
management port, and exposing the admin port to the internet is not an
acceptable default. Hence v2.

### v2 — the outbound channel (issue #262)

What changed:

| | v1 | v2 |
| --- | --- | --- |
| direction | the KynoDash calls the node | the node calls the KynoDash |
| listener | `api.listen` in `front.yml` | none |
| node's signature | — | HMAC-SHA256 under the token |
| the KynoDash's signature | Ed25519 | Ed25519 |
| canonical prefix | `PANGOLIN-API-V1` | `PANGOLIN-API-V2` |
| the token | stored as a digest | stored in cleartext (the node signs with it) |
| the switch | `api_config.enabled` | none |
| `GET /api/v1/instance` | reported the KynoDash's address | reports the KynoDash API base address |

The **resource shapes, the error envelope, the write semantics and the
validators did not change** — a KynoDash that knows the v1 resources
knows the v2 ones. What changed is the transport, and the two
signatures that go with it.

### v3 — the KynoDash owns the global configuration (issue #273)

The two global singletons — `system_config` and `badbots_config` —
have **two** writers: the node's own admin UI and the KynoDash. Both
wrote the same row, and both **merged**: a field the body did not
mention kept the stored value. So each of the two writers changed half
of the row, neither knew what the final state was, and the KynoDash
could not tell a clean node from a drifted one — there was no version
number on the row to compare.

v3 makes the KynoDash the **single source of truth** for the two
singletons:

| | v2 | v3 |
| --- | --- | --- |
| canonical prefix | `PANGOLIN-API-V2` | `PANGOLIN-API-V3` |
| `PUT /api/v1/system_config` | merge | **full replace** |
| `PUT /api/v1/badbots_config` | merge | **full replace** |
| the version counters | — | `revision`, `synced_revision` on both singletons |

Everything else is unchanged: the error envelope, the validators and
the exceptions (a site's `enabled`, the site's sub-objects) are the
same as in v2, and the only shape change is the two counters the two
singletons now carry.

> Issue #453 later superseded the v3 **full replace** rule on the
> `/api/v1/` channel: an absent or unusable field keeps the stored
> value and the two singletons **merge** again on this channel; the
> admin UI's own write path is unchanged. See
> [the staged sync write contract](#the-staged-sync-write-contract-issue-453)
> and [The write semantics](#the-write-semantics).

#### The write semantics changed in v3

In v3 a `PUT` of a global singleton was a **replace** (superseded
by issue #453, which merges again on the `/api/v1/` channel): the body
was the desired state, and a field the body omitted was cleared or
fell back to its default.

| resource | field | the body omits it → |
| --- | --- | --- |
| `system_config` | `provider` | refused in v3; issue #453 keeps the stored provider |
| | `kyno_headers_enabled` | `true` |
| | `origin_guard_enabled` | `false` |
| | `client_ip_header`, `client_country_header`, `client_region_header` | cleared |
| | `log_access_retention_days` | `7` (issue #406) |
| | `log_bot_retention_days` | `30` (issue #406) |
| | `log_referer_retention_days` | `30` (issue #406) |
| | `log_process_retention_days` | `30` (issue #424) |
| | `log_cleanup_interval_secs` | `3600` (issue #406) |
| `badbots_config` | `enabled` | `true` |
| | `evidence_policy` | `lenient` |
| | `abuseipdb_api_key`, `crowdsec_api_key` | **the stored key is kept** |

The credentials are the exception. A credential is write-only: the
KynoDash only ever sees *whether* a key is configured, so it could
never restore a key it has not read. "Omitted" therefore keeps the
stored key, `null` clears it and a non-empty string replaces it —
exactly as in v2.

**A KynoDash written against v2 must not be used against a v3 node.**
Under v2 a body that changed one field left the others alone; under v3
the same body clears them. The prefix is what makes the mismatch
visible instead of silent: both sides build the canonical string with
the version line, so a v2 KynoDash's signature does not verify against
a v3 node — the channel fails at the signature instead of quietly
overwriting a configuration the KynoDash never asked for.

#### The two version counters

Every answer about a global singleton carries two numbers:

| number | who moves it | what it means |
| --- | --- | --- |
| `revision` | the node, **only when the content really changes** | the version of the row the node holds |
| `synced_revision` | the KynoDash's writes | the value `revision` had when the KynoDash's last write landed |

`revision == synced_revision` means the row still holds what the
KynoDash pushed — **for the fields the KynoDash manages**. The
credentials are the exception: the KynoDash cannot read a key back,
so a key the operator rotated locally survives every sync. The two
numbers differ once something changed the row locally — a **drift**.
`synced_revision = 0` means "never synchronised".

The KynoDash's rule is one line: **read the two numbers; if they
differ, push the whole desired configuration again.** The node answers
the push with `synced_revision` aligned to `revision`, so the row is
clean afterwards. No field-level diff is needed — under the replace
semantics "what I push is what you get" for every field the KynoDash
manages.

The node does **not** push a drift notification of its own: the
KynoDash reads the two numbers in the `GET` answer, and one more
upstream channel would buy nothing.

A **local** write — the operator saving the settings form — moves
`revision` and leaves `synced_revision` alone. The settings page shows
both numbers and says that the KynoDash's next sync will overwrite the
local change, so the operator is not surprised by it.

### v4 — the node enrols itself (issue #366)

The KynoDash changed its protocol: the node now holds **its own**
identity on the channel and enrols itself with an organisation's
access token. The node's requests are no longer signed, and the
endpoints were renamed.

| | v3 | v4 |
| --- | --- | --- |
| endpoints | `GET {console_api}join`, `POST {console_api}report` | `GET {console_api}connect`, `POST {console_api}result` |
| canonical prefix | `PANGOLIN-API-V3` | `PANGOLIN-API-V4` |
| the node's credential | a shared token, signed with HMAC-SHA256 | the **node key**, presented as the bearer credential |
| the node's signature | `X-Pangolin-Node-Sig` | — gone |
| enrolment | the operator pasted the KynoDash's token into the panel | the node presents the organisation's **access token** and the KynoDash registers the node key |
| the old shared token | the node's credential | dropped — the KynoDash does not know it any more |
| the KynoDash's signature | Ed25519 | Ed25519 |
| the dial address | `https`, or `http` on the loopback | `http` or `https`, any host |

What did **not** change: the resource shapes, the error envelope, the
write semantics, the validators, the command frames and the result
frames. A KynoDash that knows the v3 resources knows the v4 ones.

**A KynoDash written against v3 must not be used against a v4 node.**
The prefix is what makes the mismatch visible instead of silent: the
KynoDash signs its answers with the v3 prefix and the node verifies
them against the v4 one, so the handshake fails at the signature
instead of the two sides talking past each other. The endpoints were
renamed as well, so a v3 KynoDash does not even find the v4 ones.

The node's **enrolment** is a state the KynoDash owns and the node
does not: the node sends its node key and its access token on every
connect request, and the KynoDash decides whether the key is known.
The node keeps no state of its own about it — see
[the credentials](#the-credentials).

#### The staged sync write contract (issue #453)

The KynoDash's rollout model became staged: content changes are
collected in the console and pushed to a node only on an explicit
trigger, as one atomic per-node batch of commands followed by a version
commit. The node's content write contract now matches it; **the protocol
version does not move** (the canonical prefix stays `PANGOLIN-API-V4`),
because the changes are backward compatible with a console that predates
the staged model:

- every content write **overwrites by natural key**: `POST` of an
  existing resource replaces it and `PUT` of a missing resource creates
  it; no content write answers `409` or `404`;
- content writes answer `2xx` or `5xx` only — the sole `4xx` is
  `400 malformed_request` for an empty or non-JSON body or a
  non-filename-safe domain name; unknown fields are ignored, and an
  absent or unusable field keeps the stored value and logs a warning
  naming the field;
- `PUT /api/v1/sync_state` stores the console's `sync_epoch` and
  `sync_version` verbatim, and `GET /api/v1/instance` reports both as
  strings (empty on a fresh database) and lists `sync_state` in
  `capabilities`;
- the `V26` migration adds `sync_epoch` and `sync_version` to the
  `api_config` singleton; `upsert_api_config` leaves the pair alone;
- the per-site sub-resource writes (`site_rate_limits`,
  `site_rate_limit_bots`, `site_providers`, `site_origin_allow`) no
  longer require the site to exist, and a reference to a site, DNS
  credential or scope the node does not hold is stored as given;
- the two singletons `system_config` and `badbots_config` **merge** on
  this channel again: an absent field keeps the stored value (superseding
  the v3 full replace for `/api/v1/` writes; the admin UI's own forms
  are unchanged).

The certificate endpoints and `POST /api/v1/peer_blocks` /
`DELETE /api/v1/peer_blocks/{site}/{ip}` keep their validation and status
codes — neither is part of a sync batch.

### v5 — the KynoFront rebrand

The product, the canonical prefix and the channel headers were
renamed. The shape of the canonical string, the endpoints, the
resource shapes and the write semantics did not change.

| | v4 | v5 |
| --- | --- | --- |
| canonical prefix | `PANGOLIN-API-V4` | `KYNOFRONT-API-V5` |
| node timestamp | `X-Pangolin-Node-Ts` | `Kyno-Node-Ts` |
| node nonce | `X-Pangolin-Node-Nonce` | `Kyno-Node-Nonce` |
| access token | `X-Pangolin-Access-Token` | `Kyno-Access-Token` |
| node hostname | `X-Pangolin-Node-Hostname` | `Kyno-Node-Hostname` |
| KynoDash timestamp | `X-Pangolin-Dashboard-Ts` | `Kyno-Dash-Ts` |
| KynoDash nonce | `X-Pangolin-Dashboard-Nonce` | `Kyno-Dash-Nonce` |
| KynoDash signature | `X-Pangolin-Dashboard-Sig` | `Kyno-Dash-Sig` |
| `system_config` switch | `pgl_headers_enabled` | `kyno_headers_enabled` |

**A KynoDash written against v4 must not be used against a v5 node.**
The prefix is what makes the mismatch visible: the KynoDash signs
its answers with the v4 prefix and the node verifies them against
the v5 one, so the handshake fails at the signature. The header
names changed as well, so a v4 KynoDash does not find the v5 ones.
The node and the KynoDash have to be shipped together.

### The upgrades

#### A breaking shape change that did not move the version (issue #364)

`GET /api/v1/instance` reports the node's id under **`node_id`** now;
the `instance_id` field is **gone**. The value is the machine's
hostname instead of a random id generated on the first boot, so a
renamed host reports its new name.

This is a **breaking change** to the resource shape: a KynoDash that
reads `instance_id` has to read `node_id` instead. There is no
transition alias — the old field is not published any more, and the
KynoDash has to be released alongside the node.

The **protocol version does not move**: the canonical string covers
the *request*, and this change touches the *answer*. The signatures
still verify, so a node and a KynoDash that have not been upgraded
together still talk to each other — the KynoDash simply reads a
field that is no longer there.

The `V19` migration drops the `api_config.instance_id` column. The
row's `token`, `dash_api` and `updated_at` are untouched. There is no
downgrade path: the column is gone, and the previous release selects
it — a rollback has to restore the database from a backup.

#### A breaking shape change that did not move the version (issue #423)

`GET /api/v1/instance` reports the console's address under
**`console_api`** now; the `dash_api` field is **gone**. The field
that said whether the node was in the cluster mode is
**`console_enabled`** now; `is_cluster` is **gone**.

This is a **breaking change** to the resource shape: a console that
reads `dash_api` or `is_cluster` has to read `console_api` and
`console_enabled` instead. There is no transition alias — the old
fields are not published any more, and the console has to be released
alongside the node.

The **protocol version does not move**: the canonical string covers
the *request*, and this change touches the *answer*. The signatures
still verify, so a node and a console that have not been upgraded
together still talk to each other — the console simply reads a field
that is no longer there.

The `V24` migration renames the two columns in place:
`api_config.is_cluster` becomes `console_enabled` and
`api_config.dash_api` becomes `console_api`. It also writes the
built-in console address into every row that carries none, so the
column never holds an empty value. There is no downgrade path: the
previous release selects the old columns, so a rollback has to restore
the database from a backup.

#### The DNS provider credentials are keyed by their name (issue #432)

`POST /api/v1/dns_providers` and `PUT /api/v1/dns_providers/{name}`
answer `201` or `200` now — never `409 dns_provider_exists` and never
`404 dns_provider_not_found`. A write matches the stored credential by
the name it carries and creates it (`201`) or replaces it (`200`); a
replacement keeps every field the body omits.

**The protocol version does not move.** The change is a **widening**:
the two answers that used to be errors are successes now, and a Kyno
Console reads the status code, not the error code. A console that read
the `409` as "the write already landed" keeps working, and one that
read the `404` as a failure stops failing. The request shape, the
canonical string and the signature are untouched.

The `DELETE` answers `200` as it always did, and it now unlinks the
domains that referenced the credential in the same transaction — the
same rule the admin UI's own delete applies.

#### The console's staged sync write contract (issue #453)

Content writes on `/api/v1/` now overwrite by natural key and answer
`2xx` or `5xx` only (except `400 malformed_request` for a non-JSON
body or a non-filename-safe domain name); unknown fields are ignored and
absent or unusable fields keep the stored value. `PUT /api/v1/sync_state` and the `sync_epoch` /
`sync_version` fields of `GET /api/v1/instance` carry the console's
version state.

**The protocol version does not move.** The changes are compatible with a
console that predates the staged model: it ignores unknown fields in the
instance answer and tolerates `2xx` (`200`/`201`) on content writes.
The `V26` migration adds the two `api_config` columns with an empty
default, so an upgraded node starts at version 0 and the console pushes
its full content on the next trigger. The node stores the epoch and the
version token verbatim and never parses, validates, rewrites or compares
them.

#### Additive changes that did not move the version

The certificate extension (issue #371) is additive: five endpoints
(`/api/v1/certs…`), one capability (`"certs"`) and one field
(`InstanceView.console_enabled`) on the node's side; four endpoints on the
KynoDash's side. The canonical string, the signature and the
handshake did not move — the new endpoints are ordinary requests on
the ordinary channel.

**`TunView` gained four keys (issue #285).** `last_error`,
`last_error_kind`, `last_error_at` and `last_error_transport` are
always present and `null` when the gateway has never refused the tun.
No existing key changed type or meaning and nothing in the signing
protocol changed, so the version stays at **v3**: a KynoDash that
ignores the four keys keeps working, and one that reads them needs no
new signature. The `V18` migration adds the columns behind them.

#### To v5 (the KynoFront rebrand)

The node and the KynoDash have to be upgraded together. After the
upgrade:

- the canonical prefix is `KYNOFRONT-API-V5` (it was `PANGOLIN-API-V4`);
- the channel headers are `Kyno-Node-Ts`, `Kyno-Node-Nonce`,
  `Kyno-Access-Token`, `Kyno-Node-Hostname`, `Kyno-Dash-Ts`,
  `Kyno-Dash-Nonce` and `Kyno-Dash-Sig` (they were the `X-Pangolin-*`
  names);
- `GET`/`PUT /api/v1/system_config` use `kyno_headers_enabled`
  (the field was `pgl_headers_enabled`).

The `V27` migration renames the stored column. There is no alias
for the old field: a v4 KynoDash cannot complete the v5 handshake.

**There is no downgrade path** for the protocol: a v4 peer and a v5
peer do not interoperate.

#### To v4 (issue #366)

The `V20` migration **drops** `api_config.token` and adds
`api_config.node_key` and `api_config.access_token`.

The old shared token is **not** carried over. The KynoDash does not
know it any more — it was the secret of the v3 channel — and a node
that presented it would be refused with `invalid_token`. That would
be worse than useless: the node key cannot be cleared through the
settings page, so the node would be stuck with a credential nobody
accepts.

An upgraded node therefore needs the **access token** pasted into the
"KynoDash" panel once — the same single value a new node needs. The
node then makes its own key and enrols itself with it.

Nothing else has to be done on the node.

**There is no downgrade path**: the previous release selects `token`,
which no longer exists. A rollback has to restore the database from a
backup.

#### To v3 (issue #273)

The `V17` migration adds `revision` and `synced_revision` to the two
global singletons. The seeded rows read `revision = 1` and
`synced_revision = 0`, so the two differ: an upgraded node tells the
KynoDash that it has to push its desired state once — which it needs
anyway, because the write semantics changed with it.

Nothing else has to be done on the node. On the KynoDash side the
canonical prefix becomes `PANGOLIN-API-V3` and the two `PUT`s become
replaces.

#### To v2 (issue #262)

The `V16` migration rewrites the `api_config` table. The old
`token_hash` was a one-way hash of the token, so the token **cannot**
be recovered from it: after the upgrade the node has no token and does
not dial the KynoDash until the KynoDash hands the operator a fresh
one and the operator pastes it into the "KynoDash" panel.

The `api.listen` configuration key is **gone** — a configuration that
still carries an `api:` section is ignored, and the gateway binds no
port for the KynoDash.

The error code `api_disabled` is gone with the switch.

## The onboarding guide

This section is for the KynoDash side: how to bring a node onto the
channel, how to check what it sends, how to sign what you send back
and what to do when something is refused. The sections above are the
specification; the guide only says how to *use* it. When the two
disagree, the specification wins.

### Onboarding a node

Two sides meet here: the **node** (the gateway) and the **KynoDash**
(the central product). The node dials **out**, so there is nothing to
open on the node — no management port, and no `api.listen` key: that
key is gone since the outbound channel (issue #262).

**On the node**, the operator opens the node's `/settings` page and
fills in the "KynoDash" tab:

| field | editable | what it is |
| --- | --- | --- |
| the KynoDash's API base address | yes | where the node dials. `http` or `https`, any host. An empty value means the built-in default is in force. |
| the **access token** | yes | the organisation's enrolment token. Shown in cleartext: an empty field **clears** the stored token, a form that does not carry the field keeps it. |
| the **node key** | yes | the node's own identity on the channel. Shown in cleartext: an empty field **keeps** the stored key, a form that does not carry the field keeps it. Fill in a different one to change the node's identity. |
| the node id | no | the id the node is known by in the KynoDash: the machine's hostname, read at runtime. |

The card also shows whether the channel is up (the last handshake, the
last error). The state behind it is the `api_config` table — a
singleton row — so everything is changed from that one tab and nothing
has to be restarted.

One exception: the row itself is seeded on the **first boot** of the
gateway. A node whose database predates the channel has no row yet,
and its card says so instead of accepting the credentials; the operator
has to restart the gateway once, and the row appears.

**On the KynoDash**, three things have to exist before a node can
connect:

| thing | who makes it |
| --- | --- |
| the **access token** | the KynoDash generates it for the organisation — at least 128 bits of random data — and hands it to the operator, who pastes it into the panel. It must be visible ASCII without spaces: it travels in a header. |
| the **node key** | the **node** makes it: 32 bytes of cryptographic randomness, base64url without padding. The KynoDash only records it. The operator does not type one — the node key is the node's identity, and the operator may only rotate it (issue #368). |
| the **Ed25519 seed** | the KynoDash's own private key — 32 bytes. The node never has it: the node trusts the **public** key compiled into the binary (`crates/api/src/dash.pub`). |

The last one is the trap worth knowing before the first handshake: the
node's trust anchor is **compiled in**. A KynoDash whose key does not
match the shipped `crates/api/src/dash.pub` cannot talk to the
node at all — every handshake fails. Changing that key means a new
release of the node.

**What the operator has to fill in is one value**: the access token.
Everything else the node does by itself — it makes its node key the
first time the channel needs it, and it presents both on every connect
request. A node that is already known to the KynoDash (it carries a
node key the KynoDash has seen) is let through without the access
token being looked at.

The operator may **rotate** the node key — that is the one thing they
may do with it. A rotation needs an access token: the KynoDash
enrols the new key with it, and a node without one could not be
enrolled again.

The access token's entropy is the KynoDash's responsibility. The node
stores it as it is — it has to present it — and it travels in a request
header, inside the TLS session. A database dump of a node therefore
carries a live credential.

### Signing a request

**Only the KynoDash signs.** The node's requests carry no signature:
the node key travels in clear in the `Authorization` header, so a
signature under the same key would say nothing the bearer does not.

The KynoDash signs its answers over the canonical string of the
request it is answering:

```text
canonical(method, path, ts, nonce, bearer, body) =
    "KYNOFRONT-API-V5\n"
  + upper(method) + "\n"
  + path + "\n"
  + ts + "\n"
  + nonce + "\n"
  + lower_hex(sha256(bearer)) + "\n"
  + lower_hex(sha256(body)) + "\n"
```

Every line ends with `\n` — **the last one included**. `path` is the
request target as it goes on the wire: query string included, not
percent-decoded. `bearer` is the node key the request presented.

The **KynoDash** signs its answers with its own key:

```text
signature = base64url_no_pad(ed25519_sign(key = key_from_seed(seed), message = canonical))
```

#### Three notes for a Go implementation

1. **`base64.RawURLEncoding`** — not `base64.URLEncoding` and not
   `base64.StdEncoding`. The protocol uses base64url **without
   padding**: `URLEncoding` appends `=`, and `StdEncoding` produces
   `+` and `/`. Neither is accepted — the signature does not verify.

2. **`ed25519.NewKeyFromSeed(seed)`** — the KynoDash's key comes from
   a **32-byte seed**, not from a private-key file. The seed is the
   32 bytes `ed25519.NewKeyFromSeed` takes; `ed25519.PrivateKey` is
   the 64-byte `seed || public` form, and handing that to
   `NewKeyFromSeed` panics. The argument order of `ed25519.Sign` is
   the other way round from most libraries:
   `ed25519.Sign(privateKey, message)`.

3. **Sign the bytes that go on the wire.** The request target is
   signed as it is sent. In Go, `url.URL.String()` is the *absolute*
   URL — it adds the scheme and the host and re-escapes the path — so
   it is **not** the request target; the target that goes into the
   request line is `url.URL.RequestURI()`. Build the target **once**,
   sign that exact string and send the same string: never sign one
   form and send another.

### The reference client

`crates/api/src/client.rs` is the reference implementation of the
node's side — the KynoDash side mirrors it, and the end-to-end suite
drives it, so the two cannot drift apart silently.

| symbol | what it is |
| --- | --- |
| `NodeClient::new(node_key)` | the node's client. It refuses a node key an `Authorization` header could not carry, so a bad key fails at construction instead of on the first request. |
| `NodeClient::node_key()` | the key the client authenticates with. |
| `NodeClient::nonce()` | a fresh nonce: 16 random bytes as 32 lower-case hex characters. |
| `NodeClient::get(path)` | a `GET` — a `NodeRequest`. |
| `NodeClient::post(path, body)` | a `POST` — a `NodeRequest`. |
| `NodeClient::request(method, path, body, ts, nonce)` | a request with **any** method and a pinned timestamp and nonce. |

The request carries exactly three headers: `Authorization`, the
timestamp and the nonce. The two enrolment headers — the access token
and the hostname — are added by the caller, because they belong to the
**connect** request alone.

The client does not open a socket: it hands the caller a
`NodeRequest` — the method, the target, the headers and the body —
and the transport is the caller's business. That is why the crate
carries no HTTP client dependency.

**The KynoDash's side is no longer in this repository.** The checks
the KynoDash runs — the headers, the timestamp window, the identity
and the replay check — belong to the KynoDash product, and a second
copy of them here would be a second source of truth that drifts from
the real one. The end-to-end suite's mock KynoDash
(`tests/src/mock_dashboard.rs`) is the executable copy the node is
tested against.

The Ed25519 half lives in `crates/api/src/protocol/signature.rs`:
`sign_with_seed(&[u8; 32], message)` and `public_key_from_seed(&[u8; 32])`.
The public key the node trusts is the compiled-in
`crates/api/src/dash.pub`.

There is **no** sample key pair in the repository — the KynoDash's
key pair is not in the repository at all, and the end-to-end suite
verifies the KynoDash's signature with a **mock** verifier (issue
#262): a build with the `test-dashboard-key` feature accepts one
sentinel signature and refuses every other one. So there is nothing to
copy for a local run; the seed is the KynoDash's to keep.

### A walkthrough

The whole loop, from the KynoDash's side.

**1 — the node dials out.** It opens the subscription:

```http
GET /api/v1/connect HTTP/1.1
Host: dash.example.com
Authorization: Bearer <node key>
Kyno-Node-Ts: 1700000000
Kyno-Node-Nonce: 0123456789abcdef0123456789abcdef
Kyno-Access-Token: <the organisation's access token>
Kyno-Node-Hostname: gateway-01
Accept: text/event-stream
```

**2 — the KynoDash verifies it,** cheapest check first:

| # | check | failure |
| --- | --- | --- |
| 1 | the three headers are present and well-formed | `400 malformed_request` |
| 2 | `\|now - ts\| ≤ 300` | `401 timestamp_out_of_window` |
| 3 | the node key is known — or the access token enrols it | `401 invalid_token` / `401 invalid_access_token` |
| 4 | the nonce was not used inside the window | `401 replayed_nonce` |

**3 — the KynoDash answers with the handshake,** three headers that
prove it holds the private key:

```http
HTTP/1.1 200 OK
Content-Type: text/event-stream
Kyno-Dash-Ts: 1700000001
Kyno-Dash-Nonce: 0123456789abcdef0123456789abcdef
Kyno-Dash-Sig: <base64url(ed25519 signature)>
```

The signature covers the canonical string of the **connect** request,
with the KynoDash's own timestamp and the node's nonce echoed back:

```text
KYNOFRONT-API-V5\n
GET\n
/api/v1/connect\n
{the console's ts}\n
{node's nonce}\n
{sha256_hex(node key)}\n
{sha256_hex("")}\n
```

The node refuses the subscription unless the echoed nonce is the nonce
it just sent, the timestamp is inside ±300 s and the signature
verifies against the compiled-in key.

**4 — the KynoDash sends a command** down the subscription, one
`data:` frame per command:

```text
data: {"id":"c-42","method":"GET","path":"/api/v1/sites","body":null}
```

The node runs it through the very same router the REST API used — the
resource shapes, the error envelope, the write semantics and the
validators are unchanged — and answers a command that is not inside
`/api/v1/` with the namespace's `404`.

**5 — the node reports the result:**

```json
{ "id": "c-42", "status": 200, "headers": { "content-type": "application/json" }, "body": "eyJ…" }
```

The KynoDash correlates the result with the command by `id`. A command
the KynoDash retried — because its answer did not arrive — is
executed **again**: a content write overwrites by natural key and answers
`2xx`, so the retry is idempotent and the first write is not undone.

### Troubleshooting

Every code of [the error envelope](#the-error-envelope), with what it
looks like, what causes it and what to do about it.

| code | symptom | cause | what to do |
| --- | --- | --- | --- |
| `malformed_request` | the request is refused before it is authenticated | a header is missing or malformed — the timestamp is not a number, the nonce is not 32 hex characters, the `Authorization` header is not a bearer token — the body is not valid JSON, or a domain is not filename-safe | check the three headers against the table in "The connect request"; the body has to be JSON the KynoDash can parse, and a domain must be a single filename-safe name (no separator, control character, whitespace or `..`) |
| `unauthorized` | the request is refused and no other code explains why | the catch-all for an authentication failure | check the node key; one of the codes below says more |
| `timestamp_out_of_window` | every request is refused, a fresh one too | the node's clock is more than 300 s away from the KynoDash's | sync the node's clock (NTP); the window is ±300 s |
| `invalid_token` | the request is refused although the timestamp is fine | the node key is not known to the KynoDash, and no access token came with the request | the node was never enrolled, or its record was deleted: hand the operator the organisation's access token and paste it into the "KynoDash" panel, or paste a node key the KynoDash knows |
| `invalid_access_token` | the request is refused although the timestamp is fine | the access token is not the organisation's — it was rotated, revoked, or never valid | hand the operator a fresh access token and paste it into the "KynoDash" panel |
| `replayed_nonce` | a retry is refused while a fresh request passes | the nonce was already used inside the window | a fresh nonce per request — 16 random bytes as 32 hex characters — and never reuse one |
| `not_found` | the command is answered with a `404` | no such endpoint; a target outside `/api/v1/` is refused here too | check the namespace — the admin UI's own routes are not reachable through the channel |
| `<resource>_not_found` | a read is answered with a `404` and a specific code | the resource does not exist — e.g. `site_not_found` | read the node's state first; content writes never answer `404` |
| `peer_block_invalid`, `cert_invalid` | a peer-block or certificate write is refused with a `422` | the entry or certificate material failed validation | these endpoints keep strict validation; content writes never answer `422` |
| `cert_mode_local`, `cert_mode_cluster` | a certificate write is refused with a `409` | the certificate mode does not allow the write | content writes never answer `409` |
| `internal_error` | the write is refused with a `500` | the resource could not be produced or stored — e.g. missing natural key or required field | the node's log has the details; the write did **not** happen — retry later |

### Integration notes

Nine things that are easy to get wrong when a KynoDash drives a
node for the first time.

1. **`DELETE` is idempotent.** `DELETE /api/v1/sites/{name}` on a site
   that does not exist is a success, not a `404`. The KynoDash can
   delete without reading first.

2. **Content writes overwrite by natural key and keep stored values.**
   `POST` overwrites an existing resource and `PUT` creates a missing
   one; neither answers `409` or `404`. A field the body carries
   replaces the stored one; a field the body omits, or a value that
   cannot be parsed or applied safely, keeps the stored value and logs a
   warning naming the field; unknown fields are ignored. A content
   write answers `2xx` or `5xx` only, except `400 malformed_request` for
   a non-JSON body or a non-filename-safe domain name. See
   [The write semantics](#the-write-semantics).

3. **The result is capped at 1 MiB.** The result the node sends back
   may not be bigger than that. A command whose *answer* does not fit
   — the raw log of a busy day, say — comes back as an **error**:
   `413 result_too_large`. The KynoDash learns that the command
   failed instead of waiting for an answer that never comes, so a
   resource that does not fit has to be fetched in pieces.

4. **Every write reloads the indexes.** Each write calls
   `reload_indexes()`, so the next proxied request sees the change. A
   KynoDash that writes in a loop pays the reload on every write.

5. **The log endpoints serve raw content.** The analysis belongs to
   the KynoDash: `/api/v1/logs/bot/raw` is the
   `bot-YYYY-MM-DD.jsonl` byte for byte, and `/api/v1/logs/access` is
   the in-memory ring buffer. The node neither aggregates nor counts
   nor classifies.

6. **Credentials are never echoed.** A read answers `has_api_token`,
   `has_token`, `has_abuseipdb_api_key` — booleans, not the secret.
   The tunnel token comes back **exactly once**: in the answer of the
   `POST` that created the tunnel and of the `PUT` that rotated it.
   Keep it — the KynoDash cannot read it back.

7. **Clock skew is the only symptom.** A node whose clock drifted out
   of the ±300 s window is refused with `timestamp_out_of_window` and
   nothing else: no retry hint, no different code. Sync the clock
   before looking anywhere else.

8. **A nonce is used once.** 32 hex characters — 16 random bytes —
   and a fresh one per request. The KynoDash remembers the nonces it
   has answered for **twice** the window (600 s), so a reused nonce is
   refused for longer than the window it was sent in.

9. **The node key is the identity; the access token is the door.**
   A node the KynoDash already knows is let through on its node key
   alone — the access token is not even looked at. A node it does not
   know is enrolled by the access token, and the key it presented
   becomes its identity from then on. Deleting a node's record in the
   KynoDash is what makes it a new node again: the next connect
   enrols it afresh, under a new key, and the old record stays in the
   the KynoDash's list until an operator removes it.

### Versioning

`/api/v1/` is a **published contract**. The KynoDash is a separate
product; it may run a different version than the node, and the two
have to keep talking. So:

- changing the **signing protocol**, the **error codes** or the
  **resource shapes** is a **breaking change**: it needs a version
  bump and a migration note, and the node and the KynoDash have to be
  shipped together;
- changing a **message**, the **order of the fields** or a field that
  is not part of a resource's shape is not;
- the **canonical prefix** names the protocol version, so an old
  client cannot produce a new string by accident;
- the **KynoDash's public key** is compiled into the binary
  (`crates/api/src/dash.pub`): changing it means a new release of
  the node.

[The versions](#the-versions) says which versions have shipped and
what changed between them; the rules above decide whether the next
change needs one.

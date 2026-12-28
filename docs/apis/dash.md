# The management API (`/api/v1/`)

The management API lets an optional KynoCDN Console manage a fleet of
Pangolin gateways. It is separate from each gateway's local admin UI.

- **Direction:** The gateway opens an outbound subscription to the
  KynoCDN Console and executes commands it receives on that subscription
  (issue #262). It exposes no management port and can connect from a
  private network or behind NAT.
- **Namespace:** `/api/v1/`. Commands outside this namespace return
  `404`; the admin UI's routes are not reachable through the channel.
- **Authentication:** Each side authenticates separately from the admin UI.
  The node presents its **node key** as the bearer credential, and the
  KynoCDN Console signs every response with its Ed25519 key.
- **Transport:** With HTTPS, the node verifies the KynoCDN Console's certificate
  against the system trust store. Verification cannot be disabled.
  The address may also use `http`; see
  [the channel](#the-channel).

This document is the KynoCDN Console integration specification. The reference
client is in `crates/api/src/client.rs`. The end-to-end suite
(`tests/src/api_e2e.rs`) verifies the contract against a mock KynoCDN Console.

**The protocol version is v4.** The v4 protocol is a **breaking
change**: it renames the endpoints, removes signatures from node
requests, and uses an access token to enroll the node.
A v3 KynoCDN Console and a v4 node do not interoperate — see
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
- [The managed release](#the-managed-release)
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

The channel uses two endpoints relative to the KynoCDN Console API base
address, which defaults to `https://dash.kynocdn.com/api/v1/`:

| Endpoint | Direction | Purpose |
| --- | --- | --- |
| `GET {console_api}connect` | node → KynoCDN Console | the **subscription**: an SSE stream of commands |
| `POST {console_api}result` | node → KynoCDN Console | the **result** of one command |

The base address ends with a slash; a base without one is normalized
(`{base}/connect`, not `{base}connect` replacing the last segment).

The address must be an absolute `http` or `https` URL. HTTP is
supported for self-hosted deployments and test environments without TLS.
Other URL schemes are rejected.

**The cost of a plain-HTTP address**: the node key and the access
token travel in clear text on such a link, so a third party on the
path can read them and impersonate the node. **The command stream is
in clear text too**: the frames the KynoCDN Console pushes down the
subscription carry no signature of their own — the handshake
authenticates the *answer's headers*, not the frames that follow — so
an on-path attacker can also inject commands and read every result
the node posts back. Production deployments should use HTTPS, or
terminate TLS in a reverse proxy in front of the KynoCDN Console.

The admin UI warns when the KynoCDN Console address uses HTTP and is not local.

The gateway does not listen for KynoCDN Console connections. The command channel
does not share the admin UI's cookies, session, or CSRF tokens.

### The connect request

```http
GET /api/v1/connect HTTP/1.1
Authorization: Bearer <node key>
X-Pangolin-Node-Ts: <unix seconds>
X-Pangolin-Node-Nonce: <32 hex characters>
X-Pangolin-Access-Token: <the organisation's access token>
X-Pangolin-Node-Hostname: <the node's hostname>
Accept: text/event-stream
```

| header | value |
| --- | --- |
| `Authorization` | `Bearer` followed by the node's **node key**. The scheme is case-insensitive; the key must not be empty and must be visible ASCII — it travels in this header. |
| `X-Pangolin-Node-Ts` | The request's Unix timestamp in seconds, decimal. |
| `X-Pangolin-Node-Nonce` | 32 hex characters (16 random bytes). A nonce is used **once**. |
| `X-Pangolin-Access-Token` | The organization's **enrollment token**. Optional: the node sends it on every connect request while it is configured. The KynoCDN Console uses it only for unrecognized node keys. |
| `X-Pangolin-Node-Hostname` | The node's hostname — readable information only. It takes part in no check. |
| `Accept` | `text/event-stream`. |

The node signs **nothing**: there is no signature header any more. The
node key travels in clear inside the bearer credential, so a signature
under the same key would say nothing the bearer does not.

### The result request

```http
POST /api/v1/result HTTP/1.1
Authorization: Bearer <node key>
X-Pangolin-Node-Ts: <unix seconds>
X-Pangolin-Node-Nonce: <32 hex characters>
Content-Type: application/json

{"id":"c-42","status":200,"headers":{"content-type":"application/json"},"body":"eyJ…"}
```

The three credentials are the same. The access token and the hostname
are **not** on the result request: the access token belongs to the
connect request, and the hostname is not a credential at all.

The KynoCDN Console answers `200` when it has taken the result, and a
non-`2xx` status when it has not. A result the KynoCDN Console refused stays
in the node's queue and is reported again after a backoff.

## The canonical string

The canonical string is the byte-level contract of the **KynoCDN Console's**
signature. Every line is terminated by a `\n` — **the last one
included** — so no field can contain a newline and no two different
requests share a canonical string.

```text
PANGOLIN-API-V4\n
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
PANGOLIN-API-V4\n
GET\n
/api/v1/connect\n
1700000000\n
0123456789abcdef0123456789abcdef\n
2bb80d537b1da3e38bd30361aa855686bde0eacd7162fef6a25fe97bf527a25b\n
e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855\n
```

(The seven lines above are one line each; the example is wrapped for
readability.)

**The KynoCDN Console signs its answers over the same string** — the method
and path of the request it is answering, its own timestamp, and the
node's nonce echoed back. The node verifies it.

## The credentials

There are **two** credentials on the node's side, and they have
different jobs:

| credential | who makes it | what it is |
| --- | --- | --- |
| **node key** | the **node** | the node's identity on the channel and its credential: 32 bytes of cryptographic randomness, base64url without padding (43 characters). It travels in the `Authorization` header of every request. The KynoCDN Console only **records** it — it never generates it and never hands it down. |
| **access token** | the **KynoCDN Console** | The organization's enrollment token. The node sends it on the connect request, and the KynoCDN Console registers the node key from `Authorization`. |

Enrollment works as follows:

```
the node's connect request
├─ Bearer is a node key the KynoCDN Console knows ──► an existing node: let it through
└─ Bearer is unknown
   ├─ X-Pangolin-Access-Token present and equal to the organisation's token
   │  ──► register the Bearer as a new node key, let it through
   ├─ X-Pangolin-Access-Token present but not equal ──► 401 invalid_access_token
   └─ no X-Pangolin-Access-Token ──► 401 invalid_token
```

The node sends **both** on every connect request and keeps **no state**
about whether it is enrolled: the KynoCDN Console decides. An already-enrolled
node does not depend on the access token any more — the organisation's
token may be rotated or revoked without affecting the nodes that are
already known.

The KynoCDN Console's key is **compiled into the binary**
(`crates/api/src/console.pub`). There is no runtime path that reads
a key file and no configuration knob that replaces it — changing the
the KynoCDN Console's key means a new release. The node publishes the key's
fingerprint (the SHA-256 hex digest of the raw public key) in
`GET /api/v1/instance`, so an operator can see which key the node
trusts.

The KynoCDN Console checks the node's request with four checks, cheapest
first:

| # | check | failure |
| --- | --- | --- |
| 1 | the three headers are present and well-formed | `400 malformed_request` |
| 2 | `\|now - ts\| ≤ 300` | `401 timestamp_out_of_window` |
| 3 | the node key is known — or the access token enrols it | `401 invalid_token` / `401 invalid_access_token` |
| 4 | the nonce was not used inside the window | `401 replayed_nonce` |

The node's own view of a refusal is written down in the node's log and
on the settings page in the **node's own words** — the KynoCDN Console's
`message` is never echoed back, because it is third-party text and a
credential must not reach the log:

| `error.code` | what the node writes down |
| --- | --- |
| `invalid_access_token` | the KynoCDN Console refused the access token — it was rotated, revoked or never valid; update it on the settings page |
| `invalid_token` | the KynoCDN Console does not know this node key — the node was never enrolled, or its record was deleted |
| `timestamp_out_of_window` | the KynoCDN Console refused the request: this machine's clock is more than five minutes off |
| anything else | the KynoCDN Console refused the connect request: `{status} ({code})` |

## The handshake

The KynoCDN Console answers the `connect` request with the three headers that
prove it holds the KynoCDN Console's private key:

```http
HTTP/1.1 200 OK
Content-Type: text/event-stream
X-Pangolin-Dashboard-Ts: <unix seconds>
X-Pangolin-Dashboard-Nonce: <the node's nonce, echoed>
X-Pangolin-Dashboard-Sig: <base64url(ed25519 signature)>
```

The node refuses the subscription unless **all** of the following
hold:

1. the echoed nonce is **the nonce the node just sent**;
2. the timestamp is inside the ±300 s window;
3. the signature verifies against the compiled-in key.

The signature covers the canonical string of the **connect request**,
with the KynoCDN Console's own timestamp and the echoed nonce:

```text
PANGOLIN-API-V4\n
GET\n
/api/v1/connect\n
{the console's ts}\n
{node's nonce}\n
{sha256_hex(node key)}\n
{sha256_hex("")}\n
```

The nonce is the replay protection: the node generates a **fresh** one
for every request, and the answer has to echo exactly that one — so a
captured answer from an earlier attempt cannot pass. The KynoCDN Console
mirrors the rule on its side: it remembers the nonces it has already
answered and refuses a request that reuses one.

A refused handshake is not fatal: the node backs off and tries again.

## The commands and the results

The subscription is a plain [Server-Sent Events](https://html.spec.whatwg.org/multipage/server-sent-events.html)
stream. The KynoCDN Console sends one `data:` frame per command:

```json
{ "id": "c-42", "method": "GET", "path": "/api/v1/sites", "body": null }
```

| field | meaning |
| --- | --- |
| `id` | The KynoCDN Console's id for this command. The node carries it back verbatim. |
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

The KynoCDN Console correlates the result with the command by `id`. A command
the KynoCDN Console retried — because its answer did not arrive — is
executed **again**: the second answer is the resource's own conflict
(`409 site_exists`), and the first write is not undone. The KynoCDN Console
treats the conflict as "the write happened".

## The error envelope

Every failure answers with the same shape:

```json
{ "error": { "code": "site_not_found", "message": "no site named 'x'", "field": null } }
```

- `code` is **stable** and machine-readable — a KynoCDN Console branches on
  it, never on the message.
- `message` is for the operator's log.
- `field` names the offending input when there is one, `null`
  otherwise.

| code | HTTP | meaning |
| --- | --- | --- |
| `malformed_request` | 400 | a header is missing or malformed, or the body is not valid JSON |
| `unauthorized` | 401 | the catch-all for an authentication failure |
| `timestamp_out_of_window` | 401 | the timestamp is outside the ±300 s window |
| `invalid_token` | 401 | the node key is not known |
| `invalid_access_token` | 401 | the access token is not known, or was rotated or revoked |
| `replayed_nonce` | 401 | the nonce was already used inside the window |
| `not_found` | 404 | no such endpoint |
| `<resource>_not_found` | 404 | no such resource (e.g. `site_not_found`) |
| `<resource>_exists` | 409 | the resource already exists (e.g. `site_exists`) |
| `<field>_invalid` | 422 | a field failed validation (e.g. `backend_invalid`) |
| `cidr_default_route` | 422 | a source range is a default route (`0.0.0.0/0`, `::/0`) — it matches every address, so it is refused |
| `internal_error` | 500 | something the API did not expect |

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
| `POST` | `/api/v1/sites` | full replace |
| `PUT` | `/api/v1/sites/{name}` | full replace |
| `DELETE` | `/api/v1/sites/{name}` | idempotent |
| `POST` | `/api/v1/domains` | full replace |
| `PUT` | `/api/v1/domains/{domain}` | full replace |
| `DELETE` | `/api/v1/domains/{domain}` | idempotent |
| `POST` | `/api/v1/dns_providers` | **create or replace**, keyed by the name |
| `PUT` | `/api/v1/dns_providers/{name}` | **create or replace**, keyed by the name |
| `DELETE` | `/api/v1/dns_providers/{name}` | idempotent (unlinks the domains) |
| `POST` | `/api/v1/tun` | full replace |
| `PUT` | `/api/v1/tun/{name}` | full replace |
| `DELETE` | `/api/v1/tun/{name}` | idempotent |
| `POST` | `/api/v1/ip_rules` | full replace |
| `DELETE` | `/api/v1/ip_rules/{id}` | idempotent |
| `PUT` | `/api/v1/site_rate_limits/{site}` | full replace |
| `DELETE` | `/api/v1/site_rate_limits/{site}` | idempotent |
| `PUT` | `/api/v1/site_rate_limit_bots/{site}` | **replace** |
| `PUT` | `/api/v1/site_providers/{site}` | full replace |
| `DELETE` | `/api/v1/site_providers/{site}` | idempotent |
| `PUT` | `/api/v1/site_origin_allow/{site}` | **replace** |
| `PUT` | `/api/v1/system_config` | full replace (issue #273) |
| `PUT` | `/api/v1/badbots_config` | full replace (issue #273) |
| `PUT` | `/api/v1/certs/{domain}` | install (overwrite) a certificate |
| `DELETE` | `/api/v1/certs/{domain}` | idempotent |
| `POST` | `/api/v1/peer_blocks` | **batch upsert** — only the entries in the body are touched |
| `DELETE` | `/api/v1/peer_blocks/{site}/{ip}` | idempotent |
| `POST` | `/api/v1/reload` | — |

Every write reloads the in-memory indexes, so the next proxied
request sees the change — exactly like the admin UI's form
submissions.

## The peer blocks

A **peer block** is a block the KynoCDN Console handed down: "this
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
X-Pangolin-Node-Ts: <unix seconds>
X-Pangolin-Node-Nonce: <32 hex characters>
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

## The managed release

The **managed release** is the takeover: the KynoCDN Console publishes a
version onto the node, and the node applies it as a whole instead of
writing the live resources one by one. The **model** — who decides what,
which phases a release goes through, what happens when one of them fails
— is in [the managed-release design
document](../design/managed-release.md). This section is the **wire
contract**.

The feature is **additive**: the release endpoints below
`/api/v1/`, one capability and one contract version. The canonical string, the
signature, the handshake, the command frames, the result frames and the
error envelope do not move. The protocol version stays at **v4**.

### The capability and the contract

| | |
| --- | --- |
| the capability | `managed_release` |
| the contract version | `managed_release/1` |
| the header | `X-Pangolin-Dashboard-Capabilities` |

The console declares what it has in the **response headers** of the
connect request:

```http
X-Pangolin-Dashboard-Capabilities: managed_release/1
```

The value is a comma-separated list of `name/version` entries. A
missing header, an unreadable header and a header that names another
version of the capability all mean the same thing: **the peer does not
have it**.

**Both sides have to have it.** The node refuses every release frame
with `409 peer_capability_missing`, and the console does not publish to
a node that did not declare the capability. A node without it is not
"the old protocol" — it is a peer that cannot be published to.

The header is **not** covered by the Ed25519 signature: the signature
covers the canonical string of the connect request, and the header
rides on the response's headers. It carries the trust of the channel —
the same trust the command frames carry — so a production deployment
has to use HTTPS (see [the channel](#the-channel)). **Stripping the
header only closes the release management; it opens nothing.** This
document does not claim that the header is signed.

The node declares its own capabilities in `instance.capabilities`
(issue #446).

### The endpoints

They are all **additions** below `/api/v1/`, and all of them are
targets of the command frames the console pushes down the subscription.
The node's router does not answer them yet (issue #442).

| method | path | what it does |
| --- | --- | --- |
| `GET` | `/api/v1/release` | the **status query** — the only authoritative answer about the node |
| `POST` | `/api/v1/release/bind` | the takeover: the node allocates a new binding epoch |
| `GET` | `/api/v1/release/snapshot` | pins a snapshot and answers its chunk list |
| `GET` | `/api/v1/release/snapshot?snapshot=<id>&chunk=<k>` | one chunk of the snapshot |
| `POST` | `/api/v1/release/candidates` | starts a release — a full one or a delta |
| `PUT` | `/api/v1/release/candidates/{id}/chunks/{index}` | one chunk of the release payload |
| `POST` | `/api/v1/release/candidates/{id}/authorize` | the authorization of the release |
| `DELETE` | `/api/v1/release/candidates/{id}` | cancels a release that has not taken effect |

The **release of the binding** is a **local** action — the operator on
the node (issue #447). The channel offers no endpoint for it; the
consequences of a local release are in the boundary table below.

### The status query

`GET /api/v1/release` is the **only authoritative answer** about the
node. It has to be answerable in **every** phase — while a release is
being switched in as well — and it has to stay far below 1 MiB: a
fixed-size object and a bounded array.

```json
{
  "contract": "managed_release/1",
  "binding": { "epoch": 3, "state": "bound" },
  "peer": { "contract": "managed_release/1" },
  "limits": { "max_frame_bytes": 1048576, "max_chunk_bytes": 524288,
              "max_release_bytes": 67108864, "max_chunk_count": 4096 },
  "current_version": "2026-12-28.1",
  "last_known_good_version": "2026-12-27.4",
  "candidate": { "release_id": "r-9", "target_version": "2026-12-28.2",
                 "base_version": "2026-12-28.1", "phase": "staging",
                 "chunk_count": 4, "chunks_received": 2, "missing_chunks": [1, 3],
                 "authorized": false },
  "error": { "code": "chunk_digest_mismatch", "message": "…", "field": "chunks[1]" }
}
```

| field | meaning |
| --- | --- |
| `contract` | the contract the node speaks |
| `binding.epoch` | the node's own, persisted counter for the binding. The binding and the release of the binding each advance it by one; only the epoch the node is at is accepted. |
| `binding.state` | `bound` or `unbound` |
| `peer.contract` | the contract the peer declared — `null` when it declared none |
| `limits` | the limits the node advertises. The console splits the payload according to these. |
| `current_version` | the version in force — `null` before the first release |
| `last_known_good_version` | the last version that applied and verified |
| `candidate` | the release the node is holding, if any |
| `error` | the failure the node ran into |

The `target_version` is an **opaque string**: the node compares it for
equality and never orders it. Its length and its character set are
bounded.

The `missing_chunks` array is a list of **indices**. Its length is
bounded by `max_chunk_count`, and that bound is what keeps the answer
below 1 MiB.

### The frames

Every frame carries the `contract` and the `epoch` it was issued
under.

**The bind** — `POST /api/v1/release/bind`:

```json
{ "contract": "managed_release/1", "epoch": 2 }
```

The node allocates the **new** binding epoch and answers with it. A
console that binds with an epoch the node does not hold is refused with
`409 binding_epoch_mismatch`.

**The begin** — `POST /api/v1/release/candidates`:

```json
{ "contract": "managed_release/1", "epoch": 3,
  "release_id": "r-9", "target_version": "2026-12-28.2",
  "base_version": "2026-12-28.1",
  "chunk_count": 4, "payload_bytes": 1048576, "payload_digest": "sha256:…",
  "manifest": [ { "kind": "site", "key": "example", "op": "set", "digest": "sha256:…" } ],
  "timeouts": { "chunk_idle_secs": 300, "apply_secs": 30, "verify_secs": 60 } }
```

| field | meaning |
| --- | --- |
| `epoch` | the binding epoch the frame was issued under |
| `release_id` | the console's id for this release |
| `target_version` | the version the release publishes — opaque |
| `base_version` | the version the release builds on. **Absent means a full release.** |
| `chunk_count` | the number of chunks the payload is split into |
| `payload_bytes` | the size of the assembled payload |
| `payload_digest` | the digest of the assembled payload |
| `manifest` | the resources the release carries |
| `timeouts` | what the console proposes. The node clamps it silently. |

The ids of the release — `release_id`, `target_version` and
`base_version` — are at most **256 bytes** long, are not empty
and carry no control character. A release that breaks the rule is
refused with `422 candidate_invalid`.

A manifest entry's `op` is `set` or `delete`. **A full release only
allows `set`** — a resource the full release does not name is removed
by the switch — while a delta may carry both.

**The chunk** — `PUT /api/v1/release/candidates/{id}/chunks/{index}`:

```json
{ "contract": "managed_release/1", "epoch": 3, "release_id": "r-9",
  "index": 1, "chunk_count": 4, "digest": "sha256:…", "payload": "…" }
```

The `payload` is **base64** — the bytes of the payload are arbitrary,
and the frame is UTF-8. The chunks are assembled as a **set**: they may
arrive in any order, and the same chunk may arrive twice. The `index`
is in `[0, chunk_count)`.

**The authorization** — `POST /api/v1/release/candidates/{id}/authorize`:

```json
{ "contract": "managed_release/1", "epoch": 3, "release_id": "r-9",
  "target_version": "2026-12-28.2", "manifest_digest": "sha256:…",
  "issued_at": 1796000000, "expires_at": 1796003600 }
```

The authorization **binds the manifest and the version**: an
authorization that names another one does not apply. The frame answers
with the facts at once — the phase is `applying` — and the terminal
state is observed through the status query: the command frames run one
after another, and the switch does not fit into an answer. A resend of
the same authorization is a **fact query**: it never publishes a second
time.

**The cancel** — `DELETE /api/v1/release/candidates/{id}`:

```json
{ "contract": "managed_release/1", "epoch": 3 }
```

The cancel is idempotent, and it is refused with
`409 release_not_cancellable` for a release that is already being
switched in.

### The payload

The chunks carry the **canonical JSON** of the payload document:

```json
{
  "contract": "managed_release/1",
  "entries": [
    { "kind": "site", "key": "example", "op": "set",
      "resource": { "backend": "http://127.0.0.1:3000", "enabled": true },
      "secrets": { "api_token": "keep" } }
  ]
}
```

The `resource` is the **configuration** of the resource — its own
shape, without the runtime state, without the node's timestamps and
without ids. The `secrets` map carries the credentials: `keep` (the
default), `null` (clear it) or a value (replace it).

A value that reads `keep` itself needs the unambiguous spelling:
`{"replace": "keep"}`. The bare string `keep` is the directive to
keep the node's own material, and the node always writes a value as
the object.

### The digests

There are **two levels**, and they cover different things:

| digest | covers | where |
| --- | --- | --- |
| the **transport digest** | the bytes that arrived | the `digest` of a chunk |
| the **manifest digest** | the canonical JSON of a resource | the `digest` of a manifest entry |

The **canonical JSON** is the JSON whose keys are sorted by code point,
without whitespace, in UTF-8. The managed resources carry no number
with a fraction, so the spelling of a number is unambiguous.

A digest is `sha256:` and the lower-case hex of the SHA-256 — `64
characters. The digest of a whole manifest is the digest of the
canonical JSON of the manifest array; the authorization binds it.

The digest of the **assembled payload** covers the whole payload, the
credentials included. The digest of a **resource** covers its
configuration only — the credentials travel beside it, and a snapshot
reports only whether a credential is configured (`has_*`).

After the assembly the node checks the payload against the manifest:
the size, the payload digest, the digest of every resource, the shape
of every resource and the references of every resource. A payload that
does not check out **rejects** the candidate — the version in force is
not touched.

### The snapshot

`GET /api/v1/release/snapshot` pins a snapshot: the node computes the
**digest of the whole snapshot** and answers the chunk list. The
snapshot is the node's current managed configuration **without the
credentials** — a credential is a `has_*` boolean and never a value.

The node recomputes the snapshot on demand and keeps **nothing**: a
restart is safe, and a snapshot id that is not the current one is
refused with `409 snapshot_stale` — the console pins a new one.

The node splits the snapshot into chunks of at most
`max_chunk_bytes` — the size it advertises. A chunk size of zero
is refused: it would be a pin the console can never fetch.

### The managed scope

The eleven managed kinds and the four states of a field — omitted,
`null`, a value, and the `secrets` directive — are in [the
managed-release design
document](../design/managed-release.md#the-managed-scope). The
certificates, the peer blocks, the provider registry, the logs, the
channel credentials, the process configuration, the sessions and the
statistics are **not** managed.

### The boundary behaviour

| situation | the node answers |
| --- | --- |
| the same `release_id` with the same manifest and the same plan, again | the facts — a resend never publishes twice |
| the same `release_id` with another manifest, another version or another plan | `409 release_id_conflict` |
| a chunk twice, the same one | accepted — the chunks are a set |
| a chunk at an index that holds another one | `409 chunk_conflict`, the candidate does not move |
| a chunk is missing | the candidate does not reach `staged`; the status reports the missing indices; the staging window runs out and the candidate `expired` |
| the staging window runs out | the candidate `expired` — a chunk or an authorization that arrives afterwards is `409 step_timeout` |
| a release of no chunks, or a payload that does not fit the chunks it declares | `422 candidate_invalid` / `422 chunk_count_mismatch` — the begin frame is refused |
| the epoch is stale or ahead | `409 binding_epoch_mismatch`, nothing changes |
| the node is not bound | `409 not_bound` |
| a delta without a baseline | `409 delta_without_baseline` |
| a delta on another version | `409 base_mismatch` |
| a release while one is going on | `409 release_in_progress` |
| an unknown `release_id` | `404 release_unknown` |
| the authorization is expired, or binds another manifest or version | `409 authorization_expired` / `409 authorization_mismatch` — the release does not execute |
| the last chunk is there and the authorization is valid | **it applies itself** — no local approval, no second confirmation |
| a cancel while the release is applying | `409 release_not_cancellable`; the release carries on |
| a cancel that was accepted | the candidate is `cancelled`; a chunk that arrives afterwards is `409 release_cancelled` |
| a chunk or an authorization for a release that is in force, refused or failed | `409 release_applied` / `release_rejected` / `release_failed` |
| a missing reference, an unknown kind of resource, an illegal field | `422 missing_reference` / `unknown_resource_kind` / `candidate_invalid`, the candidate is `rejected` |
| the switch or the verification fails | the candidate is `failed` and the version in force falls back to the last known good one |
| the connection drops and no new frame arrives | the binding and the candidate do not move; the console reads the status and continues with the missing chunks |
| the peer does not declare the capability | `409 peer_capability_missing` for every release frame; a candidate that is already authorized and complete carries on |
| an ordinary resource write on a bound node | `409 takeover_bound` — the release is the only way in |
| the operator releases the binding locally | the epoch moves on, the node is `unbound`, the candidate is void, the last working business stays |

The limits, the over-limit answers and the timeouts are in [the
managed-release design
document](../design/managed-release.md#the-limits).

### The error codes

The **envelope does not change**: it is still
`{ "error": { "code", "message", "field" } }`, and it carries **no**
`category` key. The categories below are a table in this document: the
console decides what to do by the category, and the `code` is stable
and machine-readable.

| category | the codes |
| --- | --- |
| rebind | `not_bound`, `binding_epoch_mismatch` |
| start the release again | `release_in_progress`, `release_cancelled`, `release_unknown`, `release_not_cancellable`, `release_id_conflict`, `snapshot_stale`, `base_mismatch`, `delta_without_baseline` |
| the release is over | `release_applied`, `release_rejected`, `release_failed` |
| authorize again | `authorization_expired`, `authorization_mismatch` |
| resend the same frame | `step_timeout` |
| contract error — do not retry | `contract_unsupported`, `chunk_digest_mismatch`, `payload_digest_mismatch`, `manifest_digest_mismatch`, `chunk_conflict`, `chunk_index_out_of_range`, `chunk_count_mismatch`, `chunk_too_large`, `release_too_large`, `manifest_incomplete`, `unknown_resource_kind`, `missing_reference`, `candidate_invalid` |
| the peer does not have it | `peer_capability_missing` |
| the node is taken over | `takeover_bound` |

The `message` is **safe**: it carries no secret, no path and no
configuration value. The `field` names the offending piece — a chunk
(`chunks[1]`) or a resource (`site:example.provider`).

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

`enabled` is the one flag that keeps the stored value when the body
omits it: a body that only changes the backend must not switch a
paused site back on. On create, an omitted `enabled` means `true`.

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
| `kind` | **refused** — `422 dns_provider_invalid` | the stored kind |
| `enabled` | `true` | the stored value |
| `api_token` (Cloudflare) | **refused** — `422 dns_provider_invalid` | the stored secret |
| `access_key_id`, `access_key_secret` (Aliyun) | **refused** — `422 dns_provider_invalid` | the stored values |
| `region` (Aliyun) | `cn-hangzhou` | the stored region |
| `secret_id`, `secret_key` (Tencent) | **refused** — `422 dns_provider_invalid` | the stored values |

An empty string counts as an omitted field: it keeps the stored value.
A write that changes the `kind` needs the credentials of the **new**
kind — the stored blob belongs to the stored one.

The two writes never answer `409 dns_provider_exists` and never
`404 dns_provider_not_found`: a credential is written by its name, and
the name decides whether the write creates it or replaces it. The read
`GET /api/v1/dns_providers/{name}` still answers `404
dns_provider_not_found` for a credential the node does not hold.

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
`YYYY-MM-DDTHH:MM` (UTC). A token the body omits keeps the stored
one; on create, one is generated.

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

**Write body** — the same fields, all optional. The object replaces the
stored policy as a whole, so an omitted field falls back to its
default (not to the stored value).

### `SiteRateLimitBotsView`

```json
{ "site_name": "example", "bots": ["ccbot", "gptbot"] }
```

The bots are the known-bot ids that are **not** exempt from the
site's rate limits. The write body is `{ "bots": ["…"] }` — the list
is the site's list, so an entry the body omits is **removed**.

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

A **default route** in `origin_allow` — `0.0.0.0/0` or `::/0` — is
refused with `422 cidr_default_route` and the field `origin_allow`:
it matches every address, so it is not a range but "allow the whole
internet", and the origin protection allowlist must never include one.
`PUT /api/v1/site_origin_allow/{site}` refuses the same value with
the **same code** and the field `cidrs` — the code is the branch key
a KynoCDN Console acts on, the field names the input of the request that
carried it.

A range that is not a CIDR at all is refused too — `422
provider_invalid` here, `422 cidr_invalid` on the
`site_origin_allow` endpoint. That difference predates the default
route rule and is kept as it is: both are a `422` on the same
field's worth of input, and the message says which.

### `SiteOriginAllowView`

```json
{ "site_name": "example", "cidrs": ["1.2.3.0/24"] }
```

The write body is `{ "cidrs": ["…"] }` — the list is the site's list,
so an entry the body omits is **removed**.

A **default route** — `0.0.0.0/0` or `::/0` — is refused with `422
cidr_default_route` and the field `cidrs`: it matches every address,
so it is not a range but "allow the whole internet", and the origin
guard's allowlist must never hold one. `PUT
/api/v1/site_providers/{site}` refuses the same value with the same
code and the field `origin_allow`.

### `SystemConfig`

```json
{
  "provider": "cloudflare",
  "pgl_headers_enabled": true,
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

**Write body** — the write **replaces** the stored configuration: the
body is the desired state, and a field the body omits is cleared or
falls back to its default. `provider` is the one field with no
default: the enum has no "unset" member, so a body without one is
refused with `422 system_config_invalid`.

The five `log_*_retention*` fields carry the log retention (issue
#406, issue #424): how many days each of the three per-day JSONL
streams keeps (`0` = forever), how many days the gateway's own
process log (`log.file`) keeps its rolled files (`0` = forever) and
how often the cleanup worker sweeps them, in seconds (`0` = the
periodic sweep is off). They are ordinary content of the row: a
changed retention moves `revision` like any other change.

The node checks the ranges before it writes: a retention is `0` …
`3650` days and the cleanup interval is `0` or `60` …
`31536000` seconds. A value outside them is refused with
`422 system_config_invalid` — the row keeps its old value. The bounds
also keep the values inside the `INTEGER` the row stores them in, so
a body can never write a row the node cannot read back.

**A KynoCDN Console that does not send the fields resets them.** The
replace semantics apply to them like every other field of the row, so
a KynoCDN Console that predates issue #406 — one that never learned the
fields — puts the node back to `7` / `30` / `30` / `30` / `3600` with
every push. A KynoCDN Console that manages the retention sends all five
fields on every push.

**The KynoCDN Console pushes the four fields only to a node that knows them.**
The `GET` answer is how it finds out: a node whose
`GET /api/v1/system_config` does not carry `log_access_retention_days`
is a node that predates issue #406, and pushing the field to it is
refused — the body carries a field the node does not know, and the
node answers `400 malformed_request`. The KynoCDN Console reads the node's
capabilities from the answer and leaves the field out of the push for
a node that does not carry it.

`revision` and `synced_revision` are the two version counters — see
[the versions](#v3--the-kynocdn-console-owns-the-global-configuration-issue-273).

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

**Write body** — the write **replaces** the stored configuration:

```json
{
  "enabled": true,
  "evidence_policy": "strict",
  "abuseipdb_api_key": "…",
  "crowdsec_api_key": null
}
```

A credential is `null` to **clear** it and a non-empty string to
replace it; an omitted credential — or an empty one — **keeps the stored
one**. The credential is the one exception to the replace semantics,
because the KynoCDN Console cannot read a key back and could never restore
one it never saw: "omitted" must not wipe a credential the KynoCDN Console
does not even know about.

### `InstanceView`

```json
{
  "node_id": "gateway-01",
  "version": "0.1.0",
  "uptime_seconds": 3600,
  "dashboard_key_fingerprint": "…",
  "console_api": "https://dash.kynocdn.com/api/v1/",
  "console_enabled": true,
  "tunnel_nodes": [
    { "name": "office", "online": true, "last_seen_at": "2026-01-01T00:00:00Z" }
  ],
  "capabilities": ["instance", "sites", "…"]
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
which changes on every restart. The KynoCDN Console identifies a node by the
**bearer token**, not by this id — the id is what an operator reads
to tell two nodes apart, so a fleet that wants a stable name has to
set the hostname (a container's `--hostname`, a Kubernetes
`spec.hostname`).

`dashboard_key_fingerprint` is the SHA-256 hex digest of the public
key the node trusts — the KynoCDN Console shows it so an operator can tell
at a glance which key the node has.

`console_api` is the KynoCDN Console's API base address the node dials
out to. It replaced the old `dashboard` object: the node no longer
learns the console's address from an inbound call, and the console does
not need one — the node comes to it. It carries the built-in default
(`https://dash.kynocdn.com/api/v1/`) when the operator did not set one.

`console_enabled` says whether the **KynoCDN Console manages this
node** (issue #423). `false` means the console is disabled: the node
issues its certificates itself and never dials the console. `true` means
the console is enabled: the node dials it, asks it for a permit before
every issuance and runs the commands it receives. The switch is not a
configuration key — the operator changes it on the node's settings
page.

`capabilities` names what this node's API offers. `peer_blocks` is
among them when the node can enforce the fleet's blocks — see
[the peer blocks](#the-peer-blocks).

### `PeerBlockView`

One peer block the KynoCDN Console handed down.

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
it asks the KynoCDN Console for a **permit** before it issues, publishes the
result to the KynoCDN Console's central store, and installs the certificates
the KynoCDN Console hands down (issue #371). The node's side of it is in
[`../design/cert-central.md`](../design/cert-central.md).

The extension is **part of the protocol**: a KynoCDN Console that serves a
cluster node implements it. The node does not negotiate it — there is
no capability handshake and no new header — so a KynoCDN Console that does
not implement it simply refuses the endpoints below.

### The direction of the traffic

The node has **no inbound management port**. Everything the KynoCDN Console
wants of the node travels down the existing subscription as a command
frame, and the node executes it with its own `/api/v1/` routes. The
node never serves an HTTP request from the KynoCDN Console.

| direction | shape |
| --- | --- |
| KynoCDN Console → node | a command frame: `PUT /api/v1/certs/{domain}` |
| node → KynoCDN Console | an HTTP request the node makes: `POST {console_api}certs/permits` |

### The node's endpoints (the command frames' targets)

| method | path | semantics |
| --- | --- | --- |
| `GET` | `/api/v1/certs` | the certificates this node holds, paged |
| `GET` | `/api/v1/certs/{domain}` | one certificate's view |
| `GET` | `/api/v1/certs/{domain}/blob` | the blob, `text/plain` |
| `PUT` | `/api/v1/certs/{domain}` | install (overwrite) a certificate |
| `DELETE` | `/api/v1/certs/{domain}` | withdraw a certificate, idempotent |

A wildcard in the path is percent-encoded (`%2A.example.com`); the
node decodes it before it looks the certificate up.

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
in bytes — the KynoCDN Console compares them to tell whether the copy in its
central store is behind the one on the node. `sans`, `expires_at` and
`issued_at` are parsed by the node **out of the leaf certificate**: the
node does not take an external claim about them on trust.

`source` says where the blob came from: `acme` (the node signed it),
`manual` (the operator's own file) or `central` (the KynoCDN Console handed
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
| the blob does not parse | `422 cert_invalid` |
| the private key does not belong to the leaf | `422 cert_invalid` |
| the leaf's SANs do not cover the name | `422 cert_invalid` |
| the certificate is expired | `422 cert_invalid` |
| the console does not manage the node | `409 cert_mode_local` |

A refused material changes **nothing** on the node: no blob, no row,
no cache invalidation. An accepted one overwrites the certificate the
node held — one fleet, one certificate — and the answer is the
certificate's view.

### The KynoCDN Console's endpoints (the node calls them)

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
for the identifier. The KynoCDN Console compares them with its own copy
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
KynoCDN Console hands out one permit. A node that does not hold the
certificate's own `domains` row cannot sign it: it does not ask for a
permit at all, and the node that does hold the row renews the
certificate.

The permit's TTL is the KynoCDN Console's decision (an hour is a sensible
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

The KynoCDN Console stores the blob, compares its digest with the copies the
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
answer from the KynoCDN Console. The node looks at its **own** file first —
a hit costs no round trip and has no race.

### The new error codes

| code | HTTP | what it means |
| --- | --- | --- |
| `cert_not_found` | 404 | the node does not hold this certificate |
| `cert_invalid` | 422 | the material is not usable |
| `cert_mode_local` | 409 | the console does not manage the node and it refuses a pushed certificate |
| `cert_mode_cluster` | 409 | the console manages the node and it refuses a hand-uploaded certificate — the refusal is the admin UI's own upload form (`POST /certs/new`), not an `/api/v1/` endpoint |

## The write semantics

Three rules, and the resource decides which one applies:

- **replace** — the body is the final set. An entry the body omits is
  **removed**. `site_rate_limit_bots` and `site_origin_allow`.
- **full replace** — the body replaces the resource as a whole; an
  optional field the body omits is cleared or falls back to its
  default. Everything else, including the two global singletons
  `system_config` and `badbots_config` (issue #273).
- **create or replace, keyed by the name** — the DNS provider
  credentials. The name is the key, so the write matches the stored
  row by the name it carries: the row was not there and the write
  creates it (`201`), the row was there and the write replaces it
  (`200`). A field the body omits keeps the stored value on a
  replacement; a create needs the `kind` and that kind's credentials
  (issue #432).

There is **no merge** in the two global singletons any more. Until v3
they were merged — a field the body omitted kept the stored value — and
the two writers of those rows each changed half of them. The KynoCDN Console is now
the single source of truth: what it pushes is what the node gets.

The API validates through the **admin UI's own parsers**, so a body
the HTML form would reject is rejected here too — with the same
message. What differs is only what an omitted field means.

### The exceptions

Four places keep the stored value instead of clearing it, because
clearing it would be a trap:

- **`enabled`** (a site and a domain) — an omitted `enabled` keeps the
  stored value. A body that only changes the backend must not switch
  a paused site back on. On create, an omitted `enabled` means `true`.
- **The site's sub-objects** — `rate_limit`, `rate_limit_bots` and
  `provider` are writes to the **sub-resources**
  (`site_rate_limits`, `site_rate_limit_bots`, `site_providers`),
  each of which has its own endpoint and its own semantics. An
  omitted sub-object leaves that sub-resource alone; a present one
  replaces it as the sub-resource's own rule says. The site's own
  fields — `backend`, `host_mode`, `host_custom` — are replaced.
- **The credentials** (`badbots_config`) — an omitted (or empty)
  `abuseipdb_api_key` or `crowdsec_api_key` keeps the stored key. A
  credential is write-only: the KynoCDN Console only ever sees *whether* a
  key is configured, so it could never restore a key it has not read.
- **The DNS provider credentials** — the same reason (issue #432). A
  write that leaves a credential field out keeps the stored one, and a
  replacement never clears a secret the KynoCDN Console cannot read
  back.

A `PUT` of a per-site sub-resource for a site that does not exist is
a `404 site_not_found`: the sub-resource tables carry no foreign key,
so an orphan row would attach itself to a site of that name created
later.

## The logs

The API returns raw log data. The KynoCDN Console handles analysis.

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
same limit the inbound API put on a request body. The KynoCDN Console
refuses a bigger one with a `413`.

A command whose **answer** is bigger than the limit — the raw log of a
busy day, say — is answered with an **error**: the node reports
`413 result_too_large` instead of the body. The KynoCDN Console learns that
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
is the state the KynoCDN Console saw, not a snapshot.

## The runtime state

The channel's settings live in the `api_config` table, not in
`ngx.yml`:

| column | meaning |
| --- | --- |
| `id` | Always 1 — the table is a singleton. |
| `node_key` | The node's own key, **in cleartext**. Empty means "the node has no key yet". |
| `access_token` | The organization's enrollment token, **in cleartext**. Empty means "not configured". |
| `console_api` | The KynoCDN Console's API base address. The column never holds an empty value: it carries the built-in default until the operator changes it (issue #423). |
| `console_enabled` | Whether the KynoCDN Console manages this node: `0` means it does not, `1` means it does (issue #423). |
| `updated_at` | RFC-3339 timestamp of the last change. |

The id this node is known by is **not** a column: since issue #364 it
is the machine's hostname, read at runtime.

The operator sets the console switch, the access token, and the console
API address on the node's `/settings` page (the "KynoCDN Console" tab).
The page also
shows the node id and the two credentials — **masked**: the operator
has to be able to read the node's identity and the token the
KynoCDN Console handed them, but they must not sit on the screen for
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
access token: the KynoCDN Console enrols the new key with it, and without
one the node would be locked out of its own channel with no way back.

A node key that is **cleared** is not filled in again behind the
operator's back: the channel generates the next one when it dials, and
it enrols itself with the access token under the same hostname — so
the KynoCDN Console sees a new node identity.

**The console switch decides whether the node dials at all.** A node
the console does not manage (`console_enabled = 0`) never dials it, not
even with credentials in its row: it issues its certificates itself and
has no fleet to share them with. A node the console manages
(`console_enabled = 1`) dials and needs an access token — it is the
enrolment credential, and a node without one cannot register itself.

The lifecycle of the key — and of the channel itself — is in
[`../design/dashboard-channel.md`](../design/dashboard-channel.md).

**The access token's entropy is the KynoCDN Console's responsibility.** It
must be at least 128 bits of random data, generated by the KynoCDN Console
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
(`api.listen` in `ngx.yml`, default `0.0.0.0:9443`) that the KynoCDN Console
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
| direction | the KynoCDN Console calls the node | the node calls the KynoCDN Console |
| listener | `api.listen` in `ngx.yml` | none |
| node's signature | — | HMAC-SHA256 under the token |
| the KynoCDN Console's signature | Ed25519 | Ed25519 |
| canonical prefix | `PANGOLIN-API-V1` | `PANGOLIN-API-V2` |
| the token | stored as a digest | stored in cleartext (the node signs with it) |
| the switch | `api_config.enabled` | none |
| `GET /api/v1/instance` | reported the KynoCDN Console's address | reports the KynoCDN Console API base address |

The **resource shapes, the error envelope, the write semantics and the
validators did not change** — a KynoCDN Console that knows the v1 resources
knows the v2 ones. What changed is the transport, and the two
signatures that go with it.

### v3 — the KynoCDN Console owns the global configuration (issue #273)

The two global singletons — `system_config` and `badbots_config` —
have **two** writers: the node's own admin UI and the KynoCDN Console. Both
wrote the same row, and both **merged**: a field the body did not
mention kept the stored value. So each of the two writers changed half
of the row, neither knew what the final state was, and the KynoCDN Console
could not tell a clean node from a drifted one — there was no version
number on the row to compare.

v3 makes the KynoCDN Console the **single source of truth** for the two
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

#### The write semantics changed

A `PUT` of a global singleton is now a **replace**: the body is the
desired state, and a field the body does not mention is cleared or
falls back to its default.

| resource | field | the body omits it → |
| --- | --- | --- |
| `system_config` | `provider` | **refused** — `422 system_config_invalid`; the enum has no "unset" member |
| | `pgl_headers_enabled` | `true` |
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
KynoCDN Console only ever sees *whether* a key is configured, so it could
never restore a key it has not read. "Omitted" therefore keeps the
stored key, `null` clears it and a non-empty string replaces it —
exactly as in v2.

**A KynoCDN Console written against v2 must not be used against a v3 node.**
Under v2 a body that changed one field left the others alone; under v3
the same body clears them. The prefix is what makes the mismatch
visible instead of silent: both sides build the canonical string with
the version line, so a v2 KynoCDN Console's signature does not verify against
a v3 node — the channel fails at the signature instead of quietly
overwriting a configuration the KynoCDN Console never asked for.

#### The two version counters

Every answer about a global singleton carries two numbers:

| number | who moves it | what it means |
| --- | --- | --- |
| `revision` | the node, **only when the content really changes** | the version of the row the node holds |
| `synced_revision` | the KynoCDN Console's writes | the value `revision` had when the KynoCDN Console's last write landed |

`revision == synced_revision` means the row still holds what the
KynoCDN Console pushed — **for the fields the KynoCDN Console manages**. The
credentials are the exception: the KynoCDN Console cannot read a key back,
so a key the operator rotated locally survives every sync. The two
numbers differ once something changed the row locally — a **drift**.
`synced_revision = 0` means "never synchronised".

The KynoCDN Console's rule is one line: **read the two numbers; if they
differ, push the whole desired configuration again.** The node answers
the push with `synced_revision` aligned to `revision`, so the row is
clean afterwards. No field-level diff is needed — under the replace
semantics "what I push is what you get" for every field the KynoCDN Console
manages.

The node does **not** push a drift notification of its own: the
KynoCDN Console reads the two numbers in the `GET` answer, and one more
upstream channel would buy nothing.

A **local** write — the operator saving the settings form — moves
`revision` and leaves `synced_revision` alone. The settings page shows
both numbers and says that the KynoCDN Console's next sync will overwrite the
local change, so the operator is not surprised by it.

### v4 — the node enrols itself (issue #366)

The KynoCDN Console changed its protocol: the node now holds **its own**
identity on the channel and enrols itself with an organisation's
access token. The node's requests are no longer signed, and the
endpoints were renamed.

| | v3 | v4 |
| --- | --- | --- |
| endpoints | `GET {console_api}join`, `POST {console_api}report` | `GET {console_api}connect`, `POST {console_api}result` |
| canonical prefix | `PANGOLIN-API-V3` | `PANGOLIN-API-V4` |
| the node's credential | a shared token, signed with HMAC-SHA256 | the **node key**, presented as the bearer credential |
| the node's signature | `X-Pangolin-Node-Sig` | — gone |
| enrolment | the operator pasted the KynoCDN Console's token into the panel | the node presents the organisation's **access token** and the KynoCDN Console registers the node key |
| the old shared token | the node's credential | dropped — the KynoCDN Console does not know it any more |
| the KynoCDN Console's signature | Ed25519 | Ed25519 |
| the dial address | `https`, or `http` on the loopback | `http` or `https`, any host |

What did **not** change: the resource shapes, the error envelope, the
write semantics, the validators, the command frames and the result
frames. A KynoCDN Console that knows the v3 resources knows the v4 ones.

**A KynoCDN Console written against v3 must not be used against a v4 node.**
The prefix is what makes the mismatch visible instead of silent: the
KynoCDN Console signs its answers with the v3 prefix and the node verifies
them against the v4 one, so the handshake fails at the signature
instead of the two sides talking past each other. The endpoints were
renamed as well, so a v3 KynoCDN Console does not even find the v4 ones.

The node's **enrolment** is a state the KynoCDN Console owns and the node
does not: the node sends its node key and its access token on every
connect request, and the KynoCDN Console decides whether the key is known.
The node keeps no state of its own about it — see
[the credentials](#the-credentials).

### The upgrades

#### A breaking shape change that did not move the version (issue #364)

`GET /api/v1/instance` reports the node's id under **`node_id`** now;
the `instance_id` field is **gone**. The value is the machine's
hostname instead of a random id generated on the first boot, so a
renamed host reports its new name.

This is a **breaking change** to the resource shape: a KynoCDN Console that
reads `instance_id` has to read `node_id` instead. There is no
transition alias — the old field is not published any more, and the
KynoCDN Console has to be released alongside the node.

The **protocol version does not move**: the canonical string covers
the *request*, and this change touches the *answer*. The signatures
still verify, so a node and a KynoCDN Console that have not been upgraded
together still talk to each other — the KynoCDN Console simply reads a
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
the two answers that used to be errors are successes now, and a KynoCDN
Console reads the status code, not the error code. A console that read
the `409` as "the write already landed" keeps working, and one that
read the `404` as a failure stops failing. The request shape, the
canonical string and the signature are untouched.

The `DELETE` answers `200` as it always did, and it now unlinks the
domains that referenced the credential in the same transaction — the
same rule the admin UI's own delete applies.

#### Additive changes that did not move the version

The certificate extension (issue #371) is additive: five endpoints
(`/api/v1/certs…`), one capability (`"certs"`) and one field
(`InstanceView.console_enabled`) on the node's side; four endpoints on the
KynoCDN Console's side. The canonical string, the signature and the
handshake did not move — the new endpoints are ordinary requests on
the ordinary channel.

**The managed release is additive (issue #441).** It adds the release
endpoints below `/api/v1/`, one capability
(`managed_release`) and one contract version
(`managed_release/1`) on the node's side.
The canonical string, the signature, the handshake, the command frames,
the result frames and the error envelope are untouched, so the version
stays at **v4**: a KynoCDN Console that does not know the capability
simply never publishes a release.

**`TunView` gained four keys (issue #285).** `last_error`,
`last_error_kind`, `last_error_at` and `last_error_transport` are
always present and `null` when the gateway has never refused the tun.
No existing key changed type or meaning and nothing in the signing
protocol changed, so the version stays at **v3**: a KynoCDN Console that
ignores the four keys keeps working, and one that reads them needs no
new signature. The `V18` migration adds the columns behind them.

#### To v4 (issue #366)

The `V20` migration **drops** `api_config.token` and adds
`api_config.node_key` and `api_config.access_token`.

The old shared token is **not** carried over. The KynoCDN Console does not
know it any more — it was the secret of the v3 channel — and a node
that presented it would be refused with `invalid_token`. That would
be worse than useless: the node key cannot be cleared through the
settings page, so the node would be stuck with a credential nobody
accepts.

An upgraded node therefore needs the **access token** pasted into the
"KynoCDN Console" panel once — the same single value a new node needs. The
node then makes its own key and enrols itself with it.

Nothing else has to be done on the node.

**There is no downgrade path**: the previous release selects `token`,
which no longer exists. A rollback has to restore the database from a
backup.

#### To v3 (issue #273)

The `V17` migration adds `revision` and `synced_revision` to the two
global singletons. The seeded rows read `revision = 1` and
`synced_revision = 0`, so the two differ: an upgraded node tells the
KynoCDN Console that it has to push its desired state once — which it needs
anyway, because the write semantics changed with it.

Nothing else has to be done on the node. On the KynoCDN Console side the
canonical prefix becomes `PANGOLIN-API-V3` and the two `PUT`s become
replaces.

#### To v2 (issue #262)

The `V16` migration rewrites the `api_config` table. The old
`token_hash` was a one-way hash of the token, so the token **cannot**
be recovered from it: after the upgrade the node has no token and does
not dial the KynoCDN Console until the KynoCDN Console hands the operator a fresh
one and the operator pastes it into the "KynoCDN Console" panel.

The `api.listen` configuration key is **gone** — a configuration that
still carries an `api:` section is ignored, and the gateway binds no
port for the KynoCDN Console.

The error code `api_disabled` is gone with the switch.

## The onboarding guide

This section is for the KynoCDN Console side: how to bring a node onto the
channel, how to check what it sends, how to sign what you send back
and what to do when something is refused. The sections above are the
specification; the guide only says how to *use* it. When the two
disagree, the specification wins.

### Onboarding a node

Two sides meet here: the **node** (the gateway) and the **KynoCDN Console**
(the central product). The node dials **out**, so there is nothing to
open on the node — no management port, and no `api.listen` key: that
key is gone since the outbound channel (issue #262).

**On the node**, the operator opens the node's `/settings` page and
fills in the "KynoCDN Console" tab:

| field | editable | what it is |
| --- | --- | --- |
| the KynoCDN Console's API base address | yes | where the node dials. `http` or `https`, any host. An empty value means the built-in default is in force. |
| the **access token** | yes | the organisation's enrolment token. Shown in cleartext: an empty field **clears** the stored token, a form that does not carry the field keeps it. |
| the **node key** | yes | the node's own identity on the channel. Shown in cleartext: an empty field **keeps** the stored key, a form that does not carry the field keeps it. Fill in a different one to change the node's identity. |
| the node id | no | the id the node is known by in the KynoCDN Console: the machine's hostname, read at runtime. |

The card also shows whether the channel is up (the last handshake, the
last error). The state behind it is the `api_config` table — a
singleton row — so everything is changed from that one tab and nothing
has to be restarted.

One exception: the row itself is seeded on the **first boot** of the
gateway. A node whose database predates the channel has no row yet,
and its card says so instead of accepting the credentials; the operator
has to restart the gateway once, and the row appears.

**On the KynoCDN Console**, three things have to exist before a node can
connect:

| thing | who makes it |
| --- | --- |
| the **access token** | the KynoCDN Console generates it for the organisation — at least 128 bits of random data — and hands it to the operator, who pastes it into the panel. It must be visible ASCII without spaces: it travels in a header. |
| the **node key** | the **node** makes it: 32 bytes of cryptographic randomness, base64url without padding. The KynoCDN Console only records it. The operator does not type one — the node key is the node's identity, and the operator may only rotate it (issue #368). |
| the **Ed25519 seed** | the KynoCDN Console's own private key — 32 bytes. The node never has it: the node trusts the **public** key compiled into the binary (`crates/api/src/console.pub`). |

The last one is the trap worth knowing before the first handshake: the
node's trust anchor is **compiled in**. A KynoCDN Console whose key does not
match the shipped `crates/api/src/console.pub` cannot talk to the
node at all — every handshake fails. Changing that key means a new
release of the node.

**What the operator has to fill in is one value**: the access token.
Everything else the node does by itself — it makes its node key the
first time the channel needs it, and it presents both on every connect
request. A node that is already known to the KynoCDN Console (it carries a
node key the KynoCDN Console has seen) is let through without the access
token being looked at.

The operator may **rotate** the node key — that is the one thing they
may do with it. A rotation needs an access token: the KynoCDN Console
enrols the new key with it, and a node without one could not be
enrolled again.

The access token's entropy is the KynoCDN Console's responsibility. The node
stores it as it is — it has to present it — and it travels in a request
header, inside the TLS session. A database dump of a node therefore
carries a live credential.

### Signing a request

**Only the KynoCDN Console signs.** The node's requests carry no signature:
the node key travels in clear in the `Authorization` header, so a
signature under the same key would say nothing the bearer does not.

The KynoCDN Console signs its answers over the canonical string of the
request it is answering:

```text
canonical(method, path, ts, nonce, bearer, body) =
    "PANGOLIN-API-V4\n"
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

The **KynoCDN Console** signs its answers with its own key:

```text
signature = base64url_no_pad(ed25519_sign(key = key_from_seed(seed), message = canonical))
```

#### Three notes for a Go implementation

1. **`base64.RawURLEncoding`** — not `base64.URLEncoding` and not
   `base64.StdEncoding`. The protocol uses base64url **without
   padding**: `URLEncoding` appends `=`, and `StdEncoding` produces
   `+` and `/`. Neither is accepted — the signature does not verify.

2. **`ed25519.NewKeyFromSeed(seed)`** — the KynoCDN Console's key comes from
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
node's side — the KynoCDN Console side mirrors it, and the end-to-end suite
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

**The KynoCDN Console's side is no longer in this repository.** The checks
the KynoCDN Console runs — the headers, the timestamp window, the identity
and the replay check — belong to the KynoCDN Console product, and a second
copy of them here would be a second source of truth that drifts from
the real one. The end-to-end suite's mock KynoCDN Console
(`tests/src/mock_dashboard.rs`) is the executable copy the node is
tested against.

The Ed25519 half lives in `crates/api/src/protocol/signature.rs`:
`sign_with_seed(&[u8; 32], message)` and `public_key_from_seed(&[u8; 32])`.
The public key the node trusts is the compiled-in
`crates/api/src/console.pub`.

There is **no** sample key pair in the repository — the KynoCDN Console's
key pair is not in the repository at all, and the end-to-end suite
verifies the KynoCDN Console's signature with a **mock** verifier (issue
#262): a build with the `test-dashboard-key` feature accepts one
sentinel signature and refuses every other one. So there is nothing to
copy for a local run; the seed is the KynoCDN Console's to keep.

### A walkthrough

The whole loop, from the KynoCDN Console's side.

**1 — the node dials out.** It opens the subscription:

```http
GET /api/v1/connect HTTP/1.1
Host: dash.example.com
Authorization: Bearer <node key>
X-Pangolin-Node-Ts: 1700000000
X-Pangolin-Node-Nonce: 0123456789abcdef0123456789abcdef
X-Pangolin-Access-Token: <the organisation's access token>
X-Pangolin-Node-Hostname: gateway-01
Accept: text/event-stream
```

**2 — the KynoCDN Console verifies it,** cheapest check first:

| # | check | failure |
| --- | --- | --- |
| 1 | the three headers are present and well-formed | `400 malformed_request` |
| 2 | `\|now - ts\| ≤ 300` | `401 timestamp_out_of_window` |
| 3 | the node key is known — or the access token enrols it | `401 invalid_token` / `401 invalid_access_token` |
| 4 | the nonce was not used inside the window | `401 replayed_nonce` |

**3 — the KynoCDN Console answers with the handshake,** three headers that
prove it holds the private key:

```http
HTTP/1.1 200 OK
Content-Type: text/event-stream
X-Pangolin-Dashboard-Ts: 1700000001
X-Pangolin-Dashboard-Nonce: 0123456789abcdef0123456789abcdef
X-Pangolin-Dashboard-Sig: <base64url(ed25519 signature)>
```

The signature covers the canonical string of the **connect** request,
with the KynoCDN Console's own timestamp and the node's nonce echoed back:

```text
PANGOLIN-API-V4\n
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

**4 — the KynoCDN Console sends a command** down the subscription, one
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

The KynoCDN Console correlates the result with the command by `id`. A command
the KynoCDN Console retried — because its answer did not arrive — is
executed **again**: the second answer is the resource's own conflict
(`409 site_exists`), and the first write is not undone. Treat the
conflict as "the write happened".

### Troubleshooting

Every code of [the error envelope](#the-error-envelope), with what it
looks like, what causes it and what to do about it.

| code | symptom | cause | what to do |
| --- | --- | --- | --- |
| `malformed_request` | the request is refused before it is authenticated | a header is missing or malformed — the timestamp is not a number, the nonce is not 32 hex characters, the `Authorization` header is not a bearer token — or the body is not valid JSON | check the three headers against the table in "The connect request"; the body has to be JSON the KynoCDN Console can parse |
| `unauthorized` | the request is refused and no other code explains why | the catch-all for an authentication failure | check the node key; one of the codes below says more |
| `timestamp_out_of_window` | every request is refused, a fresh one too | the node's clock is more than 300 s away from the KynoCDN Console's | sync the node's clock (NTP); the window is ±300 s |
| `invalid_token` | the request is refused although the timestamp is fine | the node key is not known to the KynoCDN Console, and no access token came with the request | the node was never enrolled, or its record was deleted: hand the operator the organisation's access token and paste it into the "KynoCDN Console" panel, or paste a node key the KynoCDN Console knows |
| `invalid_access_token` | the request is refused although the timestamp is fine | the access token is not the organisation's — it was rotated, revoked, or never valid | hand the operator a fresh access token and paste it into the "KynoCDN Console" panel |
| `replayed_nonce` | a retry is refused while a fresh request passes | the nonce was already used inside the window | a fresh nonce per request — 16 random bytes as 32 hex characters — and never reuse one |
| `not_found` | the command is answered with a `404` | no such endpoint; a target outside `/api/v1/` is refused here too | check the namespace — the admin UI's own routes are not reachable through the channel |
| `<resource>_not_found` | the command is answered with a `404` and a specific code | the resource does not exist — e.g. `site_not_found` | read the node's state first; a `PUT` of a per-site sub-resource for a site that does not exist is this error too |
| `<resource>_exists` | a `POST` is answered with a `409` | the resource already exists — e.g. `site_exists` | a retried command lands here: treat the conflict as "the write happened" |
| `<field>_invalid` | the write is refused and the error names a field | a field failed validation — e.g. `backend_invalid` | the envelope's `field` key names it; the API validates through the admin UI's own parsers, so the message is the form's own message |
| `internal_error` | the write is refused with a `500` | something the API did not expect | the node's log has the details; the write did **not** happen — retry later |

### Integration notes

Nine things that are easy to get wrong when a KynoCDN Console drives a
node for the first time.

1. **`DELETE` is idempotent.** `DELETE /api/v1/sites/{name}` on a site
   that does not exist is a success, not a `404`. The KynoCDN Console can
   delete without reading first.

2. **`PUT` is a full replace.** The body replaces the resource as a
   whole: a field the body omits is cleared or falls back to its
   default. Send the whole resource, or read it first and merge on the
   KynoCDN Console side. The two exceptions — the `enabled` flag and the
   site's sub-objects — keep the stored value; see
   [The write semantics](#the-write-semantics).

3. **The result is capped at 1 MiB.** The result the node sends back
   may not be bigger than that. A command whose *answer* does not fit
   — the raw log of a busy day, say — comes back as an **error**:
   `413 result_too_large`. The KynoCDN Console learns that the command
   failed instead of waiting for an answer that never comes, so a
   resource that does not fit has to be fetched in pieces.

4. **Every write reloads the indexes.** Each write calls
   `reload_indexes()`, so the next proxied request sees the change. A
   KynoCDN Console that writes in a loop pays the reload on every write.

5. **The log endpoints serve raw content.** The analysis belongs to
   the KynoCDN Console: `/api/v1/logs/bot/raw` is the
   `bot-YYYY-MM-DD.jsonl` byte for byte, and `/api/v1/logs/access` is
   the in-memory ring buffer. The node neither aggregates nor counts
   nor classifies.

6. **Credentials are never echoed.** A read answers `has_api_token`,
   `has_token`, `has_abuseipdb_api_key` — booleans, not the secret.
   The tunnel token comes back **exactly once**: in the answer of the
   `POST` that created the tunnel and of the `PUT` that rotated it.
   Keep it — the KynoCDN Console cannot read it back.

7. **Clock skew is the only symptom.** A node whose clock drifted out
   of the ±300 s window is refused with `timestamp_out_of_window` and
   nothing else: no retry hint, no different code. Sync the clock
   before looking anywhere else.

8. **A nonce is used once.** 32 hex characters — 16 random bytes —
   and a fresh one per request. The KynoCDN Console remembers the nonces it
   has answered for **twice** the window (600 s), so a reused nonce is
   refused for longer than the window it was sent in.

9. **The node key is the identity; the access token is the door.**
   A node the KynoCDN Console already knows is let through on its node key
   alone — the access token is not even looked at. A node it does not
   know is enrolled by the access token, and the key it presented
   becomes its identity from then on. Deleting a node's record in the
   KynoCDN Console is what makes it a new node again: the next connect
   enrols it afresh, under a new key, and the old record stays in the
   the KynoCDN Console's list until an operator removes it.

### Versioning

`/api/v1/` is a **published contract**. The KynoCDN Console is a separate
product; it may run a different version than the node, and the two
have to keep talking. So:

- changing the **signing protocol**, the **error codes** or the
  **resource shapes** is a **breaking change**: it needs a version
  bump and a migration note, and the node and the KynoCDN Console have to be
  shipped together;
- changing a **message**, the **order of the fields** or a field that
  is not part of a resource's shape is not;
- the **canonical prefix** names the protocol version, so an old
  client cannot produce a new string by accident;
- the **KynoCDN Console's public key** is compiled into the binary
  (`crates/api/src/console.pub`): changing it means a new release of
  the node.

[The versions](#the-versions) says which versions have shipped and
what changed between them; the rules above decide whether the next
change needs one.

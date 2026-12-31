# Gateway headers (`Kyno-*`)

> **Status:** implemented (issue #115)
> **Code:** `crates/kyno-core/src/gateway_headers.rs`, `crates/kyno-core/src/client_ip.rs`,
> `crates/front/src/proxy.rs`, and the `pangolin-tun` crate (the tunnel client)

> **⚠ Breaking change (the KynoFront rebrand):** the four gateway
> headers were `P-Known-Bot`, `P-Client-Ip`, `P-Client-Country` and
> `P-Client-Region`. They are now `Kyno-Known-Bot`, `Kyno-Client-Ip`,
> `Kyno-Client-Country` and `Kyno-Client-Region`. A backend that still
> reads the `P-*` names must be updated in the same upgrade. The
> gateway still **strips** a client-supplied `P-*` copy so it cannot
> be forged, but it no longer **writes** those names.
>
> **⚠ Breaking change (issue #131):** `Kyno-Known-Bot` no longer carries
> `1` / `0`. It carries the verified bot's **registry id**
> (`googlebot`, `gptbot`, …) and is empty when the request did not
> come from a verified bot. A backend that compared the header to
> `"1"` must now test for a **non-empty** value:
>
> ```
> # before
> if ($http_kyno_known_bot = "1") { … }
> # after
> if ($http_kyno_known_bot != "") { … }
> ```
>
> When gateway headers are enabled, check the value rather than the
> presence of the header.

When enabled, KynoFront adds the same four gateway headers to every
request it forwards:

| Header              | Value                                    | Source |
| ------------------- | ---------------------------------------- | ------ |
| `Kyno-Known-Bot`       | the verified bot's registry ID, or empty | knownbots verification (User-Agent + IP ownership) |
| `Kyno-Client-Ip`       | the normalized client IP, or empty       | the authoritative client IP |
| `Kyno-Client-Country`  | country code, or empty                    | `CF-IPCountry` / the configured key |
| `Kyno-Client-Region`   | region code, or empty                     | `CF-Region-Code` / `CF-Region` / the configured key |

Why the `Kyno-` prefix: RFC 6648 reserves the `X-` prefix for
non-standard fields and discourages new uses of it. The short
`Kyno-` product prefix is a valid HTTP token and unambiguous, so the
names survive every proxy and framework in the path.

## The problem this solves

These headers give backends a consistent way to read the client IP,
verified bot identity, country, and region. Previously, backends had to
interpret provider-specific headers such as `CF-Connecting-IP`,
`X-Real-IP`, and `X-Forwarded-For`:

* `X-Real-IP` carried the **TCP peer** — behind Cloudflare that is
  a Cloudflare edge node, never the visitor.
* The gateway resolved the client IP for the access log but never
  forwarded, so the backend saw the proxy hop.
* Bot identity was visible only in KynoFront's bot logs.
* Geo data (country / region) was never forwarded at all.
* The client IP was resolved more than once per request, with
  different results on different paths.

## Contract

1. **Exactly one** of each header, on **every** forwarding path:
   direct (HTTP and WebSocket upgrade), tunnel (HTTP), tunnel
   streaming (SSE / chunked), tunnel WebSocket relay.
2. The names are **stripped** from the incoming request before
   forwarding — unconditionally, case-insensitively, including
   repeated occurrences. A client can never impersonate a gateway
   header. The strip happens even when the headers are disabled.
3. The client IP is resolved **once** per request. The single
   result feeds the access log, the four headers and the bot
   verification, so they cannot disagree.
4. The IP is **normalized** everywhere (access log included):
   `::ffff:203.0.113.7` → `203.0.113.7`, `203.0.113.7:54321` →
   `203.0.113.7`, `[2001:db8::1]:443` → `2001:db8::1`.
5. `X-Real-IP` is **not emitted** on any path. The client IP has
   exactly one name now.

## Where the values are computed

The gateway computes all four headers in `AppProxy::request_filter`,
where both the provider headers and the knownbots verifier are available.
The tunnel client relays the values unchanged over either transport.

```
client ──▶ [CDN / LB] ──▶ front ──────────────▶ backend        (direct)
                             │  Kyno-* headers + XFF
                             └──▶ tun ──▶ backend             (tunnel / streaming / WS)
```

`request_filter` mutates the downstream request header
(`session.req_header_mut()`): it removes the four names and inserts
kynofront's values. Every downstream path then inherits them without
further work, because

* the direct path's upstream request is a clone of the downstream
  request header (pingora `proxy_h1.rs` / `proxy_h2.rs`),
* the tunnel path is the same: since issue #153 the tun is a byte
  splice, so pingora clones the downstream header into the upstream
  request and writes those bytes into the tunnel stream — the
  tun forwards them unchanged.

The pure value computation lives in `kyno-core::gateway_headers` so it can
be unit-tested without pingora.

**The values are borrowed, not copied** (issue #338). The country and
the region are read out of the request headers, and the resolved
values (`GatewayHeaders`) borrow them: a copy per request was an
allocation per value. The four `(name, value)` pairs are a
fixed-size array — the same four headers, every time — and the client
IP is the only value that has to be built.

The headers are written **after** the rate limiter has read the geo
(it records the country and the region of a rejected client). A
header map cannot be borrowed mutably while the values borrowed from
it are alive, and the geo is the last consumer of them. A request the
gateway rejects never reaches a backend, so its gateway headers are
never seen by anybody.

## Client-IP resolution

Provider headers are believed only when the gateway can tell the
connection came from the provider. The **TCP peer** is checked against
the site's effective allowlist (the provider's published ranges ∪ the
site's manual ranges in `site_origin_allow`); the result is
`kyno_core::provider::HeaderTrust`:

| Situation | Authoritative client IP | Country / region |
| --------- | ----------------------- | ---------------- |
| `direct` | the TCP peer (normalized) | empty |
| `Verified` — a verifiable source exists and the peer is inside it | the provider header (below), normalized | read from the provider header |
| `Untrusted` — a verifiable source exists and the peer is outside it, or there is no peer | the TCP peer (normalized) | empty |
| `Unverifiable` — the provider publishes no list and the site has no manual ranges | the provider header (below), normalized | read from the provider header |

The `custom_lb` header is the value of `client_ip_header`; every other
provider uses the address the registry declares (below). The provider
is the **effective provider of the site being served** — the site's own
setting when it has one, the global default otherwise. The column was
named `frontend_mode` before V10; see [provider.md](provider.md) for
the registry and the inheritance chain.

An `Untrusted` peer is treated exactly like `direct`: a connection that
did not come from the provider was opened by the visitor, so the TCP
peer is the visitor, the geo values stay empty, the known-bots
verification runs against the peer, and the access log and rate limiter
use the peer. A provider that publishes a list whose table has not been
fetched yet is `Untrusted` (fail closed); the five providers with no
list at all are `Unverifiable` (headers believed from any peer,
availability first) until the site enters manual ranges. The trust check
never rejects, delays or drops a request — only the believed value
changes.

The **access log** uses the authoritative IP, falling back to the TCP
peer when there is none (with no peer at all the log carries the
literal `unknown`). On an untrusted site that means the log records the
TCP peer, not the host's address.

The registry defines each provider's client IP header and its value format:

* `Single` — the entire value must parse as one address. A comma-separated
  list is invalid.
* `ChainLast` — the value is a comma-separated chain and the
  **rightmost** entry that parses as an address is the visitor's. A
  CDN that appends the address it saw on the connection puts the
  visitor's address at the end of the chain, so the visitor cannot
  forge it (CloudFront's `X-Forwarded-For`, the Tencent CDN's).

Cloudflare's **Pseudo IPv4** is a registry field, not a branch: when
the primary header holds a synthetic address in `240.0.0.0/4` *and*
a parseable `CF-Connecting-IPv6` exists, the IPv6 wins — the IPv4 is
synthetic.

A provider header that does not yield a valid IP address is treated as
absent. The access log does not record the invalid value.

## `Kyno-Known-Bot`

The **registry id** of the verified bot (`googlebot`, `gptbot`,
`ccbot`) — the same string the JSONL bot log writes as `bot_name`.
It is empty when the request did not come from a verified bot.

The value is only set for
[`knownbots::VerifyStatus::Verified`] — a User-Agent word-boundary
match **and** IP ownership. Everything else — pending, failed,
unknown — is empty (fail closed), matching the bot-log side channel.

The verifier is always present (the bot log is always on — issue
#117), so a verified crawler always carries its id. The header is
never absent: it is written with an empty value when there is no
verified bot, so a consumer asks "is the value non-empty?" and never
has to distinguish an absent header from an empty one.

With no authoritative client IP there is nothing to verify against,
so the value is empty. On an untrusted site the verification runs
against the TCP peer (the authoritative client IP there), so a forged
`CF-Connecting-IP` cannot make a request look like a verified crawler.

The crawler is verified **once** per request (issue #253). The
verification is the expensive part of the bot side channel — a
User-Agent match plus an address-range scan — and the verdict is
needed by three consumers: this header, the rate limiter's bot
exemption and the bot log. The gateway computes it once, in
`request_filter`, and the verdict travels with the request; the bot log
does not verify it a second time.

The registry id comes from the operator's own YAML, so it can be
anything — including a string that is not a legal HTTP header value.
The header is still written in that case, with an **empty** value and
a warning in the log: the contract is "the header is always present",
and a backend cannot tell an absent header from an empty one.

The value is **never** the raw User-Agent and **never** a boolean
literal. It is the registry id, so a backend can tell a search
crawler from an AI scraper — and the per-site bot-limited list of
the rate limiter matches against the very same string (see
[rate-limit.md](rate-limit.md)).

## Configuration

The `system_config` singleton stores these settings (admin UI:
`/settings`; admin API: `GET` / `POST /api/system/config`):

| Key                     | Default | Meaning |
| ----------------------- | ------- | ------- |
| `kyno_headers_enabled`   | `true`  | master switch; when false the four headers are not added (their names are still stripped) |
| `client_ip_header`      | unset   | provider header containing the client IP (`custom_lb` only) |
| `client_country_header` | unset   | provider header containing the country code (`custom_lb` only) |
| `client_region_header`  | unset   | provider header containing the region code (`custom_lb` only) |

The three keys are **independent**: a configured key is read, an
unconfigured key yields an empty value. There is no cross-field
inference — the country key is never consulted to find the IP.

In `cloudflare` mode the built-in header names are used and the
configured keys are ignored. In `direct` mode the country and region
values are always empty: a `CF-IPCountry` header could only have
been sent by the client.

A non-empty header key that is not a valid HTTP header name is
rejected by the admin handler with a message naming the field.

## `X-Forwarded-For`

`X-Forwarded-For` keeps standard proxy semantics: the incoming
chain with the **TCP peer** appended, and nothing else. The resolved
client IP is never injected into it by kynofront — that is what
`Kyno-Client-Ip` is for.

```
client sends:  X-Forwarded-For: 1.2.3.4, 5.6.7.8
backend sees:  X-Forwarded-For: 1.2.3.4, 5.6.7.8, 127.0.0.1
```

The TCP peer is computed **on the gateway**, from the connection the
gateway accepted, and it goes straight into `X-Forwarded-For` — the
same value on both delivery paths, direct and tunnelled. There is no
tunnel frame: the tunnel is a byte splice, so nothing carries the
peer address across it. (Before issue #153 the tunnel frame had an
IP field, renamed `client_ip` → `peer_ip`, and the frame carried the
peer to the tun.)

## Failure matrix

Rows that read a provider header assume the peer is trusted (`Verified`,
or `Unverifiable` for a provider that publishes no list and a site with
no manual ranges); the untrusted rows show the fallback.

| Scenario | `Kyno-Client-Ip` | `Kyno-Known-Bot` | geo |
| --------- | ------------- | ------------- | --- |
| `direct`, client `203.0.113.7` | `203.0.113.7` | empty | empty |
| provider peer outside the allowlist (or published list not fetched), `CF-Connecting-IP: 203.0.113.7` | the TCP peer (log shows the peer) | verified against the peer (empty unless the peer really is a crawler) | empty |
| `custom_lb` with manual ranges, peer outside | the TCP peer | verified against the peer | empty |
| `custom_lb` with no manual ranges (unverifiable), `X-Client-IP: 203.0.113.7` | `203.0.113.7` | verified against `203.0.113.7` | read from the configured keys |
| `cloudflare`, no `CF-Connecting-IP` | empty (log shows the peer) | empty | empty |
| `cloudflare`, `CF-Connecting-IP: 243.201.173.220` + `CF-Connecting-IPv6: 2001:db8::1` | `2001:db8::1` (pseudo IPv4 discarded) | empty | empty |
| `cloudflare`, `CF-Connecting-IP: 203.0.113.7` | `203.0.113.7` | empty | empty |
| `cloudfront`, `X-Forwarded-For: 198.51.100.1, 203.0.113.7` | `203.0.113.7` (the last entry) | empty | empty |
| `custom_lb`, key unset / header absent / value not an IP | empty (log shows the peer) | empty | empty |
| bot UA + bot IP, RDNS cache cold | client IP | empty (fail closed) | — |
| bot UA + bot IP, verified | client IP | the registry ID (`googlebot`) | — |
| bot log disabled | client IP | empty | — |
| `kyno_headers_enabled=false` | header absent (name still stripped) | absent | absent |
| client sends `Kyno-Client-Ip: 9.9.9.9` | the resolved value | the verified value | the resolved value |
| client sends `P-Client-Ip: 9.9.9.9` | the resolved value (`P-*` is stripped, not written) | the verified value | the resolved value |
| `file://` backend | — (kynofront serves the file) | — | — |
| ACME HTTP-01 challenge | — (served by kynofront) | — | — |

## Out of scope

* Cloudflare's original headers (`CF-Connecting-IP`, `CF-IPCountry`,
  `CF-Region-Code`, `CF-Region`) are **not** stripped — backends
  that read them today keep working. The spoofing surface they
  represent is pre-existing.
* A separate `Kyno-Bot-Name` header — the registry id travels in
  `Kyno-Known-Bot` itself, so there is no second header to keep in
  sync (issue #131).
* Geo resolution from a local MaxMind / GeoIP database — geo comes
  from the CDN's headers only.
* `file://` backends — kynofront serves them itself, so there is no
  forwarding.

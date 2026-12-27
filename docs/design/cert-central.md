# Central certificate store (issue #371)

With the console disabled, each gateway runs its own ACME client, uses
local DNS credentials, and renews independently. Certificate material
stays on that gateway.

Independent issuance can hit Let's Encrypt's weekly limit of five
certificates for the same set of names when multiple gateways renew at
the same time. Gateways beyond that limit cannot obtain a certificate.

With the **console enabled**, each gateway retains its ACME client and
DNS credentials. The console coordinates issuance and distributes the
result to each gateway that serves the name.

This document describes gateway behavior. The [management API
specification](../apis/dash.md) defines the KynoCDN Console protocol.

## The console is disabled or enabled

The node either connects to the KynoCDN Console or it does not. The
state is stored in the `api_config` table as `console_enabled`:

| state | `console_enabled` | what the node does |
| --- | --- | --- |
| **disabled** | `0` | issues its certificates itself, never dials the console |
| **enabled** | `1` | dials the console, asks for a permit before every issuance, publishes the result and installs what the console hands down |

A node the console does not manage does **not** dial it — not even when
its row carries credentials. The console manages the whole node: its
sites, domains, tunnels, rate limits, certificates and IP reputation
settings.

The switch is **not** a configuration key. It lives in the database and
is changed on the `/settings` page, in its "KynoCDN Console" panel.

### What the upgrade does

The V21 migration derives the state from the facts the row already
carried: a row with a node key or an access token was dialling the
console before the migration, so the console managed the node; a row
without any credential never dialled, so it did not. The upgrade
therefore changes no node's behaviour — the flag only records what was
already true. V24 renames the column the flag lives in.

## The rules

1. **One identifier, one issuer.** A certificate's identity is its
   primary domain. The KynoCDN Console grants at most one permit per
   identifier, and the permit's TTL releases it — so an issuer that
   dies mid-flight does not lock the identifier for ever.
2. **The trigger is the node, the permit is the KynoCDN Console's.** The
   node's own renewal loop decides *that* a certificate is needed — it
   knows its renewal window, and the KynoCDN Console must not guess it. The
   KynoCDN Console decides *whether* the issuance happens.
3. **A permit that is refused is not an error.** It is a decision:
   another node holds the identifier, the central store already
   covers the name, or this node may not sign it. The node logs it,
   shows it in the activity feed and comes back on the console's own
   schedule.
4. **A KynoCDN Console that is unreachable costs a round, not a
   certificate.** The node reports the failure, skips the round and
   tries again at the next tick. The certificate it already holds
   keeps serving until `expires_at`.
5. **The certificate is always served from the local disk.** The
   KynoCDN Console is a synchronisation layer, not a data plane: a node that
   cannot reach the KynoCDN Console keeps serving the certificate it has.
6. **The central certificate does not widen the node's coverage.** A
   certificate the KynoCDN Console installs is offered only for the names in
   this node's `domains` table — the same rule every other
   certificate follows.
7. **The new certificate replaces the old one.** One fleet, one
   certificate: the installation overwrites what the node holds.
8. **A node asks for a permit only for an identifier it can sign.**
   The identifier needs a `domains` row of its own — a permit the
   node would never use blocks the identifier for the console's
   permit lifetime, and the node takes a new one on every tick.

## The flows

### ① The issuance (the console enabled)

```
the node's renewal loop        the console
        │                             │
        │  the loop scans the        │
        │  `auto_issue` domains and   │
        │  finds one that needs a     │
        │  certificate                │
        │                             │
        │  POST {console_api}certs/permits
        │  {"domain": "*.example.com",
        │   "sha256": "e3b0…",
        │   "expires_at": "2026-12-20T12:00:00Z"}
        │ ───────────────────────────>│
        │                             │  one permit per identifier
        │  {"granted": true, ...}     │
        │ <───────────────────────────│
        │                             │
        │  the local ACME engine runs │
        │  (the DNS credentials never │
        │   leave the node)            │
        │                             │
        │  POST {console_api}certs       │
        │  {"domain": ..., "blob": …} │
        │ ───────────────────────────>│  the central store
        │                             │
        │  POST {console_api}certs/challenges
        │  {"token": …, "key_authorization": …}
        │ ───────────────────────────>│
```

The **identifier** of the permit is the certificate's primary domain —
the certificate that *covers* the name, not the name itself. Two nodes
that serve the same name therefore ask for the same identifier, and the
KynoCDN Console hands out one permit.

The node checks the identifier **before** it asks for a permit: the
identifier needs a `domains` row of its own with `auto_issue` enabled —
the same condition the issuance itself imposes. A node that cannot sign
the identifier does not ask for a permit at all: a permit it would never
use blocks the identifier for the console's permit lifetime, and the
node takes a new one on every tick. The reason goes to the log and to
the activity feed, and the node that does hold the row renews the
certificate.

### ② The distribution

The KynoCDN Console pushes the certificate down the **existing** subscription
as a command frame:

```
PUT /api/v1/certs/{domain}
{"blob": "<the private key PEM followed by the chain>"}
```

The node validates the material, writes it, and answers with the
certificate's view. The installation is **idempotent**, so the
KynoCDN Console's "poll → compare the digest → reinstall" loop fills in
what a node missed while it was offline.

### ③ The challenges

An http-01 challenge has to be answered by whichever node the ACME
validator reaches. The issuer writes the challenge file **and**
publishes the challenge to the KynoCDN Console; a peer that has no copy of
the file pulls the answer from there.

The answer is looked up **locally first**: a node that has the file
answers without a round trip, and there is no race.

The publisher reaches the ACME client that writes the challenge. The
client is built **lazily**, long after the publisher was installed, so
the state hands the publisher to the client it builds. A client that
does not know the publisher keeps the challenge on its own disk, and
the peer the validator reaches cannot answer it.

### ④ The renewal, the refusal and the failover

The permit's TTL releases the identifier when it expires — and the
issuance's result releases it too. An issuer that dies mid-flight
therefore does not lock the identifier: the next node that asks for a
permit gets it, signs, publishes and the distribution follows.

**The renewal handshake.** The permit request carries the material the
node already holds for the identifier: the SHA-256 digest of the blob
and the expiry of its leaf certificate. The KynoCDN Console compares
them with its own copy to tell a renewal from a first issuance — a node
whose copy is not older than the central one may re-issue. A node that
holds nothing for the identifier sends neither field.

The console does not take the node's word for it: the digest is checked
against the blob the console stores for the identifier, and the expiry
is only **advisory** — the console reads the expiry from its own copy
of the blob, not from the node's claim. A node that claims a
far-future expiry with a digest that does not match the central blob
does not get to decide the renewal.

**The refusal.** A refused permit is a decision, not an error, and it
is visible: the node logs it, shows it in the activity feed and writes
a retryable state to the **name's** certificate row — the row of the
name the node was asked about, which is the row the renewal loop reads
before it tries the name again.

The refusal does not touch the **status** of a certificate the node
holds: the status belongs to the ACME engine, and a refusal says that
no permit was granted, not that the certificate is broken. The covering
certificate therefore keeps resolving the identifier, the node asks for
its next permit under the same identifier, and the fleet keeps one
certificate per name.

| column | value |
| --- | --- |
| `status` | `failed` — unless the row holds a certificate, and then it keeps its `issued` status |
| `error_class` | `transient` |
| `last_error` | the reason, and the moment the node comes back |
| `next_retry_at` | now + the delay |
| `attempt_count` | the previous value + 1 |

The delay is the console's own `retry_after_secs` when the answer
carries one, and the node's own fallback otherwise: 60 s for
`held_by_other`, 300 s for `covered`, 900 s for `not_issuer` and
`not_eligible`, and 300 s for a reason the node does not know. A
`retry_after_secs` of zero is "no hint" — the fallback of the reason
applies. The delay is clamped into the node's renewal tick, so
a console can neither make the node hammer it nor park it for longer
than the tick.

`next_retry_at` is honoured: the loop wakes at the moment the console
asked for, not at the next tick. The schedule speaks whatever the
row's status is — a row that keeps its `issued` status waits for the
console just the same.

**A valid certificate is left alone.** The state is written only when
the node holds no valid certificate for the identifier. A node that
holds one and is refused is normal operation — a peer holds the permit
— and the certificate keeps serving either way: the row keeps its
`issued` status, and the serving link is built from the issued rows.

## The node's side

### The provider

The mode is a **trait seam** (`pangolin_core::cert_provider::CertProvider`),
not a branch scattered over the code:

| method | what it does |
| --- | --- |
| `ensure_cert(domain)` | make the name have a usable certificate |
| `challenge_response(token)` | answer an http-01 challenge |
| `install_cert(request)` | install a certificate the KynoCDN Console handed down |
| `remove_cert(domain)` | withdraw a certificate |

Two implementations live in `ngx`: the **local** one issues on its
own, the **KynoCDN Console** one asks for a permit first. A third one — the
**node** provider — dispatches on the mode, because the mode can be
changed on the settings page while the process runs.

### The installation

The material is validated **before** anything is written:

1. the blob parses — a private key and at least one certificate;
2. the private key belongs to the leaf certificate;
3. the leaf's SANs cover the name the certificate is filed under;
4. the certificate has not expired.

A material that fails the check changes nothing: no blob, no row, no
cache invalidation. A material that passes is written **atomically**
(the blob is written under a temporary name and renamed over the
target), the row is upserted with `source = 'central'`, the
parsed-certificate cache is invalidated and the link cache is
relinked — in that order, so a handshake never sees a half-installed
certificate.

### The state

| state | where | what it is |
| --- | --- | --- |
| the console switch | `api_config.console_enabled` | `INTEGER NOT NULL DEFAULT 0` |
| the certificates | the `certs` table and `acme.cert_dir` | unchanged from a node the console does not manage |
| `certs.source` | the row | `acme` (the node signed it), `manual` (the operator's own file) or `central` (the KynoCDN Console handed it down) |
| the in-flight issuance | the node's memory | one per identifier |

`source` describes **where the blob came from** — it is for the admin
UI. It does **not** decide the renewal: the renewal is the
`domains.auto_issue` flag and the node's loop.

## The settings page

The "KynoCDN Console" panel carries two things: the **console switch**
and the two credentials that go with it. Its layout is described in
[docs/admin/ui-ux.md](../admin/ui-ux.md).

* the **console switch**. A node the console does not manage issues
  its own certificates and never dials; a node it manages dials and
  shares its certificates with the fleet. Enabling the console needs
  an access token: it is the enrolment credential, and a node without
  one cannot register itself. A save that enables the console without
  a token is refused, and the switch does not move.
* the **node key** and the **access token** — two credentials, masked.
  The mask is a **display** concern: the field carries the true value
  and submits the true value, and a button reveals it.

Both credential fields mean the same thing:

| field | has a value | left empty | absent from the form |
| --- | --- | --- | --- |
| `dashboard_node_key` | replaces the stored key | **clears** it | keeps it |
| `dashboard_access_token` | replaces the stored token | **clears** it | keeps it |

A cleared node key is not filled in again behind the operator's back:
the channel generates the next one when it dials, and it enrols itself
with the access token under the same hostname — so the KynoCDN Console sees
a new node identity.

To leave the fleet for good: switch the console off first (the node
stops dialling), then clear the credentials.

## The costs

* **The private key lives in three places**: the issuer node, the
  the KynoCDN Console's central store and every peer that received the
  certificate. That is the price of sharing a certificate, and it is
  the price the operator chose by enabling the console. Nothing else
  is shared: there is no node-to-node trust and no shared marker beyond
  the organisation's access token.
* **A KynoCDN Console outage costs a renewal round.** The loop runs every
  six hours by default and the renewal window is fourteen days, so a
  KynoCDN Console that is down for a day costs the node about four attempts
  and nothing else.
* **The KynoCDN Console has to implement the certificate extension.** It is
  part of the protocol, not an optional feature: the node does not
  negotiate capabilities, and the handshake does not carry a new
  header. A cluster node needs a KynoCDN Console that implements it.

## What is not here

* **The KynoCDN Console's side** — the central store, the scheduling, the
  encryption at rest and the retention are implemented in the
  the KynoCDN Console's own repository. This repository specifies the protocol.
* **Revocation.** Let's Encrypt does not revoke; the fleet renews
  early instead.
* **The KynoCDN Console running ACME.** The DNS credentials never leave the
  node.
* **A configuration key.** The mode is not in `ngx.yml` — it is on the
  settings page.

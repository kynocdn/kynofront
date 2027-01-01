# Installing with a package manager

[中文](./packaging.md)

On Linux, install the gateway from KynoFront's signed `apt` or `dnf`
repository. Add the repository for your distribution first, then use your
package manager to install and upgrade KynoFront.

```bash
sudo apt install kyno-front     # Debian / Ubuntu
sudo dnf install kyno-front     # RHEL / Rocky / Alma
```

On Linux and macOS, you can also use the [one-line installer](./getting-started.en-US.md#one-line-installation)
(`curl … | sudo sh`) or [install a release archive manually](./getting-started.en-US.md#install-by-hand).
With either option, you manage upgrades yourself.

The [container images](./getting-started.en-US.md#install-with-a-container-image)
use the packaged binaries and configuration: `ghcr.io/kynocdn/kyno-front`
for the gateway and `ghcr.io/kynocdn/kyno-tun` for the tunnel client. For
example, `docker pull ghcr.io/kynocdn/kyno-front:v0.3.0`.

## Before you install

### Supported distributions

The build derives the package's minimum glibc version from the highest
`GLIBC_x.y` symbol version the binary requires. The current minimum is
**2.34**.

| Distribution | glibc | Supported |
| --- | --- | --- |
| Debian 12 / 13 | 2.36 / 2.41 | yes |
| Ubuntu 22.04 / 24.04 | 2.35 / 2.39 | yes |
| Rocky 9 / Alma 9 / RHEL 9 | 2.34 | yes |
| Debian 11 | 2.31 | no |
| RHEL 8 / CentOS 7 | 2.28 / 2.17 | no |

If the system's glibc is too old, `apt` or `dnf` reports an unsatisfied
dependency.

### Architectures

`amd64` and `arm64` are both built. The rpm repository carries one set of metadata for both; `dnf` picks the package that matches the machine.

## Debian / Ubuntu

### 1. Install the public key

Install the project's public key so `apt` can verify the repository metadata.
Compare it with the [published fingerprint](#the-public-keys-fingerprint).

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://kynocdn.github.io/kynofront/kynofront-archive-keyring.gpg \
  | sudo tee /etc/apt/keyrings/kynofront-archive-keyring.gpg > /dev/null
```

### 2. Add the source

```bash
echo "deb [signed-by=/etc/apt/keyrings/kynofront-archive-keyring.gpg] https://kynocdn.github.io/kynofront stable main" \
  | sudo tee /etc/apt/sources.list.d/kynofront.list
```

### 3. Install

```bash
sudo apt update
sudo apt install kyno-front
```

The package enables the gateway to start at boot but does not start it
immediately. Edit `/etc/kynofront/front.yml` before starting it: set a new admin
password, restrict the admin listener, and set a contact address for ACME.
See the [production checklist](./getting-started.en-US.md#before-you-go-to-production).

```bash
sudo systemctl start kyno-front
```

Install the tunnel client separately on the host that can reach the private
backend:

```bash
sudo apt install kyno-tun
```

The package leaves `kyno-tun` disabled. Register a tunnel node in the
gateway's admin UI and put the matching `(name, token)` credentials in
`/etc/kynofront/tun.yml` before starting the service.

## RHEL / Rocky / Alma

### 1. Add the repository

```bash
sudo tee /etc/yum.repos.d/kynofront.repo > /dev/null <<'EOF'
[kynofront]
name=KynoFront
baseurl=https://kynocdn.github.io/kynofront/rpm/
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=https://kynocdn.github.io/kynofront/kynofront-archive-keyring.asc
EOF
```

`gpgcheck=1` verifies package signatures. `repo_gpgcheck=1` verifies
repository metadata.

### 2. Install

```bash
sudo dnf install kyno-front
```

Edit `/etc/kynofront/front.yml` before starting the gateway. See the
[production checklist](./getting-started.en-US.md#before-you-go-to-production).

```bash
sudo systemctl start kyno-front
```

## The public key's fingerprint

To check the downloaded repository key, compare its fingerprint with the
value below:

```bash
gpg --show-keys --with-fingerprint /etc/apt/keyrings/kynofront-archive-keyring.gpg
```

```
pub   rsa4096 2026-12-15 [SC]
      8F20 3336 C201 90AA B01D  4C36 2181 D83D 6610 8B18
uid                      Pangolin Archive Key <noreply@github.com>
```

**Fingerprint: `8F203336C20190AAB01D4C362181D83D66108B18`**

The UID's old name predates the rename: the key was never reissued, so `gpg`
still shows the user ID it was created with. Compare the fingerprint.

The archive key signs `apt` and RPM repository metadata and the RPM packages
in the repository. It does not sign the release archives and is separate from
personal keys. See the [release procedure](./release.md#packages-and-the-repository)
for key rotation.

## What is in the packages

> The maintainer address in the package metadata is still the placeholder `KynoFront maintainers <noreply@github.com>` — replace it with a real contact address before the first release.

| Package | What it installs |
| --- | --- |
| `kyno-front` | The gateway: `/usr/bin/kyno-front`, the systemd unit, `/etc/kynofront/front.yml` |
| `kyno-tun` | The tunnel client: `/usr/bin/kyno-tun`, the systemd unit, `/etc/kynofront/tun.yml` |

The gateway's runtime directories:

| Path | Mode / owner | What lands there |
| --- | --- | --- |
| `/var/lib/kynofront/` | 0750 kynofront:kynofront | `kynofront.db` (SQLite), `certs/` (the ACME certificates) |
| `/var/log/kynofront/bots/` | 0750 kynofront:kynofront | the bot log JSONL |
| `/var/log/kynofront/referers/` | 0750 kynofront:kynofront | the referral log JSONL |
| `/var/log/kynofront/access/` | 0750 kynofront:kynofront | the access log JSONL |
| `/var/cache/kynofront/bots/` | 0750 kynofront:kynofront | the knownbots address-list cache |
| `/var/cache/kynofront/cache/` | 0750 kynofront:kynofront | the edge cache's disk tier (the static-asset cache — see [design/cache.md](design/cache.md)) |
| `/etc/tmpfiles.d/kynofront.conf` | 0644 root:root | creates the three log directories; the retention is the gateway's own (`system_config` row, issue #406) |

The tunnel client stores its trust-on-first-use pin and QUIC failure record
under `/var/lib/kyno-tun/`. It writes logs to stderr, which systemd
captures in the journal. It does not write separate log files.

The packages do not ship runtime state. The running service creates the
database, certificates, and logs in the directories the package provides.

### State file and directory modes

Every state file the gateway creates is born `0600`: the SQLite database (and
the `-wal` / `-shm` companions SQLite creates beside it), the three JSONL logs
(bot, referral, access), the process log, the certificate blobs and the ACME
account key. Every directory the gateway creates for them is born `0750`;
ownership stays `kynofront:kynofront`.

The rule is creation-only: files and directories that already exist are never
modified, and upgrading does not tighten an existing installation's modes. To
tighten an older installation, the operator has to `chmod` / `chown` it by hand.

Because the JSONL logs are per-UTC-day files, the process log rolls at UTC
midnight and a new certificate blob is written on the next issuance or
installation, a log shipper or backup tool running as another unprivileged
user loses access when the next new file appears — such tools must run as
`kynofront` (or root).

Install only `kyno-tun` on a private backend host that needs a tunnel.
The client uses an outbound connection and does not bind ports 80 or 443.
On the gateway, HTTP uses TCP 80, HTTPS uses TCP 443, and HTTP/3 for directly
served sites uses UDP 443. The tunnel listener uses UDP 9001 for QUIC and
TCP 9001 for WebSocket/TCP fallback by default. See the
[production checklist](./getting-started.en-US.md#before-you-go-to-production)
for when to expose those ports.

### The configuration files are conffiles

The packages mark `/etc/kynofront/front.yml` and `/etc/kynofront/tun.yml` as
configuration files (`config|noreplace` in the package definition). Keep your
local copy when the package manager offers a replacement, and review any new
template separately.

> **Upgrading from the old tunnel client configuration.** `tun.yml`
> used to be flat (`server:` / `token:` / `name:`) and is now a
> `gateways:` list, one entry per gateway. The current binary can't read a
> retained flat file (`missing field gateways`). On upgrade, the postinstall
> script detects this format, stops the tunnel client, and prints the keys
> to move. Start it again with
> `systemctl start kyno-tun` once the file is migrated; the
> migration is described in
> [`configuration.md`](./configuration.md#migrating-from-the-flat-format).

### Versions

The package version comes from the release tag: the leading `v` is dropped and the Debian revision is `1`.

| Tag | deb | rpm |
| --- | --- | --- |
| `v0.3.0` | `0.3.0-1` | `0.3.0-1` (Version 0.3.0 / Release 1) |
| `v1.2.3-rc1` | `1.2.3~rc1-1` | `1.2.3~rc1-1` |

A prerelease uses `~` so it sorts before the corresponding final release:
`1.2.3~rc1-1 < 1.2.3-1`.

The binary's `--version` reports the compiled workspace version, in the
form `v0.3.0`. It does not include the package revision.

## Upgrading

> **The source address and the package names changed.** The repository moved from
> `cnlangzi` to `kynocdn` in December 2026, and the product was renamed from
> Pangolin to KynoFront. The old source address
> `https://cnlangzi.github.io/pangolin` no longer serves the package repository,
> and `apt upgrade` does not replace `pangolin-ngx` / `pangolin-tun` with
> `kyno-front` / `kyno-tun`. Before you upgrade, change the source address to
> `https://kynocdn.github.io/kynofront` and install the new packages:
>
> - Debian / Ubuntu: edit `/etc/apt/sources.list.d/kynofront.list`
> - RHEL / Rocky / Alma: edit `/etc/yum.repos.d/kynofront.repo`
>
> Leave it alone and `apt update` fails with a 404, and `dnf upgrade` finds no
> package.

```bash
sudo apt update && sudo apt install kyno-front kyno-tun   # Debian / Ubuntu
sudo dnf install kyno-front kyno-tun                      # RHEL / Rocky / Alma
```

An upgrade replaces the binary and the systemd unit. It normally restarts
running services with `systemctl try-restart` and does not start stopped
services. A running tunnel client with the old flat configuration is
stopped for migration. To restart the gateway yourself:

```bash
sudo systemctl restart kyno-front
```

An upgrade leaves the enable state alone: a unit you disabled with `systemctl disable` stays disabled.

## Uninstalling

```bash
sudo apt remove kyno-front               # Debian / Ubuntu
sudo dnf remove kyno-front               # RHEL / Rocky / Alma
```

The uninstall stops the service and takes the unit out of the boot sequence, but it does **not** delete the runtime data — the database and the certificates under `/var/lib/kynofront/` are still there. Remove them by hand once you are sure:

```bash
sudo rm -rf /var/lib/kynofront
```

On Debian and Ubuntu, `apt remove` keeps `/etc/kynofront/front.yml`. To remove
that configuration too, use `purge`:

```bash
sudo apt purge kyno-front      # Debian / Ubuntu
```

## Migrating from `/usr/local/kynofront`

If you installed an archive or used the [one-line installer](./getting-started.en-US.md#one-line-installation),
your data may be in `/usr/local/kynofront/`. The packages use `/usr/bin`,
`/etc/kynofront`, and `/var/lib` instead.

The postinstall script warns when it finds an older installation. It does not
migrate or delete data, and it does not stop the installation.

By hand:

```bash
# 1. Stop the old service
sudo systemctl stop kyno-front        # the old script installs the same unit name

# 2. Install the package
sudo apt install kyno-front

# 3. Move the database (the gateway's database is relative to the
#    working directory and its file name is fixed)
sudo cp -a /usr/local/kynofront/kynofront.db /var/lib/kynofront/kynofront.db
sudo chown kynofront:kynofront /var/lib/kynofront/kynofront.db

# 4. Move the certificates (if you use self-signed certificate blobs)
sudo cp -a /usr/local/kynofront/certs/. /var/lib/kynofront/certs/
sudo chown -R kynofront:kynofront /var/lib/kynofront/certs

# 5. Fix the configuration: the paths are different now
#    /usr/local/kynofront/front.yml  →  /etc/kynofront/front.yml
#    and cert_dir, log.bot.dir and log.referer.dir inside it have to
#    become /var/lib/… and /var/log/…
sudo vi /etc/kynofront/front.yml

# 6. Start the new one
sudo systemctl start kyno-front
```

Step 5 cannot be skipped: the old configuration's paths are relative to the working directory, the new one's are absolute, and the two mean different things.

Once the new gateway is serving, the old directory can go:

```bash
sudo rm -rf /usr/local/kynofront
```

## Troubleshooting

### `NO_PUBKEY` / `The following signatures couldn't be verified`

The public key is missing or wrong.

```bash
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://kynocdn.github.io/kynofront/kynofront-archive-keyring.gpg \
  | sudo tee /etc/apt/keyrings/kynofront-archive-keyring.gpg > /dev/null
sudo apt update
```

If the fingerprint does not match, verify whether the project rotated its
key before trusting the downloaded key. See [the fingerprint](#the-public-keys-fingerprint).

### `apt update` says `Release file expired`

The KynoFront repository does not publish `Valid-Until`. Check which source
the error names, then retry `sudo apt update` after correcting the source if
needed. See [Upgrading](#upgrading) for the current KynoFront source URL.

### `apt install` says `libc6 (>= 2.34) ... but your version of libc6 is older`

The machine's glibc is below the measured floor. See the [supported distributions](#supported-distributions) table.

### `dnf install` says `package ... requires glibc >= 2.34`

The system's glibc is below the package minimum. See
[supported distributions](#supported-distributions).

### The service does not come up after the installation

```bash
sudo systemctl status kyno-front
sudo journalctl -u kyno-front -n 50
```

If the journal reports an address already in use, another service may be
listening on 80 or 443. `sudo ss -tlnp | grep ':80'` shows which process is
listening on port 80.

Before serving traffic, also change the default `admin.password`, restrict
`admin.addr` from `0.0.0.0:9081`, and set `acme.email` to an address that can
receive mail in `/etc/kynofront/front.yml`. These are production configuration
steps, not explanations for a port conflict.

### The tunnel node restarts in a loop

```bash
sudo journalctl -u kyno-tun -n 50
```

If the gateway rejects the handshake, check that its admin UI has a tunnel
node with the same `(name, token)` as the client configuration. After
correcting the credentials, run `systemctl start kyno-tun`.

### `sudo apt install kyno-front` says `trying to overwrite ... which is also in package`

The message identifies another package that owns the file. Check the
reported package and path before retrying. An unmanaged install in
`/usr/local/kynofront` does not itself cause a package ownership conflict; use
the [migration steps](#migrating-from-usrlocalkynofront) if you also have that
installation.

### Checking which version is installed

```bash
dpkg -l kyno-front        # Debian / Ubuntu
rpm -q kyno-front         # RHEL / Rocky / Alma
/usr/bin/kyno-front --version
```

The first two are the package version; the third is what the binary reports itself.

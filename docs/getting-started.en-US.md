# Install and deploy KynoFront

[中文](./getting-started.md)

Install the self-hosted reverse proxy, connect a backend, and set up automatic
HTTPS for your domains. Start with a Linux package or a container image, or
use a release archive or build from source. Before exposing the gateway to
traffic, follow the [production checklist](#before-you-go-to-production).

## Quick start

### Install with a package manager

For Linux, use the project's signed package repository. Once you add the
repository, `apt` or `dnf` can install KynoFront and manage updates:

```bash
sudo apt install kyno-front     # Debian / Ubuntu
sudo dnf install kyno-front     # RHEL / Rocky / Alma
```

Add the repository before running the install command:

```bash
# Debian / Ubuntu
sudo install -d -m 0755 /etc/apt/keyrings
curl -fsSL https://kynocdn.github.io/kynofront/kynofront-archive-keyring.gpg \
  | sudo tee /etc/apt/keyrings/kynofront-archive-keyring.gpg > /dev/null
echo "deb [signed-by=/etc/apt/keyrings/kynofront-archive-keyring.gpg] https://kynocdn.github.io/kynofront stable main" \
  | sudo tee /etc/apt/sources.list.d/kynofront.list
sudo apt update
```

```ini
# RHEL / Rocky / Alma — /etc/yum.repos.d/kynofront.repo
[kynofront]
name=KynoFront
baseurl=https://kynocdn.github.io/kynofront/rpm/
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=https://kynocdn.github.io/kynofront/kynofront-archive-keyring.asc
```

Installing the package enables the gateway to start at boot but does not
start it immediately. Edit `/etc/kynofront/front.yml` before starting it:

```bash
sudo systemctl start kyno-front
```

The tunnel client is a separate package (`sudo apt install kyno-tun`).
The package leaves the service disabled. Register a tunnel node with matching
`(name, token)` credentials in the gateway's admin UI before connecting it.

The full procedure — the key's fingerprint, the supported distributions, upgrading, uninstalling, migrating from `/usr/local/kynofront` and the troubleshooting notes — is in [packaging.en-US.md](./packaging.en-US.md).

### Install with a container image

The official container image is available for `linux/amd64` and `linux/arm64`:

```bash
docker pull ghcr.io/kynocdn/kyno-front:v0.3.0
```

> **The images moved to a new namespace.** The images are published under
> `ghcr.io/kynocdn/` now. The previous namespace `ghcr.io/cnlangzi/` is frozen at
> `v0.0.7`: the old command `docker pull ghcr.io/cnlangzi/pangolin-ngx:latest`
> still succeeds, but it silently yields a stale image. Use
> `ghcr.io/kynocdn/kyno-front` instead.

The image contains the same binary and configuration as the Debian package.
The gateway reads `/etc/kynofront/front.yml` and listens on ports `80` and `443`.
Run the gateway:

```bash
docker run -d --name kyno-front \
  -p 80:80 -p 443:443 -p 9081:9081 \
  -p 9001:9001/udp -p 9001:9001 \
  -v kynofront-data:/var/lib/kynofront \
  -v kynofront-logs:/var/log/kynofront \
  -v kynofront-cache:/var/cache/kynofront \
  ghcr.io/kynocdn/kyno-front:v0.3.0
```

The named volumes persist the database and certificates, logs, and caches
when you remove or replace the container.

The tunnel client has its own image:

```bash
docker run -d --name kyno-tun \
  -v kyno-tun-data:/var/lib/kyno-tun \
  ghcr.io/kynocdn/kyno-tun:v0.3.0
```

The tunnel client does not need an inbound port. It opens an outbound
connection to the gateway, whose `tunnel.addr` listens on `0.0.0.0:9001` by
default. The gateway opens request streams back over that connection. Set
the client's `server` to a gateway address the container can reach.

Both images run as the unprivileged `kynofront` user (uid/gid `1000`).
The packaged gateway configuration uses the privileged ports 80 and 443,
so `/usr/bin/kyno-front` carries the `cap_net_bind_service` file
capability; the tunnel node carries no capability. The configuration
files are `root:kynofront` with mode `0640`, and the state directories
belong to `kynofront`.

Container caveats:

- **`--security-opt no-new-privileges:true` or `--cap-drop=ALL`.** Both
  stop the kernel from granting the gateway's file capability, so
  binding 80 and 443 fails and the gateway exits at startup. Mount a
  configuration that binds unprivileged ports instead, or add
  `--sysctl net.ipv4.ip_unprivileged_port_start=0` to the `docker run`
  command. The file capability needs `CAP_NET_BIND_SERVICE` to stay in
  the container's bounding set.
- **A configuration mounted `root:root` mode `0600`.** The host file
  keeps its owner and mode inside the container, so the unprivileged
  user cannot read it and the gateway exits with a configuration error.
  Give the file group `kynofront` (gid `1000`) and mode `0640`, or as a
  last resort run the container with `--user 0:0`.
- **Named volumes created by an earlier image.** Those volumes are owned
  by root, so the gateway cannot write its database or certificates.
  Hand them to uid 1000 once; repeat for the log and cache volumes and
  for `kyno-tun-data` on the tunnel node:

  ```bash
  docker run --rm --user root \
    -v kynofront-data:/var/lib/kynofront \
    --entrypoint chown ghcr.io/kynocdn/kyno-front:v0.3.0 \
    -R 1000:1000 /var/lib/kynofront
  ```

⚠ **Before you go to production** (the full checklist is in [Before you
go to production](#before-you-go-to-production)):

- [ ] **Change `admin.password`.** The configuration in the image says
  `admin`, which is a public value, and the gateway does **not** warn
  about it.
- [ ] **Narrow `admin.addr`.** It is `0.0.0.0:9081`, which exposes the
  admin UI to the whole network.
- [ ] **Set `acme.email` to an address that can receive mail.** It is empty in
  the image.
- [ ] **Mount your configuration.** Mount the edited `front.yml` at
  `/etc/kynofront/front.yml` so the container reads your settings at startup.
- [ ] **If you use the tunnel, register the tunnel node first.** Create the
  `(name, token)` entry in the gateway's admin UI and use the matching
  credentials in the `tun.yml` you mount at `/etc/kynofront/tun.yml`.

The image contract and the publishing procedure are in
[release.md](./release.md).

### Build from source

Requires Rust 1.96.

```bash
git clone https://github.com/kynocdn/kynofront.git
cd kynofront
make build
```

`make build` produces two binaries:

```
./bin/kyno-front
./bin/kyno-tun
```

The first is the gateway; the second is the tunnel client. The build also
generates the admin UI stylesheet (`make build-css` downloads the Tailwind
CLI on its first run).

Run it with the repository's development configuration:

```bash
make start-front
```

The gateway reads `./front.yml` from the current directory, listens on `8000` /
`8443`, and serves the admin UI at `http://127.0.0.1:9081/` (default user and
password are both `admin`). **Read [Before you go to
production](#before-you-go-to-production) before putting this in front of
real traffic.**

### One-line installation

The one-line installer supports Linux (x86_64 and arm64) and macOS (Apple
silicon and Intel). Install one component per invocation: the gateway on the
public-facing host or the tunnel client on a host that can reach your private
backend.

```bash
# gateway
curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- front

# tunnel node
curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- tun
```

The script works in this order:

1. Detects the platform (`uname -s` / `uname -m`) and component (`front` / `tun`), and selects the matching release archive.
2. Resolves the version: the **latest stable release** by default (following the `releases/latest` redirect), or a specific version pinned with `KYNO_FRONT_VERSION=v0.3.0`.
3. Downloads the archive, `SHA256SUMS.txt` and the selected component's systemd unit, and verifies every SHA-256 digest.
4. Writes files only after verification succeeds: unpacks into `/usr/local/kynofront` and installs only the selected component's binary (`0755`) and configuration (`0600`); the gateway install also creates `certs/`, `logs/bots/`, `logs/referers/` and `logs/access/`.
5. For the gateway, rewrites five production settings in `front.yml` (ports, admin password, ACME email and log level); `tun.yml` is left untouched.
6. On Linux, creates the `kynofront` system user and installs the selected systemd unit. It enables and starts the gateway. The tunnel client stays stopped until you register the tunnel node, configure `tun.yml`, and run `systemctl enable --now kyno-tun`.

If a digest does not match, the script exits **before writing anything**, leaving no files in the install directory. Re-running is safe: existing `front.yml` / `tun.yml` files are preserved, existing binaries and systemd units are renamed to `.bak` before replacement, and a running gateway is restarted with the new binary.

On Linux, the installer starts `kyno-front` from `/usr/local/kynofront` as
a systemd service on ports `80` and `443`. The local admin UI is at
`http://<host>:9081/` (default user `admin`, default password `kynofront`).
Change those public defaults as described in the production checklist.

Arguments and environment variables:

| Argument / variable | Default | Description |
| --- | --- | --- |
| first argument / `KYNO_FRONT_COMPONENT` | required | Component to install: `front` (gateway) or `tun` (tunnel client). The recommended form is `... \| sudo sh -s -- front`; `KYNO_FRONT_COMPONENT=tun` also works |
| `KYNO_FRONT_VERSION` | empty (latest stable release) | Pins the version; `0.3.0` and `v0.3.0` both work. Only releases that **include the packaged configuration (`front.yml` / `tun.yml`) and systemd units** are supported; install older releases by hand |
| `KYNO_FRONT_INSTALL_DIR` | `/usr/local/kynofront` | Where the component is installed (must be an absolute path) |
| `KYNO_FRONT_BASE_URL` | `https://github.com/kynocdn/kynofront/releases/download` | Base URL for downloads |
| `KYNO_FRONT_LATEST_URL` | `https://github.com/kynocdn/kynofront/releases/latest` | URL used to resolve the latest version |
| `KYNO_FRONT_NO_SERVICE` | unset | Set to `1` to skip the system user, unit installation and all `systemctl` calls |
| `KYNO_FRONT_SYSTEMD_DIR` | `/etc/systemd/system` | Where the systemd unit is installed |

macOS has no systemd: the script only writes the files (rewriting the gateway configuration when installing `front`) and then prints the start command for the selected component. Ports `80` / `443` are privileged — run the gateway as root, or change `addr.http` / `addr.https` back to `8000` / `8443`.

On Linux the shipped systemd unit sets `ProtectHome=yes`, so
`KYNO_FRONT_INSTALL_DIR` must not point under `/home`, `/root` or
`/run/user`. Install outside those directories; to keep an existing
installation there, add a systemd drop-in with an empty `ProtectHome=`
(for example `sudo systemctl edit kyno-front`, then a `ProtectHome=`
line).

### Install by hand

Every release publishes one archive per platform plus a checksum file on
GitHub Releases. Linux (`linux_amd64` / `linux_arm64`) and macOS
(`macos_arm64` / `macos_x64`) ship as `.tar.gz` containing four files:

| File | What it is |
| --- | --- |
| `kyno-front` | The gateway binary |
| `kyno-tun` | The tunnel client binary |
| `front.yml` | Gateway configuration template (holds the admin password, mode 0600) |
| `tun.yml` | Tunnel client configuration template (holds the bearer token, mode 0600) |

Windows (`windows_amd64` / `windows_arm64`) ships as a `.zip` holding only
`kyno-tun.exe` and `tun.yml` — the gateway depends on Unix-only APIs,
so there is no Windows build of it.

Download, verify and unpack (`v0.3.0` below is an example — substitute the
version you want to install):

```bash
VERSION=v0.3.0
curl -LO "https://github.com/kynocdn/kynofront/releases/download/${VERSION}/kynofront_${VERSION}_linux_amd64.tar.gz"
curl -LO "https://github.com/kynocdn/kynofront/releases/download/${VERSION}/SHA256SUMS.txt"

sha256sum -c SHA256SUMS.txt

sudo mkdir -p /usr/local/kynofront
sudo tar -xzf "kynofront_${VERSION}_linux_amd64.tar.gz" -C /usr/local/kynofront
```

(The `v0.0.2` archive and the ones before it hold only the two binaries, not
the two configuration files.)

After unpacking, `/usr/local/kynofront` holds exactly the four files above.
Run it:

```bash
cd /usr/local/kynofront
./kyno-front
```

The `front.yml` / `tun.yml` in the archive are **development defaults**, not a
production configuration — the ports, the admin password, the paths and the
token all have to change. The full list is in
[Before you go to production](#before-you-go-to-production).

> The example above is Linux amd64; on the other platforms substitute
> `linux_arm64` / `macos_arm64` / `macos_x64` for `linux_amd64` in the file
> name. The Windows `.zip` unpacks with Explorer or
> `tar -xf kynofront_${VERSION}_windows_amd64.zip`. The full artifact list
> and the platform policy are in [the release procedure](release.md).

## Connect your first site

1. In the local admin UI, add a site and set its backend address. If the
   gateway can reach it directly, use a backend such as
   `http://127.0.0.1:8080`. If the backend is private, register a tunnel node,
   connect `kyno-tun`, and use a backend such as
   `office:http://192.168.1.100:8080`. See the [backend format](./features.en-US.md#the-backend-field-format).
2. Add each domain to the site. Point DNS at the gateway for a direct
   deployment, or use your CDN or load balancer's DNS setup. If KynoFront
   should manage HTTPS, enable automatic certificate issuance for each domain
   and choose a challenge compatible with your DNS and routing. Wildcard
   domains cannot use HTTP-01.
3. If a CDN or load balancer is in front, select its provider in the admin UI
   so logs, bot verification, and rate limits can use the forwarded client
   IP. To restrict direct access to the origin, configure origin protection
   with a nonempty allowlist for the upstream proxy's connection addresses.
   See the [provider guide](./design/provider.md).
4. Open the site over HTTPS and check the response and access log. For a
   site behind a proxy, confirm that the log shows your client IP. Use
   **Bot logs** (`/logs/bots`) to check verified crawler requests as they arrive.

The local admin UI opens on **Overview**. The optional **KynoDash** in
Settings is for managing a fleet; you do not need it to run a single gateway.

## Before you go to production

The configuration in the release archive is there so that `make start-front`
runs on a development machine without privileges. **It cannot be used
unchanged in production.** The one-line installer does part of the work;
the rest is yours, item by item — each with its reason:

### What the one-line installer already did

(If you installed the archive by hand, these are yours to change.)

- [x] **`addr.http` / `addr.https` → `0.0.0.0:80` / `0.0.0.0:443`.** The
  archive ships `8000` / `8443` (development defaults). Ports 80 and 443 are
  privileged and need root or `CAP_NET_BIND_SERVICE` — the packaged systemd
  unit grants the latter, so an unprivileged user can still bind them.
- [x] **`admin.password` → `kynofront`.** The archive ships `admin`. **But
  `kynofront` is a published value — still change it, see below.**
- [x] **`acme.email` → `kynofront@<host>.local`.** The archive ships an empty
  string. **But that is a placeholder, not a mailbox — still change it, see
  below.**
- [x] **`log.level` → `info`.** The archive ships `debug`. A noisy deployment
  can go down to `warn`.
- [x] **Installed modes**: the binaries `0755`, `front.yml` / `tun.yml` `0600`
  (they carry the admin password and the bearer token).
- [x] **Runtime directories**: `certs/`, `logs/bots/`, `logs/referers/`, `logs/access/`.
- [x] **The `kynofront` system user, the systemd units and a running gateway**
  (Linux; on macOS there is no systemd, so the script prints the start
  command instead).

### What is still left to do

- [ ] **`admin.password` — change it.** The script writes `kynofront`, which is
  a published value. The gateway emits **no** warning about the default, and
  nothing in the log will tell you.
- [ ] **`admin.addr` — narrow it.** The archive ships `0.0.0.0:9081`, which
  exposes the admin UI to the whole network. Use `127.0.0.1:9081` (and reach it
  over an SSH port-forward) or an address that is only reachable from your
  internal network.
- [ ] **`acme.email` — fill in a real address.** The script writes
  `kynofront@<host>.local` — a placeholder, not an address that receives mail.
- [ ] **`acme.cert_dir`, `log.file`, `log.bot.dir`, `log.referer.dir`,
  `log.access_log_dir` — make them absolute paths.** The archive ships relative
  paths (`./certs`, `./logs/bots`, `./logs/referers`, `./logs/access`) that
  follow the **working directory**. The
  systemd unit's working directory is `/usr/local/kynofront`, so your logs land
  somewhere you did not expect. `log.file` defaults to an empty string (stderr
  only, nothing on disk); give it an absolute path such as
  `/var/log/kynofront/kynofront.log` if you want a file.
- [ ] **If you use the tunnel, make `tunnel.addr` reachable from the client.**
  QUIC uses UDP 9001 by default, while the WebSocket/TCP fallback uses TCP
  9001. If only TCP is reachable and the client uses `transport: auto`,
  it falls back to the unencrypted transport.
- [ ] **Allow UDP 443 if KynoFront serves HTTP/3 directly.** The HTTP/3
  endpoint uses the same port number as HTTPS, but over UDP. If UDP is
  blocked, clients fall back to HTTP/2 or HTTP/1.1. If the gateway should
  not listen for HTTP/3, set `tls.enable_h3` to `false`. A reload cannot
  take over if HTTP/3 is enabled and the UDP socket cannot bind.
- [ ] **Set `tls.alt_svc_port` to advertise HTTP/3 for directly served sites.**
  KynoFront does not send `Alt-Svc` by default because it does not know which
  UDP port clients can reach. If the HTTP/3 endpoint is bound and clients can
  reach UDP 443, setting the key to `443` produces
  `Alt-Svc: h3=":443"; ma=300` on eligible responses.
- [ ] **`tun.yml`'s `server`, `token` and `name` — change all three.** They
  live in the entry of the `gateways` list; the archive ships
  `127.0.0.1:9001`, `dev` and `local`. `server` must point at the gateway's
  `tunnel.addr`; `token` must be a real token; `name` is this tunnel node's
  name. To reach more than one gateway, add another entry to the list — each
  gateway gets its own session.
- [ ] **Create the matching `(name, token)` row in the admin UI.** The gateway
  does **not** auto-register tunnel nodes — a handshake that finds no matching
  row is refused. Create the entry before starting the tunnel client with
  `systemctl enable --now kyno-tun`.

Additionally: `front.yml` and `tun.yml` hold secrets, so keep their mode at
`0600` — the one-line installer and the archive both do.

## Operations

### Where the configuration files live

| Program | Default path | How to override |
| --- | --- | --- |
| `kyno-front` | `./front.yml` in the current working directory | `--config <path>` (short form `-c`) |
| `kyno-tun` | `./tun.yml` in the current working directory | `--config <path>` (short form `-c`) |

KynoFront reads the specified file without searching other directories.
The one-line installer's systemd unit uses
`WorkingDirectory=/usr/local/kynofront` and
`ExecStart=/usr/local/kynofront/kyno-front --config /usr/local/kynofront/front.yml`.
The Linux packages use a [different layout](./packaging.en-US.md#what-is-in-the-packages).

### Environment-variable overrides

Both configuration files are loaded with `figment`, so environment variables
override the YAML **field by field**:

- prefix: `FRONT_` for `front.yml`, `TUN_` for `tun.yml`;
- the nested-key separator is a **double underscore** `__`;
- variable names are matched to configuration keys in lower case;
- environment variables replace whole lists, not individual entries.
  `TUN_GATEWAYS` replaces the tunnel client's `gateways` list.

```bash
FRONT_ADDR__HTTP=":8080" ./kyno-front
FRONT_ADMIN__PASSWORD=secret ./kyno-front
FRONT_ACME__CERT_DIR=/etc/kynofront/certs ./kyno-front
TUN_GATEWAYS='[{server="gw.example.com:9001",token="abc123",name="office"}]' ./kyno-tun
TUN_LOG__LEVEL=debug ./kyno-tun
```

Precedence: environment variables already exported in the shell > the `.env`
file > the values in the YAML. The loader never scans the YAML text for `$VAR`
placeholders. The complete field reference is in
[`configuration.md`](./configuration.md).

### Log and JSONL output

| Key | Default | What it is |
| --- | --- | --- |
| `log.level` | `info` | `trace` / `debug` / `info` / `warn` / `error`. The archive ships `debug`. |
| `log.file` | empty | An empty string means stderr only, nothing on disk. |
| `log.bot.dir` | `./logs/bots` | The bot log directory; files are named `bot-YYYY-MM-DD.jsonl`. |
| `log.bot.cache_dir` | `./logs/bots/cache` | The root of the knownbots address-list cache. |
| `log.referer.dir` | `./logs/referers` | The referral JSONL directory; files are named `referer-YYYY-MM-DD.jsonl`. |
| `log.access_log_dir` | `./logs/access` | The access-log JSONL directory; files are named `access-YYYY-MM-DD.jsonl` and carry one line per proxied request. |

All three JSONL logs rotate daily at midnight UTC. A background task writes
the access log, so forwarding does not wait for disk writes. Traffic
statistics are in-memory only and reset on restart.

The database is SQLite, in a file fixed at **`kynofront.db` in the current
working directory** — that path has **no configuration key and no
command-line flag**, so use a different working directory to use a different
one. The field-by-field description of the fourteen tables is in
[the schema](./schema.md); the migration mechanism, the version history and
the database location are in [database migrations](./migrations.md).

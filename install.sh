#!/bin/sh
#
# One-line installer for one KynoFront component.  The gateway and the
# tunnel node usually live on different hosts, so the installer installs
# exactly one of them:
#
#   curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- front
#   curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- tun
#
# What it does, in order:
#
#   1. works out the platform (Linux / macOS, x86_64 / arm64), the
#      version to install (the latest stable release unless
#      KYNO_FRONT_VERSION pins one) and the component to install;
#   2. downloads the release archive, the checksum file and the selected
#      component's systemd unit — and verifies every one of them against
#      SHA256SUMS.txt BEFORE touching the install directory, so a failed
#      install never leaves a half-written component behind;
#   3. unpacks the archive into the install directory and installs only
#      the selected component's binary (0755) and configuration (0600);
#   4. for the gateway, rewrites the five gateway settings that have to
#      change between a developer checkout and a production host;
#   5. on Linux, creates the `kynofront` system user, installs the
#      selected systemd unit and starts the gateway (the tunnel node is
#      left stopped until its (name, token) row exists);
#   6. prints what the operator still has to do.
#
# POSIX `sh` only.  macOS ships bash 3.2 and Linux bash 5.x, and a
# bashism would break the installer on one of the two platforms it
# exists to serve.
#
# Environment variables (all optional except the component):
#
#   KYNO_FRONT_COMPONENT    what to install: `front` (gateway) or `tun`
#                         (tunnel node).  Required unless passed as the
#                         first argument (`sh -s -- front` / `sh -s -- tun`).
#   KYNO_FRONT_VERSION      version to install, e.g. v0.3.0.  Unset means
#                         "the latest stable release".
#   KYNO_FRONT_INSTALL_DIR  where the gateway is installed.
#                         Default: /usr/local/kynofront
#   KYNO_FRONT_BASE_URL     release download base.  The artefacts live at
#                         $KYNO_FRONT_BASE_URL/$VERSION/<asset>.
#                         Default: https://github.com/kynocdn/kynofront/releases/download
#   KYNO_FRONT_LATEST_URL   where the latest version is resolved from.
#                         Default: https://github.com/kynocdn/kynofront/releases/latest
#   KYNO_FRONT_NO_SERVICE   set to 1 to skip the system user, the systemd
#                         units and every systemctl call.
#   KYNO_FRONT_SYSTEMD_DIR  where the systemd units are installed.
#                         Default: /etc/systemd/system

set -eu

# ── configuration ───────────────────────────────────────────────────────────

install_dir_default='/usr/local/kynofront'
base_url_default='https://github.com/kynocdn/kynofront/releases/download'
latest_url_default='https://github.com/kynocdn/kynofront/releases/latest'
systemd_dir_default='/etc/systemd/system'

component="${KYNO_FRONT_COMPONENT:-}"
version="${KYNO_FRONT_VERSION:-}"
install_dir="${KYNO_FRONT_INSTALL_DIR:-$install_dir_default}"
base_url="${KYNO_FRONT_BASE_URL:-$base_url_default}"
latest_url="${KYNO_FRONT_LATEST_URL:-$latest_url_default}"
no_service="${KYNO_FRONT_NO_SERVICE:-}"
systemd_dir="${KYNO_FRONT_SYSTEMD_DIR:-$systemd_dir_default}"

# A trailing slash would leak into the systemd unit paths.
case "$install_dir" in
    /) ;;
    */) install_dir="${install_dir%/}" ;;
esac
case "$systemd_dir" in
    /) ;;
    */) systemd_dir="${systemd_dir%/}" ;;
esac

# The gateway's own defaults in the shipped front.yml.  The installer
# rewrites the two listen addresses and the log level; the tunnel port
# is left alone and only reported in the summary.
#
# The summary reports what is actually installed, so these are only the
# fallbacks for a configuration that does not carry the key.
admin_addr_default='0.0.0.0:9081'
admin_user_default='admin'
admin_password_default='kynofront'
tunnel_addr_default='0.0.0.0:9001'

# ── helpers ─────────────────────────────────────────────────────────────────

log() {
    printf '%s\n' "$*"
}

warn() {
    printf 'warning: %s\n' "$*" >&2
}

die() {
    printf 'error: %s\n' "$*" >&2
    exit 1
}

cleanup() {
    if [ -n "${work_dir:-}" ] && [ -d "${work_dir:-}" ]; then
        rm -rf "$work_dir"
    fi
}

# Escape the characters that are special in the replacement half of a
# `sed` expression: a backslash, an ampersand (which stands for the
# matched text) and the separator itself.
escape_sed() {
    printf '%s' "$1" | sed -e 's/[\\&|]/\\&/g'
}

# Show the default listener and credential warning before installation
# and again when the operator is ready to sign in.
print_admin_warning() {
    cat <<'EOF'
--------------------------------------------------------------------------
WARNING: The default admin configuration is not for public access.
  * The admin UI listens on all interfaces (0.0.0.0:9081).
  * It uses plain HTTP, so credentials and session cookies are not encrypted.
  * The installer sets the public default password "kynofront".
    The release archive uses the public default "admin".
Change the password and restrict `admin.addr` before exposing this host
to an untrusted network.
--------------------------------------------------------------------------
EOF
}

# The value of one key of the gateway configuration, looked up by its
# section.
#
# The summary has to report the configuration that is actually
# installed — which is the operator's own file when they kept one — so
# the values are read back instead of being repeated here.
config_value() {
    awk -v want_section="$2" -v want_key="$3" '
        /^[A-Za-z_][A-Za-z0-9_]*:/ {
            section = $0
            sub(/:.*$/, "", section)
            next
        }
        section == want_section && $0 ~ ("^  " want_key ":") {
            value = $0
            sub(/^  [A-Za-z_][A-Za-z0-9_]*:[ \t]*/, "", value)
            sub(/[ \t]*#.*$/, "", value)
            sub(/[ \t]+$/, "", value)
            print value
            exit
        }
    ' "$1"
}

# The command that prints the whole install procedure — used when the
# script cannot do it itself (no systemd) and on macOS.
print_manual_start() {
    if [ "$want_front" -eq 1 ]; then
        log ""
        log "Start the gateway manually:"
        log "  cd $install_dir && ./kyno-front --config $install_dir/front.yml"
        log ""
        log "The installed configuration binds $http_addr and $https_addr."
        if [ "$http_port" -lt 1024 ] 2>/dev/null; then
            log "Those are privileged ports: run the gateway as root, or grant it"
            log 'CAP_NET_BIND_SERVICE, or change `addr.http` / `addr.https` back to'
            log "the unprivileged 8000 / 8443."
        fi
    else
        log ""
        log "Start the tunnel client manually:"
        log "  cd $install_dir && ./kyno-tun --config $install_dir/tun.yml"
    fi
}

# ── the component ───────────────────────────────────────────────────────────

while [ "$#" -gt 0 ]; do
    case "$1" in
        front|tun)
            if [ -n "$component" ] && [ "$component" != "$1" ]; then
                die "conflicting components: KYNO_FRONT_COMPONENT=$component and argument $1"
            fi
            component="$1"
            shift
            ;;
        --component)
            [ "$#" -ge 2 ] || die "--component needs a value (front or tun)"
            component="$2"
            shift 2
            ;;
        --component=*)
            component="${1#--component=}"
            shift
            ;;
        -h|--help)
            log "usage: install.sh front|tun"
            log "  front  install the gateway (kyno-front)"
            log "  tun  install the tunnel node (kyno-tun)"
            exit 0
            ;;
        *)
            die "unknown argument '$1' — usage: install.sh front|tun"
            ;;
    esac
done

case "$component" in
    front) want_front=1; want_tun=0 ;;
    tun) want_front=0; want_tun=1 ;;
    '')
        die "choose what to install: front (gateway) or tun (tunnel node).
  curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- front
  curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- tun"
        ;;
    *)
        die "unknown component '$component' — choose front (gateway) or tun (tunnel node)"
        ;;
esac

# ── the platform ────────────────────────────────────────────────────────────

unsupported_platform() {
    die "unsupported platform: $os_name/$arch_name
KynoFront publishes one-line installers for these four platforms:
  linux_amd64   Linux   x86_64
  linux_arm64   Linux   aarch64
  macos_arm64   macOS   Apple Silicon
  macos_x64     macOS   Intel
Install by hand instead: https://github.com/kynocdn/kynofront/blob/main/docs/getting-started.md"
}

os_name=$(uname -s 2>/dev/null || printf 'unknown')
arch_name=$(uname -m 2>/dev/null || printf 'unknown')

case "$os_name" in
    Linux)
        case "$arch_name" in
            x86_64|amd64) target='linux_amd64' ;;
            aarch64|arm64) target='linux_arm64' ;;
            *) unsupported_platform ;;
        esac
        ;;
    Darwin)
        case "$arch_name" in
            arm64|aarch64) target='macos_arm64' ;;
            x86_64|amd64) target='macos_x64' ;;
            *) unsupported_platform ;;
        esac
        ;;
    *)
        unsupported_platform
        ;;
esac

# ── preflight ───────────────────────────────────────────────────────────────

command -v curl >/dev/null 2>&1 || die "curl is required — install curl and run the command again"
command -v tar >/dev/null 2>&1 || die "tar is required — install tar and run the command again"

# The install directory ends up in the unit's `WorkingDirectory=` and
# `ExecStart=`.  systemd resolves a relative path against `/`, so a
# relative install directory would produce a unit that starts a binary
# that is not there.
case "$install_dir" in
    /*) ;;
    *) die "KYNO_FRONT_INSTALL_DIR must be an absolute path, got '$install_dir'" ;;
esac

if [ "$want_front" -eq 1 ]; then
    print_admin_warning
fi

# ── the version ─────────────────────────────────────────────────────────────

# A version is `v<something>`; the leading `v` is added when it is
# missing so that `KYNO_FRONT_VERSION=0.3.0` and `KYNO_FRONT_VERSION=v0.3.0`
# mean the same thing.
validate_version() {
    vv_tag="$1"
    vv_what="$2"
    case "$vv_tag" in
        '')
            die "could not determine the version to install ($vv_what)"
            ;;
        *[!A-Za-z0-9._+-]*)
            die "invalid version '$vv_tag' ($vv_what)"
            ;;
    esac
    case "$vv_tag" in
        v[0-9]*) ;;
        *) die "invalid version '$vv_tag' ($vv_what)" ;;
    esac
}

if [ -n "$version" ]; then
    case "$version" in
        v*) ;;
        *) version="v$version" ;;
    esac
    validate_version "$version" "KYNO_FRONT_VERSION"
else
    # The `releases/latest` URL redirects to the tag page of the newest
    # stable release; the tag is the last path segment of the URL the
    # redirect landed on.  No API call — an unauthenticated GitHub API
    # request is rate-limited to 60 per hour per address.
    latest_effective=$(curl -fsSL -o /dev/null -w '%{url_effective}' "$latest_url") \
        || die "could not resolve the latest release from $latest_url"
    latest_effective=${latest_effective%%\?*}
    latest_effective=${latest_effective%%#*}
    latest_effective=${latest_effective%/}
    version=${latest_effective##*/}
    validate_version "$version" "the latest release at $latest_url"
fi

archive_name="kynofront_${version}_${target}.tar.gz"
archive_url="$base_url/$version/$archive_name"
sums_name='SHA256SUMS.txt'
sums_url="$base_url/$version/$sums_name"
unit_front_name='kyno-front.service'
unit_tun_name='kyno-tun.service'
unit_front_url="$base_url/$version/$unit_front_name"
unit_tun_url="$base_url/$version/$unit_tun_name"
if [ "$want_front" -eq 1 ]; then
    unit_name="$unit_front_name"
    unit_url="$unit_front_url"
else
    unit_name="$unit_tun_name"
    unit_url="$unit_tun_url"
fi

# ── the privilege check ─────────────────────────────────────────────────────

# The steps that need root are: writing into the install directory,
# creating the system user, installing the systemd units and calling
# systemctl.  Everything else works as an unprivileged user.
is_root() {
    [ "$(id -u 2>/dev/null || printf '1')" = '0' ]
}

# The nearest existing ancestor of the install directory — the directory
# that has to be writable for the install to work at all.
install_dir_parent() {
    idp_dir="$1"
    while [ ! -e "$idp_dir" ]; do
        idp_up="${idp_dir%/*}"
        [ -n "$idp_up" ] || idp_up='/'
        if [ "$idp_up" = "$idp_dir" ]; then
            break
        fi
        idp_dir="$idp_up"
    done
    printf '%s' "$idp_dir"
}

# True when the systemd units are installed and the gateway is started.
service_is_planned() {
    [ "$os_name" = 'Linux' ] || return 1
    [ "$no_service" != '1' ] || return 1
    command -v systemctl >/dev/null 2>&1 || return 1
    return 0
}

if ! is_root; then
    if [ ! -w "$(install_dir_parent "$install_dir")" ]; then
        die "$install_dir is not writable by $(id -un 2>/dev/null || printf 'this user') — re-run with sudo:
  curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- $component"
    fi
    if service_is_planned; then
        if [ "$want_front" -eq 1 ]; then
            die "installing the systemd unit and starting the gateway needs root — re-run with sudo:
  curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- front"
        else
            die "installing the systemd unit needs root — re-run with sudo:
  curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- tun"
        fi
    fi
fi

# ── the downloads ───────────────────────────────────────────────────────────

work_dir=$(mktemp -d)
trap 'cleanup' 0
trap 'cleanup; exit 1' 1 2 15

fetch() {
    fetch_url="$1"
    fetch_dest="$2"
    fetch_code=$(curl -fsSL --retry 2 -o "$fetch_dest" -w '%{http_code}' "$fetch_url") || {
        rm -f "$fetch_dest"
        die "could not download $fetch_url (HTTP status: ${fetch_code:-unknown})"
    }
}

# Fetch a file that the release may not have at all.  A 404 is not an
# error here — the caller decides what a missing file means.
fetch_optional() {
    fo_url="$1"
    fo_dest="$2"
    fo_code=$(curl -fsSL -o "$fo_dest" -w '%{http_code}' "$fo_url") || {
        rm -f "$fo_dest"
        if [ "$fo_code" = '404' ]; then
            return 1
        fi
        die "could not download $fo_url (HTTP status: ${fo_code:-unknown})"
    }
    return 0
}

log "Downloading $archive_url"
fetch "$archive_url" "$work_dir/$archive_name"

log "Downloading $sums_url"
fetch "$sums_url" "$work_dir/$sums_name"

log "Downloading $unit_url"
if ! fetch_optional "$unit_url" "$work_dir/$unit_name"; then
    die "release $version does not ship $unit_name — it predates the one-line installer.
Only a release that ships the packaged configuration and the systemd units can be
installed with it.  Install this one by hand:
  https://github.com/kynocdn/kynofront/blob/main/docs/getting-started.md"
fi

# ── the checksums ───────────────────────────────────────────────────────────

# The digest tool, in order of preference: sha256sum (GNU coreutils),
# shasum -a 256 (macOS, Perl) and openssl dgst -sha256 (the fallback on
# a host that has neither of the first two).
if command -v sha256sum >/dev/null 2>&1; then
    digest_of() {
        sha256sum "$1" | cut -d' ' -f1
    }
elif command -v shasum >/dev/null 2>&1; then
    digest_of() {
        shasum -a 256 "$1" | cut -d' ' -f1
    }
elif command -v openssl >/dev/null 2>&1; then
    digest_of() {
        openssl dgst -sha256 "$1" | sed -e 's/^.*= *//'
    }
else
    die "no SHA-256 tool found — install one of sha256sum, shasum or openssl and run the command again"
fi

# The recorded digest of one file.  SHA256SUMS.txt lists bare file
# names, one per line, in `sha256sum` format — but it also lists the
# five archives this machine did not download, so the entry is looked up
# instead of running `sha256sum -c` over the whole file.
recorded_digest() {
    awk -v want="$2" '
        {
            name = $0
            sub(/^[0-9a-fA-F]+[[:space:]]+\*?/, "", name)
            if (name == want) {
                print $1
                exit
            }
        }
    ' "$1"
}

verify_digest() {
    vd_file="$1"
    vd_name="$2"
    vd_want=$(recorded_digest "$work_dir/$sums_name" "$vd_name")
    if [ -z "$vd_want" ]; then
        die "the $sums_name of release $version has no entry for $vd_name — refusing to install"
    fi
    vd_got=$(digest_of "$vd_file")
    if [ "$(printf '%s' "$vd_want" | tr 'A-Z' 'a-z')" != "$(printf '%s' "$vd_got" | tr 'A-Z' 'a-z')" ]; then
        die "checksum mismatch for $vd_name
  expected: $vd_want
  got:      $vd_got
Nothing was installed — the download is corrupt or the mirror is wrong."
    fi
    log "  ok  $vd_name"
}

log "Verifying the downloads against $sums_name"
verify_digest "$work_dir/$archive_name" "$archive_name"
verify_digest "$work_dir/$unit_name" "$unit_name"

# ── the system user ─────────────────────────────────────────────────────────

# The gateway and the tunnel node run as an unprivileged user; the unit
# files say so.  The user is created before the files are installed,
# because the install directory is handed over to it right after.
kynofront_user_exists() {
    id -u kynofront >/dev/null 2>&1
}

kynofront_group_exists() {
    getent group kynofront >/dev/null 2>&1
}

ensure_kynofront_user() {
    if kynofront_user_exists; then
        log "The system user 'kynofront' already exists — keeping it."
        return 0
    fi
    if command -v useradd >/dev/null 2>&1; then
        # The group has to exist as well: the unit says `Group=kynofront`
        # and the install directory is handed over to `kynofront:kynofront`.
        # `useradd` only creates a same-named group where
        # USERGROUPS_ENAB is yes (Debian) — on the RHEL family the user
        # would land in the default group instead, and the chown below
        # would fail.  `--user-group` asks for the group explicitly.
        if kynofront_group_exists; then
            useradd --system --no-create-home --shell /usr/sbin/nologin kynofront
        else
            useradd --system --no-create-home --user-group --shell /usr/sbin/nologin kynofront
        fi
    elif command -v adduser >/dev/null 2>&1; then
        # Debian's adduser creates the group with the user.
        adduser --system kynofront
    else
        die "neither useradd nor adduser is available — cannot create the 'kynofront' system user"
    fi
    log "Created the system user 'kynofront'."
}

if service_is_planned; then
    ensure_kynofront_user
fi

# ── unpacking ───────────────────────────────────────────────────────────────

stage_dir="$work_dir/stage"
mkdir -p "$stage_dir"
tar -xzf "$work_dir/$archive_name" -C "$stage_dir"

# The archive of a release that predates the packaged configuration
# holds the two binaries and nothing else.  There is no configuration
# to install and nothing to rewrite, so such a release cannot be
# installed by this script.
if [ "$want_front" -eq 1 ]; then
    required_config='front.yml'
else
    required_config='tun.yml'
fi
if [ ! -f "$stage_dir/$required_config" ]; then
    die "release $version ships no packaged configuration ($required_config) — it
predates the one-line installer.  Install this one by hand:
  https://github.com/kynocdn/kynofront/blob/main/docs/getting-started.md"
fi

# One file at a time, because the operator's own configuration must
# survive a re-run: the shipped front.yml / tun.yml are only installed
# when they are not there yet, and an existing binary is moved aside to
# <name>.bak first — the same rolling-backup convention the Ansible
# role uses.
install_binary() {
    ib_src="$1"
    ib_dst="$2"
    ib_name="${ib_dst##*/}"
    if [ -e "$ib_dst" ]; then
        mv "$ib_dst" "$ib_dst.bak"
        log "  kept the previous $ib_name as $ib_name.bak"
    fi
    cp "$ib_src" "$ib_dst"
    chmod 0755 "$ib_dst"
}

install_config() {
    ic_src="$1"
    ic_dst="$2"
    ic_name="${ic_dst##*/}"
    if [ -e "$ic_dst" ]; then
        log "  kept the existing $ic_name — it was not overwritten"
        return 0
    fi
    cp "$ic_src" "$ic_dst"
    chmod 0600 "$ic_dst"
}

# Create a directory with mode 0750 when it does not exist yet; an
# existing one keeps its mode (issue #482). The umask is set inside a
# subshell so every directory `mkdir -p` creates — including intermediate
# parents — is born 0750; `mkdir -m` would only mode the leaf.
install_state_dir() {
    if [ -d "$1" ]; then
        return 0
    fi
    if ! ( umask 027 && mkdir -p "$1" ); then
        die "could not create state directory $1"
    fi
}

log "Installing into $install_dir"
install_state_dir "$install_dir"

if [ "$want_front" -eq 1 ]; then
    install_binary "$stage_dir/kyno-front" "$install_dir/kyno-front"
else
    install_binary "$stage_dir/kyno-tun" "$install_dir/kyno-tun"
fi

# The flag is read before the call: `install_config` keeps an existing
# file, and only a freshly installed one may be rewritten.
front_installed=0
if [ "$want_front" -eq 1 ]; then
    if [ ! -e "$install_dir/front.yml" ]; then
        front_installed=1
    fi
    install_config "$stage_dir/front.yml" "$install_dir/front.yml"
    # The relative paths in the shipped configuration (./certs,
    # ./logs/bots, ./logs/referers, ./logs/access) resolve against the
    # unit's working directory, so the directories have to exist before
    # the gateway starts.
    install_state_dir "$install_dir/certs"
    install_state_dir "$install_dir/logs/bots"
    install_state_dir "$install_dir/logs/referers"
    install_state_dir "$install_dir/logs/access"
else
    install_config "$stage_dir/tun.yml" "$install_dir/tun.yml"
fi

# ── the configuration rewrite ───────────────────────────────────────────────

# The ACME contact address is derived from the host name: lower-cased,
# with everything that cannot appear in a host name replaced by a dash.
# An empty result falls back to "localhost".
acme_email_host=$(hostname -s 2>/dev/null || printf '')
acme_email_host=$(printf '%s' "$acme_email_host" | tr 'A-Z' 'a-z' | tr -c 'a-z0-9-' '-')
acme_email_host=$(printf '%s' "$acme_email_host" | sed -e 's/^-*//' -e 's/-*$//')
[ -n "$acme_email_host" ] || acme_email_host='localhost'
acme_email="kynofront@${acme_email_host}.local"

# Five keys change between a developer checkout and a production host:
# the two listen addresses, the admin password, the ACME contact and the
# log level.  Everything else — including `admin.addr`, which stays at
# 0.0.0.0:9081 — is left exactly as the release shipped it.
#
# The keys are located by their section, not by their name alone: `addr`
# is a section of its own and a key under `admin` and under `tunnel`,
# and a global substitution would hit all three.
rewrite_front_config() {
    awk \
        -v addr_http='0.0.0.0:80' \
        -v addr_https='0.0.0.0:443' \
        -v admin_password="$admin_password_default" \
        -v acme_email="\"$acme_email\"" \
        -v log_level='info' '
        {
            line = $0

            # A top-level key opens a section.  The keys below it
            # belong to it until the next top-level key.
            if (line ~ /^[A-Za-z_][A-Za-z0-9_]*:/) {
                section = line
                sub(/:.*$/, "", section)
                print line
                next
            }

            if (line ~ /^  [A-Za-z_][A-Za-z0-9_]*:/) {
                key = line
                sub(/^  /, "", key)
                sub(/:.*$/, "", key)

                value = ""
                if (section == "addr" && key == "http") value = addr_http
                else if (section == "addr" && key == "https") value = addr_https
                else if (section == "admin" && key == "password") value = admin_password
                else if (section == "acme" && key == "email") value = acme_email
                else if (section == "log" && key == "level") value = log_level

                if (value != "") {
                    if (match(line, /^  [A-Za-z_][A-Za-z0-9_]*:[ \t]*[^ \t]+/)) {
                        head = substr(line, 1, RLENGTH)
                        tail = substr(line, RLENGTH + 1)
                        # Replace the value only — the key and the
                        # trailing comment stay as they were.
                        sub(/[^ \t]+$/, value, head)
                        print head tail
                    } else {
                        sub(/:[ \t]*$/, ": " value, line)
                        print line
                    }
                    next
                }
            }

            print line
        }
    ' "$1" > "$2"
}

if [ "$want_front" -eq 1 ]; then
    if [ "$front_installed" -eq 1 ]; then
        rewrite_front_config "$install_dir/front.yml" "$work_dir/front.yml"
        # The rewritten file carries the admin password — it is 0600
        # before it is moved into place, never 0644.
        chmod 0600 "$work_dir/front.yml"
        mv "$work_dir/front.yml" "$install_dir/front.yml"
        log "  rewrote addr.http/addr.https, admin.password, acme.email and log.level in front.yml"
    else
        log "  front.yml was not rewritten — the existing configuration was kept"
    fi
fi

# ── the installed configuration ─────────────────────────────────────────────

# The summary and the manual start instructions report the configuration
# that is actually installed — which is the operator's own file when
# they kept one.
if [ "$want_front" -eq 1 ]; then
    admin_addr=$(config_value "$install_dir/front.yml" admin addr)
    admin_user=$(config_value "$install_dir/front.yml" admin username)
    admin_password=$(config_value "$install_dir/front.yml" admin password)
    http_addr=$(config_value "$install_dir/front.yml" addr http)
    https_addr=$(config_value "$install_dir/front.yml" addr https)
    tunnel_addr=$(config_value "$install_dir/front.yml" tunnel addr)

    [ -n "$admin_addr" ] || admin_addr="$admin_addr_default"
    [ -n "$admin_user" ] || admin_user="$admin_user_default"
    [ -n "$admin_password" ] || admin_password="$admin_password_default"
    [ -n "$http_addr" ] || http_addr='0.0.0.0:80'
    [ -n "$https_addr" ] || https_addr='0.0.0.0:443'
    [ -n "$tunnel_addr" ] || tunnel_addr="$tunnel_addr_default"

    admin_port="${admin_addr##*:}"
    http_port="${http_addr##*:}"
    https_port="${https_addr##*:}"
    tunnel_port="${tunnel_addr##*:}"
fi

# ── the ownership ───────────────────────────────────────────────────────────

# The gateway writes its SQLite database, its certificates and its logs
# into the install directory, so the directory belongs to the user the
# unit runs as.
if kynofront_user_exists; then
    chown -R "kynofront:kynofront" "$install_dir" \
        || die "could not hand $install_dir over to the 'kynofront' user — does the group 'kynofront' exist?"
    log "  $install_dir now belongs to kynofront:kynofront"
fi

# ── the service ─────────────────────────────────────────────────────────────

install_unit() {
    iu_src="$1"
    iu_name="$2"
    iu_dst="$systemd_dir/$iu_name"

    # The unit ships with the default install directory baked in.  A
    # different install directory has to be reflected in the unit, or
    # systemd would start a binary that is not there.
    mkdir -p "$systemd_dir"
    sed -e "s|$(escape_sed "$install_dir_default")|$(escape_sed "$install_dir")|g" \
        "$iu_src" > "$iu_dst.new"
    chmod 0644 "$iu_dst.new"
    # A unit the operator edited is kept as <name>.bak, the same
    # rolling-backup convention the binaries get.
    if [ -e "$iu_dst" ]; then
        mv "$iu_dst" "$iu_dst.bak"
        log "  kept the previous $iu_name as $iu_name.bak"
    fi
    mv "$iu_dst.new" "$iu_dst"
}

# The service is the last thing the script does, and a service that
# does not come up must not swallow the summary — the operator needs
# the credentials, the ports and the tunnel steps exactly then.
service_ok=1

# A host installed by the previous release still has
# `pangolin-ngx.service` / `pangolin-tun.service`. Those units hold
# the same ports, so leaving them enabled makes `kyno-front` fail
# to bind. Stop and disable them before the new unit starts.
retire_legacy_unit() {
    legacy_unit="$1"
    if [ -f "$systemd_dir/$legacy_unit" ] \
        || [ -f "/lib/systemd/system/$legacy_unit" ] \
        || [ -f "/usr/lib/systemd/system/$legacy_unit" ]; then
        log "Stopping the previous release's $legacy_unit"
        if ! systemctl disable --now "$legacy_unit"; then
            warn "could not stop $legacy_unit — stop it by hand before starting $unit_name"
            service_ok=0
        fi
    fi
}

if service_is_planned; then
    log "Installing the systemd unit into $systemd_dir"
    install_unit "$work_dir/$unit_name" "$unit_name"

    if [ "$want_front" -eq 1 ]; then
        retire_legacy_unit pangolin-ngx.service
    else
        retire_legacy_unit pangolin-tun.service
    fi

    if ! systemctl daemon-reload; then
        warn "systemctl daemon-reload failed — systemd may not know the new unit"
        service_ok=0
    fi

    if [ "$want_front" -eq 1 ]; then
        # `enable --now` starts the unit — but a unit that is already
        # running is left alone, and then the binary that was just
        # installed would not be the one serving.  Restart it in that
        # case, the way the Ansible role's restart handler does.
        if systemctl is-active --quiet kyno-front; then
            was_active=1
        else
            was_active=0
        fi

        if ! systemctl enable --now kyno-front; then
            warn "systemctl could not start the gateway — check 'systemctl status kyno-front'"
            service_ok=0
        elif [ "$was_active" -eq 1 ]; then
            log "  the gateway was already running — restarting it with the new binary"
            if ! systemctl restart kyno-front; then
                warn "systemctl could not restart the gateway — check 'systemctl status kyno-front'"
                service_ok=0
            fi
        else
            # The start job is only enqueued at this point, so the unit
            # may not be up yet.  Give it a moment before the summary
            # claims it is running.
            waited=0
            while [ "$waited" -lt 5 ]; do
                if systemctl is-active --quiet kyno-front; then
                    break
                fi
                waited=$((waited + 1))
                sleep 1
            done
            if [ "$waited" -ge 5 ]; then
                warn "The gateway did not start. Check 'systemctl status kyno-front'."
                service_ok=0
            fi
        fi
        log "  systemctl enable --now kyno-front"
    else
        # The tunnel node is installed but NOT started: the gateway
        # rejects a tun whose (name, token) row does not exist yet, so
        # starting it now would only produce a restart loop.
        log "  installed $unit_tun_name — not enabled or started; configure tun.yml first"
    fi
else
    if [ "$no_service" = '1' ]; then
        log "KYNO_FRONT_NO_SERVICE=1 — no system user, no systemd unit, no systemctl call."
    elif [ "$os_name" != 'Linux' ]; then
        log "macOS has no systemd — the component is not registered as a service."
    else
        warn "systemctl was not found — the component was not registered as a service."
    fi
    print_manual_start
fi

# ── the summary ─────────────────────────────────────────────────────────────

host_name=$(hostname -s 2>/dev/null || printf 'this-host')

log ""
log "--------------------------------------------------------------------------"
if [ "$want_front" -eq 1 ]; then
    if [ "$service_ok" -eq 1 ]; then
        log "KynoFront gateway (kyno-front) $version installed."
    else
        log "KynoFront gateway (kyno-front) $version installed — but the gateway is not running."
        log "Check 'systemctl status kyno-front' and 'journalctl -u kyno-front'."
    fi
    log ""
    log "  install directory : $install_dir"
    log "  version           : $version"
    log "  admin UI          : http://$host_name:$admin_port/  (bound to $admin_addr)"
    log "  admin credentials : $admin_user / $admin_password"
    log "  database          : $install_dir/kynofront.db"
    log ""
    log "  Ports to open:"
    log "    TCP $http_port            HTTP"
    log "    TCP $https_port           HTTPS"
    log "    TCP+UDP $tunnel_port      tunnel (QUIC on UDP, WebSocket/TCP fallback)"
    log ""
    log "  If you need a tunnel, install the tunnel client (kyno-tun)"
    log "  on a host that can reach your backend:"
    log "    curl -fsSL https://github.com/kynocdn/kynofront/releases/latest/download/install.sh | sudo sh -s -- tun"
    log ""
    print_admin_warning
else
    log "KynoFront tunnel client (kyno-tun) $version installed."
    log ""
    log "  install directory : $install_dir"
    log "  version           : $version"
    log "  configuration     : $install_dir/tun.yml"
    log ""
    log "  The tunnel client is stopped. To connect it:"
    log "    1. Register a tunnel node on the gateway's Tunnels page."
    log "    2. In $install_dir/tun.yml, set 'server' under 'gateways' to the"
    log "       gateway's tunnel address. Copy the registered 'name' and 'token'."
    if service_is_planned; then
        log "    3. systemctl enable --now kyno-tun"
    else
        log "    3. Start kyno-tun manually."
    fi
    log ""
    log "  Allow TCP and UDP to the gateway's tunnel port (9001 by default)."
fi

# A gateway that did not come up is a failed install: the files are in
# place, but the operator asked for a running gateway.
if [ "$service_ok" -ne 1 ]; then
    exit 1
fi

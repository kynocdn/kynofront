# syntax=docker/dockerfile:1.7
# ────────────────────────────────────────────────────────────────────────────
# The runtime images of KynoFront.
#
# Two images, one per binary:
#
#   kyno-front   the gateway
#   kyno-tun   the tunnel node
#
# Three stages: `base` carries the Debian base image and its CA bundle,
# `front` and `tun` add the binary, the packaged configuration and the
# runtime directories of their own program.
#
# ── why the binary is *not* compiled here ───────────────────────────────────
#
# The image is assembled from the release binaries — the very bytes the
# GitHub Release ships — and never compiles anything.  The other
# pipeline in this repository, `build/docker/dist.dockerfile`, does
# compile, but with rustc 1.98.1 while the release uses Rust 1.96
# (the version CI tests), and on a base image with a different glibc
# floor.  A container built that way would be "another binary" with
# another compatibility floor, and it would cost another 26 minutes of
# compilation.  Here the binary is the release binary.
#
# ── why the build context is not the repository root ───────────────────────
#
# The context of this build is a staging directory holding exactly four
# files (see `packaging/container/stage.sh`): the two binaries and the
# two packaged configuration templates.  `.dockerignore` therefore does
# not apply to it and does not have to change — that file governs the
# other pipeline, whose context *is* the repository root.
#
# ── why the images run as an unprivileged user ─────────────────────────────
#
# Both images run as the fixed `kynofront` user (uid/gid 1000), so a
# file-write or command-execution bug does not run with uid 0.  The
# packaged gateway configuration binds the privileged ports 80 and 443:
# `kyno-front` carries the `cap_net_bind_service` file capability,
# applied after the last write to the binary (a write clears
# `security.capability`).  The tunnel node dials out and never binds a
# privileged port, so it carries no capability.  `--cap-drop=ALL` or
# `--security-opt no-new-privileges:true` disables the file capability
# and makes the gateway fail to bind 80/443.
# ────────────────────────────────────────────────────────────────────────────

FROM debian:bookworm-slim AS base

# `ca-certificates` is not optional: the gateway talks HTTPS to the
# ACME directory, to the dashboard and to the DNS providers, and all
# of them need a CA bundle.
# The Debian slim image does not ship one.
RUN apt-get update -y \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/*

# A fixed uid and gid keep host bind mounts and `docker run --user`
# predictable; the documentation names 1000 as the single number.
RUN groupadd --gid 1000 kynofront \
 && useradd --uid 1000 --gid 1000 --no-create-home --shell /usr/sbin/nologin kynofront

# ── The gateway ─────────────────────────────────────────────────────────────
FROM base AS front

# The tag the release was cut from, and the commit it points at.  The
# build passes them in; the defaults keep a local build honest about
# what it does not know.
ARG IMAGE_VERSION=dev
ARG IMAGE_REVISION=unknown

LABEL org.opencontainers.image.source="https://github.com/kynocdn/kynofront" \
      org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.revision="${IMAGE_REVISION}"

COPY kyno-front /usr/bin/kyno-front
# The *packaged* configuration template (`packaging/config/front.yml`),
# not the development one in the release archive: it carries the
# absolute paths and the privileged ports the packaged service runs
# with.  0640 is the mode the deb/rpm package gives it.
COPY front.yml /etc/kynofront/front.yml

# The directories the deb/rpm package owns, and only those.  They are
# empty skeletons — the database, the certificates and the JSONL logs
# are written by the running service.
#
# The parent directories are declared as volumes below, and Docker
# copies the content of a volume's mount point out of the image when it
# creates the volume — so the subdirectories below them have to exist
# *in the image*, or a fresh volume would come up empty.
RUN chmod 0755 /usr/bin/kyno-front \
 && chmod 0640 /etc/kynofront/front.yml \
 && mkdir -p /var/lib/kynofront \
              /var/log/kynofront/bots \
              /var/log/kynofront/referers \
              /var/log/kynofront/access \
              /var/cache/kynofront/bots \
              /var/cache/kynofront/cache

# The binary needs CAP_NET_BIND_SERVICE to bind 80 and 443 as uid 1000.
# `setcap` runs after the last write to the file (`chmod` clears the
# `security.capability` xattr) and `libcap2-bin` is removed again; the
# capability lives in the xattr and survives the removal.
RUN apt-get update -y \
 && apt-get install -y --no-install-recommends libcap2-bin \
 && setcap cap_net_bind_service=+ep /usr/bin/kyno-front \
 && apt-get remove -y libcap2-bin \
 && rm -rf /var/lib/apt/lists/*
RUN chown -R kynofront:kynofront /var/lib/kynofront /var/log/kynofront /var/cache/kynofront \
 && chown root:kynofront /etc/kynofront/front.yml
USER kynofront

# The database path (`kynofront.db`) is relative to the working
# directory, so the working directory *is* the state directory.  It
# lives in this stage and not in `base`: the two images keep their
# state apart.
WORKDIR /var/lib/kynofront

# The state directories, so that removing the container does not take
# the database, the certificates and the logs with it.
VOLUME ["/var/lib/kynofront", "/var/log/kynofront", "/var/cache/kynofront"]

# 80 / 443   the proxy
# 9081       the admin UI
# 9001       the tunnel endpoint — QUIC (udp) and the TCP fallback
#             share the port number
EXPOSE 80/tcp 443/tcp 9081/tcp 9001/udp 9001/tcp

# SIGTERM is the gateway's graceful-shutdown path, and it is also what
# `docker stop` sends.
STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/bin/kyno-front"]
CMD ["--config", "/etc/kynofront/front.yml"]

# ── The tunnel node ─────────────────────────────────────────────────────────
FROM base AS tun

ARG IMAGE_VERSION=dev
ARG IMAGE_REVISION=unknown

LABEL org.opencontainers.image.source="https://github.com/kynocdn/kynofront" \
      org.opencontainers.image.version="${IMAGE_VERSION}" \
      org.opencontainers.image.revision="${IMAGE_REVISION}"

COPY kyno-tun /usr/bin/kyno-tun
# The *packaged* configuration template (`packaging/config/tun.yml`):
# it names the absolute paths of the pin file and the QUIC-failure
# record, both of which live under the tunnel node's own directory.
COPY tun.yml /etc/kynofront/tun.yml

# The tunnel node keeps no logs on disk — its log lines go to stderr
# and from there into the container's log.  What it keeps is the
# trust-on-first-use pin file and the record of the last failed QUIC
# attempt, both under /var/lib/kyno-tun.
RUN chmod 0755 /usr/bin/kyno-tun \
 && chmod 0640 /etc/kynofront/tun.yml \
 && mkdir -p /var/lib/kyno-tun

# The tunnel node dials out and never binds a privileged port, so it
# needs no file capability.  The state directory and the configuration
# group belong to the runtime user.
RUN chown -R kynofront:kynofront /var/lib/kyno-tun \
 && chown root:kynofront /etc/kynofront/tun.yml
USER kynofront

WORKDIR /var/lib/kyno-tun

VOLUME ["/var/lib/kyno-tun"]

# 9001 is the tunnel port — QUIC over UDP and the WebSocket/TCP
# fallback over TCP.  The tunnel node *dials* the gateway's
# `tunnel.addr` from an ephemeral local port, so it never listens
# here; the port is declared for symmetry with the gateway image,
# which does bind it.
EXPOSE 9001/udp 9001/tcp

STOPSIGNAL SIGTERM

ENTRYPOINT ["/usr/bin/kyno-tun"]
CMD ["--config", "/etc/kynofront/tun.yml"]

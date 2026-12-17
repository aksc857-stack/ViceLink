# Vice Link dedicated server (vicelink-server, crate vicelink-mp-server) for Linux.
#
# Build from the repository root (it needs mp-server/, crates/vicelink-mp-proto/,
# crates/vicelink-report/, crates/vicelink-diag/ and crates/vicelink-luau/):
#   docker build -f mp-server/deploy/Dockerfile -t vicelink-mp-server:current .
# or use mp-server/deploy/docker-compose.yml (deploy.sh does both).

FROM rust:1-bookworm AS builder

WORKDIR /build

# Only the crates the server needs, in a tiny workspace of their own (the repository's
# root workspace also holds Windows-only crates). The root Cargo.lock pins the versions.
# Plus every file outside them that the server's source includes: the game's weapon list
# (mp-server/src/server/weapon_names.rs, #[path]). Check with:
#   git grep -n '#\[path\|include!\|include_str!\|include_bytes!' -- mp-server crates/vicelink-mp-proto crates/vicelink-report crates/vicelink-diag crates/vicelink-luau
# The scripts feature (on by default) builds Luau and SQLite from C and C++ sources: the
# rust image already has gcc and g++.
COPY Cargo.lock Cargo.lock
COPY crates/vicelink-mp-proto crates/vicelink-mp-proto
COPY crates/vicelink-report crates/vicelink-report
COPY crates/vicelink-diag crates/vicelink-diag
COPY crates/vicelink-luau crates/vicelink-luau
COPY mp-server mp-server
# The weapon names table is shared with the mod (weapon_names.rs includes it by path).
COPY mp/src/weapons_table.rs mp/src/weapons_table.rs
RUN printf '[workspace]\nmembers = ["mp-server", "crates/vicelink-mp-proto", "crates/vicelink-report", "crates/vicelink-diag", "crates/vicelink-luau"]\nresolver = "3"\n' > Cargo.toml
# Luau's C++ is a release build too: NDEBUG drops its debug asserts (they abort on a failed check).
ENV LUAU_CXXFLAGS=-DNDEBUG
RUN cargo build --release -p vicelink-mp-server --bin vicelink-server \
    && strip target/release/vicelink-server

FROM debian:bookworm-slim AS runtime

# curl + CA certificates: https to the public server list (the server calls the system curl).
RUN apt-get update \
    && apt-get install -y --no-install-recommends curl ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Fixed uid so the host data folder can be owned by it (setup-vps.sh does: chown 10001:10001).
RUN useradd --system --uid 10001 --no-create-home --shell /usr/sbin/nologin vicelink \
    && mkdir /data && chown vicelink:vicelink /data
COPY --from=builder /build/target/release/vicelink-server /usr/local/bin/vicelink-server

USER vicelink
# server.ini, server.key, bans.txt, economy.txt, server.id, logs/, backups/, reports/, console.cmd and the owner's
# scripts/ (name.wasm + name.toml, docs/SCRIPTING.md; built into the binary's default features) live here.
WORKDIR /data
VOLUME ["/data"]

ENV MP_PORT=27460
EXPOSE 27460/udp

# SIGTERM (docker stop) saves, tells players, leaves the server list and exits 0.
STOPSIGNAL SIGTERM
ENTRYPOINT ["/usr/local/bin/vicelink-server", "--config", "/data/server.ini", "--no-tunnel", "--no-upnp"]

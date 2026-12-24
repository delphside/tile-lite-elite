# syntax=docker/dockerfile:1

# Single Dockerfile, multiple final targets — `runtime-server` and
# `runtime-web` both build from the same `builder` stage so Docker only
# compiles the workspace once. Select which one to build with `--target`
# (docker-compose.yml does this per service).

# All three base images below are pinned by digest — #360. A floating tag
# meant the image could move without a commit saying so, which is the same
# defect as an unpinned dependency and the reason `TILE_LITE_ELITE_BUILD_ID`
# identifies a build by its artefact digest rather than by the commit that
# named it (#214). Pinning turns a base bump into an ordinary, diffable
# commit instead: bump it here, `.github/dependabot.yml`'s `docker`
# ecosystem watches for the next one, and the build goes through preview and
# rehearsal like any other change. The tag stays alongside the digest so the
# line still reads for a person; the `@sha256:...` is what Docker actually
# resolves.
FROM rust:1-bookworm@sha256:e12566d5abc17a0da741628782cdb504b68b8961f5bfcf677936bf3e8b32de29 AS builder
WORKDIR /workspace

# The compiler is the one rust-toolchain.toml pins, not the one this base
# image carries: copied in before the first rustup or cargo command, it makes
# rustup install that channel, its components and the wasm32 target, so the
# release build and CI use the same compiler (#559). Only the builder stage
# has it; the runtime stages copy built output alone.
COPY rust-toolchain.toml ./

# dioxus-cli must equal the `dioxus` version in Cargo.lock exactly: on a
# mismatch dx 0.7 logs "dx and dioxus versions are incompatible!" and builds
# on regardless.
# wasm-bindgen-cli must equal the `wasm-bindgen` crate in Cargo.lock. A
# mismatched dx/wasm-bindgen version is a known source of wasm build failures
# in this project.
#
# dx 0.7 also uses esbuild and binaryen's wasm-opt, and by default downloads
# its own copy of each of these three tools. NO_DOWNLOADS makes it take them
# from PATH instead, so each is pinned here rather than chosen by dx at build
# time. The esbuild and binaryen versions are the ones dx 0.7.10 downloads
# (binaryen by its hard-coded URLs, though its BINARYEN_VERSION const reads
# 129).
ARG ESBUILD_VERSION=0.27.3
ARG BINARYEN_VERSION=127
ENV NO_DOWNLOADS=1
RUN rustup target add wasm32-unknown-unknown \
    && cargo install dioxus-cli --version 0.7.10 --locked \
    && cargo install wasm-bindgen-cli --version 0.2.130 --locked \
    && case "$(uname -m)" in \
        x86_64) ESBUILD_ARCH=x64; BINARYEN_ARCH=x86_64 ;; \
        aarch64) ESBUILD_ARCH=arm64; BINARYEN_ARCH=aarch64 ;; \
        *) echo "no esbuild/wasm-opt pin for $(uname -m)" >&2; exit 1 ;; \
       esac \
    && curl -sSfL "https://registry.npmjs.org/@esbuild/linux-${ESBUILD_ARCH}/-/linux-${ESBUILD_ARCH}-${ESBUILD_VERSION}.tgz" \
        | tar -xzO package/bin/esbuild > /usr/local/bin/esbuild \
    && chmod +x /usr/local/bin/esbuild \
    && curl -sSfL "https://github.com/WebAssembly/binaryen/releases/download/version_${BINARYEN_VERSION}/binaryen-version_${BINARYEN_VERSION}-${BINARYEN_ARCH}-linux.tar.gz" \
        | tar -xzO "binaryen-version_${BINARYEN_VERSION}/bin/wasm-opt" > /usr/local/bin/wasm-opt \
    && chmod +x /usr/local/bin/wasm-opt

# .cargo/config.toml sets required wasm32 rustflags
# (target-feature=+reference-types,+multivalue) that wasm-bindgen needs to
# process the compiled binary — dropping this file breaks the wasm build
# with a misleading "failed to read file" error, not an obvious one. It also
# sets `rustc-wrapper = sccache` for fast local rebuilds, which doesn't
# exist in this image; RUSTC_WRAPPER="" below overrides that (env vars take
# precedence over the config file), matching what scripts/services.sh does
# for local wasm dev builds.
COPY .cargo ./.cargo
ENV RUSTC_WRAPPER=""

# Workspace manifests first, so dependency compilation is cached across
# rebuilds that only touch application code. old-crates/{first-try,
# second-try} are workspace members (Cargo needs their manifests present to
# load the workspace), but nothing built here depends on them. Their only
# non-crates.io dependency, `srm-utils`, is a git dependency
# (github.com/SteveStyle/utils, pinned by rev in Cargo.lock) that Cargo
# fetches over the network like any crates.io dependency — no local
# `../utils` checkout or stub crate is needed. old-crates themselves are
# never compiled: the build below is scoped to server-game/admin-cli plus
# the wasm UI.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY old-crates ./old-crates

# Baked into both binaries via `option_env!` (see each crate's
# `app_version()`) as SemVer build metadata, e.g. `0.2.0+a1c9f02`. Passed
# through from docker-compose.yml's `build.args`, which the `build` hook
# (turpin/hooks/build) sets to the commit's short SHA — see
# docs/operations.md's "Versioning" section. Placed just before the two build steps below
# rather than at the top of the stage, so a rebuild of the same commit
# (same ARG value) still hits Docker's layer cache.
ARG TILE_LITE_ELITE_BUILD_ID
ENV TILE_LITE_ELITE_BUILD_ID=${TILE_LITE_ELITE_BUILD_ID}

RUN cargo build --release -p server-game -p admin-cli

# Built with an empty API base URL baked in — the client then talks to
# whatever origin it was served from (see `websocket_url` /
# `RootApp`'s `server_url` in crates/ui/src/app.rs), which is what lets one
# wasm build work behind the Caddy reverse proxy regardless of the host's
# actual IP or domain, with no rebuild needed if that changes.
# `--package` names the client: without it dx 0.7 canonicalises each
# `default-members` entry as a literal path, and panics on the glob
# `crates/*`.
RUN CARGO_INCREMENTAL=0 TILE_LITE_ELITE_API_BASE_URL="" dx build --package tile-lite-elite-ui --platform web --release

# Identifies the bundle in /srv by the build id, the commit it was built from.
# An already-running tab fetches this to decide whether reloading would land
# it on different code; see `watch_for_new_bundle` in crates/ui/src/app.rs.
#
# So every deploy of a new commit asks open tabs to reload, a server-only one
# included. A hash of the bundle would not avoid that: the build id is compiled
# into the wasm, so the bundle changes on every commit anyway. The workspace
# version is not used either: a rebuild of the same version at another commit
# would then go unnoticed. And the signal stays off `API_VERSION`, which is a
# statement about the wire contract.
#
# It has to come from the *web* container rather than /health, because the
# one moment it matters is the deploy window where the new server is already
# up and this container still serves the old bundle; /health would report the
# new version and send the tab into a reload loop against unchanged code.
#
# The tab compares three ids it knows, its own build, this container's and
# the server's, which tells "a deploy is in flight" apart from "there is new
# code for me".
#
# Written only when there is an id to write. A dev build sets no
# TILE_LITE_ELITE_BUILD_ID, and no file is better than an empty one: Caddy's
# SPA fallback answers the missing path with index.html, which the client
# already rejects as unreadable and correctly treats as "cannot tell".
RUN BUNDLE_DIR=target/dx/tile-lite-elite-ui/release/web/public \
    && if [ -n "$TILE_LITE_ELITE_BUILD_ID" ]; then \
        printf '%s' "$TILE_LITE_ELITE_BUILD_ID" > "$BUNDLE_DIR/version.txt" \
        && echo "build id: $TILE_LITE_ELITE_BUILD_ID"; \
    else \
        echo "no build id set — writing no version.txt, so clients will not auto-update"; \
    fi

# ---------------------------------------------------------------------------

FROM debian:bookworm-slim@sha256:7c7b2c966bc9ee8cedfeef67e0e279108992c77681fa595db4a9d65c06ccc587 AS runtime-server
# curl is otherwise unused here — pulled in solely so HEALTHCHECK below has
# something to hit /health with, without reaching for a heavier base image.
#
# sqlite3 is here for two jobs the image could not do without it (#174).
#
# **The nightly backup needs a *consistent* copy while the server is running.**
# `VACUUM INTO` gives one; a tar of the volume gives a crash-consistent set that
# depends on the WAL being caught with the file it completes. The alternative
# was `docker compose stop server` every night — which is what `deploy.sh` does,
# and is fine as a deliberate act at a chosen moment, less so unattended at
# 03:00 while somebody is mid-move.
#
# **And it retires a wart `docs/3.4` already complains about**: reading the
# database on production installed the sqlite package into a throwaway Alpine
# container on every single invocation, needing the network each time.
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates curl sqlite3 \
    && rm -rf /var/lib/apt/lists/* \
    && mkdir -p /data

COPY --from=builder /workspace/target/release/server-game /usr/local/bin/server-game
COPY --from=builder /workspace/target/release/tile-lite-elite-admin /usr/local/bin/tile-lite-elite-admin

# Turpin's payload (delphside/programme#117): what a host runs to deploy this
# image set, at /turpin/. `turpin build` assembles it into `.turpin-payload/`
# before the build; a build by hand or in CI makes the folder empty first
# (`mkdir -p .turpin-payload`), which copies nothing and still builds. It holds
# no secret and no environment's configuration: the compose files and the
# Caddyfiles are joined at deploy, from the payload, never from this image.
COPY .turpin-payload/ /turpin/

# Not published by docker-compose.yml — reachable only from the `web`
# (Caddy) container over the compose network. `tile-lite-elite-admin` is run via
# `docker compose exec server tile-lite-elite-admin ...`, which is a genuinely
# loopback connection from inside this container, satisfying the server's
# existing loopback-only guard on /admin/* without weakening it.
EXPOSE 3000
# Gives `docker compose ps`/orchestration a real "unhealthy" signal instead
# of only "still running" — a hung server (e.g. deadlocked on the DB pool)
# would otherwise look identical to a working one until a request failed.
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s \
    CMD curl -f http://localhost:3000/health || exit 1
ENTRYPOINT ["/usr/local/bin/server-game"]

# ---------------------------------------------------------------------------

FROM caddy:2-alpine@sha256:eb4d35b7452d1ab6171fbdbe8d9275b2301dad6dad92115d91e19fb9b24d510f AS runtime-web
COPY --from=builder /workspace/target/dx/tile-lite-elite-ui/release/web/public /srv
# No Caddyfile here: each environment's is mounted by its compose file, so one
# image runs on every environment and a Caddyfile change is not an image change.
EXPOSE 80
# Probes the site's own files, through a loopback-only listener the Caddyfile
# adds for exactly this (`http://127.0.0.1:2020`). It proves routing, the file
# server and the static build — a broken static root fails it.
#
# NOT the public :80/:443 site, and not because nobody tried: a bare loopback
# probe there fails in production, because Caddy's global HTTP->HTTPS redirect
# fires for any Host on :80 and the TLS handshake on :443 then fails with no
# cert for that SNI. Preview has no TLS, so that only showed up once deployed —
# a real lesson in why "verified" means checked against the environment that
# actually differs.
#
# It was Caddy's admin API until 2026-08-21 (#174), which answered "the process
# is alive and a config is loaded" and nothing about whether the site serves —
# and logged every probe, at 2,858 lines a day against 19 real ones.
#
# Must be 127.0.0.1, not localhost: busybox wget resolves "localhost" to the
# IPv6 loopback first, which gets a misleading "connection refused".
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s \
    CMD wget --no-verbose --tries=1 --spider http://127.0.0.1:2020/version.txt || exit 1

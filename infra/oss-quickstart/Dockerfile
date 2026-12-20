# OSS quickstart — single image carrying every BOSS service binary
# + both built SPAs. Ships from `docker compose up` in
# `infra/oss-quickstart/docker-compose.yml`.
#
# Multi-stage:
#   1. rust-base   — toolchain + build deps.
#   2. rust-build  — compile the workspace in release mode, cargo's
#                    target and registry kept in BuildKit cache mounts
#                    between builds.
#   3. spa-build   — bun install + bun run build for BOTH SPAs
#                    (apps/web and apps/simulator).
#   4. runtime     — debian:slim with the binaries + SPAs copied in,
#                    and BOSS_BUILD_COMMIT set last.
#
# Image size: ~250 MB (binaries are stripped via `-C strip=symbols`
# in the workspace Cargo.toml; SPA dist is gzipped by Caddy).
#
# Build context: the repo root. Compose mounts this Dockerfile via
# `build.context: ../..` so the entire workspace is available.

# ---------------------------------------------------------------------------
# Stages 1–2 — Rust build, with the compiler's own cache kept between
# builds.
#
# THE BUILDER IS THE FORGE'S ROOTLESS BUILDKIT DAEMON, every train, and
# `docker compose` on an operator's machine; nothing else builds this
# file (CI's kaniko builds boss-ci, a different Dockerfile). Both keep
# local BuildKit state between builds, so `RUN --mount=type=cache` is
# warm where it runs — the reason it was once dropped for cargo-chef
# (a GitHub Actions layer cache that could not carry mounts) no longer
# applies, and the forge's converge stamps said what chef's layer was
# costing: 2026-09-12, `build_s=522` for a train that changed no Rust.
# Two causes, both fixed here:
#
#   - `ENV BOSS_BUILD_COMMIT` stood before `cargo build`, and
#     `option_env!` baked it into boss-core — so a value that changes
#     on every train recompiled every workspace crate on every train.
#     It now lives in the runtime stage (the last lines of this file),
#     read by the binaries from their environment: the image still
#     names the tree it was built from, and the compiled layer is
#     invalidated only by what it compiles.
#   - nothing of one build's `target/` survived into the next, so even
#     a one-crate change paid the whole workspace. The cache mounts
#     below keep cargo's incremental state and the registry between
#     builds; a cold or pruned cache costs one full build and nothing
#     else (`docker builder prune` is the reset).
#
# WHAT THE CACHE DOES NOT CHANGE: the binaries copied to /out are what
# `cargo build --release` produced for this tree, and the runtime stage
# is rebuilt for every commit. A train without a Rust change ships the
# identical binaries under a new commit, which is exactly what it is.
# ---------------------------------------------------------------------------
FROM rust:1.97-slim-bookworm@sha256:2775a09d208ff0d7c1f50490c45b62db929e87ba1dcbc3f2132ac71a704bcdd3 AS rust-base

# sqlx + reqwest need pkg-config + libssl-dev for the rustls-native
# bridge; the rest of the workspace is pure Rust.
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    ca-certificates \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build

FROM rust-base AS rust-build

# The real source. .dockerignore excludes target/ and node_modules/
# so only source goes into the build context.
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
# The receipt binds the actual compiler recipe as well as Cargo's inputs.
COPY infra/oss-quickstart/Dockerfile ./infra/oss-quickstart/Dockerfile
# The isolated consist worker derives its image from the gate's one
# definition at compile time, so rustc needs it in this stage (2710c8fc).
COPY infra/gate-runner/gate-runner.yaml ./infra/gate-runner/gate-runner.yaml
# The generator and lifecycle reader share this owning Job spec.
COPY infra/consist-worker/job.json ./infra/consist-worker/job.json
COPY infra/consist-worker/private-tmp.sh ./infra/consist-worker/private-tmp.sh
# `boss check` compiles in its Job and its two scripts, so a check runs
# main's, never the candidate's (item 0ce148fc).
COPY infra/check-lane/check-lane.yaml ./infra/check-lane/check-lane.yaml
COPY infra/check-lane/fetch.sh ./infra/check-lane/fetch.sh
COPY infra/check-lane/run.sh ./infra/check-lane/run.sh
COPY examples ./examples
# EVERY PATH THE CRATES READ AT BUILD TIME MUST BE HERE — through a
# build.rs, which RUNS in this stage, or an `include_str!`, which is
# read by rustc while compiling in it. This stage is a SUBSET of the
# repo, so a crate reaching outside `crates/` compiles on any full
# checkout and fails here, where nobody is looking. Both bit us on
# 2026-09-09, in consecutive trains:
# boss-dispatcher-handlers/build.rs derives the observer's spool
# directory and cap from infra/estate/observe-lib.sh so the shell and
# the Rust side cannot drift (CLAUDE.md §9a, a collapse rather than a
# pin). It landed green through a gate that builds from a full
# checkout, and then every converge from 04:30 failed on the build
# script's own `must exist relative to the crate root` panic. Before
# it, train 283 added infra/forge/host-absent-tools.txt, which
# boss-cli's gate.rs `include_str!`s in PRODUCTION code, and its
# converge failed four times from 03:46. Both were invisible, because
# the build was quiet.
# infra/lint/the-image-carries-what-build-scripts-read.sh now derives
# this list from the build scripts themselves and fails when they
# disagree.
COPY infra/postgres ./infra/postgres
# Named FILES, not their directories, on purpose: infra/forge changes
# several times a day and a directory COPY would invalidate the whole
# Rust build layer every time a shell script moved.
COPY infra/estate/observe-lib.sh ./infra/estate/observe-lib.sh
COPY infra/forge/host-absent-tools.txt ./infra/forge/host-absent-tools.txt
COPY infra/forge/delivery-plan.py ./infra/forge/delivery-plan.py
COPY infra/forge/gate-storage.py ./infra/forge/gate-storage.py
COPY infra/forge/volume-snapshots.py ./infra/forge/volume-snapshots.py
COPY infra/forge/worker-teardown-witness.py ./infra/forge/worker-teardown-witness.py
COPY infra/forge/worker-teardown-witness.sh ./infra/forge/worker-teardown-witness.sh
COPY infra/forge/probe-bin/boss-gateway-read ./infra/forge/probe-bin/boss-gateway-read
# boss-core `include_str!`s the tiers registry (ba429e7f). The runtime
# stage copies all of infra/platform for the services to READ at run
# time; that copy is a different stage and does not feed rustc here —
# train #473 could not build its image for want of this one line while
# the lint counted the runtime COPY as coverage (2026-09-19).
COPY infra/platform/tiers.toml ./infra/platform/tiers.toml
# ... and boss-core's build.rs compiles the priority band registry in,
# the DIRECTORY of band files (backlog 9ca42fe5, design 67f17da0 D2).
COPY infra/platform/priority-bands ./infra/platform/priority-bands
# `boss ops` compiles the ops allowlist in — the DIRECTORY of verb files
# the host runner enforces (one per verb, 5086842d), listed by boss-cli's
# build.rs; the terminal applies the same rules first.
COPY infra/ops/verbs ./infra/ops/verbs
# The CLI and dev activation door read ONE compatibility contract.
COPY infra/dev/control-contract.txt ./infra/dev/control-contract.txt
# The collector's immutable helper witnesses are embedded by rustc.
COPY infra/agent/private-collector.py ./infra/agent/private-collector.py
COPY infra/agent/private-collector-contract.json ./infra/agent/private-collector-contract.json
# The same multiline guard covers test includes without guessing cfg.
COPY infra/dispatcher/rules/run-car-probes-on-train-arrived.toml ./infra/dispatcher/rules/run-car-probes-on-train-arrived.toml
COPY infra/dispatcher/rules/recheck-failing-probes-hourly.toml ./infra/dispatcher/rules/recheck-failing-probes-hourly.toml
COPY infra/platform/automations/dispatcher.toml ./infra/platform/automations/dispatcher.toml
# `boss tenant check` compiles the platform workflow roster in — the
# DIRECTORY of kind files, listed by the same build.rs — because it
# judges a tenant's sensor references offline, with no registry to ask
# (b8d8c928).
COPY infra/platform/workflows ./infra/platform/workflows
# ... and the platform station bundle, the same way: a tenant workflow's
# station audience and owner are judged against it offline, since a
# tenant declares no stations file (backlog e9bb77b3).
COPY infra/platform/stations ./infra/platform/stations
# ... and the harness roster: `boss dispatch` reads each CLI family's
# session variable from the roster build.rs compiles in, because the
# published dev-control generation ships no copy of the directory
# (backlog 5c58d393, S2).
COPY infra/platform/harnesses ./infra/platform/harnesses
# The attended qualifier compiles the fixed public asset/suite contract;
# its owning equality tests read the same whole public bundle bytes.
COPY infra/step-plugins ./infra/step-plugins
# boss-jobs `include_str!`s the IT map's declared hand-offs — the one
# file every rule, cadence and verb that turns one packet into another
# declares its route in (design e765b3fc car R2) — so the routes it
# serves need no file at run time.
COPY infra/platform/yard/handoffs.toml ./infra/platform/yard/handoffs.toml
# boss-jobs `include_str!`s the superseded areas admission refuses new
# backlog items about (backlog f4b0ad41 rule 1).
COPY infra/platform/superseded-areas.toml ./infra/platform/superseded-areas.toml
# boss-jobs `include_str!`s the one trust-area list, which the admission
# tag registry serves as its trust-area values (backlog 6986138a, design
# a1ccfebb D1).
COPY infra/platform/trust-areas.toml ./infra/platform/trust-areas.toml
# boss-jobs `include_str!`s the admission tag-kind registry and the value
# registries of its area and size kinds; boss-jobs and boss-cli both
# `include_str!` the company outcomes (backlog e5c3ed96, design 187ab077 D3).
COPY infra/platform/admission-areas.toml ./infra/platform/admission-areas.toml
COPY infra/platform/admission-sizes.toml ./infra/platform/admission-sizes.toml
COPY infra/platform/admission-tag-kinds.toml ./infra/platform/admission-tag-kinds.toml
COPY infra/platform/company-outcomes.toml ./infra/platform/company-outcomes.toml
# boss-jobs `include_str!`s the department wire's precedence row — the
# order a department's region states roll to its factory tile's one
# wire (conductor_decision_20261104_2022Z on backlog 809872c9).
# boss-dispatcher-handlers' estate.compare `include_str!`s the estate
# declaration for its [ops_credentials.<host>] tables — which credentials
# each cluster-operator holds and who brings each into being — the same
# file the hosts' shell check reads (backlog f371c749).
COPY infra/estate/estate.toml ./infra/estate/estate.toml

# NO `ENV BOSS_BUILD_COMMIT` HERE — see the stage header; it is set in
# the runtime stage so this layer keys on the sources alone.

# Build every binary the runtime needs. --features postgres pulls in
# the sqlx-backed adapters; the workspace builds in one cargo
# invocation so dep compilation is shared across crates. The three
# mounts are cargo's state between builds: the target dir (incremental
# compilation of deps and workspace alike), the registry (downloaded
# crates) and git checkouts. They are not part of the image; /out is.
RUN --mount=type=cache,id=boss-cargo-target,target=/build/target \
    --mount=type=cache,id=boss-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=boss-cargo-git,target=/usr/local/cargo/git \
    set -eu && \
    : > /tmp/boss-cargo.jsonl && \
    cargo_record() { "$@" --message-format=json-render-diagnostics >> /tmp/boss-cargo.jsonl || { cat /tmp/boss-cargo.jsonl >&2; return 1; }; } && \
    # Single cargo invocation across the whole workspace —
    # boss-brewery-sim builds by default (no feature gate), so it
    # rides the same --workspace --bins pass, sharing dep compilation.
    # The prior two-cargo-build pattern invalidated cache between
    # passes (different feature set) and recompiled boss-brewery-
    # engine + dep tree twice; one pass halves the cold-build
    # wall-clock on cache-cold builds.
    cargo_record cargo build --release --workspace \
        --features postgres \
        --bins && \
    # boss-accounts-api + boss-events-api gate on umbrella features
    # (accounts-api / events-api), not `postgres`, so the workspace
    # build above silently skips them. Build explicitly — else the
    # gateway 502s on /api/accounts and the brewery data-seed can't
    # land accounts/vendors.
    cargo_record cargo build --release -p boss-accounts --bin boss-accounts-api --features accounts-api && \
    cargo_record cargo build --release -p boss-events-api --bin boss-events-api --features events-api && \
    mkdir -p /out && \
    # Copy every workspace binary to /out — the runtime stage's COPY
    # source. Strict mode (set -e) means the build fails if the
    # cargo step didn't produce binaries — silent failure used to
    # mask "image came up with no bins inside" bugs.
    find target/release -maxdepth 1 -type f \
        \( -name 'boss' -o -name 'boss-*' \) ! -name '*.d' \
        -exec cp {} /out/ \; && \
    test -x /out/boss-gateway || (echo "FATAL: boss-gateway missing in /out" >&2; ls /out >&2; exit 1) && \
    # Read only: preserve complete compiler evidence beside the real binaries.
    /out/boss channels --compiler-inputs /tmp/boss-cargo.jsonl --compiler-artifacts /out --repository /build > /out/boss-inputs.json && \
    # The brewery's engine is one tenant's binary, not the platform's
    # (backlog 18d6a6c9, 2026-09-17): the launcher SKIPs it when absent
    # and starts it only for a tenant that declares the sim. Said out
    # loud, never fatal.
    (test -x /out/boss-brewery-sim || echo "WARN: boss-brewery-sim missing in /out — the image ships without the brewery's engine" >&2)

# ---------------------------------------------------------------------------
# Stage 3 — SPA build.
# ---------------------------------------------------------------------------
FROM oven/bun:1.4-debian@sha256:5bb0f9be3a1a36a03e27c9a9dd894a3b1ad26657155c7df4dda771e17bf872ef AS spa-build

# Skip puppeteer's Chrome download in this build stage — puppeteer
# is a devDependency for browser-based smoke tests, not needed by
# the SPA build itself. Without this, `bun install` calls
# puppeteer's postinstall script which tries to extract Chrome via
# `unzip` and fails because the base image doesn't include it.
ENV PUPPETEER_SKIP_DOWNLOAD=true

WORKDIR /spa
# The frontend is a Bun WORKSPACE (root package.json `workspaces`
# [apps/*, libs/*]); the lockfile + `patchedDependencies` patch files
# live at the workspace ROOT, and apps/web depends on @boss/web-kit
# (workspace:*). Install from the root with every member's package.json
# present so the dependency layer stays cacheable + the workspace symlinks
# resolve.
COPY package.json bun.lock ./
COPY patches ./patches
COPY apps/web/package.json ./apps/web/package.json
COPY apps/simulator/package.json ./apps/simulator/package.json
COPY libs/web-kit/package.json ./libs/web-kit/package.json
RUN bun install --frozen-lockfile

# Source for the members the SPA build needs — apps/web, apps/simulator,
# and the @boss/web-kit workspace dependency they share.
COPY apps/web ./apps/web
COPY apps/simulator ./apps/simulator
COPY libs/web-kit ./libs/web-kit
# /it/kb draws the architecture diagrams from their Mermaid source, which
# apps/web/src/it/kbDiagrams.ts imports as text from OUTSIDE apps/web
# (backlog 4718d918): without these files the SPA build cannot resolve
# the import. The .mmd files are the whole directory — no render is
# committed beside them any longer.
COPY docs/architecture ./docs/architecture

# Both `src/build.ts` scripts shell out to `boss-ports-list` for the
# canonical service-port table (single-source-of-truth shared with
# the Rust binaries). The binary comes from stage 1; copy it onto
# PATH so the SPA build resolves it. Bare-metal `quickstart.sh`
# gets this for free because the Rust workspace builds first into
# target/release/, which the SPA's build.ts probes via
# `find_boss_bin`; in docker the stages are isolated so we have to
# stage the binary explicitly.
COPY --from=rust-build /out/boss-ports-list /usr/local/bin/boss-ports-list
RUN cd apps/web && bun run build
# The Simulator UX is a SECOND SPA — its own bundle, served by
# boss-simulator (not the gateway) under /simulator. It was never
# built here, so every image shipped without it: the service logged
# "no SPA bundle found — serving stub page" and the visitor got
# whatever the gateway's fallback handed back instead of the
# simulator. Build it in the same stage; the runtime stage below
# copies it to the dir the service reads.
RUN cd apps/simulator && bun run build && \
    test -f dist/index.html || \
    (echo "FATAL: apps/simulator built no dist/index.html" >&2; exit 1)

# ---------------------------------------------------------------------------
# Stage 4 — runtime.
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim@sha256:88200866dfff7ea7f5cbcb6ec7c8a701889efe6fe859fe64d6990e4b07ea4171 AS runtime

# Runtime deps: ca-certs for outbound HTTPS (the gateway), libssl
# for rustls's native bridge, postgresql-client for the init
# script's psql calls, tini as PID 1 so signal forwarding works.
# git: the cluster-resident train conductor (`boss train cadence`)
# clones the repo and asks `git merge-base --is-ancestor` to verify a
# train's merge is in the running commit. It used to run on boss-gcp,
# which had host git; moved into this image by the 2026-09-04 cutover,
# it silently lost git — exact-match convergence still worked (a string
# compare) but ancestry did not, so every superseded train wedged at
# `converged`. Named by the conductor's own log once ensure_clone
# stopped swallowing the error.
#
# python3: the SAME LOSS, found the same way one cutover later. The
# conductor runs the consist check — the 34 cheap lints, against the
# assembled tree — before it opens a PR, and
# `a-kind-bundle-does-not-tighten.sh` parses the platform manifest with
# a small inline python3 (deliberately hand-rolled rather than tomllib,
# which is 3.11+). On a box without python3 that lint cannot RUN, and
# the conductor reported the result as "1 of 34 checks disagree with
# the assembled tree" — refusing to board, striking no car, and
# blocking every train behind an infrastructure gap dressed as a
# consist failure (CLAUDE.md: an infrastructure refusal is not a
# consist failure).
#
# It hid until 2026-09-04 21:15 because every earlier board that day
# ran from the dev pod, which has python3; that firing was the first
# time the CONDUCTOR boarded from its own container since the cutover.
# The lesson both entries share: a component moved into this image
# loses every host tool it never declared, and it discovers which ones
# only when it next needs them.
#
# openssh-client: the break-glass deposit CronJob (backlog 7336cb5f,
# infra/cluster/manifests/boss-break-glass-deposit.yaml) ships the
# scoped kubeconfig to boss-gcp over a forced-command key, as uid 1500.
# Design b08725c2 Q3 asked for ONE image carrying kubectl and an ssh
# client with no package install at run time — boss-backup's `apk add`
# is a root-only step — and this image already carries kubectl. The
# alternative, alpine/k8s, was measured on 2026-09-30: uid 0, no ssh.
# It installs /usr/lib/openssh/ssh-keysign setuid root (4755, measured
# on the dev pod), in the image deploy/boss runs too; the deposit never
# signs with a HOST key, so the bit is cleared in this same layer and no
# layer of the image carries it (review b6d2a716 of 7336cb5f, N5).
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    libssl3 \
    postgresql-client \
    tini \
    bash \
    wget \
    curl \
    jq \
    git \
    python3 \
    openssh-client \
    && chmod u-s /usr/lib/openssh/ssh-keysign \
    && rm -rf /var/lib/apt/lists/*

# age, PINNED (backlog c8dd1293, design c950d7ca Q1). The nightly
# backup's `auth` leg (infra/cluster/manifests/boss-backup.yaml) runs this
# image and encrypts the boss-auth archive with age to the ONE public
# recipient the tree commits, infra/cluster/backup-recipient.txt: a
# post-quantum hybrid recipient (age1pq1…, ML-KEM-768 + X25519) that
# David generated with `age-keygen -pq` on 2026-12-14, which needs age
# 1.3.0 or later. bookworm's apt carries 1.1.1, so the upstream release
# binary is fetched by VERSION and checked against its SHA-256: the
# linux-amd64 tarball digest GitHub's release API reports for v1.3.2
# (published 2026-08-29), read 2026-12-14. A tarball that differs
# refuses the build. Both values change only by a reviewed line here.
ARG AGE_VERSION=v1.3.2
ARG AGE_LINUX_AMD64_SHA256=cbe24006683f8eb669266162894b9a522a1af52f2665fbc63a4bb032ed26ac10
RUN curl -fsSL --retry 3 -o /tmp/age.tar.gz \
      "https://github.com/FiloSottile/age/releases/download/${AGE_VERSION}/age-${AGE_VERSION}-linux-amd64.tar.gz" \
    && echo "${AGE_LINUX_AMD64_SHA256}  /tmp/age.tar.gz" | sha256sum -c - \
    && tar -xzf /tmp/age.tar.gz -C /tmp \
    && install -m 0755 /tmp/age/age /tmp/age/age-keygen /usr/local/bin/ \
    && rm -rf /tmp/age /tmp/age.tar.gz
# The recipient, where the auth leg reads it. The image carries the
# tree's file, so the key the backup encrypts to changes only with the
# tree.
COPY infra/cluster/backup-recipient.txt /opt/boss/infra/cluster/backup-recipient.txt
# THE PROOF, AT BUILD (the gate's CI image has no age, and no private
# key exists anywhere a check can reach): this age is the pinned
# version; it makes a post-quantum identity, a THROWAWAY created and
# deleted inside this one RUN so no layer keeps it, and round-trips a
# message through it; and it encrypts to the committed recipient file
# and writes an age file. Any of these failing refuses the image.
RUN set -eu; \
    got="$(age --version)"; \
    case "$got" in *"${AGE_VERSION#v}") ;; *) echo "boss image: age reports '$got', not ${AGE_VERSION}" >&2; exit 1 ;; esac; \
    d="$(mktemp -d)"; \
    age-keygen -pq -o "$d/throwaway" 2>/dev/null; \
    r="$(age-keygen -y "$d/throwaway")"; \
    case "$r" in age1pq1*) ;; *) echo 'boss image: age-keygen -pq made no post-quantum recipient' >&2; exit 1 ;; esac; \
    printf 'boss image age self-check\n' > "$d/plain"; \
    age -r "$r" -o "$d/plain.age" "$d/plain"; \
    age -d -i "$d/throwaway" -o "$d/back" "$d/plain.age"; \
    cmp "$d/plain" "$d/back"; \
    age -R /opt/boss/infra/cluster/backup-recipient.txt -o "$d/committed.age" "$d/plain"; \
    [ "$(head -n 1 "$d/committed.age")" = 'age-encryption.org/v1' ]; \
    rm -rf "$d"; \
    echo "boss image: age $got encrypts to infra/cluster/backup-recipient.txt"

# BOSS runs as a non-root user. UID 1500 matches the systemd-deploy
# convention so volume mounts behave the same in compose + bare-metal.
RUN groupadd --gid 1500 boss && \
    useradd --uid 1500 --gid boss --create-home --shell /bin/bash boss

# Pre-create the auth-volume mount point with boss ownership.
# Without this, docker volume init creates /var/lib/boss/auth as
# root:root and `boss-auth set` (run as the boss user from init.sh)
# silently fails to write credentials.toml. Same pattern for the
# sim-state dir (/var/lib/boss-sim) the brewery sim checkpoints its
# counterparty queue into — without it the sim (UID 1500) logs
# "could not create sim-state dir; Permission denied" and the
# collections queue can't survive a container restart. Same again for
# the file_refs root (/var/lib/boss/files, BOSS_FILES_ROOT): a named
# volume there copies this ownership, so the boss uid can write uploads.
RUN mkdir -p /var/lib/boss/auth /var/lib/boss/files /var/lib/boss-sim /etc/boss-gateway && \
    chown -R 1500:1500 /var/lib/boss /var/lib/boss-sim /etc/boss-gateway

# Binaries.
COPY --from=rust-build /out/ /usr/local/bin/

# SPA static files — Caddy serves these directly. A separate Caddy
# container in compose mounts /opt/boss/spa as a read-only volume.
COPY --from=spa-build /spa/apps/web/dist /opt/boss/spa

# Simulator UX bundle. Lands on boss-simulator's OWN default static
# dir rather than under /opt/boss like the web SPA: nothing mounts or
# re-serves this one, and the default is the only path the service
# reads when BOSS_SIM_STATIC_DIR is unset — which it is here, since
# services-launcher.sh execs the binary with the container's
# environment and compose sets no override. Putting it anywhere else
# would mean a second copy of the path in docker-compose.yml, free to
# drift from the binary (CLAUDE.md §9a). Read-only for the service,
# so root-owned is correct.
COPY --from=spa-build /spa/apps/simulator/dist /var/lib/boss-simulator/dist

# Brewery seeds + reference data — the `init.sh` first-run path
# applies these against the freshly-bootstrapped DB.
COPY infra/postgres /opt/boss/infra/postgres
# operator-baseline hires (emp-audit + the injected bootstrap-admin)
# MUST be available — seed-operator-baseline.sh reads this dir to POST
# them to /api/people once the stack is up.
COPY infra/operator-baseline /opt/boss/infra/operator-baseline
# THE CONDUCTOR LAUNCHES GATES (design 128b5496): `boss gate` renders
# infra/gate-runner/gate-runner.yaml and runs `kubectl create`, so the
# image carries both. kubectl is copied from the alpine/k8s image the
# converge runner already drives kubectl from — the mirrored tag
# (infra/forge/mirror-base-images.sh), no public download, no sha to
# hunt — and it is the version the cluster's own tooling runs.
COPY --from=10.20.0.15:3000/david/alpine-k8s:1.33.3 /usr/bin/kubectl /usr/local/bin/kubectl
COPY infra/gate-runner /opt/boss/infra/gate-runner
COPY infra/train/prepare-diagnostics.sh /opt/boss/infra/train/prepare-diagnostics.sh
# The platform Workflow bundle — protocols shipped as DATA
# (protocols-as-data step 1). bootstrap-db.sh seeds it insert-if-
# missing at ../platform/workflows/ relative to itself, and until
# this COPY existed that path was absent from the image, so the seed
# SILENTLY SKIPPED on every cluster boot: ten bundle kinds (the eight
# timer-maintenance protocols among them) never reached the SoR, and
# every boss-gcp maintenance unit died on a 400 posting a packet of an
# unknown kind — deploy-confirm and the conservation checks included,
# red on every tick since the cutover, invisible because a failed
# oneshot notifies nobody (found 2026-08-19).
COPY infra/platform /opt/boss/infra/platform
# Dispatcher rule registry — boss-dispatcher's side-effect runner reads
# BOSS_DISPATCHER_RULES (set in docker-compose.yml) which points at
# /opt/boss/infra/dispatcher/rules/. Without this dir the rules runner
# can't start and Jobs get assigned + worked but never close.
COPY infra/dispatcher /opt/boss/infra/dispatcher
# DNS zone declarations + their comparator (5e58922c). The dns.observe
# handler runs `check-declared.sh --json` over the zone it fetched, so
# the comparison has ONE definition — the script an operator runs by
# hand — and the image must carry it; BOSS_DNS_DECLARATIONS names it.
COPY infra/cluster/dns /opt/boss/infra/cluster/dns
COPY examples /opt/boss/examples
# `COPY docs /opt/boss/docs` stood here until 2026-09-10, and it was
# load-bearing for one reader only: boss-docs-api ran with
# repo_root=/opt/boss and walked docs/design/*.md on every boot, so
# without the prose in the image a container deploy went review-blind
# (2026-08-12). That service, its corpus index and its parser were
# deleted with the rest of the markdown-corpus machinery (backlog
# f5da586c) — the packet is the doc — and nothing in the image reads
# /opt/boss/docs any more, so the image stops carrying the prose.

# Post-API seed scripts boss-launch (services-launcher) runs once the
# API stack is up: the platform operator-baseline, then the brewery
# tenant (classes/JobKinds/policy/data via `boss-brewery-sim prepare`).
# boss-init runs PRE-API and can't seed through the API, so these live
# here and run from boss-services. Both are invoked by absolute path
# (/opt/boss/infra/...), so they need the execute bit.
COPY infra/seed-operator-baseline.sh /opt/boss/infra/seed-operator-baseline.sh
COPY infra/seed-brewery-tenant.sh /opt/boss/infra/seed-brewery-tenant.sh
# The generic tenant seed (`boss tenant publish`, ee7b62bb): what
# tenant-launch.sh runs for any tenant whose manifest is not the
# brewery's. Pinned by crates/core/boss-testing/tests/
# the_launcher_publishes_a_tenant_by_its_id.rs.
COPY infra/seed-tenant.sh /opt/boss/infra/seed-tenant.sh
# The estate declaration (`boss estate declare`, backlog ee368d0c): the
# tree's machines, published on every start BEFORE the baseline and
# the tenant — until 2026-09-18 they reached a database only as a
# migration, so every fresh database booted declaring this LAN's
# seven. The source is the one file the estate lives in.
COPY infra/seed-estate.sh /opt/boss/infra/seed-estate.sh
COPY infra/estate/estate.toml /opt/boss/infra/estate/estate.toml

# Quickstart launcher + init scripts.
COPY infra/oss-quickstart/init.sh /usr/local/bin/boss-init
# boss-init's database name comes off DATABASE_URL through this helper
# (2026-09-16, 063dba4e): the tree copy at /opt/boss is what init.sh
# calls, by $REPO.
COPY infra/oss-quickstart/database-from-url.sh /opt/boss/infra/oss-quickstart/database-from-url.sh
COPY infra/oss-quickstart/services-launcher.sh /usr/local/bin/boss-launch
# What the launcher SOURCES must land beside it: services-launcher.sh
# reads tenant-launch.sh from its own directory, which in this image is
# /usr/local/bin, not infra/oss-quickstart. On 2026-09-05 the launcher
# landed without this line and the pod crash-looped on "No such file"
# before any API started — the system of record was dark for the
# duration of a rollback. The gate cannot see the image's file set
# (it never builds the image), so infra/lint/the-image-carries-what-
# the-launcher-sources.sh pins this pairing instead.
COPY infra/oss-quickstart/tenant-launch.sh /usr/local/bin/tenant-launch.sh
COPY infra/oss-quickstart/tenant-modules.sh /usr/local/bin/tenant-modules.sh
# The maintenance-packet wrap scripts, so in-cluster CronJob chores
# (boss-search-reindex first) open and complete their packets the same
# way the boss-gcp timers do — one script pair, both hosts (jq above
# is theirs) — and boss-chore.sh, the CronJob's ExecStopPost: it runs
# the pair around a check and records ok AND failed (480e183c), and
# finds the pair next to itself, which is why all four share this line.
# crates/core/boss-testing/tests/a_chore_records_ok_and_failed.rs pins
# the pairing; the gate never builds the image.
COPY infra/boss-maintenance-wrap.sh infra/boss-step.sh infra/boss-api-curl.sh infra/boss-chore.sh /usr/local/bin/
COPY infra/boss-filesystem-sample.sh /usr/local/bin/
# boss-api-curl.sh sources the one roll wait from lib/ beside itself and
# refuses without it (backlog c51967b5);
# crates/core/boss-testing/tests/a_chore_write_is_sent_once.rs pins it.
COPY infra/lib/curl-through-a-roll.sh /usr/local/bin/lib/curl-through-a-roll.sh
# boss-step.sh and boss-maintenance-wrap.sh hand the machine token to
# curl as a 0600 header file, never in its argv, through the lib beside
# them, and refuse without it (backlog 5f3ad356);
# crates/core/boss-testing/tests/secret_header_sh.rs pins this line.
COPY infra/lib/secret-header.sh /usr/local/bin/lib/secret-header.sh
COPY infra/lib/jq.sh /usr/local/bin/lib/jq.sh
COPY infra/lib/jobs-pages.sh infra/lib/immutable-metadata.jq /usr/local/bin/lib/
# The converge guard the playground crawl's `record` container runs
# before it tells the browser to start (backlog 37742794): the guard
# reads the record, so it runs where the machine token is, and that
# container runs this image rather than a clone. Beside the curl door
# and lib/ it resolves next to itself. The manifest names this path and
# says so when an older image has no file there;
# crates/core/boss-testing/tests/the_playground_crawl_record_takes_its_result_as_data.rs
# pins the pair.
COPY infra/wait-out-a-converge.sh /usr/local/bin/wait-out-a-converge.sh
# The break-glass deposit CronJob's one script (backlog 7336cb5f): it
# runs as the manifest's `command`, so the name here is the name there;
# crates/core/boss-testing/tests/break_glass_deposit_sh.rs pins the two
# equal, because the gate never builds the image.
COPY infra/cluster/break-glass-deposit.sh /usr/local/bin/boss-break-glass-deposit
# The machine token push CronJob's one script (backlog 88379df3): the
# same arrangement — the name here is the name in
# infra/cluster/manifests/boss-machine-token-push.yaml, and
# crates/core/boss-testing/tests/machine_token_push_sh.rs pins the two
# equal, because the gate never builds the image.
COPY infra/cluster/machine-token-push.sh /usr/local/bin/boss-machine-token-push
# The platform's conservation-invariant sweep and the helper it sources,
# for the hourly boss-conservation-invariants CronJob (H12, backlog
# 236529aa) — the brewery's own sweep rides in with `COPY examples`
# above. The gate never builds the image, so
# crates/core/boss-testing/tests/conservation_invariants_sweep_the_sor.rs
# pins this pairing to the path the manifest runs.
COPY infra/lint/conservation-invariants.sh /opt/boss/infra/lint/conservation-invariants.sh
COPY infra/lint/lib/conservation.sh /opt/boss/infra/lint/lib/conservation.sh
COPY infra/lib/secret-header.sh /opt/boss/infra/lib/secret-header.sh
COPY infra/forge/isolation-receiver.py /opt/boss/infra/forge/isolation-receiver.py
COPY infra/oss-quickstart/generate-configs.sh /usr/local/bin/boss-generate-configs
RUN chmod +x /opt/boss/infra/oss-quickstart/database-from-url.sh /usr/local/bin/boss-init /usr/local/bin/boss-launch \
    /usr/local/bin/boss-generate-configs \
    /opt/boss/infra/seed-operator-baseline.sh \
    /opt/boss/infra/seed-brewery-tenant.sh \
    /opt/boss/infra/seed-tenant.sh \
    /opt/boss/infra/seed-estate.sh

# /etc must be writable by the boss user so generate-configs can
# write the per-service TOML files at container start. Default
# debian permissions on /etc are root:root 0755, which the boss
# user can't write to. Open it up; the container is ephemeral.
RUN chmod 0777 /etc

# The commit this image is built from, for every binary to read from
# its environment: `Capabilities.commit` on each service's /health (the
# train's `converged` step reads it back from the RUNNING pod — the
# proof of installation the arrival report requires, fdff316c /
# 7e5ee013) and `boss --version` / `boss orient` in the conductor.
# LAST, on purpose: it changes every build, and everything above it is
# cached by content.
ARG BOSS_BUILD_COMMIT=
ENV BOSS_BUILD_COMMIT=$BOSS_BUILD_COMMIT

USER boss
WORKDIR /home/boss

ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/usr/local/bin/boss-launch"]

# Control tooling is taken from the SAME reviewed image as its CLI.
# Only the data manifest's explicit source closure enters the artifact;
# no build target, dependency cache or runtime credential is packed.
FROM runtime AS dev-control-artifact
USER root
COPY infra /tmp/dev-control-source/infra
RUN mkdir /tmp/dev-control-artifacts && \
    if [ -n "$BOSS_BUILD_COMMIT" ] && [ "$BOSS_BUILD_COMMIT" != unknown ]; then \
      /usr/bin/python3 -I /tmp/dev-control-source/infra/dev/control-artifact.py \
        pack /tmp/dev-control-source /usr/local/bin /tmp/dev-control-artifacts/dev-control.tar "$BOSS_BUILD_COMMIT" && \
      cp /tmp/dev-control-source/infra/dev/control-artifact.py /tmp/dev-control-artifacts/dev-control && \
      chmod 0755 /tmp/dev-control-artifacts/dev-control; \
    else \
      echo 'NOT BUILT: dev control artifact requires a published full commit; quickstart services remain available'; \
    fi

FROM runtime AS final
COPY --from=dev-control-artifact /tmp/dev-control-artifacts/ /opt/boss/

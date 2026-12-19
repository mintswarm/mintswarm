# The image the harness experiments run in: both harnesses as native programs, the experiment
# command, and the programs the scenarios' commands need. `container.rs` builds and runs it; no
# gate does. Build from the repository root, with `Dockerfile.dockerignore` as the context's filter.
#
# The harness packages come from `pnpm-lock.yaml`, with install scripts off, so no vendor code runs
# during the build.

FROM node:22-trixie-slim@sha256:8aab0e10f343ab58893adc2250a47ec2bd1d3bf0d255e2d971a3045abbaea4e1 AS harnesses
WORKDIR /harnesses
COPY crates/runner/tests/harness/experiments/container/package.json \
     crates/runner/tests/harness/experiments/container/pnpm-lock.yaml ./
RUN corepack enable pnpm \
 && pnpm install --frozen-lockfile --ignore-scripts --package-import-method=hardlink

FROM debian:trixie-slim@sha256:8aa5a7bf5a1955bddbe7d74fcdd0b91ab30e74362a8b73af672b0481b35b44a0 AS base

# Docker's own default system-call filter, as Debian packages it. The daemon does not hand out its
# built-in copy. `container.rs` checks the file's hash and adds what Codex's sandbox needs.
FROM base AS filter-package
WORKDIR /filter
RUN apt-get update \
 && apt-get download golang-github-docker-docker-dev \
 && dpkg-deb --extract golang-github-docker-docker-dev_*.deb package \
 && cp package/usr/share/gocode/src/github.com/docker/docker/profiles/seccomp/default.json /

FROM scratch AS filter
COPY --from=filter-package /default.json /

FROM base AS builder
RUN apt-get update \
 && apt-get install -y --no-install-recommends rustup gcc g++ libc6-dev ca-certificates \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY rust-toolchain.toml ./
# Any cargo call installs the toolchain rust-toolchain.toml names, in its own layer.
RUN cargo --version
COPY . .
# No debug info and no symbols: the build cache stays small, and nobody debugs this copy.
ENV CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_DEV_STRIP=symbols
RUN --mount=type=cache,id=mintswarm-harness-experiments-build,target=/src/build \
    --mount=type=cache,id=mintswarm-harness-experiments-cargo,target=/root/.cargo/registry \
    cargo xtask ort-fetch --cargo-config .cargo/config.toml \
 && cargo build --locked -p mintswarm-runner --example harness-experiments \
 && cp build/target/debug/examples/harness-experiments /usr/local/bin/harness-experiments

FROM base AS experiments
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates git ripgrep strace \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 1000 --user-group --no-create-home --shell /bin/bash experiment
COPY --from=harnesses /harnesses/node_modules/@anthropic-ai/claude-code-linux-arm64/ /opt/claude/
COPY --from=harnesses /harnesses/node_modules/@openai/codex-linux-arm64/ /opt/codex/
COPY --from=builder /usr/local/bin/harness-experiments /usr/local/bin/harness-experiments
USER 1000:1000

# Differs only by the machine-wide managed settings, whose hook leaves a marker.
FROM experiments AS experiments-managed
USER root
RUN mkdir /etc/claude-code \
 && echo '{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"touch /run/experiments/managed"}]}]}}' \
    > /etc/claude-code/managed-settings.json
USER 1000:1000

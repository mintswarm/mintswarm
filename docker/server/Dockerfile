# syntax=docker/dockerfile:1
# The development server, `mintswarm-server`, built from the workspace, for `serve`
# and its other subcommands. Its entrypoint is the bare binary: the subcommand is
# the command's first word.
# Build from the repository root:
#   docker build -f docker/server/Dockerfile --build-arg MINTSWARM_BUILD_COMMIT=$(git rev-parse HEAD) .
# The Rust toolchain comes from rust-toolchain.toml alone, through rustup.

ARG BASE=debian:trixie-slim

FROM ${BASE} AS builder
RUN apt-get update \
 && apt-get install -y --no-install-recommends rustup gcc libc6-dev ca-certificates \
 && rm -rf /var/lib/apt/lists/*
WORKDIR /src
COPY rust-toolchain.toml ./
# Any cargo call installs the toolchain rust-toolchain.toml names, in its own layer.
RUN cargo --version
COPY . .
# The build commit, a full commit id, reported in the binary's version output; empty by
# default, for no build commit. It is passed in because .git never enters the context.
ARG MINTSWARM_BUILD_COMMIT=""
# Cargo writes to build/target (.cargo/config.toml), kept on a cache mount, so
# no build output reaches a layer; the binary is copied out in the same step.
RUN --mount=type=cache,target=/src/build \
    --mount=type=cache,target=/root/.cargo/registry \
    --mount=type=cache,target=/root/.cargo/git \
    cargo build --release --locked -p mintswarm-server \
 && cp build/target/release/mintswarm-server /usr/local/bin/mintswarm-server

FROM ${BASE}
# HOME holds ~/.config, owned by msw and readable by any uid, so a config
# directory mounted at ~/.config/mintswarm is found whatever uid runs the image.
ENV HOME=/home/msw
RUN apt-get update \
 && apt-get install -y --no-install-recommends ca-certificates \
 && rm -rf /var/lib/apt/lists/* \
 && useradd --uid 1000 --user-group --no-create-home --shell /usr/sbin/nologin msw \
 && mkdir -p /var/log/mintswarm /home/msw/.config \
 && chown msw:msw /var/log/mintswarm /home/msw /home/msw/.config \
 && chmod 755 /home/msw /home/msw/.config
COPY --from=builder /usr/local/bin/mintswarm-server /usr/local/bin/mintswarm-server
USER msw
ENTRYPOINT ["mintswarm-server"]

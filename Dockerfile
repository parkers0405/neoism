# syntax=docker/dockerfile:1.20
# Match rust-toolchain.toml. Blaze cannot lower the scheduler's async state machine.
FROM rust:1.92.0-slim-bookworm AS builder
ENV RUSTUP_TOOLCHAIN=1.92.0

# CPU fonts and Agent computer-use libraries; no frontend GPU renderer.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        build-essential clang git curl pkg-config cmake python3 ninja-build libfontconfig1-dev \
        libgbm-dev libxkbcommon-dev libwayland-dev libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY . .
# Initialize submodules on the host before docker build; .git is not in context.
# Fail clearly rather than fetching an unpinned latest docs revision in the image.
RUN test -f vendor/neoism-docs/manifest.json \
    && test -f vendor/neoism-docs/bundle/content.json \
    && test -f vendor/neoism-docs/reference/openapi.json \
    || (echo 'Run git submodule update --init --recursive vendor/neoism-docs before docker build' >&2; exit 1)
# Keep the hosted runner memory limits and release semantics (including unwind).
# Optimize at O2 without repeating whole-graph optimization for both binaries.
RUN CARGO_BUILD_JOBS=2 CARGO_PROFILE_RELEASE_DEBUG=0 \
    CARGO_PROFILE_RELEASE_OPT_LEVEL=2 CARGO_PROFILE_RELEASE_LTO=off \
    CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
    cargo build --locked --release -p neoism-workspace-daemon -p neoism-agent

FROM node:24-bookworm-slim AS runtime

# bash: bare `sh` gets no block-prompt integration, so commands look
# perpetually running to joined clients. Fontconfig (including its FreeType
# dependency) is used by daemon configuration/font discovery even on a headless host.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash \
        ca-certificates \
        curl \
        git \
        libfontconfig1 \
        libgbm1 \
        libxkbcommon0 \
        libwayland-client0 \
        libwayland-server0 \
        openssh-client \
        util-linux \
        tini \
    && rm -rf /var/lib/apt/lists/*

# neovim: remote editor panes spawn nvim ON the daemon host — without it
# joined clients get a blank editor. Debian's packaged 0.7.x is too old
# for the daemon's ide init commands (`vim/_meta.lua` errors abort the
# spawn), so install the current stable release tarball instead.
ARG TARGETARCH
RUN case "$TARGETARCH" in amd64) arch=x86_64 ;; arm64) arch=arm64 ;; *) exit 1 ;; esac \
    && curl -fsSL -o /tmp/nvim.tar.gz \
        "https://github.com/neovim/neovim/releases/download/v0.12.3/nvim-linux-${arch}.tar.gz" \
    && tar -xzf /tmp/nvim.tar.gz -C /opt \
    && ln -s "/opt/nvim-linux-${arch}/bin/nvim" /usr/local/bin/nvim \
    && nvim --version \
    && rm /tmp/nvim.tar.gz

RUN useradd --system --create-home --home-dir /var/lib/neoism --shell /usr/sbin/nologin neoism \
    && mkdir -p /var/lib/neoism/state /var/lib/neoism/workspaces /var/lib/neoism/data /var/lib/neoism/config /var/lib/neoism/cache \
    && chown -R neoism:neoism /var/lib/neoism

COPY --from=builder /src/target/release/neoism-workspace-daemon /usr/local/bin/neoism-workspace-daemon
COPY --from=builder /src/target/release/neoism-agent /usr/local/bin/neoism-agent
# Exercise the runtime loader in the slim image before publishing it. A builder
# dependency alone does not provide the shared libraries needed at startup.
RUN neoism-workspace-daemon --version && neoism-agent --version
USER neoism
ENV NEOISM_DAEMON_ADDR=0.0.0.0:9876 \
    NEOISM_AGENT_HEADLESS=true \
    NEOISM_DAEMON_DATA_DIR=/var/lib/neoism/data \
    NEOISM_CONFIG_DIR=/var/lib/neoism/config \
    NEOISM_CONFIG_HOME=/var/lib/neoism/config \
    NEOISM_AGENT_CONFIG_DIR=/var/lib/neoism/config \
    XDG_CONFIG_HOME=/var/lib/neoism/config \
    XDG_STATE_HOME=/var/lib/neoism/state \
    XDG_CACHE_HOME=/var/lib/neoism/cache \
    NEOISM_STATE_HOME=/var/lib/neoism/state \
    NEOISM_AGENT_STATE_DIR=/var/lib/neoism/state/neoism-agent \
    NEOISM_AGENT_AUTH_PATH=/var/lib/neoism/state/neoism-agent/auth.json \
    NEOISM_AGENT_CACHE_DIR=/var/lib/neoism/cache \
    XDG_DATA_HOME=/var/lib/neoism/data \
    NEOISM_WORKSPACES_DIR=/var/lib/neoism/workspaces \
    RUST_LOG=info,neoism_workspace_daemon=debug \
    TERM=xterm-256color \
    SHELL=/bin/bash

EXPOSE 9876
VOLUME ["/var/lib/neoism/state", "/var/lib/neoism/workspaces", "/var/lib/neoism/data", "/var/lib/neoism/config"]
HEALTHCHECK --interval=30s --timeout=3s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:9876/health || exit 1

ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["neoism-workspace-daemon", "--state-dir", "/var/lib/neoism/state"]

# Agent-only runtime: supply Linux binaries built by the existing release workflow.
# All COPY paths are relative to the repository-root build context.
FROM oven/bun:1.5.0 AS setup-deps
WORKDIR /opt/neoism/setup-tui
COPY neoism-agent/setup-tui/package.json neoism-agent/setup-tui/bun.lock ./
# Install on the target architecture; OpenTUI's Linux shared library is optional.
# Omit peers too, otherwise Bun pulls TypeScript back into production.
RUN bun install --production --frozen-lockfile --omit peer

FROM node:24-bookworm-slim AS agent-worker
ARG AGENT_BINARY=worker-artifacts/neoism-agent

# GBM/xkbcommon are linked by Agent computer-use backends, even headless.
# jq is used for bootstrap/readiness checks; no renderer, daemon, GUI or nvim.
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        bash ca-certificates curl git jq libgbm1 libwayland-client0 libxkbcommon0 openssh-client openssl tini \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 10001 neoism \
    && useradd --uid 10001 --gid 10001 --home-dir /var/lib/neoism/home --no-create-home --shell /bin/bash neoism \
    && mkdir -p /workspace /var/lib/neoism/home /var/lib/neoism/config /var/lib/neoism/state /var/lib/neoism/cache /var/lib/neoism/data \
    && chown -R 10001:10001 /workspace /var/lib/neoism

COPY --from=setup-deps /usr/local/bin/bun /usr/local/bin/bun
COPY --from=setup-deps /opt/neoism/setup-tui /opt/neoism/setup-tui
COPY neoism-agent/setup-tui/src/ /opt/neoism/setup-tui/src/
COPY packaging/cloud-worker/credential.sh /opt/neoism/setup-tui/credential.sh
COPY ${AGENT_BINARY} /usr/local/bin/neoism-agent
COPY packaging/cloud-worker/entrypoint.sh /usr/local/bin/worker-entrypoint
COPY packaging/cloud-worker/healthcheck.sh /usr/local/bin/worker-healthcheck
RUN chmod 0755 /usr/local/bin/neoism-agent /usr/local/bin/worker-entrypoint /usr/local/bin/worker-healthcheck \
    && neoism-agent setup --help

ENV HOME=/var/lib/neoism/home \
    XDG_CONFIG_HOME=/var/lib/neoism/config \
    XDG_STATE_HOME=/var/lib/neoism/state \
    XDG_CACHE_HOME=/var/lib/neoism/cache \
    XDG_DATA_HOME=/var/lib/neoism/data \
    NEOISM_CONFIG_HOME=/var/lib/neoism/config \
    NEOISM_AGENT_CONFIG_DIR=/var/lib/neoism/config \
    NEOISM_STATE_HOME=/var/lib/neoism/state \
    NEOISM_AGENT_CACHE_DIR=/var/lib/neoism/cache \
    NEOISM_AGENT_STATE_DIR=/var/lib/neoism/state/neoism-agent \
    NEOISM_AGENT_AUTH_PATH=/var/lib/neoism/state/neoism-agent/auth.json \
    NEOISM_AGENT_HEADLESS=true \
    TERM=xterm-256color \
    SHELL=/bin/bash
USER 10001:10001
WORKDIR /opt/neoism/setup-tui
RUN test -r src/index.ts && bun --no-install -e 'import {createCliRenderer} from "@opentui/core"; if (typeof createCliRenderer !== "function") process.exit(1)'
WORKDIR /workspace
EXPOSE 4096
STOPSIGNAL SIGTERM
HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 CMD ["/usr/local/bin/worker-healthcheck"]
ENTRYPOINT ["/usr/bin/tini", "--", "/usr/local/bin/worker-entrypoint"]

# Sandbox image for Council's engineering agents.
#
# Why this exists:
#   The engineering agents run their `run_command` tool inside an ephemeral
#   Docker container with a read-only root filesystem and (by default) no
#   network. The stock `node:22-bookworm-slim` image ships npm but no pnpm,
#   and the agent could not install one:
#     * `corepack enable` symlinks into /usr/local/bin — read-only root,
#     * `corepack prepare` downloads the package manager — no network.
#   Their prompt asks them to verify with `pnpm check`, so without this image
#   they spend their whole iteration budget on a step that can never
#   succeed, and then die without reporting the stage.
#
# pnpm is installed here as a real binary rather than a corepack shim: a
# shim re-resolves the package manager at runtime and needs both a writable
# cache and the network to do it.

FROM node:22-bookworm-slim

# git for git-hosted dependencies; ca-certificates for TLS.
RUN apt-get update \
    && apt-get install -y --no-install-recommends git ca-certificates \
    && rm -rf /var/lib/apt/lists/*

# Drop any corepack shims so the standalone pnpm binary wins the PATH.
RUN corepack disable || true

# pnpm itself.
RUN npm install -g pnpm@9 && pnpm --version

# The container runs with a read-only root and HOME=/tmp (a tmpfs), so the
# package manager must keep its state on a writable path.
ENV PNPM_HOME=/tmp/pnpm
ENV npm_config_store_dir=/tmp/.pnpm-store
ENV npm_config_cache=/tmp/.npm-cache
# The workspace is a bind mount from the host, so the store (tmpfs) and
# node_modules (the mount) are different filesystems. Hardlinks across that
# boundary fail, and pnpm's fallback copy is slow — use the hoisted layout
# and let it copy directly.
ENV npm_config_node_linker=hoisted
ENV CI=true

WORKDIR /workspace

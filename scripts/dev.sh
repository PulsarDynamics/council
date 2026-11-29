#!/usr/bin/env bash
# scripts/dev.sh — one-shot dev environment for Council.
# Starts Redis, the orchestrator (which spawns and supervises all agents
# under agents/*.toml), and the SvelteKit UI.
# Ctrl-C in this terminal kills the orchestrator; Redis and the UI are
# left running (Ctrl-C twice to kill the UI).

set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

# --- 0. sanity ---
command -v docker >/dev/null 2>&1 || { echo "docker is required"; exit 1; }
command -v cargo  >/dev/null 2>&1 || { echo "cargo is required";  exit 1; }

# --- 1. .env ---
if [[ ! -f .env ]]; then
  echo "No .env found. Copying .env.example -> .env — fill in OPENAI_API_KEY before continuing."
  cp .env.example .env
  echo "Edit .env then re-run scripts/dev.sh."
  exit 1
fi
# shellcheck disable=SC1091
set -a; source .env; set +a

# --- 2. Redis ---
if ! docker ps --format '{{.Names}}' | grep -q '^council-redis$'; then
  echo "Starting redis (docker compose)..."
  docker compose up -d redis
fi

# --- 3. Build (cached if nothing changed) ---
echo "Building workspace (cargo build --workspace)..."
cargo build --workspace

# --- 3b. Dev sandbox image ---
# The engineering agents run their shell tools inside this image. It bakes in
# pnpm, which the stock node image lacks — without it the agents cannot
# install dependencies and burn their whole iteration budget on `pnpm check`.
if ! docker image inspect council-dev-sandbox:latest >/dev/null 2>&1; then
  echo "Building dev sandbox image (council-dev-sandbox:latest)..."
  docker build -t council-dev-sandbox:latest services/dev-sandbox
fi

# --- 4. Launch orchestrator in background (supervises agents/*.toml) ---
echo "Starting orchestrator (logs: /tmp/council-orchestrator.log)..."
RUST_LOG="${RUST_LOG:-info}" \
  ./target/debug/council-orchestrator serve --bind "${COUNCIL_BIND:-0.0.0.0:8080}" \
  > /tmp/council-orchestrator.log 2>&1 &
echo $! > /tmp/council-orchestrator.pid

cleanup() {
  echo "Stopping background processes..."
  [[ -f /tmp/council-orchestrator.pid ]] && kill "$(cat /tmp/council-orchestrator.pid)" 2>/dev/null || true
  rm -f /tmp/council-orchestrator.pid
}
trap cleanup EXIT INT TERM

echo
echo "Council running."
echo "  Orchestrator:  http://${COUNCIL_BIND:-0.0.0.0:8080} (supervising agents/*.toml)"
echo
echo "Now starting Council Desktop (Rune) in the foreground. Close the window or Ctrl-C to stop."
echo

# --- 5. Native desktop UI in foreground ---
./target/debug/council-desktop

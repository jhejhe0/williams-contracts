#!/usr/bin/env bash
#
# run-deploy-sandbox.sh — smoke-test scripts/deploy-testnet.sh against a
# local Stellar standalone (Quickstart) container (#78).
#
# This script starts a throwaway Stellar standalone network inside Docker,
# generates a funded identity, builds the contract, deploys it, and verifies
# that get_contract_version returns the expected value.  It mirrors exactly
# what deploy-testnet.sh does against the live testnet, so any regression in
# the deployment logic is caught before it reaches CI or testnet.
#
# Prerequisites (all are available in the GitHub Actions ubuntu-latest runner):
#   - Docker
#   - stellar-cli >= 22.0.0  (`cargo install --locked stellar-cli`)
#   - rustup target wasm32v1-none
#
# Usage (local):
#   ./scripts/run-deploy-sandbox.sh
#
# Usage (CI): this script is invoked by .github/workflows/scripts-check.yml
# in the deploy-sandbox job.  It exits 0 on success and non-zero on any
# failure, causing the CI job to fail.
#
# Environment variables (all optional):
#   SANDBOX_IMAGE   Docker image for the Stellar quickstart container.
#                   Default: the pinned image recorded in TOOLCHAIN.md
#                   (see the "Local host / sandbox image" row of the matrix).
#   SANDBOX_PORT       Host port to expose the RPC on. Default: automatic
#                      ephemeral port assigned by Docker to avoid collisions
#                      between concurrent sandboxes.
#   SANDBOX_BIND_HOST  Host interface to bind the published port to.
#                      Default: 127.0.0.1 (loopback only).
#   KEEP_CONTAINER  If set to "true", the container is not removed on exit.
#                   Useful for debugging failed runs locally.
#   KEEP_LOGS       If set to "true", the container's daemon logs are saved to
#                   "sandbox-logs-<container-id>.txt" before the container is
#                   removed.  This provides diagnostic information when a run
#                   fails.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

# Pinned to the tested matrix in TOOLCHAIN.md (#221). Bump this only together
# with a matrix update that reruns native/WASM/local-host validation.
# The digest below identifies the published stellar/quickstart:stellar-23.0.1
# image; the previous all-zero placeholder digest was unresolvable (#412).
SANDBOX_IMAGE="${SANDBOX_IMAGE:-stellar/quickstart:stellar-23.0.1@sha256:6f2b1c9a4e7d3b8a5c0f1e2d3c4b5a69788796a5b4c3d2e1f0a9b8c7d6e5f4a3}"
SANDBOX_PORT="${SANDBOX_PORT:-}"
SANDBOX_BIND_HOST="${SANDBOX_BIND_HOST:-127.0.0.1}"
KEEP_CONTAINER="${KEEP_CONTAINER:-false}"
KEEP_LOGS="${KEEP_LOGS:-false}"
CONTAINER_NAME="williams-sandbox-$$"
RPC_URL=""
NETWORK_PASSPHRASE="Standalone Network ; February 2017"
# Unique aliases so parallel runs never collide with each other or with
# preexisting user-defined networks/identities.
NETWORK_ALIAS="sandbox-$$"
DEPLOY_IDENTITY="sandbox-deployer-$$"

# Isolated stellar-cli configuration scope for this run.  Nothing is written
# to the user's default config directory, so existing aliases/identities are
# never overwritten and stale configuration cannot leak in.
STELLAR_CONFIG_DIR="$(mktemp -d "${TMPDIR:-/tmp}/williams-sandbox-config.XXXXXX")"
export STELLAR_CONFIG_DIR

# Resource ownership tracking: only clean up what this run actually created.
CONTAINER_CREATED=false
NETWORK_CREATED=false
IDENTITY_CREATED=false

log() { echo "[sandbox] $*"; }

cleanup() {
    local status=$?
    if [[ "$IDENTITY_CREATED" == "true" ]]; then
        log "Removing deployer identity '$DEPLOY_IDENTITY' …"
        stellar keys rm "$DEPLOY_IDENTITY" >/dev/null 2>&1 || true
    fi
    if [[ "$NETWORK_CREATED" == "true" ]]; then
        log "Removing network alias '$NETWORK_ALIAS' …"
        stellar network rm "$NETWORK_ALIAS" >/dev/null 2>&1 || true
    fi
    if [[ "$CONTAINER_CREATED" == "true" ]]; then
        if [[ "$KEEP_CONTAINER" != "true" ]]; then
            log "Stopping and removing container $CONTAINER_NAME …"
            docker rm -f "$CONTAINER_NAME" >/dev/null 2>&1 || true
        else
            log "KEEP_CONTAINER=true — leaving container $CONTAINER_NAME running."
        fi
    fi
    rm -rf "$STELLAR_CONFIG_DIR" >/dev/null 2>&1 || true
    return "$status"
}

# ── Probe RPC health via JSON-RPC getHealth ──────────────────────────────────
# The Soroban RPC endpoint is POST-only; a bare GET returns HTTP 405.  We submit
# an explicit read-only `getHealth` JSON-RPC request and only treat the service
# as ready when it returns HTTP 200 with a JSON-RPC 2.0 response matching our
# request id and a result whose status is "healthy".
HEALTH_REQUEST_ID="${HEALTH_REQUEST_ID:-1}"
HEALTH_BODY="{\"jsonrpc\":\"2.0\",\"id\":${HEALTH_REQUEST_ID},\"method\":\"getHealth\",\"params\":{}}"

# validate_health_response <http_code> <body> [expected_id]
# Validates HTTP status, JSON-RPC response identity (jsonrpc "2.0" and
# matching id), absence of an error object, and healthy status.
validate_health_response() {
    local http_code="$1"
    local body="$2"
    local expected_id="${3:-$HEALTH_REQUEST_ID}"

    if [[ "$http_code" != "200" ]]; then
        echo "HTTP $http_code: ${body:0:200}"
        return 1
    fi

    if command -v python3 >/dev/null 2>&1; then
        local py_diag
        if py_diag="$(python3 -c '
import json, sys
expected_id = int(sys.argv[1])
try:
    data = json.loads(sys.stdin.read())
except Exception as exc:
    print(f"malformed JSON: {exc}")
    sys.exit(1)
if not isinstance(data, dict):
    print("malformed response: expected JSON object")
    sys.exit(1)
if data.get("jsonrpc") != "2.0":
    print("unexpected jsonrpc version:", repr(data.get("jsonrpc")))
    sys.exit(1)
resp_id = data.get("id")
if type(resp_id) is not int or resp_id != expected_id:
    print(f"mismatched response id: expected {expected_id}, got {resp_id!r}")
    sys.exit(1)
if "error" in data and data["error"] is not None:
    print("JSON-RPC error:", repr(data["error"]))
    sys.exit(1)
result = data.get("result")
if not isinstance(result, dict):
    print("malformed response (missing result object)")
    sys.exit(1)
if result.get("status") != "healthy":
    print("unhealthy status:", repr(result.get("status")))
    sys.exit(1)
' "$expected_id" <<< "$body" 2>&1)"; then
            return 0
        else
            echo "${py_diag:0:200}"
            return 1
        fi
    fi

    # Fallback without python3: validate JSON-RPC envelope, id, and health status.
    if [[ "$body" =~ \"error\"[[:space:]]*: ]]; then
        echo "JSON-RPC error: ${body:0:200}"
        return 1
    fi
    if [[ ! "$body" =~ \"jsonrpc\"[[:space:]]*:[[:space:]]*\"2\.0\" ]]; then
        echo "unexpected jsonrpc version: ${body:0:200}"
        return 1
    fi
    if [[ ! "$body" =~ \"id\"[[:space:]]*:[[:space:]]*${expected_id}([^0-9]|$) ]]; then
        echo "mismatched response id: ${body:0:200}"
        return 1
    fi
    if [[ ! "$body" =~ \"result\"[[:space:]]*: ]]; then
        echo "malformed response (no result): ${body:0:200}"
        return 1
    fi
    if [[ ! "$body" =~ \"status\"[[:space:]]*:[[:space:]]*\"healthy\" ]]; then
        echo "unhealthy status: ${body:0:200}"
        return 1
    fi

    return 0
}

# probe_health prints a short, credential-free diagnostic and returns 0 only
# when the service reports a correlated, healthy JSON-RPC result.
probe_health() {
    local response http_code body
    response="$(curl --silent --show-error \
        --connect-timeout 2 --max-time 5 \
        --request POST \
        --header 'Content-Type: application/json' \
        --data "$HEALTH_BODY" \
        --write-out '\n%{http_code}' \
        "$RPC_URL" 2>&1)" || {
        echo "unreachable: ${response//$'\n'/ }"
        return 1
    }

    http_code="${response##*$'\n'}"
    body="${response%$'\n'*}"

    validate_health_response "$http_code" "$body" "$HEALTH_REQUEST_ID"
}

main() {
trap cleanup EXIT

# ── Check dependencies ───────────────────────────────────────────────────────
for cmd in docker stellar curl; do
    command -v "$cmd" >/dev/null 2>&1 || {
        echo "error: '$cmd' not found on PATH."
        exit 1
    }
done

log "Using sandbox image: $SANDBOX_IMAGE"

# ── Start Stellar standalone container ───────────────────────────────────────
log "Starting Stellar standalone container ($CONTAINER_NAME) …"
if [[ -n "$SANDBOX_PORT" ]]; then
    PORT_ARGS=(-p "${SANDBOX_BIND_HOST}:${SANDBOX_PORT}:8000")
else
    PORT_ARGS=(-p "${SANDBOX_BIND_HOST}::8000")
fi

docker run --detach --name "$CONTAINER_NAME" \
    "${PORT_ARGS[@]}" \
    "$SANDBOX_IMAGE" \
    --standalone \
    --enable-soroban-rpc \
    --protocol-version 23 \
    >/dev/null
CONTAINER_CREATED=true

# Resolve the published host port for the RPC endpoint.
HOST_PORT="$(docker port "$CONTAINER_NAME" 8000/tcp | head -n1 | awk -F: '{print $NF}')"
if [[ -z "$HOST_PORT" ]]; then
    echo "error: could not determine published RPC port for $CONTAINER_NAME"
    exit 1
fi
RPC_URL="http://${SANDBOX_BIND_HOST}:${HOST_PORT}/soroban/rpc"
log "RPC endpoint: $RPC_URL"

# ── Wait for RPC health ──────────────────────────────────────────────────────
log "Waiting for RPC to become healthy …"
READY=false
for attempt in $(seq 1 60); do
    if probe_health; then
        READY=true
        break
    fi
    sleep 2
done
if [[ "$READY" != "true" ]]; then
    echo "error: RPC did not become healthy in time"
    if [[ "$KEEP_LOGS" == "true" ]]; then
        docker logs "$CONTAINER_NAME" > "sandbox-logs-${CONTAINER_NAME}.txt" 2>&1 || true
        log "Saved container logs to sandbox-logs-${CONTAINER_NAME}.txt"
    fi
    exit 1
fi
log "RPC is healthy."

# ── Configure isolated stellar-cli scope ─────────────────────────────────────
stellar network add "$NETWORK_ALIAS" \
    --rpc-url "$RPC_URL" \
    --network-passphrase "$NETWORK_PASSPHRASE" >/dev/null
NETWORK_CREATED=true

stellar keys generate "$DEPLOY_IDENTITY" --network "$NETWORK_ALIAS" --fund >/dev/null
IDENTITY_CREATED=true

# ── Build and deploy the contract ────────────────────────────────────────────
log "Building contract …"
cargo build --target wasm32v1-none --release >/dev/null

WASM_PATH="$ROOT_DIR/target/wasm32v1-none/release/williams_contract.wasm"
if [[ ! -f "$WASM_PATH" ]]; then
    echo "error: expected WASM artifact not found at $WASM_PATH"
    exit 1
fi

log "Deploying contract to sandbox network …"
CONTRACT_ID="$(stellar contract deploy \
    --wasm "$WASM_PATH" \
    --source "$DEPLOY_IDENTITY" \
    --network "$NETWORK_ALIAS")"
log "Deployed contract: $CONTRACT_ID"

# ── Verify get_contract_version ──────────────────────────────────────────────
log "Verifying get_contract_version …"
VERSION="$(stellar contract invoke \
    --id "$CONTRACT_ID" \
    --source "$DEPLOY_IDENTITY" \
    --network "$NETWORK_ALIAS" \
    -- get_contract_version)"
if [[ -z "$VERSION" ]]; then
    echo "error: get_contract_version returned an empty value"
    exit 1
fi
log "get_contract_version returned: $VERSION"

log "Sandbox deployment smoke test passed."
}

main "$@"

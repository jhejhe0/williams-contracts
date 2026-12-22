#!/usr/bin/env bash
#
# deploy-testnet.sh — build and deploy the `will` contract to Stellar
# Testnet, then record the result in deployments/testnet.json.
#
# Prerequisites:
#   - stellar-cli >= 22.0.0 (`cargo install --locked stellar-cli`)
#   - rustup target wasm32v1-none (`rustup target add wasm32v1-none`)
#   - A funded testnet identity already configured in stellar-cli, e.g.:
#       stellar keys generate deployer --network testnet --fund
#     or, to import an existing key:
#       stellar keys add deployer --secret-key
#
# Configuration (environment variables):
#   DEPLOY_IDENTITY   Required. stellar-cli identity name used to sign and
#                      pay for the deployment. Must already exist and be
#                      funded on testnet.
#   NETWORK            Optional. Soroban network alias. Default: testnet
#                      Must be one of: testnet, futurenet, mainnet, sandbox.
#   RPC_URL             Optional. Soroban RPC endpoint. Must be consistent
#                      with NETWORK (see NETWORK_RPC_DEFAULTS below).
#                        Default: https://soroban-testnet.stellar.org
#   OUTPUT_FILE         Optional. Deployment artifact path. Defaults to
#                      deployments/<NETWORK>.json, so a non-testnet run can
#                      never overwrite deployments/testnet.json.
#   PROVENANCE_OUTPUT_FILE
#                      Optional. Destination for `--emit-provenance-only`
#                      records. Defaults to
#                      deployments/provenance-<NETWORK>.json, kept separate
#                      from OUTPUT_FILE so provenance-only runs can never
#                      clobber a populated deployment record.
#   RECOVERY_FILE       Optional. Recovery receipt path. Defaults to
#                      deployments/recovery-<NETWORK>.json. Written as soon
#                      as the contract ID is obtained, before version and
#                      bytecode verification, so a failed verification never
#                      loses the deployed contract ID.
#
# Usage:
#   DEPLOY_IDENTITY=deployer ./scripts/deploy-testnet.sh
#
# After it finishes, review and commit the updated deployment artifact
# (deployments/testnet.json for the default network)
# — see CONTRIBUTING.md#updating-deploymentstestnetjson-after-a-redeploy.
#
# Recovery (#409): the contract ID is obtained before version and bytecode
# checks. If verification fails, the deployment still happened, so the
# contract ID and network are persisted immediately in a distinct recovery
# receipt (RECOVERY_FILE). Replay verification from that receipt without
# deploying again:
#   DEPLOY_IDENTITY=deployer ./scripts/deploy-testnet.sh --verify-from-recovery
#
# Version consistency (#501): CONTRACT_VERSION being correct in source is not
# the same thing as the *deployed* contract actually running that source. A
# stale local build, a wrong --wasm path, or deploying from the wrong git
# worktree would all still "succeed" as far as `stellar contract deploy` is
# concerned. So after deploying, this script calls the freshly deployed
# contract's own `get_contract_version` over RPC and fails loudly, before
# writing deployments/testnet.json, if it disagrees with the source
# CONTRACT_VERSION that was supposedly just built and deployed.
#
# Deployment artifact (#87): deployments/testnet.json records the concrete
# contract ID, the network, an ISO-8601 deployment timestamp, and the SHA-256
# hash of the deployed WASM bytecode so the artifact can be verified against
# the current release build.
#
# Provenance (#285): the artifact also records a nested `provenance` object
# identifying the source revision (git HEAD), whether the worktree was dirty,
# the pinned tool identifiers (rustc/cargo/stellar-cli versions and the
# wasm32v1-none target) and the canonical build invocation. A hash alone does
# not tell a reviewer which source state produced it; this record does. Dirty
# builds are explicitly marked (dirty: true plus a dirtyDisclosure string)
# rather than being presented as the clean revision. No secrets, private keys
# or environment variables beyond the already-recorded identity name are
# serialized.
#
# Record schema (#411): deployment records are validated against a schema
# covering rpcUrl, deployedAt, wasmHash and the nested provenance object.
# Malformed deployedAt timestamps (must be ISO-8601 UTC, e.g.
# 2024-01-02T03:04:05Z) and inconsistent nested hashes (provenance.wasmHash
# must match the top-level wasmHash when present) are rejected. Validate a
# checked-in record with:
#   ./scripts/deploy-testnet.sh --validate-record deployments/testnet.json
#
# Testing: `./scripts/deploy-testnet.sh --emit-provenance-only` writes just the
# provenance record (no build, no deploy) so tests can exercise it in clean and
# dirty temporary git trees. Provenance-only records go to
# PROVENANCE_OUTPUT_FILE (default deployments/provenance-<NETWORK>.json), never
# to OUTPUT_FILE, so they cannot overwrite a populated deployment record.

set -euo pipefail

ROOT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT_DIR"

: "${DEPLOY_IDENTITY:?Set DEPLOY_IDENTITY to a funded stellar-cli identity name, e.g. DEPLOY_IDENTITY=deployer ./scripts/deploy-testnet.sh}"
NETWORK="${NETWORK:-testnet}"

# Known networks and their canonical RPC endpoints. Keeping this mapping in
# one place lets us reject unknown networks and catch a NETWORK/RPC_URL
# mismatch before any transaction is submitted.
declare -A NETWORK_RPC_DEFAULTS=(
  [testnet]="https://soroban-testnet.stellar.org"
  [futurenet]="https://rpc-futurenet.stellar.org"
  [mainnet]="https://soroban-rpc.mainnet.stellar.gateway.fm"
  [sandbox]="http://localhost:8000/soroban/rpc"
)

if [[ -z "${NETWORK_RPC_DEFAULTS[$NETWORK]+set}" ]]; then
  echo "error: unsupported NETWORK '$NETWORK'. Supported networks: ${!NETWORK_RPC_DEFAULTS[*]}" >&2
  exit 1
fi

RPC_URL="${RPC_URL:-${NETWORK_RPC_DEFAULTS[$NETWORK]}}"
WASM_PATH="target/wasm32v1-none/release/will.wasm"
# Network-specific artifact path: a non-testnet run writes its own file and
# can never silently overwrite deployments/testnet.json.
OUTPUT_FILE="${OUTPUT_FILE:-deployments/${NETWORK}.json}"
# Provenance-only records use a separate destination so they can never
# clobber a populated deployment record (which also carries WillContract).
PROVENANCE_OUTPUT_FILE="${PROVENANCE_OUTPUT_FILE:-deployments/provenance-${NETWORK}.json}"
# Recovery receipt (#409): distinct from OUTPUT_FILE so a failed verification
# never loses the contract ID of a deployment that already succeeded.
RECOVERY_FILE="${RECOVERY_FILE:-deployments/recovery-${NETWORK}.json}"
LIB_RS="contracts/will/src/lib.rs"
# The canonical build invocation. Recorded verbatim in the provenance record so
# a reviewer can reproduce the artifact under the same pinned settings.
#
# #408: execution delegates to scripts/build-wasm.sh, which sets its own
# environment (CARGO_TARGET_DIR, RUSTFLAGS, etc.) and passes the target,
# flags and profile itself. Recording a handwritten `cargo build ...` string
# here would diverge from what actually produced the WASM. Instead we record
# the real builder invocation — the script path plus the exact arguments and
# environment it is run with — so provenance matches an instrumented build.
BUILD_SCRIPT="scripts/build-wasm.sh"
BUILD_TARGET="wasm32v1-none"
BUILD_PROFILE="release"
BUILD_FLAGS="--package will --release --target wasm32v1-none"
# Environment exported to the builder; kept in one place so the recorded
# provenance and the actual invocation cannot drift apart.
BUILD_ENV_VARS=(
  "CARGO_TARGET_DIR=target"
  "RUSTFLAGS=-C target-feature=-reference-types"
)
# The full invocation string recorded in provenance. Built from the same
# variables used to execute the builder below.
BUILD_COMMAND="env ${BUILD_ENV_VARS[*]} bash ${BUILD_SCRIPT} ${BUILD_FLAGS}"
WASM_TARGET="wasm32v1-none"

# Run the actual builder with the recorded environment and flags. Any change
# to BUILD_ENV_VARS/BUILD_FLAGS is reflected in both execution and provenance.
run_build() {
  env "${BUILD_ENV_VARS[@]}" bash "$BUILD_SCRIPT" $BUILD_FLAGS
}

# --- Deployment record schema validation (#411) -----------------------------
#
# Deployment records are JSON objects with the shape:
#   {
#     "rpcUrl":     "https://...",
#     "deployedAt": "2024-01-02T03:04:05Z",
#     "wasmHash":   "<64 hex chars>",
#     "provenance": { ... "wasmHash": "<64 hex chars>" ... }
#   }
#
# validate_deployment_record <path> checks a checked-in record against that
# schema and exits non-zero on the first violation. It is intentionally
# dependency-light (python3 is already required by the provenance emitter) so
# it can run in CI and locally without extra tooling.
validate_deployment_record() {
  local record_path="$1"
  if [[ ! -f "$record_path" ]]; then
    echo "error: deployment record not found: $record_path" >&2
    return 1
  fi
  python3 - "$record_path" <<'PY'
import json
import re
import sys

path = sys.argv[1]
try:
    with open(path, "r", encoding="utf-8") as fh:
        record = json.load(fh)
except (OSError, ValueError) as exc:
    print(f"error: {path}: not valid JSON: {exc}", file=sys.stderr)
    sys.exit(1)

if not isinstance(record, dict):
    print(f"error: {path}: record must be a JSON object", file=sys.stderr)
    sys.exit(1)

errors = []

# rpcUrl: required, non-empty string with an http(s) scheme.
rpc_url = record.get("rpcUrl")
if not isinstance(rpc_url, str) or not re.match(r"^https?://\S+$", rpc_url):
    errors.append("rpcUrl must be an http(s) URL string")

# deployedAt: required ISO-8601 UTC timestamp, e.g. 2024-01-02T03:04:05Z.
deployed_at = record.get("deployedAt")
ISO_UTC = re.compile(
    r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}(\.\d+)?Z$"
)
if not isinstance(deployed_at, str) or not ISO_UTC.match(deployed_at):
    errors.append(
        "deployedAt must be an ISO-8601 UTC timestamp (YYYY-MM-DDTHH:MM:SSZ)"
    )
else:
    # Reject syntactically valid but impossible dates (e.g. 2024-13-40).
    import datetime
    try:
        datetime.datetime.strptime(
            deployed_at.replace("Z", "+0000"),
            "%Y-%m-%dT%H:%M:%S.%f%z" if "." in deployed_at else "%Y-%m-%dT%H:%M:%S%z",
        )
    except ValueError:
        errors.append(f"deployedAt is not a real calendar timestamp: {deployed_at}")

# wasmHash: required 64-char lowercase hex SHA-256 digest.
HEX64 = re.compile(r"^[0-9a-f]{64}$")
wasm_hash = record.get("wasmHash")
if not isinstance(wasm_hash, str) or not HEX64.match(wasm_hash):
    errors.append("wasmHash must be a 64-character lowercase hex SHA-256 digest")

# provenance: required nested object; when it carries a wasmHash it must agree
# with the top-level wasmHash so the record cannot contradict itself.
provenance = record.get("provenance")
if not isinstance(provenance, dict):
    errors.append("provenance must be a nested JSON object")
else:
    nested_hash = provenance.get("wasmHash")
    if nested_hash is not None:
        if not isinstance(nested_hash, str) or not HEX64.match(nested_hash):
            errors.append(
                "provenance.wasmHash must be a 64-character lowercase hex SHA-256 digest"
            )
        elif isinstance(wasm_hash, str) and nested_hash != wasm_hash:
            errors.append(
                "provenance.wasmHash does not match top-level wasmHash"
            )

if errors:
    for err in errors:
        print(f"error: {path}: {err}", file=sys.stderr)
    sys.exit(1)

print(f"ok: {path} matches deployment record schema")
PY
}

# Allow validating a checked-in record without deploying anything:
#   ./scripts/deploy-testnet.sh --validate-record deployments/testnet.json
if [[ "${1:-}" == "--validate-record" ]]; then
  if [[ -z "${2:-}" ]]; then
    echo "error: --validate-record requires a path to a deployment record" >&2
    exit 1
  fi
  validate_deployment_record "$2"
  exit $?
fi

# Resolve a path to its canonical absolute form, following symlinks and
# collapsing `.`/`..` segments. Works even when the target does not exist yet
# by canonicalizing the deepest existing ancestor and re-appending the rest.
canonicalize_path() {
  local p="$1"
  local dir base
  if [[ -e "$p" || -L "$p" ]]; then
    if

/* … truncated 4884 chars — edit only what you need near the top … */

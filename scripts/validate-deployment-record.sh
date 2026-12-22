#!/usr/bin/env bash
# Validate checked-in deployment records against the deployment record schema.
#
# Usage: scripts/validate-deployment-record.sh [record.json ...]
#
# When no paths are given, every *.json record under deployments/ is validated.
# A record must contain:
#   - rpcUrl:     non-empty string
#   - deployedAt: ISO-8601 UTC timestamp (YYYY-MM-DDTHH:MM:SSZ)
#   - wasmHash:   64-char hex SHA-256 digest
#   - provenance: object with a wasmHash that matches the top-level wasmHash
#
# Exits non-zero if any record is malformed or has inconsistent nested hashes.

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "${SCRIPT_DIR}/.." && pwd)"

if ! command -v jq >/dev/null 2>&1; then
  echo "error: jq is required to validate deployment records" >&2
  exit 1
fi

records=()
if [ "$#" -gt 0 ]; then
  records=("$@")
else
  while IFS= read -r -d '' f; do
    records+=("$f")
  done < <(find "${REPO_ROOT}/deployments" -type f -name '*.json' -print0 2>/dev/null | sort -z)
fi

if [ "${#records[@]}" -eq 0 ]; then
  echo "error: no deployment records found to validate" >&2
  exit 1
fi

failures=0

validate_record() {
  local file="$1"
  local errors=()

  if ! jq -e . "$file" >/dev/null 2>&1; then
    echo "FAIL ${file}: not valid JSON" >&2
    return 1
  fi

  # rpcUrl: non-empty string
  if ! jq -e '(.rpcUrl | type == "string") and (.rpcUrl | length > 0)' "$file" >/dev/null 2>&1; then
    errors+=("rpcUrl must be a non-empty string")
  fi

  # deployedAt: strict ISO-8601 UTC timestamp, and a real calendar date
  local deployed_at
  deployed_at="$(jq -r '.deployedAt // empty' "$file" 2>/dev/null || true)"
  if [ -z "${deployed_at}" ]; then
    errors+=("deployedAt is missing")
  elif ! [[ "${deployed_at}" =~ ^[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z$ ]]; then
    errors+=("deployedAt '${deployed_at}' is not an ISO-8601 UTC timestamp (YYYY-MM-DDTHH:MM:SSZ)")
  else
    # Reject impossible calendar dates/times (e.g. 2024-13-40T25:61:61Z).
    local y m d hh mm ss
    y="${deployed_at:0:4}"; m="${deployed_at:5:2}"; d="${deployed_at:8:2}"
    hh="${deployed_at:11:2}"; mm="${deployed_at:14:2}"; ss="${deployed_at:17:2}"
    if ! date -u -d "${y}-${m}-${d} ${hh}:${mm}:${ss}" +%Y-%m-%dT%H:%M:%SZ >/dev/null 2>&1; then
      errors+=("deployedAt '${deployed_at}' is not a valid calendar date/time")
    elif [ "$(date -u -d "${y}-${m}-${d} ${hh}:${mm}:${ss}" +%Y-%m-%dT%H:%M:%SZ)" != "${deployed_at}" ]; then
      errors+=("deployedAt '${deployed_at}' is not a valid calendar date/time")
    fi
  fi

  # wasmHash: 64-char lowercase hex SHA-256 digest
  local wasm_hash
  wasm_hash="$(jq -r '.wasmHash // empty' "$file" 2>/dev/null || true)"
  if [ -z "${wasm_hash}" ]; then
    errors+=("wasmHash is missing")
  elif ! [[ "${wasm_hash}" =~ ^[0-9a-f]{64}$ ]]; then
    errors+=("wasmHash '${wasm_hash}' is not a 64-char lowercase hex digest")
  fi

  # provenance: object with a wasmHash that matches the top-level wasmHash
  if ! jq -e '(.provenance | type == "object")' "$file" >/dev/null 2>&1; then
    errors+=("provenance must be an object")
  else
    local prov_hash
    prov_hash="$(jq -r '.provenance.wasmHash // empty' "$file" 2>/dev/null || true)"
    if [ -z "${prov_hash}" ]; then
      errors+=("provenance.wasmHash is missing")
    elif ! [[ "${prov_hash}" =~ ^[0-9a-f]{64}$ ]]; then
      errors+=("provenance.wasmHash '${prov_hash}' is not a 64-char lowercase hex digest")
    elif [ -n "${wasm_hash}" ] && [ "${prov_hash}" != "${wasm_hash}" ]; then
      errors+=("provenance.wasmHash '${prov_hash}' does not match wasmHash '${wasm_hash}'")
    fi
  fi

  if [ "${#errors[@]}" -gt 0 ]; then
    echo "FAIL ${file}:" >&2
    for e in "${errors[@]}"; do
      echo "  - ${e}" >&2
    done
    return 1
  fi

  echo "OK   ${file}"
  return 0
}

for record in "${records[@]}"; do
  if [ ! -f "${record}" ]; then
    echo "FAIL ${record}: file not found" >&2
    failures=$((failures + 1))
    continue
  fi
  if ! validate_record "${record}"; then
    failures=$((failures + 1))
  fi
done

if [ "${failures}" -gt 0 ]; then
  echo "error: ${failures} deployment record(s) failed validation" >&2
  exit 1
fi

echo "all ${#records[@]} deployment record(s) valid"

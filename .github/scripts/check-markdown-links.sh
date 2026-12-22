#!/usr/bin/env bash
# check-markdown-links.sh
#
# Offline relative-file and heading-anchor checker for maintained Markdown.
#
# Scans maintained Markdown documents for relative file links and heading
# fragments, resolving them against the containing document. Fails with a
# non-zero exit code and a clear report when a local file or anchor is missing.
#
# Usage:
#   .github/scripts/check-markdown-links.sh            # check maintained docs
#   .github/scripts/check-markdown-links.sh --self-test # run fixture self-tests
#
# Exit codes:
#   0  all links valid (or self-tests passed)
#   1  broken links/anchors found (or self-tests failed)
#   2  usage / environment error

set -euo pipefail

# ---------------------------------------------------------------------------
# Maintained Markdown documents to check.
# ---------------------------------------------------------------------------
MAINTAINED_DOCS=(
  "README.md"
  "CONTRIBUTING.md"
  "CHANGELOG.md"
  "SECURITY.md"
  "spec/README.md"
  "drips wave backlog.md"
)

# ---------------------------------------------------------------------------
# Exemptions: narrow, documented list for HISTORICAL EXTERNAL references only.
#
# Each entry is a literal substring of a link target that is intentionally
# allowed to be broken. These must only cover historical external references
# (e.g. links to artifacts that no longer exist upstream) and must NOT be used
# to silence broken local files or anchors. Keep this list as small as possible
# and add a comment explaining each entry.
# ---------------------------------------------------------------------------
EXEMPTIONS=(
  # Historical external reference to a removed upstream workflow artifact.
  # (Add entries here only with a documented justification.)
)

# ---------------------------------------------------------------------------
# Helpers
# ---------------------------------------------------------------------------

# URL-decode a percent-encoded string (e.g. %20 -> space).
url_decode() {
  local input="$1"
  local out=""
  local i=0
  local len=${#input}
  while (( i < len )); do
    local ch="${input:i:1}"
    if [[ "$ch" == "%" ]] && (( i + 2 < len )); then
      local hex="${input:i+1:2}"
      if [[ "$hex" =~ ^[0-9A-Fa-f]{2}$ ]]; then
        local decoded
        decoded=$(printf "\\x$hex")
        out+="$decoded"
        i=$(( i + 3 ))
        continue
      fi
    fi
    out+="$ch"
    i=$(( i + 1 ))
  done
  printf '%s' "$out"
}

# GitHub-style slugify for a single heading line.
# Lowercase, strip punctuation (keep Unicode letters/digits, spaces, hyphens,
# underscores), spaces -> hyphens. Retains accented and non-Latin characters so
# Unicode heading fragments resolve correctly.
slugify() {
  local text="$1"
  # Trim leading/trailing whitespace.
  text="${text#"${text%%[![:space:]]*}"}"
  text="${text%"${text##*[![:space:]]}"}"
  # Lowercase.
  text="${text,,}"
  # Remove characters that are not Unicode letters/digits, space, hyphen, or
  # underscore. Uses a UTF-8 aware locale so accented and non-Latin letters are
  # preserved.
  text=$(LC_ALL=C.UTF-8 printf '%s' "$text" | LC_ALL=C.UTF-8 sed -E 's/[^[:alnum:] _-]//g')
  # Spaces -> hyphens.
  text="${text// /-}"
  printf '%s' "$text"
}

# Cache of collected anchor sets keyed by resolved target path, valid for the
# duration of a single script run. Repeated links to the same document reuse
# the cached anchor set instead of re-parsing the file.
declare -A ANCHOR_CACHE=()

# Build the set of valid anchors for a Markdown file, one per line.
# Accounts for duplicate headings by appending -1, -2, etc.
# Also recognizes explicit HTML anchors: <a name="..."> and id="...".
collect_anchors() {
  local file="$1"
  local -A seen=()
  local line heading slug count stripped

  stripped=$(strip_fenced_blocks "$file")

  # Heading anchors.
  while IFS= read -r line; do
    # ATX headings: 1-6 leading #, then a space.
    if [[ "$line" =~ ^(#{1,6})[[:space:]]+(.*)$ ]]; then
      heading="${BASH_REMATCH[2]}"
      # Strip trailing closing hashes.
      heading=$(printf '%s' "$heading" | sed -E 's/[[:space:]]+#+[[:space:]]*$//')
      slug=$(slugify "$heading")
      if [[ -n "${seen[$slug]:-}" ]]; then
        count="${seen[$slug]}"
        seen[$slug]=$(( count + 1 ))
        printf '%s-%s\n' "$slug" "$count"
      else
        seen[$slug]=1
        printf '%s\n' "$slug"
      fi
    fi
  done <<< "$stripped"

  # Explicit HTML anchors: <a name="..."> and id="...".
  grep -oE '<a[[:space:]]+name="[^"]+"' <<< "$stripped" 2>/dev/null \
    | sed -E 's/.*name="([^"]+)"/\1/' || true
  grep -oE 'id="[^"]+"' <<< "$stripped" 2>/dev/null \
    | sed -E 's/id="([^"]+)"/\1/' || true
}

# Return the anchor set for a file, collecting it at most once per run.
get_anchors() {
  local file="$1"
  if [[ -z "${ANCHOR_CACHE[$file]+x}" ]]; then
    ANCHOR_CACHE[$file]=$(collect_anchors "$file")
  fi
  printf '%s\n' "${ANCHOR_CACHE[$file]}"
}

# Check whether a target is exempt.
is_exempt() {
  local target="$1"
  local entry
  for entry in "${EXEMPTIONS[@]}"; do
    if [[ -n "$entry" && "$target" == *"$entry"* ]]; then
      return 0
    fi
  done
  return 1
}

# Extract link targets from a Markdown file.
# Emits one target per line: inline links [text](target) and reference-style
# definitions [id]: target. Skips images and bare autolinks.
extract_links() {
  local file="$1"
  # Inline links: [text](target) — capture the target inside parentheses,
  # allowing balanced parentheses within the destination (e.g. file(1).md).
  awk '
    {
      line = $0
      n = length(line)
      i = 1
      while (i <= n) {
        c = substr(line, i, 1)
        if (c == "\\") { i += 2; continue }
        if (c == "]" && substr(line, i + 1, 1) == "(") {
          j = i + 2
          depth = 1
          start = j
          while (j <= n && depth > 0) {
            d = substr(line, j, 1)
            if (d == "\\") { j += 2; continue }
            if (d == "(") { depth++ }
            else if (d == ")") { depth-- }
            if (depth == 0) break
            j++
          }
          if (depth == 0) {
            target = substr(line, start, j - start)
            if (target != "") print target
            i = j + 1
            continue
          }
        }
        i++
      }
    }
  ' "$file" 2>/dev/null || true
  # Reference-style definitions: [id]: target
  grep -oE '^[[:space:]]*\[[^]]+\]:[[:space:]]+[^[:space:]]+' <<< "$stripped" 2>/dev/null \
    | sed -E 's/^[[:space:]]*\[[^]]+\]:[[:space:]]+//' || true
}

# Check a single Markdown file. Returns 0 if all links valid, 1 otherwise.
check_file() {
  local file="$1"
  local dir
  dir=$(dirname "$file")
  local failed=0
  local target path fragment decoded_path resolved

  while IFS= read -r target; do
    [[ -z "$target" ]] && continue

    # Skip external URLs and mailto.
    case "$target" in
      http://*|https://*|mailto:*|tel:*|ftp://*)
        continue
        ;;
    esac

    # Skip pure in-page anchors handled below.
    # Split target into path and fragment.
    path="$target"
    fragment=""
    if [[ "$target" == *"#"* ]]; then
      path="${target%%#*}"
      fragment="${target#*#}"
    fi

    # Decode percent-encoding in the path.
    decoded_path=$(url_decode "$path")

    # Resolve relative path against the containing document's directory.
    if [[ -z "$decoded_path" ]]; then
      resolved="$file"
    elif [[ "$decoded_path" == /* ]]; then
      resolved="$decoded_path"
    else
      resolved="$dir/$decoded_path"
    fi

    # Check file existence (only if a path was given).
    if [[ -n "$decoded_path" ]]; then
      if [[ ! -e "$resolved" ]]; then
        if is_exempt "$target"; then
          continue
        fi
        printf 'BROKEN FILE: %s -> %s (resolved: %s)\n' "$file" "$target" "$resolved" >&2
        failed=1
        continue
      fi
    fi

    # Check fragment anchor if present.
    if [[ -n "$fragment" ]]; then
      # Only check anchors in Markdown files.
      if [[ "$resolved" == *.md ]]; then
        local decoded_fragment anchors
        decoded_fragment=$(url_decode "$fragment")
        if ! get_anchors "$resolved" | grep -qxF "$decoded_fragment"; then
          if is_exempt "$target"; then
            continue
          fi
          printf 'BROKEN ANCHOR: %s -> %s (missing #%s in %s)\n' \
            "$file" "$target" "$decoded_fragment" "$resolved" >&2
          failed=1
        fi
      fi
    fi
  done < <(extract_links "$file")

  return "$failed"
}

# ---------------------------------------------------------------------------
# Main check mode
# ---------------------------------------------------------------------------
run_check() {
  local overall=0
  local doc

  for doc in "${MAINTAINED_DOCS[@]}"; do
    if [[ ! -f "$doc" ]]; then
      printf 'MISSING 

/* … truncated 1971 chars — edit only what you need near the top … */

#!/usr/bin/env bash
# Fails on ruling history in Rust comments (dates, "ruled"/"superseded"/"amended", issue numbers
# outside a "stand-in for #N", DESIGN quotes), and on a "stand-in for #N" in src, tests or identities
# whose issue is closed (›A stand-in names an open issue …‹ [[R407]]). Where GitHub cannot be asked,
# it warns and leaves the stand-ins unchecked.
set -uo pipefail
cd "$(dirname "$0")/../.."
warn() {
  if [ -n "${GITHUB_ACTIONS:-}" ]; then
    echo "::warning::comment-check: $1"
  else
    echo "comment-check: warning: $1" >&2
  fi
}
lines=$(grep -rn --include='*.rs' -E '^\s*//' src tests)
months='January|February|March|April|May|June|July|August|September|October|November|December'
hits=$(
  { echo "$lines" | grep -E "\b20[0-9]{2}-[0-9]{2}-[0-9]{2}\b|\b($months) 20[0-9]{2}\b|\b[0-9]{1,2} ($months)\b" | grep -v Copyright | sed 's/^/date: /'
    echo "$lines" | grep -iE '\b(ruled|superseded|amended)\b|recorded as (rejected|declined)' | sed 's/^/ruling word: /'
    echo "$lines" | grep -E '#[0-9]+' | grep -vE 'stand-in for #[0-9]+' | sed 's/^/issue number: /'
    echo "$lines" | grep -E 'DESIGN[^"]*"[^"]+"' | sed 's/^/DESIGN quote: /'
  } | grep -v '^$' || true
)
markers=$(grep -rnoE --include='*.rs' --include='*.logos' 'stand-in for #[0-9]+' src tests identities)
if [ -n "$markers" ]; then
  if ! command -v gh >/dev/null; then
    warn "gh is not installed, so no stand-in was checked against its issue"
  elif ! answer=$(timeout 60 gh issue list --state closed --limit 100000 --json number --jq '.[].number' 2>&1); then
    warn "gh could not list the closed issues, so no stand-in was checked against its issue: ${answer:-timed out}"
  else
    closed=$(echo "$answer" | grep -E '^[0-9]+$' | paste -sd'|')
    if [ -n "$closed" ]; then
      stale=$(echo "$markers" | grep -E "#($closed)\$" | sed 's/^/closed issue: /')
      hits=$(printf '%s\n%s\n' "$hits" "$stale" | grep -v '^$')
    fi
  fi
fi
if [ -n "$hits" ]; then
  echo "$hits"
  echo "comment-check: $(echo "$hits" | wc -l) comment line(s) carry ruling history or a stand-in for a closed issue"
  exit 1
fi
echo "comment-check: OK"

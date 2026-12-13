#!/usr/bin/env bash
# Fails on ruling history in Rust comments (dates, "ruled"/"superseded"/"amended", issue numbers
# outside a "stand-in for #N", DESIGN quotes), and on a "stand-in for #N" in src, tests or identities
# whose issue is closed, or which the pull request closes by a keyword in its body (›A stand-in names
# an open issue …‹ [[R407]]). Where GitHub cannot be asked, it warns and leaves the stand-ins unchecked.
set -uo pipefail
cd "$(dirname "$0")/../.."
# One line, since an annotation ends at the first newline.
warn() {
  local message="${1//$'\n'/ }"
  if [ -n "${GITHUB_ACTIONS:-}" ]; then
    echo "::warning::comment-check: $message"
  else
    echo "comment-check: warning: $message" >&2
  fi
}
# The pull request's URL, then its body: $PR_NUMBER's in CI, else the open one this branch heads.
# A push in CI has none.
pull_request() {
  local branch
  if [ -n "${PR_NUMBER:-}" ]; then
    timeout 60 gh pr view "$PR_NUMBER" --json url,body --jq '.url, .body'
  elif [ -z "${GITHUB_ACTIONS:-}" ] && branch=$(git branch --show-current 2>/dev/null) && [ -n "$branch" ]; then
    timeout 60 gh pr list --head "$branch" --state open --limit 1 --json url,body --jq '.[] | .url, .body'
  fi
}
# The issues of repository $1 (OWNER/NAME) that the body on stdin closes, by GitHub's closing keywords.
closed_by() {
  local keyword='\b(close[sd]?|fix(e[sd])?|resolve[sd]?):?[[:space:]]+' own
  own=$(sed 's/[.]/[.]/g' <<<"$1")
  grep -oiE "${keyword}([A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+)?#[0-9]+\b" |
    sed -E "s/^${keyword}//I" | grep -iE "^(${own})?#" | sed 's/.*#//'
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
stale=
if [ -n "$markers" ]; then
  if ! command -v gh >/dev/null; then
    warn "gh is not installed, so no stand-in was checked against its issue"
  elif ! answer=$(timeout 60 gh issue list --state closed --limit 100000 --json number --jq '.[].number' 2>&1); then
    warn "gh could not list the closed issues, so no stand-in was checked against its issue: ${answer:-timed out}"
  else
    closed=$(grep -E '^[0-9]+$' <<<"$answer" | paste -sd'|')
    if [ -n "$closed" ]; then
      stale=$(grep -E "#($closed)\$" <<<"$markers" | sed 's/^/closed issue: /')
    fi
    if ! pr=$(pull_request 2>&1); then
      warn "gh could not read the pull request, so the issues it closes were not checked: ${pr:-timed out}"
    elif [ -n "$pr" ]; then
      repo=$(head -n1 <<<"$pr" | sed -E 's#^https?://[^/]+/([^/]+/[^/]+)/pull/.*#\1#')
      closes=$(tail -n +2 <<<"$pr" | closed_by "$repo" | sort -u | paste -sd'|')
      if [ -n "$closes" ]; then
        stale=$(printf '%s\n' "$stale" "$(grep -E "#($closes)\$" <<<"$markers" | sed 's/^/closed by this pull request: /')" | grep -v '^$')
      fi
    fi
  fi
fi
hits=$(printf '%s\n' "$hits" "$stale" | grep -v '^$')
if [ -n "$hits" ]; then
  echo "$hits"
  if [ -n "$stale" ]; then
    echo "comment-check: a stand-in must name an open issue: repoint it to the open root, or remove the code it marks (rg -n 'stand-in for #N\\b' src tests identities lists issue N's markers)"
  fi
  echo "comment-check: $(wc -l <<<"$hits") comment line(s) carry ruling history, or a stand-in for an issue that is closed or that this pull request closes"
  exit 1
fi
echo "comment-check: OK"

#!/usr/bin/env bash
# Self-test for comment-check.sh. Builds throwaway trees holding the guard, a few comments and a
# fake `gh` that lists chosen issues as closed, gives a chosen pull request body, fails, or is
# missing, and asserts the guard's exit code and what it names. Pure bash.
#
#   bash .github/scripts/comment-check.test.sh
#
# Exit 0 when every case passes, 1 otherwise.

set -uo pipefail

SCRIPT="$(cd "$(dirname "$0")" && pwd)/comment-check.sh"

# Each case sets these itself, so a run inside CI tests what a run outside it does.
unset GITHUB_ACTIONS PR_NUMBER

PASS=0
FAIL=0
TMPDIRS=()

cleanup() {
	for d in "${TMPDIRS[@]:-}"; do [ -n "$d" ] && rm -rf "$d"; done
}
trap cleanup EXIT

# A git tree on branch `feat` with the guard at .github/scripts, empty src, tests and identities,
# and bin/gh, which logs each call and fails when $FAKE_GH_FAIL is set. `gh issue` prints
# $FAKE_CLOSED one number a line. `gh pr` fails when $FAKE_PR_FAIL is set, and otherwise prints
# the URL of a pull request of `o/r.x` and then $FAKE_PR_BODY, or nothing when that is unset.
fresh_tree() {
	local dir
	dir="$(mktemp -d)"
	TMPDIRS+=("$dir")
	mkdir -p "$dir/.github/scripts" "$dir/src" "$dir/tests" "$dir/identities" "$dir/bin"
	cp "$SCRIPT" "$dir/.github/scripts/comment-check.sh"
	git -C "$dir" init -q -b feat
	printf '%s\n' \
		'#!/usr/bin/env bash' \
		'echo "$*" >>"$(dirname "$0")/../gh.log"' \
		'if [ -n "${FAKE_GH_FAIL:-}" ]; then echo "error connecting to api.github.com" >&2; exit 1; fi' \
		'case "$1" in' \
		'issue) printf "%s\n" ${FAKE_CLOSED:-} ;;' \
		'pr)' \
		'  if [ -n "${FAKE_PR_FAIL:-}" ]; then echo "HTTP 502: Bad Gateway" >&2; exit 1; fi' \
		'  if [ -n "${FAKE_PR_BODY:-}" ]; then printf "%s\n%s\n" "https://github.com/o/r.x/pull/5" "$FAKE_PR_BODY"; fi ;;' \
		'esac' >"$dir/bin/gh"
	chmod +x "$dir/bin/gh"
	printf '%s' "$dir"
}

run() { (cd "$1" && PATH="$1/bin:$PATH" bash .github/scripts/comment-check.sh >"$1/out" 2>&1); }

expect() { # description, expected_rc, actual_rc
	if [ "$2" = "$3" ]; then
		echo "ok   - $1"
		PASS=$((PASS + 1))
	else
		echo "FAIL - $1 (expected rc=$2, got rc=$3)"
		FAIL=$((FAIL + 1))
	fi
}

expect_out() { # description, tree, fixed string the output must hold
	if grep -qF -- "$3" "$2/out"; then
		echo "ok   - $1"
		PASS=$((PASS + 1))
	else
		echo "FAIL - $1 (no \"$3\" in:)"
		sed 's/^/       /' "$2/out"
		FAIL=$((FAIL + 1))
	fi
}

expect_no_out() { # description, tree, fixed string the output must not hold
	if grep -qF -- "$3" "$2/out"; then
		echo "FAIL - $1 (\"$3\" in:)"
		sed 's/^/       /' "$2/out"
		FAIL=$((FAIL + 1))
	else
		echo "ok   - $1"
		PASS=$((PASS + 1))
	fi
}

# 1. A stand-in for an open issue passes.
t="$(fresh_tree)"
printf 'fn a() {}\n// stand-in for #5\nfn b() {}\n' >"$t/src/a.rs"
FAKE_CLOSED="3 7" run "$t"
expect "stand-in for an open issue -> passes" 0 $?

# 2. A stand-in for a closed issue fails, naming its line and what to do.
t="$(fresh_tree)"
printf 'fn a() {}\n// stand-in for #7\nfn b() {}\n' >"$t/src/a.rs"
FAKE_CLOSED="3 7" run "$t"
expect "stand-in for a closed issue -> fails" 1 $?
expect_out "  and names the file, line and marker" "$t" "closed issue: src/a.rs:2:stand-in for #7"
expect_out "  and says what to do" "$t" "repoint it to the open root, or remove the code it marks"

# 3. A stand-in in an identities file or a test is checked as one in src is.
t="$(fresh_tree)"
printf 'x := i32 1\n    # The block is read out: stand-in for #7.\n' >"$t/identities/x.logos"
printf '    /// A doc line; stand-in for #3.\n' >"$t/tests/b.rs"
FAKE_CLOSED="3 7" run "$t"
expect "stand-ins in identities and tests for closed issues -> fail" 1 $?
expect_out "  and names the identities file" "$t" "closed issue: identities/x.logos:2:stand-in for #7"
expect_out "  and names the test file" "$t" "closed issue: tests/b.rs:1:stand-in for #3"

# 4. A closed issue's number is not a prefix or a suffix of the marker's.
t="$(fresh_tree)"
printf '// stand-in for #70\n// stand-in for #17\n' >"$t/src/a.rs"
FAKE_CLOSED="7" run "$t"
expect "stand-ins for #70 and #17 with only #7 closed -> pass" 0 $?

# 5. GitHub out of reach warns and passes.
t="$(fresh_tree)"
printf '// stand-in for #7\n' >"$t/src/a.rs"
FAKE_GH_FAIL=1 FAKE_CLOSED="7" FAKE_PR_BODY="Closes #7" run "$t"
expect "gh failing -> passes" 0 $?
expect_out "  with a warning that names gh's error" "$t" "error connecting to api.github.com"

# 6. No gh at all warns and passes. PATH holds only the tools the guard runs.
t="$(fresh_tree)"
printf '// stand-in for #7\n' >"$t/src/a.rs"
mkdir "$t/nogh"
for tool in grep sed paste wc dirname timeout; do ln -s "$(command -v "$tool")" "$t/nogh/$tool"; done
(cd "$t" && PATH="$t/nogh" "$BASH" .github/scripts/comment-check.sh >"$t/out" 2>&1)
expect "gh missing -> passes" 0 $?
expect_out "  with a warning that gh is not installed" "$t" "gh is not installed"

# 7. Many stand-ins list the closed issues once.
t="$(fresh_tree)"
printf '// stand-in for #5\n// stand-in for #6\n' >"$t/src/a.rs"
printf '// stand-in for #8\n' >"$t/tests/b.rs"
FAKE_CLOSED="3" run "$t"
expect "three stand-ins for open issues -> pass" 0 $?
calls=$(grep -c '^issue list' "$t/gh.log")
expect "  listing the closed issues once" 1 "$calls"

# 8. No stand-in asks GitHub nothing.
t="$(fresh_tree)"
printf '// A plain comment.\n' >"$t/src/a.rs"
FAKE_GH_FAIL=1 run "$t"
expect "no stand-in -> passes" 0 $?
[ -e "$t/gh.log" ]
expect "  without calling gh" 1 $?

# 9. Ruling history still fails beside a sound stand-in.
t="$(fresh_tree)"
printf '// stand-in for #5\n// Ruled in a chat.\n' >"$t/src/a.rs"
FAKE_CLOSED="3" run "$t"
expect "a ruling word in a comment -> fails" 1 $?
expect_out "  and names it" "$t" "ruling word: src/a.rs:2:// Ruled in a chat."

# 10. In CI, the pull request $PR_NUMBER names closes an open issue whose stand-in is in the code.
t="$(fresh_tree)"
printf '// stand-in for #5\n// stand-in for #50\n' >"$t/src/a.rs"
GITHUB_ACTIONS=true PR_NUMBER=12 FAKE_CLOSED="3" FAKE_PR_BODY=$'Moves the check.\n\nCloses #5.' run "$t"
expect "a pull request closing a stand-in's open issue -> fails" 1 $?
expect_out "  and names the marker" "$t" "closed by this pull request: src/a.rs:1:stand-in for #5"
expect_no_out "  but not #50's" "$t" "stand-in for #50"
expect_out "  and says what to do" "$t" "repoint it to the open root, or remove the code it marks"
grep -q '^pr view 12 ' "$t/gh.log"
expect "  read by its number" 0 $?

# 11. Every keyword form GitHub reads closes its issue: any case, a colon, this repository's name.
t="$(fresh_tree)"
printf '// stand-in for #5\n// stand-in for #6\n// stand-in for #8\n// stand-in for #9\n// stand-in for #10\n' >"$t/src/a.rs"
FAKE_PR_BODY=$'fixes: #5, RESOLVED #6\nCloses o/r.x#8 and closes other/repo#9 and closes o/rxx#10' run "$t"
expect "keyword forms -> fail" 1 $?
expect_out "  on a colon" "$t" "closed by this pull request: src/a.rs:1:stand-in for #5"
expect_out "  on capitals" "$t" "closed by this pull request: src/a.rs:2:stand-in for #6"
expect_out "  on this repository's name" "$t" "closed by this pull request: src/a.rs:3:stand-in for #8"
expect_no_out "  but not on another repository's issue" "$t" "stand-in for #9"
expect_no_out "  nor on a name that differs only where this one has a dot" "$t" "stand-in for #10"

# 12. A body that names an issue without a closing keyword closes nothing.
t="$(fresh_tree)"
printf '// stand-in for #5\n// stand-in for #6\n// stand-in for #7\n' >"$t/src/a.rs"
FAKE_PR_BODY=$'Builds on #5. It prefixes #6, and is a fix for #7.' run "$t"
expect "issues named without a closing keyword -> pass" 0 $?

# 13. Outside CI, the open pull request this branch heads is read.
t="$(fresh_tree)"
printf '// stand-in for #5\n' >"$t/src/a.rs"
FAKE_PR_BODY="Closes #5" run "$t"
expect "this branch's pull request closing a stand-in's issue -> fails" 1 $?
grep -q '^pr list --head feat ' "$t/gh.log"
expect "  found by the branch" 0 $?

# 14. A branch with no pull request skips the issues it would close, without a warning.
t="$(fresh_tree)"
printf '// stand-in for #5\n' >"$t/src/a.rs"
run "$t"
expect "no pull request -> passes" 0 $?
expect_no_out "  without a warning" "$t" "warning"

# 15. A push in CI has no pull request, so none is read.
t="$(fresh_tree)"
printf '// stand-in for #5\n' >"$t/src/a.rs"
GITHUB_ACTIONS=true FAKE_PR_BODY="Closes #5" run "$t"
expect "a push in CI -> passes" 0 $?
grep -q '^pr ' "$t/gh.log"
expect "  without reading a pull request" 1 $?

# 16. A pull request GitHub cannot give warns and passes, and the closed issues are still checked.
t="$(fresh_tree)"
printf '// stand-in for #5\n' >"$t/src/a.rs"
GITHUB_ACTIONS=true PR_NUMBER=12 FAKE_PR_FAIL=1 FAKE_PR_BODY="Closes #5" run "$t"
expect "pull request out of reach -> passes" 0 $?
expect_out "  with a CI warning that names gh's error" "$t" "::warning::comment-check: gh could not read the pull request, so the issues it closes were not checked: HTTP 502: Bad Gateway"
FAKE_CLOSED="5" GITHUB_ACTIONS=true PR_NUMBER=12 FAKE_PR_FAIL=1 run "$t"
expect "  while a stand-in for a closed issue still fails" 1 $?

echo "-----"
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

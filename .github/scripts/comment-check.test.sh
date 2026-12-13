#!/usr/bin/env bash
# Self-test for comment-check.sh. Builds throwaway trees holding the guard, a few comments and a
# fake `gh` that lists chosen issues as closed, fails, or is missing, and asserts the guard's exit
# code and what it names. Pure bash.
#
#   bash .github/scripts/comment-check.test.sh
#
# Exit 0 when every case passes, 1 otherwise.

set -uo pipefail

SCRIPT="$(cd "$(dirname "$0")" && pwd)/comment-check.sh"

PASS=0
FAIL=0
TMPDIRS=()

cleanup() {
	for d in "${TMPDIRS[@]:-}"; do [ -n "$d" ] && rm -rf "$d"; done
}
trap cleanup EXIT

# A tree with the guard at .github/scripts, empty src, tests and identities, and bin/gh, which logs
# each call and prints $FAKE_CLOSED one number a line, or fails when $FAKE_GH_FAIL is set.
fresh_tree() {
	local dir
	dir="$(mktemp -d)"
	TMPDIRS+=("$dir")
	mkdir -p "$dir/.github/scripts" "$dir/src" "$dir/tests" "$dir/identities" "$dir/bin"
	cp "$SCRIPT" "$dir/.github/scripts/comment-check.sh"
	printf '%s\n' \
		'#!/usr/bin/env bash' \
		'echo "$*" >>"$(dirname "$0")/../gh.log"' \
		'if [ -n "${FAKE_GH_FAIL:-}" ]; then echo "error connecting to api.github.com" >&2; exit 1; fi' \
		'printf "%s\n" ${FAKE_CLOSED:-}' >"$dir/bin/gh"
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

# 1. A stand-in for an open issue passes.
t="$(fresh_tree)"
printf 'fn a() {}\n// stand-in for #5\nfn b() {}\n' >"$t/src/a.rs"
FAKE_CLOSED="3 7" run "$t"
expect "stand-in for an open issue -> passes" 0 $?

# 2. A stand-in for a closed issue fails, naming its line.
t="$(fresh_tree)"
printf 'fn a() {}\n// stand-in for #7\nfn b() {}\n' >"$t/src/a.rs"
FAKE_CLOSED="3 7" run "$t"
expect "stand-in for a closed issue -> fails" 1 $?
expect_out "  and names the file, line and marker" "$t" "closed issue: src/a.rs:2:stand-in for #7"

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
FAKE_GH_FAIL=1 FAKE_CLOSED="7" run "$t"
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

# 7. Many stand-ins ask GitHub once.
t="$(fresh_tree)"
printf '// stand-in for #5\n// stand-in for #6\n' >"$t/src/a.rs"
printf '// stand-in for #8\n' >"$t/tests/b.rs"
FAKE_CLOSED="3" run "$t"
expect "three stand-ins for open issues -> pass" 0 $?
calls=$(wc -l <"$t/gh.log")
expect "  asking gh once" 1 "$calls"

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

echo "-----"
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]

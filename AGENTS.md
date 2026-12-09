# LogosLang's own rules

The general rules live in the global `~/.claude/CLAUDE.md` since 29 September 2026: Musk's rules, the behaviour rules, the faithfulness protocol for the ruling document, the issue rules (root causes first), the comment rules, the branch rules, and how files and commands are handled. They bind every agent in this repo. This file holds only what is LogosLang's own. The repo has no CLAUDE.md since 17 November 2026: Claude Code reads AGENTS.md by itself when no CLAUDE.md stands in the folder or above it (code.claude.com/docs/en/memory, section "AGENTS.md", from Claude Code 2.1.277; checked 17 November 2026 on 2.1.326). Reason (Thobias, 29 September 2026): the general rules should reach every agent on the machine, in every repo. A reader who does not have that file (another machine, a contributor) asks Thobias for it. Reason for AGENTS.md (Thobias, 3 October 2026): "AGENTS.md should be used instead since its more general".

# Behaviour
- The example Thobias gets is a Logos example wherever one fits.
- Logos code shown to a reader (in the chat, a question, an issue, a pull request, a commit message or a rule) is laid out over lines as identities/*.logos is written: a body of more than one line opens its bracket at the end of a line, puts each line on its own line, indented four spaces, and closes on a line of its own; a short bracket stays on one line. A probe still runs as one line (`logos '<program>'`): show it laid out, the same program (›Newlines are whitespace; `;` does not exist‹ [[R174]]), and where its output names a place, such as `1:44`, say that the place is in the one-line form that ran, or run the laid-out form from a file so the places match. Reason (Thobias, 5 December 2026): «it would be much easier to read the code if it had newlines and indents in relecant places. add that as an instuction for all agents working in LogosLang repo».

# Working in this repo
- The work is the Rust seed of the Logos language. Probe a behaviour by running a Logos program through the release build, `target/release/logos '<program>'` (build it first with `cargo build --release`), on both tiers where a compiled path exists (`f.compile()` before the call; `compile f` is refused as an unknown name), and give the program with its exact output wherever you report one. Everything after `logos` is one line of Logos source, a file path too (`logos prog.logos` parses the path as source); a program of several lines goes through `import` or the REPL, which `logos` alone starts.
- A new worktree gets a copy of the main checkout's `target/`, so the build is incremental; run `cargo build --release` before the first probe, since nobody rebuilds the main checkout and its binary may be weeks old.
- Commits are signed off: `git commit -s` (the DCO guard checks it).
- `.vscode/` in the main checkout is Thobias's and untracked; leave it alone.

# Issues in this repo
- The labels are `root-cause`, `question` and `in-progress`. The first-line forms are `Root-cause, blocked by nothing` or `Root-cause, blocked by #N` on a root, `Blocked by #N`, `Leaf, blocked by nothing (examined <date>)` and `Umbrella (examined <date>)`. Every open issue was linked this way on 29 September 2026.
- A repro is the Logos program, its exact output, the commit and the tier (interpreted or compiled).
- A root is tested along these axes: the named value against the unnamed one, the interpreter against the compiled tier, one type against another.
- The structural facts that are roots here: one rule written twice, once for the interpreter and once for the compiler; a Rust `match`/`if` on node kind where the rules say the record decides; a hand-kept list of kinds; a mechanism the rules have superseded; a rule not written yet.

# Faithfulness in this repo
- The ruling document is the rules of the repo `LogosLang` on the PolyLogue server (since 16 November 2026). Its MCP tools (`polylogue`) read and change them, each call with `repo: "LogosLang"`: `rules` with `words` finds the rules that hold every word, `rule` reads one whole, `add_rule` adds one, and `edit_rule` writes a new version, with `replace` and `with` for one place of it. A rule is its heading and its text; its labelled lines (**Why**, **Ruled**, **Rejected**, **Open**, **Seed**) are its `notes`, and it stands in a `chapter`. A session without the tools says so and stops before it changes anything a rule governs. Reason (Thobias, 16 November 2026): "make sure i can port over all LogosLang rules so that i can continue work on LogosLang".
- The rules live on the server alone since 17 November 2026: DESIGN.md (the rules written out by the server) and DESIGN_HISTORY.md (the history up to 16 November 2026) left the repo, and their last copies are in git at 51e2a15. A pointer `DESIGN_HISTORY.md ›heading‹` in a rule is read there: `git show 51e2a15:DESIGN_HISTORY.md`. Reason (Thobias, 17 November 2026): "i want to delete DESIGN.md CLAUDE.md and DESIGN_HISTORY.md as fast as possible and then go over to only using polylogue. those files will still live in github history though". This supersedes the 16 November rule that kept DESIGN.md "in the repo as that copy, for GitHub readers and as backup": git history is that copy now.
- Point at a rule by its heading, `«### like this»`, never by line number; a `DESIGN.md l.N` in an issue or a memory means line N of the paragraph form at git e75bcdc.
- A ruling is recorded at the rule it touches, in its notes: a **Ruled** line with date, who and reason; a **Rejected, to stay rejected** line; or a new rule. A ruling of a rule's own heading and text also marks it ruled, with `ruled_by` and `quote`. An edit of the notes alone, such as a **Seed** line, leaves a ruled rule ruled. The server keeps every earlier wording, so no history file is kept.
- At the move, a rule whose notes held a **Ruled** line and that nowhere said "Claude's choice" went in as ruled (263 rules), and every other as proposed (106), which binds all the same until Thobias rules otherwise. Reason (Thobias, 16 November 2026, asked which rules go in as ruled by him): "Those with a Ruled line".
- `language_sketch.logos` illustrates the rules; a conflict between the two is surfaced as a blocking question like any other.
- Before starting work in a spec area, run /faithfulness-audit (`.agents/skills/faithfulness-audit/`).

# Release rules (a version tag is one-way):

**Release tags are immutable. Pushing one is irreversible, so a tag that fails CI burns that version number forever.**

The `freeze-release-tags` ruleset blocks both `deletion` and `update` on every `refs/tags/v*`. A pushed tag cannot be moved or removed by anyone short of editing the ruleset in repo settings. This is deliberate: a released version must always mean one commit. The consequence is that `git push origin vX.Y.Z` is a one-way door — if the release workflow then fails, the tag stays pinned to the broken commit, the version is spent, and the next attempt must use a **new, strictly higher** version. (This is exactly how v0.0.3 was lost: the `gate` job died on a first-release-only bug, and v0.0.4 shipped the identical tree.)

A spent version also freezes its docs. `docs-check.sh validate` treats any `docs/vX.Y.Z/` at or below the newest tag as frozen and fails the PR on any add, modify, or delete inside it — so the abandoned version's docs folder can no longer be removed either, and its replacement must be a copy under the new version.

Before pushing any version tag:

1. `cargo test --release` and `cargo test` are green.
2. `bash .github/scripts/docs-check.sh validate` passes.
3. `bash .github/scripts/docs-check.sh release vX.Y.Z` passes — this is the exact check the `gate` job runs, and the in-progress `docs/vX.Y.Z/` folder must be named for the version being released.
4. `bash .github/scripts/docs-check.test.sh` passes (the guard's own self-test).
5. The tag is on `main`, and `main` is already merged and green. `main` is protected: it takes a PR with 3 required checks (the docs guard's `test` and `validate`, and `ci`'s `rust`: fmt, clippy with warnings as errors, build, tests, smoke test, on the toolchain `rust-toolchain.toml` pins), never a direct push. Step 1 is what the `rust` check runs, steps 2 and 4 are the docs guard, step 3 is the release workflow's `gate` job; run them all locally anyway, the pipeline is the backstop, not the habit.
6. Rehearse the archive: build the seed, stage `bin/logos` with LICENSE, NOTICE, TRADEMARK.md and examples, pack it, unpack it, and run it. What ships must have been run.

Never tag speculatively "to see if CI passes". There is no undo.

# Branches in this repo
- `dev` is the working branch and the base of every issue branch; `main` is protected and takes a PR (Release rules, step 5).
- An issue branch reaches `dev` through a pull request too, reviewed before it merges (›A pull request is checked before it merges …‹ [[R396]]): its worker opens it with `shoal pr open` before marking ready. Reason: four workers marked ready with no PR on 9 December 2026, since this section gave a PR only to `main`.
- `git branch -r | grep -v 'origin/dev$\|origin/main$'` must list only branches with unmerged work.
- Work is tracked in GitHub issues. What the orchestrator made until 16 November 2026 (its questions, answers, PWS graph and solve drafts) is under the tag `orchestrator-archive`: `git show orchestrator-archive:.agents/orchestrator/README.md`. Reason (Thobias, 16 November 2026): "Archive it, work from issues".

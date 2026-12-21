# 100 — Handoff: answer, approve and build plan 100

Written 21 Dec 2026 for a new session in `~/Projects/harness` (Baaz). That session gets the owner's answers and
builds plan 100. Read this first, then [docs/100-any-project.md](100-any-project.md), which is the plan.

## 1. Where things stand

- **The plan** is `docs/100-any-project.md`, committed locally as `c85c147f` on `main`. It is a doc only, not
  pushed, and **not yet approved**. No code for it exists.
- **Its subject:** make checks, worktrees and orchestration work for any project, not only npm, Cargo,
  pytest, Go and make. Its evidence is the hand-made setup for the Acme M3.5 worker run:
  `~/Projects/acme-10x/.baaz/project.toml` and `.baaz/setup.sh`. Read both. **Never edit them.**
- **Uncommitted work by another session is in this checkout.** It touches `crates/baaz-core/src/worktrees.rs`
  and `worktrees/tests.rs`, `crates/baaz/src/app/sessions/worktree.rs` and `tests/worktree.rs`,
  `crates/baaz/src/dialogs.rs` and `crates/baaz/src/overlays.rs`. It changes `resolve_base` so new worktrees
  start from the folder's current branch, with no fetch from the remote default, and it makes
  `lend_dependencies` skip a folder whose lockfile differs.
  - Do not edit, stash, commit or revert those files.
  - Find out whether that session has finished. Run `git status`, `git log`, and check
    `mcp__ccd_session_mgmt__list_sessions {"linked": true}` if it is available.
  - Build each stage in a worktree under `~/Projects/c91-wt/`, branched from `main` **after** that work is
    committed. Stage B (base branch) builds directly on it.
- Hand-over notes for this group of sessions are in
  `~/Library/Application Support/Claude/side-session-notes/local_8d5af09b-076d-4162-8f57-23359aa88b45/`.
  `plan-100-any-project.md` there is the short version of this file.

## 2. What the owner must answer first (plan §12)

Ask these before building Stage D, E or B, which they affect. Stage A does not depend on them.

1. **Where `verify` runs at land (§3.3).**
   - (a) In an integration worktree, before anything lands. This is the plan's pick: one extra setup per land
     batch, and the owner's folder is never blocked by a 12-minute suite.
   - (b) In the owner's folder after landing. This is cheaper, but a failing verify cannot un-land the work.
2. **The two new controls.**
   - "Give worktrees these" on a task card (§4.3), which copies or links ignored files the worktree lacks.
   - The base-branch caption and menu on the new-session row (§6).
   - Each carries the reason plan 85 §1.0 asks for. Keep both, or decide automatically?
3. **`.baaz/local.toml`.** Baaz would write this machine-only file into the project and exclude it through
   `.git/info/exclude`, never through `.gitignore`. Is that acceptable?
4. **Approval:** the whole plan, or stage by stage? Note the answer in the plan's header.

Record every answer in `docs/100-any-project.md`: a "Decisions" section under §12, dated, in the owner's words.
Commit it on its own.

## 3. Build order (plan §10)

| stage | contents | notes |
|---|---|---|
| **A. Foundation** | one `project.toml` reader (`toml` crate) plus `local.toml`; `checks::run` takes env, and every caller passes the worktree's env; setup runs before the worker opens and before its verdict (the lead's card asks; an unrun setup gives an environment verdict, never a fix-up); `BAAZ_WORKTREE_ID`, `BAAZ_SLOT`, `[env]`, `path`; a run killed at its deadline is an environment cause | **Start here.** It fixes live bugs (plan §8) and does not depend on the open questions |
| B. Base branch | `base_branch`; the base caption and menu on the new-session row | after the other session's `resolve_base` change lands |
| C. Detection | ecosystem detectors; runner files, CI and docs as candidates; joining two languages' checks; new `environment_cause` signs; toolchain lookup | pure functions with fixture tests |
| D. Two tiers | `verify`; a `check_runs` timing table; measured deadlines; slow-check warning; goal Met only after verify; verify at land | needs question 1 answered |
| E. Worktree contents | `copy`/`link`; the ignored-file classifier; the `missing_here` list and its card | can run beside C and D: different files |
| F. Shared resources | `teardown` on every removal path; setup runs again after teardown; database recipes; port scan | after E |
| G. Doctor | the first-add draft, a dry run in a scratch worktree, one repair attempt, cards, a launch sweep for leftovers | last |

Each stage gives its tests in the plan (§2.8, §3.5, §4.4, §5.6, §6, §7.4, §8) and its probe entries (§9).

## 4. The rules that bite here (from `AGENTS.md`)

- **The gate:** `GATE_LOG_DIR=<scratch> docs/99-build/gate.sh cu post`. Read the log and check the exit code.
  Then run `cargo build -p baaz` again (rule 2).
- **Tier V:** run the workers, goals and composer entries, plus each stage's new entries. Look at the images,
  because exit 0 is not evidence. Before a capture run, check that the owner is idle (`HIDIdleTime`) and park
  the pointer.
- **Probe entries:** add each new one to `fixtures/uiprobe-entries.txt` and to the matching group in
  `AGENTS.md`. Check with `python3 scripts/uiprobe.py --check-docs`.
- **Baselines** are regenerated on `main` only, in a commit of their own. They are already stale (HANDOFF §2.1).
- **Rule 4:** tests never reach a real CLI or a real database. Recipe tests compare drafted text only.
- **Rule 9:** no new field on `Harness` or `SessionView`. The doctor lives in the projects owner (plan §7.3).
- **Rule 10:** for teardown, list every holder and enumerator touched in the commit message. Plan §5.3
  already lists the removal paths.
- **Rules 11 and 12:** delete `checks.rs`'s `toml_string` once the single reader lands, and fix any comments
  you make false (for example the module doc in `checks.rs:1-16`).
- **Rule 1:** never run `cargo fmt`.
- **Rule 5:** never use `pre_exec`.
- **Rule 17:** never push without the owner's OK in that conversation.
- **Rules 14 to 16:** no provider names in app copy, an accessibility role and label on every control, and
  tokens only for colours and sizes (`flat-gate.py`).
- **The agentic-ui library** should not need changes. If it does, follow the tag flow in `AGENTS.md`.

## 5. For the M3.5 run, while this is unbuilt

Tell the owner about these before the Acme worker run starts (plan §10):

- Workers already start on `tenx`, because they are cut from the lead folder's HEAD. Sessions with their own
  worktree start on `main` until the `resolve_base` change lands.
- **Agree to the project's setup before the first `delegate`.** Open one own-worktree session and answer the
  setup dialog. Otherwise a worker's setup can be skipped silently.
- Keep the current check, which runs in under a minute. The full Pest + Playwright suite would be killed at
  600 s at land.
- After the run, drop the leftover `acme_tenx_test_w4*` databases by hand. Port numbers are reused, so a
  later worktree can pick up an old database.

## 6. First message to start that session

> Read docs/100-handoff.md and docs/100-any-project.md. Check whether the other session's uncommitted
> worktree changes have landed. Then ask me the §2 questions in one go. Start Stage A in a worktree
> under ~/Projects/c91-wt/ while I answer.

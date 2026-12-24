# Plan 101 · status of the run

The run of [101-m35-fix-run.md](101-m35-fix-run.md), started 24 Dec 2026 by an autonomous Opus session.
This file is kept on `main` and updated as each stage moves; stage branches never touch it.

(The final report — replay table, stages merged and left, not-proven list — goes at the top when the run ends.)

## Stage 0 · Preflight — MERGED (`62582c78`)

**Worktree:** `~/Projects/c91-wt/p101-s0/harness`, branch `p101/s0`. Every stage worktree is named
`.../p101-sN/harness` so the project directory Baaz draws in captures stays `harness` (AGENTS.md: baselines
are not portable between worktrees whose folder names differ), and its `target` links to `main`'s.

### F1 forensics (done before any F1 work)

`~/Library/Application Support/baaz/logs/baaz.log`, read only:

```
17:09:39.913 worktree: made …/task-5a28175c on baaz/task-5a28175c from checkpoint (a211348b3f33)
17:32:29.022 orchestra: task-5a28175c… ended (passed); releasing worker 01a2a2b3-…
17:32:58.547 provider approval baaz-ask-01a2a2c8-…: Baaz asks the person (check; a turn runs)
17:50:24.658 provider approval baaz-ask-01a2a2d8-…: Baaz asks the person (check; a turn runs)
17:53:01.100 worktree: archived …/task-5a28175c (branch baaz/task-5a28175c kept)
17:53:01.100 worktree: archived …/task-5a28175c (branch baaz/task-5a28175c kept)
```

and in `acme-10x`: `a9916a6 2026-12-23 17:53:04 Land baaz/task-5a28175c`, one commit.

`worktrees::archive` logs that line once per call (`baaz-core/src/worktrees.rs:1450`), and no other line in the
log is doubled, so **two land sequences ran for one task**: two project-check cards 17½ minutes apart (the
lead's retry, §13 item 12), both answered, both lands passed `dirty_paths` and archived in the same
millisecond, and one commit came out. That is Fable's interleaving (101a §1). F1 goes ahead.

### Gate on `main` (before the run)

Two runs on `main` (`73316a53`'s code), logs in `~/Projects/c91-wt/p101/gates/s0-main*.out`:
- Run 1: every step passed but `cargo test`, which failed on a stale `desktop-core` test binary still holding the
  path of a removed worktree (`c91-wt/p100`, baked in by `env!`). `touch` on its test sources fixed it. From here
  on the stage worktrees build in their own APFS clone of `main`'s target (`~/Projects/c91-wt/p101/target`), so
  no stage leaves stale paths in `main`'s.
- Run 2: `cargo test` failed once on `baaz-core claude_accounts::tests::a_session_is_on_the_default_an_added_or_a_removed_account`
  (`cached()` is a process-wide cache shared between tests). It passed 3 of 3 reruns alone. **A pre-existing
  flake, not this run's**; listed under follow-ups. Disk: 70 GB free.

### Baselines — deferred

`design/baseline/` was last recorded 18 Dec. A full `--update-baseline` run on `main` (24 Dec, owner idle
10 min at the start) wrote 107 changed shots and 2 new ones. Then 226 shots refused with "the pointer rests over
the capture area": the owner came back partway. Per AGENTS.md the half-written set was discarded
(`git checkout -- design/baseline`), and the two new folders were removed. **Not regenerated.** Every Tier V run in
this plan compares against the 18 Dec set, so the drift since 19 Dec (the v0.7.46 transcript type change, the
always-shown "Needs you" row) reads as a change. Each stage's Tier V entries are judged by looking at the
image, not by the diff verdict. The agentic-ui gallery baselines are in the same state. Regenerate both on
`main` when the owner is away.

### Replay file — 16 failing, merged

`crates/baaz/src/app/sessions/tests/m35_replay.rs`: R1–R16, each `#[ignore = "plan 101 stage N: …"]` so the
gate stays green. `cargo test -p baaz --bin baaz m35_replay -- --ignored` gives **0 passed, 16 failed**, each on
the assertion its stage builds (`~/Projects/c91-wt/p101/s0-replay-final.txt`):

| # | Stage | Fails at | Says |
|---|---|---|---|
| R1 | 3 | :168 | no wake while the writer still runs |
| R2 | 3 | :203 | no wake once the lead's turn ended |
| R3 | 2a | :229 | verdict `{"needs_you":"spent 1200 of 1 tokens"}`, no judged commits |
| R4 | 2a | :268 | verdict `{"needs_you":"ran 1 minutes of its 1"}`, no preserved ref |
| R5 | 2a | :294 | the stopped reviewer's report is null |
| R6 | 1 | :320 | land refused: "git output exceeded the read limit" |
| R7 | 1 | :358 | the second `task_land` does not answer |
| R8 | 1 | :385 | `delegate` answers `queued`, not `waiting_for_you` |
| R9 | 3 | :411 | the lead never hears the escalation |
| R10 | 3 | :449 | Continue's typed words do not reach the worker |
| R11 | 5 | :480 | no `out_of_scope`; scope failure folded into `failures` |
| R12 | 5 | :526 | the merged `after` branch's `b/one.css` counted out of scope |
| R13 | 2a | :106 | `unknown pane tool: task_merged` (name chosen here; the plan names none) |
| R14 | 4a | :602 | the hold review's row says `"status":"passed"` |
| R15 | 4a | :624 | a `{text, proof:"screen"}` criterion is not taken |
| R16 | 4a | :658 | the reviewer opens in the lead's folder, not the writer's worktree |

**How the person is counted.** Each scenario ends with `Tally::assert(cards, acts)`. `cards` is the person-facing
cards Baaz put up (approvals and escalation cards in the lead, looked at after every step), and it can fail.
`acts` is the test's own count of what it did as the person, so it records the design. Allowed cards: R3 1
(the yes), R7 1 (agreeing to a changed project check, which M3.5 also asked), R8 1 (agreeing to the setup,
left unanswered), R10 2 (the person's own card controls). Every other scenario allows 0. R9's question goes to
the lead (F6), so it is not a card. Wakes are counted from what was submitted to the lead's own session
(`recording_factory_to`), never from text sent to workers.

**Independent checks (fresh sessions, given the plan, the file and the run log).**
- *First check:* the Tally could not fail; the recorder could not tell the lead from a worker; reports were
  unchecked; R2, R3, R8, R9, R10, R11, R12, R13, R14 and R15 asserted less than their names. All fixed in `abcf37f1`.
- *Second check:* R2 could not pass (the scripted lane pumps no turn end); R9's "resolved" read the worker; R12's
  control did not assert the refusal; R14 let the row say passed. All fixed in `62582c78`. R1, R4–R8, R11 and
  R16 were sound.
- One caveat stays open: R13 and R15 fail on the first assertion of their stage's work (the tool exists; the
  criterion is taken), ahead of their main assertion. That is the right order, but it means each of those
  stages must see the later assertions fail on their own during its fail-first proof.

**Gate on `p101/s0`** (`abcf37f1`): `GATE PASS (cu post, 11 commands)`, exit 0; `cargo test` 4169 passed, 0
failed, 22 ignored (16 of them the replay). `62582c78` changes only the ignored replay file; `cargo clippy -p baaz
--all-targets -D warnings` is clean on it. Logs in `~/Projects/c91-wt/p101/gates/s0/`.

**Rule 10:** no new holder or enumerator outside tests (`Asks::escalation_cards` is `cfg(test)`). **Rule 12:**
no comment made false. Ratchets held (11 counts, 9 big files). No `Harness` or `SessionView` field.

### Plan changes picked up during Stage 0

`main` gained `922e673b`, `68703ccd` and `73316a53` (docs only): **Stage 7**, the UI audit (docs/101b, items 1–28),
runs after Stage 6. **Stage 2a** gains `delegate(base: <task or branch>)` with a replay scenario. **Stage 6** gains
transcript links resolved against folders the session touched
(`a_relative_link_resolves_against_a_folder_the_session_touched`). Items 26 (fold a lead's workers) and 27
(spinner jank in aui-motion `looping.rs`) and 28 (stale frame to background captures) are in Stage 7.

## Stage 1 · Land safety (F1, F2, F3) — IN PROGRESS, not merged

**Paused 24 Dec at the owner's request (app update and restart).** Where it stands:
- Worktree `~/Projects/c91-wt/p101-s1/harness`, branch `p101/s1` on `main` `be238dfe`: commit `10e84146`
  (the stage) plus `Plan 101 stage 1: fixes from the independent check (not yet gated)`.
- **Fail-first:** done. The four core tests fail against `main`'s land behaviour; the new type names are
  shimmed (`~/Projects/c91-wt/p101/s1-failfirst-core.txt`). The app tests and R6–R8 fail against `main`'s
  app files (`s1-failfirst-app.txt`: the `task_land` calls time out waiting on the card). The new
  `a_declined_land_leaves_no_stale_check_card` fails on `10e84146`, with one ask left waiting
  (`s1-failfirst-declined.txt`).
- **Independent check** (fresh agent, 24 Dec): F1/F2 core sound. One blocker, fixed: a dropped first ask stranded
  the `check_asks` entry, so every later check for that session waited forever. Should-fixes also fixed: joiners
  cleared the entry, a panic left `landing` set, and a task taken on the card landed whatever its status now.
  Notes taken: the dead `saved` parameter, `nul_list(trim)`, the delegate notes' wake promise, `land_told`
  wording, and the test doc label. Left as known gaps: if the archive after a land's commit fails, the step
  still says Landed (it is logged); the lead has no way to cancel a pending land; a waiting land blocks one
  background thread.
- **Deviation from the plan (F3):** the plan says Baaz wakes the lead and the lead calls `task_land` again.
  Instead, once the person answers, Baaz finishes the land the lead asked for and sends the lead its result
  (`land_told`). The lead's request stands, and `already_landing` blocks a double land meanwhile.
- **Next on resume:** run the gate on `p101/s1`. An earlier run was stopped because these fixes superseded
  it. Have a fresh session re-check the fixes. Then write the commit message's rule 10/12 notes into the final
  squash, merge, and start Stage 2a. Stage 2a's survey is done; it adds `delegate(base:)` with replay R17.
  The criteria tally lives in agentic-ui `workers.rs:354`, so the reword needs tag `v0.7.50`. `session_read`
  needs no change: with no query it already returns the last turns, and its description says so.

## Follow-ups (not this plan's)

- `baaz-core` `land::tests::repo()` can collide in `git init` under parallel runs ("cannot copy … hooks …: File
  exists"); seen once on two tests, passing alone.

- `baaz-core` `claude_accounts::tests::a_session_is_on_the_default_an_added_or_a_removed_account` is flaky under
  the full workspace run (a process-wide `cached()`).

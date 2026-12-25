# Plan 101 · status of the run

The run of [101-m35-fix-run.md](101-m35-fix-run.md), started 24 Dec 2026 by an autonomous Opus session.
This file was kept on `main` and updated as each stage moved. The run ended on 25 Dec 2026.

## Final report

**Merged on `main` and pushed (25 Dec):** all ten stages, in this order: 0 (`ec3d9234`), 1 (`5d37f012`), 2a (`24b0a76a`), 2b
(`0e3e485c`), 3 (`269c5f57`), 4a (`0c4376e6`), 5 (`eb2999bd`), 6 (`2c7c46a5`), 7 (`86af58ad`), 4b (`09f4bc38`). agentic-ui is at
v0.7.55.
**Left:** no stage. Of Stage 7's list, items 13, 17, 19, 20, 21, 23 and 24 are done only in part or not at all because they need
your choice; 16 and 28 are not settled, 18 was not looked into, and the second half of 6 was not reproduced.

### The replay of M3.5 (plan §3), as run on `main` at `09f4bc38`

`cargo test -p baaz --bin baaz m35_replay`: 23 passed, 0 failed, 0 ignored (R1 to R17 and three tests of the walks). Stage 0 recorded R1 to R16 failing first, Stage 2a R17.

| # | Scenario from the run | Passes when | Stage | Result |
|---|---|---|---|---|
| R1 | A review reports while a writer still runs | the lead is woken, naming the review; no prompt | 3 | pass |
| R2 | Three tasks settle while the lead is mid-turn | one queued wake names all three | 3 | pass |
| R3 | A writer stops at its budget with commits and a green check | the verdict holds both; one yes lands it; the chained review starts | 2a | pass |
| R4 | A writer stops at its time limit with two uncommitted files | the files are in a preserved ref the verdict names | 2a | pass |
| R5 | A reviewer stops at its budget | its last words are its report, and appear in the wake | 2a | pass |
| R6 | A change of 300 binary files | lands; a land refused for a conflict keeps the worktree | 1 | pass |
| R7 | `task_land` twice while the first waits | the second says already landing; tree clean; change in `HEAD` once | 1 | pass |
| R8 | The first `delegate` needs the setup agreed | `waiting_for_you` within seconds, and the same in `task_status` | 1 | pass |
| R9 | A worker escalates and the lead answers with `task_send` | the task runs; the card settles; `report` is accepted | 3 | pass |
| R10 | Continue with typed text and nothing ticked; Skip on an escalation | both reach the worker | 3 | pass |
| R11 | A scope-only failure, then `amend.scope` | passes with no worker turn; criteria lines unchanged | 5 | pass |
| R12 | A worker merges its `after` task's branch | passes scope | 5 | pass |
| R13 | A task merged by hand | closes when merged; refuses, naming paths, when not | 2a | pass |
| R14 | A review reports "hold, 2 P0" | never worded passed; criteria not met; the land names them | 4a | pass |
| R15 | A screen criterion the writer claims met | not proven until a reviewer cites a delivered capture | 4a/4b | pass |
| R16 | A reviewer delegated with `reviews:` and no `after` | opens in the writer's worktree with the diff | 4a | pass |
| R17 | A task goes on from a stopped worker's branch (`base:`, added during the run; three tests) | it starts on that branch, and the chain lands whole or in turn | 2a | pass |

The full gate (`docs/99-build/gate.sh cu post`) passed on the same tree, on the Stage 4b branch: 11 commands, 4,296 tests, none failing.

**Who acted.** The plan's last line has the person act only on R3's yes and on one question R9 sends up. In the replay they
also agree to a changed project check in R7, see the setup card in R8 and press the card's own controls in R10, which those
scenarios are about; and in R9 the lead answers, so no question reaches them. The project's `run` for a walk is one more yes,
once per project.

### Not proven (plan §4, word for word)

1. That Codex and Claude Code, as shipped, let a Read-only reviewer call `browser_emulate` and
   `browser_measure`.
2. Real page rendering. Captures use an in-memory browser, so the `browser_measure` scripts and real walk
   screenshots are unchecked. `fixtures/walk-site/` is the owner's one-command first check.
3. Mid-turn token counts from live streams (deferred anyway).
4. That Send/Stop mis-clicks and the moving card are gone for a real hand. A capture proves the layout only.
5. Accessibility as a screen reader or computer use sees it, beyond the a11y ratchet.

Added by this run:

6. No walk has run in Baaz on a real page: a project's server started and stopped by Baaz, one server shared by a
   writer's walk and its reviewers, the three-minute queue, and whether a page that was never drawn answers the capture
   call. The tests script the page and serve nothing.
7. The token numbers of Stage 2b (2M by default, 5M at most, 500k where each token is paid for): the M3.5 evidence has
   totals in the old unit only. An ACP agent hears a budget warning only when its turn ends.
8. Five small guards that no test reaches: `again` and `late` (4a), `paths` (5), `stack` (6), and a walk's check that
   the lead's folder did not move on while it was captured (4b).
9. That two lands caused the M3.5 revert. The log shows two land sequences for one task; the rest is inferred.
10. Whether a real click on "Needs you" works (101b item 18), and whether a person sees the stale frame on return (28).

### The live check, 25 Dec (Codex, journey J16 in `fixtures/live-journeys.json`)

A signed check build, with state of its own, drove `fixtures/walk-site/` through real Codex turns: a lead, a writer that
changes a heading, and a Read-only reviewer. The last of four runs passes whole: Baaz asks for the check and once for the
project's `run`, serves the site, captures the screen before and after, stops the server; the reviewer opens the address,
sets the width, measures, opens the capture and accepts by it; the criterion reads met; the land makes one commit, and
`screens_walk` captures the landed page. Pictures: `~/.baaz-dev/p101/live/`.

It proves items 1 (for Codex) and 6 above, apart from a queue of walks and a page that was never drawn, and item 2 for one
small page. Not looked at live: Claude Code's reviewer (1), a real hand (4), a screen reader (5).

It found six faults, all fixed after Stage 4b; every one passed the gate before:

| Fault | Fix |
|---|---|
| The after capture was the before's: the browser kept the page of the same local address | a page on this Mac loads without the browser's cache |
| `browser_emulate` with a width alone answered yes and did nothing | the height follows from the width; a height alone is refused |
| A second approval's buttons were hidden behind the workers' row | a card whose foot was clear moves up clear of what covers it |
| A reviewer's long finding ran past the summary card and hid the criterion | the proof is cut, whole on hover; the criterion keeps its words |
| A writer whose reviewer held read "finished, not checked" | "finished, not met", on its row and in the lead's wake |
| A writer set out to prove its screen with a browser of its own and stopped on a question to the person | its brief says Baaz captures the screens, and which tools look |

Each fix has a test. Two were run with their fix undone and fail (the card's and the long finding's); the card's first version
passed without the fix and was rewritten. The gate on `main` after them: 11 commands, 4,299 tests, none failing
(`~/.baaz-dev/p101/gates/close/`).

### Yours to decide or do

- **Look and wording left open by Stage 7:** the "Preview" chips and the goal's own Stop (19), the boxes inside an
  approval card (20), and what to write or show for 13, 17, 21, 23 and 24. The words of a folded lead's row leave its
  title little room in a narrow sidebar. Captures are in `~/.baaz-dev/p101/shots/`.
- **For Acme, not Baaz** (plan §6): `.baaz/setup.sh` never migrates the worker database; add
  `php artisan migrate --env=testing --force`. Clear the view and config caches after a rebuild in a worktree.

## Stage 0 · Preflight — MERGED (`ec3d9234`)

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

Two runs on `main` (`778d3f89`'s code), logs in `~/.baaz-dev/p101/gates/s0-main*.out`:
- Run 1: every step passed but `cargo test`, which failed on a stale `desktop-core` test binary still holding the
  path of a removed worktree (`c91-wt/p100`, baked in by `env!`). `touch` on its test sources fixed it. From here
  on the stage worktrees build in their own APFS clone of `main`'s target (`~/.baaz-dev/p101/target`), so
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
the assertion its stage builds (`~/.baaz-dev/p101/s0-replay-final.txt`):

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
  unchecked; R2, R3, R8, R9, R10, R11, R12, R13, R14 and R15 asserted less than their names. All fixed in `4f253650`.
- *Second check:* R2 could not pass (the scripted lane pumps no turn end); R9's "resolved" read the worker; R12's
  control did not assert the refusal; R14 let the row say passed. All fixed in `ec3d9234`. R1, R4–R8, R11 and
  R16 were sound.
- One caveat stays open: R13 and R15 fail on the first assertion of their stage's work (the tool exists; the
  criterion is taken), ahead of their main assertion. That is the right order, but it means each of those
  stages must see the later assertions fail on their own during its fail-first proof.

**Gate on `p101/s0`** (`4f253650`): `GATE PASS (cu post, 11 commands)`, exit 0; `cargo test` 4169 passed, 0
failed, 22 ignored (16 of them the replay). `ec3d9234` changes only the ignored replay file; `cargo clippy -p baaz
--all-targets -D warnings` is clean on it. Logs in `~/.baaz-dev/p101/gates/s0/`.

**Rule 10:** no new holder or enumerator outside tests (`Asks::escalation_cards` is `cfg(test)`). **Rule 12:**
no comment made false. Ratchets held (11 counts, 9 big files). No `Harness` or `SessionView` field.

### Plan changes picked up during Stage 0

`main` gained `14272b46`, `5f927b00` and `778d3f89` (docs only): **Stage 7**, the UI audit (docs/101b, items 1–28),
runs after Stage 6. **Stage 2a** gains `delegate(base: <task or branch>)` with a replay scenario. **Stage 6** gains
transcript links resolved against folders the session touched
(`a_relative_link_resolves_against_a_folder_the_session_touched`). Items 26 (fold a lead's workers) and 27
(spinner jank in aui-motion `looping.rs`) and 28 (stale frame to background captures) are in Stage 7.

## Stage 1 · Land safety (F1, F2, F3) — MERGED (`5d37f012`)

Branch `p101/s1` (seven commits, `10e84146` to `10ec2365`), squashed onto `main`. R6, R7 and R8 pass.

- **Fail-first.** Each fix was taken out with the tests kept; every new test then fails on its own claim.
  Records in `~/.baaz-dev/p101/`:
  - `s1-failfirst-core.txt`: "[Refused … git output exceeded the read limit]" (300 binary files); "land B waits
    while land A holds the folder"; "the worktree and its uncommitted work stay"; "named, not put back".
  - `s1-failfirst-app.txt`: R6, R7, R8 and the `task_land` tests time out or fail behind the card.
  - `s1-failfirst-declined.txt`: "no ask is left waiting on a card".
  - `s1-failfirst-second-check.txt`: "the card outlives the turn that asked", "one card for one setup, past the turn".
  - `s1-failfirst-third-check.txt`: "no wider than its lead is now", "nor after the setup card".
- **Independent checks.** Three rounds by fresh sessions. The first found one blocker (a dropped first ask left
  every later check for that session waiting) and the second and third found cards that died with the turn and a
  late yes that went by old facts. All fixed. Last verdict, on `27521aed`: no blockers, no should-fixes. The two
  commits after it change a test's expected list and a doc comment.
- **Gate.** `gate.sh cu post` exit 0 on `10ec2365` (run s1h, 24 Dec 18:50–19:03): 4,186 passed, 0 failed, 19 ignored (13 replay scenarios of later stages, 6 older ones). Earlier runs, all recorded in `~/.baaz-dev/p101/gates/`: s1d was stopped and superseded;
  s1e failed on a test's expected list and a private doc link, both fixed; s1f failed only the `small_roles`
  ratchet, because it read uncommitted library source (every gate since reads the library at its pinned tag,
  through `AUI_SOURCE_DIR`); s1g failed two git tests and one speed budget while I ran library builds beside it.
  No ratchet was raised.
- **Tier V:** no screen changed, so no entry was run.
- **Different from the plan (F3).** The plan has Baaz wake the lead, which then calls `task_land` again. Here Baaz
  finishes the land the lead asked for once the person says yes, and tells the lead the result.
- **Known limits.** Waits for a card live in memory only, so quitting Baaz drops them. `session_send` still holds
  its call on a person's card. If the archive after a land's commit fails, the step says Landed and logs it. The
  lead cannot cancel a pending land, and a waiting land holds one background thread. Pressing Stop with a card up
  is untested. That the double land caused the M3.5 revert is inferred from the log, not proven. When git times out
  under heavy load, `project_key` falls back to the folder, so two checks of one project could overlap (older than
  this plan).

## Stage 2a · Stopped work stays reachable (F8) — MERGED (`24b0a76a`)

R3, R4, R5, R13 and R17 pass. A worker Baaz stops is judged on what it committed; its uncommitted files go to a
git ref the verdict names; a stopped reviewer's last reply is its report; one yes lands stopped work and starts
what was chained after it; `task_merged` (and "Mark as merged" in the worker's menu) closes work merged by hand,
only when all of it is there; `delegate(base:)` goes on from a stopped worker's branch. aui is pinned at v0.7.50
(a local tag, not pushed).

- **Fail-first** (`~/.baaz-dev/p101/s2a-failfirst.txt`): eight fixes switched off one at a time, tests kept.
  Each fails its own tests; with none off all 11 pass. For example: judged commits "left: Null, right: 1" (R3);
  the saved file list "left: Null, right: [new file.css]"; the chained review "left: Waiting, right: Running";
  a branch not merged "left: Yes, right: Differs([d.txt])".
- **Tier V.** `worker-stopped-budget`: the stopped row says "Needs you", why it stopped and "3 commits, the check
  passes". `workers-summary`: "3 criteria met · 1 for you to judge · 1 nobody has judged". `workers-block`: same
  rows as before. The sidebar still shows a ring on settled workers (Stage 7, item 6).
- **Independent check.** A fresh session named seven failures. Two blocked the merge: a continuation that edited a
  file the first task touched landed but left that task open, and it could not land once the first task had. All
  seven were fixed; its second look confirmed them and named five smaller gaps (two continuations of one task landed
  together; a task closed by a hand merge landed again; earlier work stopped with `task_stop` not named; a hand merge
  refused after a later edit; a check dropped by a restart while it ran), fixed too. New tests: `r17b_…`, `r17c_…`,
  `the_card_names_what_a_yes_leaves_out_and_brings_in`, and more of two others. Those fixes were switched off one at
  a time as well (13 in all) and each fails its test.
- **Gate.** `docs/99-build/gate.sh cu post` exit 0 on `97a9dc80`: 11 commands, 4,202 tests passed, none failed (run `s2a7`). Four earlier runs failed: a stale `walk_skill` binary in the shared target, one broken doc link, a test that read an account list other tests refill, and a store budget missed under load (465 ms against 450; about 112 ms in three runs after it, and nothing was changed for it). The commits after the independent check touch a doc comment and that test only.
- **Known limits.** A time stop interrupts the turn and judges at once, so the worker may still be writing: a commit
  made in those seconds is not in the verdict, though the land reads the branch again. A check the person has not
  agreed to is not run for stopped work; the verdict says so.

## Stage 2b · Budgets that fit a phase (F7) — MERGED (`0e3e485c`)

A worker is charged for input its provider had not read before, and for output; cached input it re-reads is not
charged. The default is 2M tokens and 120 minutes. A lead may name up to a goal's own tokens and twice its minutes:
5M and six hours on a subscription, 500k and one hour where each token is paid for. The worker and its lead hear at
50 % and 80 %. At the limit the worker gets five minutes to commit and report, once. `amend.budget` for the lead, and
"Give it more time and tokens" in the worker's menu for the person, set a stopped task going again.

- **Fail-first** (`~/.baaz-dev/p101/s2b-failfirst.txt`): 17 fixes switched off one at a time, tests kept.
  Each fails its own tests; with none off all pass. For example: recorded frames charged "left: 29680, right: 8232";
  no warning "left: Within, right: Warn(50)"; no grace turn "left: (0, NeedsYou), right: (1, Running)". One, the
  ceiling a lead may name, failed nothing at first: the old test took its number from the function it tested. A new
  one has the numbers written out.
- **Tier V.** `worker-stopped-budget`, two identical shots, opened: the stopped row says "Needs you", "spent 2.1M of 2M tokens ·
  3 commits, the check passes", with nothing cut. The sidebar still shows a ring on a stopped worker (Stage 7, item 6).
- **Independent check.** Two fresh agents. The first found the grace turn could be missed after a restart and that an amended
  budget did not clear the warnings; both fixed. The second found nothing that blocks; what it noted is fixed or is a
  limit below.
- **Gate.** `docs/99-build/gate.sh cu post`: 11 commands pass, exit 0 (`~/.baaz-dev/p101/gates/s2b1/`). Logs read: 4,211
  tests ok, none failed, store budgets 0 missed.
- **Not proven: the token numbers**, 2M by default and 5M at most (500k where each token is paid for). The plan asks
  for defaults from M3.5's phases measured in the new unit; the evidence has totals in the old unit only. The minutes
  do come from M3.5.
- **Known limits.** Tokens are counted when a turn ends, so a worker that spends its budget in one turn hears no token
  warning, only its last five minutes. An ACP agent hears a warning when its turn ends, so those minutes may pass
  unheard. Time a running worker waits on the person's approval is charged. A task from before this stage keeps the
  tokens it was charged in the old unit, and only the person can give it more than 5M.

## Stage 3 · The lead stays awake, and every question can be answered (F4, F6) — MERGED (`269c5f57`)

R1, R2, R9 and R10 pass. A lead is woken for each task that settles, in one message that names what is new and what
still runs. Mid-turn it waits for the turn to end; a closed lead hears it on opening. `escalate` asks the lead unless
it says `to: "person"`; the lead answers with `task_send`. A person's card takes typed words with nothing ticked, Skip
reaches the worker, and the card is there again after a reopen. An answer opens its worker first when nobody has it
open. A wake counts as heard once a turn starts on it, so one the session refused is told again. A card settled
elsewhere is drawn settled at once: its event did not rebuild the drawn cards, so it stood open and kept the text
field (found by this stage's own test). aui is pinned at v0.7.51 (a local tag, not pushed).

- **Fail-first** (`~/.baaz-dev/p101/s3-failfirst.txt`): with no switch on, all 24 new tests pass; each of the 20 switches, which
  undo one part of the change each, fails between 1 and 6 of them. Four switches were written badly at first and failed
  nothing: they left a second guard in place or could not matter. Corrected, they are in `s3b-failfirst.txt`.
- **Tier V.** `worker-question-typed` (new): the worker's card stands under the lead's own, "Review them asks", with
  "Keep it, but gate it at release." in its field, neither option ticked, and Continue ready. `workers-needs-you`: the
  row says "Codex · Needs you · Use baaz/session_search? · 3m". Two shots of each were the same.
- **Independent check.** Five fresh agents. The second found nothing that blocks and three things to mend: a wake refused by an
  idle lead was not sent again, a wake whose turn failed counted as heard, and a task merged by hand left its question
  up. All three are fixed, with tests. Two more read those fixes. They
  found a wake resent at once, for ever, when another task had settled as its turn failed, a refused one resent each
  minute with no end, and a first repair that would have lost the news on Codex and Claude Code. All fixed, with a test.
- **Gate.** `gates/s3b`: all 11 commands pass; 4,236 workspace tests, none failing. The first run stopped at the ratchet on
  `cx.notify()` (290 over 289); the extra call was not needed and is gone.
- **Different from the plan.** What a lead has heard is kept on the task's row (`Task.lead_told`), not as queued
  `Effect::WakeLead` rows: a queued wake says what was true when it was queued, the row says what is still unheard.
- **Known limit.** When a wake was heard and a turn the lead's agent then starts by itself fails, the same news is told
  once more.

## Stage 4a · A review has an outcome (V1, V2, F10) — MERGED (`0c4376e6`)

R14 and R16 pass, and R15's first half. A review reports accept or hold, with findings by severity and what it did not
look at; its brief carries the work's own criteria, and only its word on a line passes that line. A hold marks what it
read not met (or is a line of its own), is never worded passed, and survives the writer's next verdict. A criterion may name its proof (`check`,
`reviewer`, `screen`, `person`), and a check's line names its command. `task_land` names criteria nobody passed and
lands them, or work whose review is not over, only with `accept_unreviewed` and a reason, kept on the task. `delegate(reviews:)` opens the reviewer in that
worktree, on its diff, with the output of the proofs its lead names.

- **Fail-first** (`~/.baaz-dev/p101/s4a-failfirst.txt`): none 0 failed; with one fix undone
  at a time: before 1, brief 1, diff 2, fixing 2, fold 1, going 2, hold 6, kept 1, land 4, look 1, open 2, past 1, proof 3,
  screen 2, seen 1, tip 1, unmapped 4, unsaid 1, word 2, card 1 and told 1 (`s4t-failfirst.txt`). Two are not proven by a
  test: `again` and `late` look a second time for a review that ends in the same moment, which no test reaches.
- **Tier V.** `workers-review-hold` and `workers-summary`, two equal shots each, opened. The hold shows its two criteria as
  "Not met", each with its reviewer and finding, the review as "hold · 2 P0 · 1 P1", and the block's row as "Hold" in red. The
  summary shows "Met by the check", "Not proven", "Yours to judge" and "Review them: accepted".
- **Independent check.** Three fresh agents. The second found two failures: a hold vanished when its reviewer was sent another
  message, and landing a continuation brought in held work without naming it. Both are fixed, with tests, and so are the
  four smaller things it found. Two more read the fixes. They found a land that did not
  name a hold on earlier work sent back for a fix, an accept that hid one its reviewer was never told of, and a yes
  thrown away because a review had moved on. All fixed, with tests.
- **Gate.** `~/.baaz-dev/p101/gates/s4a2.out`, exit 0: 139 suites, 4,253 passed, 0 failed, 8 ignored. A first run failed on six linter words in
  tests and one in code, nothing else.
- **Known limits.** A screen criterion stays "not proven" until Stage 4b exists, so landing one takes
  `accept_unreviewed`. A hold counts against newer commits too, until somebody reads them; an accept counts only for the
  commit it read. A second `task_land` made while the first is being checked is still told only "already landing" (the
  first call gets the answer). Criteria marked "for you to judge" do not stop a land.

## Stage 5 · Scope and worktree contents (F9, F11) — MERGED (`eb2999bd`)

R11 and R12 pass. A new scope judges work that failed on its scope alone again at once, with no worker turn. Work a
worker merged from the same lead's other tasks no longer counts as out of scope, whether or not `after` named it. A
project says which ignored files its worktrees get (`copy`, `link` in `.baaz/project.toml`), and a brief or a project
document naming a file git leaves out tells the worker where to read it and the lead which file it is.

- **Fail-first** (`~/.baaz-dev/p101/s5-failfirst.txt`): none 0 failed; with one fix undone at
  a time: after 1, base 1, fixup 2, found 1, inside 1, link 1, linked 1, meanwhile 2, merged 1, missing 1, narrow 1,
  rejudge 3, said 1, sent 1, silent 1, stopped 1, told 2, tracked 1, whole 2, whose 2, words 3. Two undone failed nothing in all
  95 orchestra tests: `unfinished` (the card's words for merged work that is not finished), whose test came with Stage 6,
  and `paths` (a file counts as an earlier task's only when that task changed it), which no test reaches.
- **Tier V.** None: no screen changes but the words of a row and of the land card, which the tests read.
- **Independent check.** Three fresh agents. The second found that merged work could be credited to the wrong task (two that both
  merged a third each counted the other's files), that a folder with only its contents ignored gave no warning, and that
  criteria sent during a check passed unjudged. All fixed, with tests. Two more read the fixes. They found a compile error,
  three ways a merged commit went to the wrong task, merged work that failed and was not named, and a narrower scope
  sent during a check that nothing judged. All fixed, with tests.
- **Gate.** `~/.baaz-dev/p101/gates/s5a.out`, exit 0: 139 suites, 4,262 passed, 0 failed, 6 ignored.
- **Known limits.** A link that could not be made is in Baaz's log only. A squash or a rebase of other work is recognised
  only for a task named in `after`. Documents are followed two links deep, 24 at most.

## Stage 6 · Baaz's own screens (F5, F12) — MERGED (`2c7c46a5`)

Send stays Send while a turn runs, and Stop is its own button that asks first on a lead with running workers. A card
that waits keeps its place while the transcript and the queue grow; the band over the composer says what it asks and goes
to it, for a worker's question too. Several queued messages fold to a count, the Workers block shows the rows that fit
and counts the rest, and is one line while a card waits (this also settles 101b item 36). A refused command names what
Baaz asked for. A link written against another folder opens.

- **Causes, read in code.** Send and Stop were one control. The list followed its end on every row, card or not; the
  waiting band scrolled to the end, not to the card. The workers block had no height limit and the window cut its last
  row. The refused-command banner had one text for every command.
- **Fail-first** (`~/.baaz-dev/p101/s6-failfirst.txt`): none 0 failed; with one fix undone at
  a time: asks 2, back 1, fold 1, folded 1, hold 1, inview 3, jump 1, named 1, room 1, stop 1, tail 1, turn 1, width 1,
  worker 1, and in `s6r-failfirst.txt` rows 1 and Stage 5's unfinished 1. One is not proven: `stack` (a list that owes the
  end goes there once its card is answered) failed nothing, since holding the card and `back` cover the case tested.
- **Tier V.** Seven entries, two equal shots each, all opened. `composer-busy-send`: words typed while a turn runs, Send lit as
  Send, Stop beside it. `card-under-banner` (new): a reply that went on past a waiting approval; over the composer stand
  "Muse is waiting for you. 1 approval to give.", "Muse couldn't compact this conversation: a turn is running; compact
  when it finishes." and "3 messages queued", none covering another. `workers-many` (new): 14 workers, their counts, three
  whole rows and a scroll bar. `steer-mid-turn`, `workers-sidebar` and `workers-pane`: the card whole or scrolled, the
  block's columns in line. `workers-needs-you` showed a fault no test had: the worker's question was drawn under the word
  "Needs you". Stage 7 had already given that note a column of its own (its capture is right), so the two stages were
  merged one straight after the other.
- **Independent check.** Three fresh agents. The second found that a held card still jumped when the turn above it ended and folded,
  and when the queue under it went. Both are fixed, with a test. Two more read the fixes. The card still dropped by the
  progress row's height when the turn ended; fixed, and the last one found it closed.
- **Found by our own tests after those reads.** The waiting band and the held card took turns: the band covered the card,
  the card moved, the band went, and so on, a redraw every frame without end. And a panel that narrowed while a card
  waited lost the end of the transcript. Both are fixed, with tests; a further fresh agent read the fixes and
  found no fault in them.
- **Gate.** `gates/s6a`: all 11 commands pass, exit 0; 4,271 tests, none failing. Two commits after it change only the capture's own
  step (`bury-card`), which no shipped build has; Stage 7's gate ran on top of them.
- **Known limits.** A link to a file outside the project, and one that two files answer to, still say "No such file".
  The waiting band counts approvals; only a question's own words are shown.
  Its arrow points down also when the card is above (Stage 7 made it point aside). A Stop on the phone, on the desktop's own bar or in the
  Desktop pane has no confirm. When a long turn folds above a held card, the card may be drawn elsewhere for one frame. A settled Workers block opened again scrolls inside a
  scrolling panel.

## Stage 7 · The UI audit (docs/101b, items 1–31) — MERGED (`86af58ad`)

Causes found in code and fixed, by item:

- **1, 3, 5, 8, 10, 29, 30** were settled by Stages 2a and 6 (the band's ground, the block's height limit and order,
  "Merged outside Baaz", one emphasised card, the held card, the refused-command banner).
- **2.** The provider's button list was drawn in its own order, the reverse of Baaz's own footer. One order now
  (`drawn_order`): Deny on the left, the plain yes on the right.
- **3** (its columns; Stage 6 did the height and the order). What a row had to say beside its state went into the 52 px
  column for the time and ran over the state. It has a place of its own now, cut short, with the whole on hover, and the title keeps
  at least a quarter of the row.
- **4.** The block counts tasks, the sidebar counted sessions, and a lead's row counted terminal commands under the same
  words. The row now says "N commands", and a folded lead counts a worker by its task, as the block does. Two differences
  are left: a worker still starting counts as working on the lead's row and as "starting" in the block, and a worker's
  question to you has a card in its lead and in the worker, so "Needs you" counts both. Tasks the last run left waiting
  are counted at launch without a notification, on the phone too. A finished chain's one row says how many lines wait
  for you.
- **6.** A worker's row had one glyph whatever its task's state, because its release returned early for an ended session.
  Each row now shows its own state, and the worker that needs you its dot, also while that worker is open.
- **7.** Nothing in a worker's session read its task's row. Its screen now has a card, in the centre and beside its lead:
  the brief, criteria, budget, scope and state, and, in the centre, the way back to its lead.
- **9.** "Other…" was drawn with a field's border; it is a button like the options.
- **11.** Settings replaces the rows, so the row under the pointer never reports the pointer leaving. Opening Settings
  drops the card.
- **12, 14, 25** as listed. **15:** a command says which folder it went to, and one that ended is not red. **20:** the key
  hints, the rule under the buttons and the icon. **23:** a bar over 100%. **19:** the goal's words and its mark when met.
- **22.** A diff's lines run 6 px past their row on both sides, and the fold that holds them clipped at the row's
  width. The fold is now as wide as the lines.
- **26.** Only projects folded. A lead now folds its workers, by itself once they settle; one that needs you stays
  visible; the fold is kept per lead. A session's branches nest under it too, and never fold.
- **27.** Two of the three suspected causes were the stutter: a phase that restarted with its row, and a dropped wake
  that left the view waiting. The third, 30 frames a second, stays, against the plan: every frame of a spinner redraws
  the window, and the October performance audit chose the rate for that. Its steps were timed to come
  out uneven and are timed evenly now; on this Mac's screen the longest wait in any two seconds still measures 41 to 50 ms
  (33 is meant), so a small unevenness is left. The new budget is 50 ms and sits at that edge; the gate does not run it.
- **31.** A command that failed on a worker's way to its report folds with the rest, alone or in a group.
- **36** (added during the run) was settled by Stage 6: the workers' list is one line while a card waits.

Left open, with the reason:

- **13, 17, 19 (the "Preview" chips, and the goal's own Stop beside the composer's), 20 (the boxes inside an approval
  card), 21, 23 and 24.** 13, 19, 20, 23 and 24 are done in part; of 21 only a key's sign changed. What to write, show
  or draw for the rest is a choice of direction that the list does not settle, and the plan leaves those to the owner.
- **6 (one worker listed twice)** was not reproduced here, and nothing was changed for it.
- **16.** Not settled. A session opened on a model's short name still reads "Opus" where another reads "Opus 5", and the
  composer's words still differ by provider.
- **18.** Not looked into: whether a real click on "Needs you" works was never tested here.
- **28.** Not settled: nothing here shows whether a person sees the stale frame on return, or only the capture tool does.
- **26, seen in the captures:** folded with much to say ("7 working · 3 needs you"), a lead's row leaves its title five
  letters in a narrow sidebar and cuts its own words. Which of the two gives way is a choice of look.
- **32 to 35** were added to the list during the run and are outside items 1 to 31.

- **Fail-first** (`~/.baaz-dev/p101/s7-failfirst-aui.txt`, `s7-failfirst.txt`): with nothing undone all 32 changed tests pass
  (the last broken one, `the_own_task_card…`, on its own in `s7o-failfirst.txt`). With one of 18 fixes undone at a time,
  each fails its own test: wipe and fold two, the others one each. In the library, two tests fail without its fixes.
- **Tier V.** Two equal shots each, all opened. `sidebar-lead-expanded`: three workers under their lead, only the one that needs you with a
  dot. `sidebar-lead-folded`: "1 needs you" on the lead, that worker still listed. `sidebar-workers-nested`: 24 workers
  folded to the three that need you. `workers-needs-you`: the question beside the title, clear of the state and the time.
  `worker-own-task-folded`: one line over the composer, "Working 340k of 2M tokens, 31 of 120 minutes". `workers-many`,
  `card-under-banner`: as in Stage 6, with the hints reworded. `worker-own-task`: the brief, what done looks like, state and budget. The first shots of the three sidebar entries showed no workers: the
  fixture made rows no one had asked anything, which the sidebar hides. Fixed in the fixture.
- **Independent check.** Three fresh agents, one after another. The first found that opening a worker wiped its own "needs you" everywhere but in the
  Workers block, that a fold made while workers ran outlived them, that the task card was missing beside the lead, that
  grouped failures still showed red, and that this note claimed items 16 and 27 settled when they were not. Fixed, or
  said above. A second fresh agent, on those fixes, found a compile
  error, a title that a long note squeezed out, a "not saved" warning in the narrow time column, a chevron that did
  nothing when a lead had an archived worker, branches that folded with the workers, and notifications at launch for old
  tasks. Fixed. A third, also by reading, found another compile error in
  the app, a chain of finished tasks that hid "for you to judge", a fold that outlived its batch (still), rows that ran
  out of a narrow card, a phone list that disagreed with its notifications, a task card that took a waiting question's
  room, workers indented less than their lead's title, and two tests that did not test what they named. All fixed.
- **Gate.** `gates/s7a`: all 11 commands pass, exit 0; 4,280 tests, none failing.

## Stage 4b · Screens (V3, V4) — MERGED (`09f4bc38`)

Baaz looks at a worker's screens itself. A walk names screens (a path, widths, steps that press a control or wait for a
text), in `.baaz/project.toml` or on `delegate`. Baaz starts the project's own `run` on ports of its own, captures the
lead's folder when a writer's worktree is cut and the worktree when it reports, and stops it. The verdict, the wake, the
land's answer and the summary's Screens row say what was captured, what was measured, and which screen nobody opened;
the pane shows before and after. `screens_walk` captures the lead's folder after a land. A reviewer finds the work
running, with its address in its brief, and has `browser_measure`.

- **The owner's decision, 25 Dec 2026: reviewers never click.** The plan let a reviewer use `browser_act` on the task's
  own preview; the origin is not known where that is decided, so it stopped and asked. `browser_act` stays refused. What
  takes a press to reach is a walk's step, which Baaz presses.
- **Different from the plan.** A reviewer opens its own tab at the address it is given; Baaz does not open one for it.
  A project's run is asked about once, on the lead's card, as its check is.
- **Causes, read in code.** A worker with no page borrows its lead's (`page_tools.rs`, `borrowed_page`) until it opens
  one; a job that opens a page never runs on the lead's, so a reviewer's own `browser_navigate` gives it its own tab.
- **Fail-first** (`~/.baaz-dev/p101/s4b-failfirst.txt`): with no fix undone every test
  passes; with one of 26 undone at a time, 25 fail at least one test here: looked, cited and commit two, after and before
  four, the others one. The last, `pressed` (a step that finds nothing is no capture), is tested in `baaz-browser-core`
  and fails there (`s4b-failfirst-pressed.txt`).
- **Tier V.** Two equal shots each, all opened. `workers-screens` (new): under the writer's criteria, "Screens  3 screens, 2 captured, 1
  opened by a reviewer", the name a link. `pane-show-screens` (new): "Trip sheet at 1280 px, opened by Review them" and "at 390
  px, no reviewer opened it · 14 px wider than the window", before and after side by side; "Menu at 390 px, not captured (no
  control is named "Open menu")". `workers-summary`, `workers-summary-folded` and `workers-review-hold` had lost their subject
  with Stage 6: the summary makes way for a waiting card, and the session they replay had one. They, `workers-many` and the
  own-task entries replay a session with none now, and show the summary, ten whole rows of 24, and the whole task card.
- **Independent check.** One fresh agent, by reading. It found fifteen faults: a page that redirects off this Mac could have been
  pressed on; a reviewer that asked a question lost its server; a picture of uncommitted work could prove a criterion;
  the "before" could show the folder after it had moved on; a stop during the capture was undone; walks waited for each
  other without limit; two reviewers of one writer got two servers; `screens_walk` could drop declared screens; a no was
  asked about again; the pane showed old pictures; the fixture's pictures were ignored by git; a reviewer placed by
  `after` got no address; nothing tested the server's life; and a test that did not compile. All fixed, with tests for
  the ones a test can reach. A second fresh agent read those fixes and found nine more: on a
  fixed port one folder's app could be captured as another's; files left uncommitted during a capture went unsaid; a
  writer stopped at its budget had no screens and nobody was told why; a reviewer sent on after its server went did not
  always get it back; a picture of no commit was called unopened; a server that had ended was still trusted; pictures
  were decoded on the thread that draws; `screens_walk`'s captures of a task with no walk outlived it; and a no was
  noted when no card had been shown. All fixed. A third fresh agent read those and found three gaps in
  giving a reviewer its server back (one that was over by then was told anyway, a failure was not said, and a server
  that had ended by itself was not replaced), a brief that said pictures of no commit count, and a walk that saw nothing
  replacing good captures. Those are fixed too. A fourth fresh agent read those fixes: a walk that saw less, or more than the commit, still
  replaced good captures of the same commit, and a reviewer could be left with a dead address, or be told twice that it
  has none. Both are fixed, with tests (`s4c-failfirst.txt`), not read again; its last finding is the first limit below. The real server's start and stop is still untested: the
  tests serve nothing.
- **Gate.** `gates/s4b1`: all 11 commands pass, exit 0; 4,296 tests, none failing; the captures above were taken again on its build.
- **Size.** About 1,470 lines of code (1,900 with comments), tests apart.
- **Known limits.** A server that ends by itself in the middle of a review is noticed only when a walk or an answer next
  touches that folder; until then the reviewer has a dead address. Watching for it could restart a crashing server for
  ever. On a provider that takes no message mid-turn, a reviewer hears its new address when its turn ends.
  No walk has run on a real page inside Baaz: the tests use a scripted page. The script and the press
  were run by hand in a browser on `fixtures/walk-site`. Whether a page that was never drawn answers
  `Page.captureScreenshot` is on the not-proven list. A tall page shows its top (four times its width, at most 2,400 px),
  and the capture says so. A project whose run names a fixed port is captured only while nothing else answers there.

## Follow-ups (not this plan's)

- `baaz-core` `land::tests::repo()` can collide in `git init` under parallel runs ("cannot copy … hooks …: File
  exists"); seen once on two tests, passing alone.

- `baaz-core` `claude_accounts::tests::a_session_is_on_the_default_an_added_or_a_removed_account` is flaky under
  the full workspace run (a process-wide `cached()`).

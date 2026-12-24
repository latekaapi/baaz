# Advice on plan 101 (the Baaz fix run after M3.5)

Read against `main` at `f13674de`, 24 Dec 2026. I changed no files in either repo. Line numbers below are
from that commit; where I say "unverified" I did not read the code.

## 0. The five things that matter most

1. **The plan has no answer to the owner round.** Ten visual defects passed five reviews. The causes are in
   Baaz, and the plan touches only one of them (`browser_emulate` refused). §2 below designs the rest.
2. **F8's tally fix would hide the one honest signal the run gave.** "13 of 41 criteria met" was true:
   28 criteria were judged by nobody. Do not make them count as met.
3. **F1's guard is the wrong one.** I found an interleaving that produces the exact symptom, and "never write a
   path whose `HEAD` blob changed" does not stop it. The lock does. Details in §1.
4. **A budget stop usually has no judged verdict to keep.** B4 and Phase C never reported. The stop itself has
   to judge what is committed.
5. **For an autonomous run, every fuzzy rule needs to become a structural one.** "A question that asks for an
   amend", "commands the brief names as proofs", "a path the brief's plan row names" all ask Opus to write a
   text classifier and then certify it. Replace each with a parameter (§1, §4).

---

## 1. Correctness, item by item

### F1 · the reverted file

**The cause is plausible but stated imprecisely, and the second fix bullet does not fix it.**

What the code does:

- `task_land_call` (`orchestra/landing.rs:44-74`) awaits `project_check` *before* `land_tasks`. Each call puts
  up its own card (`agent_checks.rs:80-89`); nothing joins them. So a retried `task_land` is a second,
  independent land waiting on a second card. This confirms §13 item 12.
- `land_skipping` (`baaz-core/src/land.rs:233`) holds no lock. Only the check inside it is serialised
  (`checks::one_at_a_time`, `checks.rs:225`).
- `land_tasks` sets `Landed` only after `land_skipping` returns (`worker_work.rs:414-429`), so during a
  multi-minute check the task still reads `Passed` and a second land passes the `ready` test at `:406`.

An interleaving that gives the observed result (file at its pre-fix blob, `HEAD` holding the fix):

1. The person answers the two identical cards a second or two apart.
2. Land A passes `dirty_paths` (`land.rs:270`), then spends seconds in `worktrees::archive` (`:281`; it runs
   the teardown and removes a Laravel worktree, `worktrees.rs:1441-1451`).
3. Land B starts inside that window, so its `dirty_paths` is also clean.
4. A applies (`:300`); index and files now hold the fix.
5. B's `git apply` fails (index lock, or its own archive state) and B runs `put_back(root, &paths, &existed,
   None)` (`:302`), which does `checkout -q HEAD -- path` (`land.rs:205`). `HEAD` is still pre-fix, so the
   file goes back.
6. A's check passes and `Landed::commit` (`:119-134`) commits from a **private index built from the saved
   tree**, never from the files. `HEAD` gets the fix; the file stays pre-fix. `git status` shows a plain
   modification that reverts it.

The same result arrives if B's check fails and B's `put_back` runs between A's check and A's commit.

Consequences for the plan:

- **Keep bullet 1** (one land per root). Take the lock for the whole of `land_skipping`, keyed by the folder's
  `rev-parse --show-toplevel`, as a second static map beside `one_at_a_time`'s. Lock order is land lock, then
  check lock; worker checks take only the check lock, so there is no cycle.
- **Replace bullet 2.** In the bad interleaving `HEAD` has not moved when `put_back` runs. Guard on content
  instead: before the replay, record each path's blob; `put_back` restores a path only when the file is what
  its own replay wrote (the replayed tree's blob, or a conflict state). Anything else is left and reported.
- **Add a post-land check that does not depend on knowing the cause.** After `commit`, run
  `git diff --quiet HEAD -- <landed paths>`. A difference goes in the step as `left_modified`. The cause is
  not proven, so this is the part that protects the owner if I am wrong.
- **Add the in-flight answer in the app layer.** A set of landing task ids in `registry.orchestra` (an owner
  struct, so rule 9 holds). A second `task_land` for a task in the set answers
  `already_landing: waiting for <the check card | the check, N s>` and starts nothing.
- **First step of the stage: look for proof.** `logs/baaz.log` in the state dir for 23 Dec around
  `a9916a6`: two `Land …` sequences for one task, or a "git refused to apply" beside a landed step. Record
  what is found in the status file. If the log shows a single land, **stop and report**: the cause is then
  something else and the lock alone would be a false fix.

**The plan's test is not deterministic and would pass before the fix.** If B starts while A is in its check, B
sees A's staged paths as dirty and returns `Overlap`, which is harmless. Tests that fail first:

- `land::tests::a_second_land_of_one_root_waits_for_the_first`: A's check blocks on a sentinel file. B, on a
  thread, must *not* return within 300 ms (today it returns `Overlap` at once). Release; A lands; B answers
  that the branch is gone; `status --porcelain` is empty; the change is in `HEAD` once.
- `land::tests::put_back_leaves_a_path_it_did_not_write`: apply a change to index and files by hand, call
  `put_back(.., None)` for those paths, assert the files are untouched and returned in `kept`.
- `orchestra::a_second_task_land_for_a_landing_task_says_so` (gpui, in `app/sessions/tests/orchestra.rs`).

### F2 · large lands, archive order

Confirmed: `run_git_bytes` refuses truncated output (`git_ops.rs:284-286`), the patch is read whole
(`land.rs:291-296`), and archive runs first (`:280-289`).

- Simplest fix: `git diff … --output=<temp file>` and `git apply … <temp file>`. No new read path.
- **Do not simply move `archive` after the commit.** The module's first promise is "the work is saved before
  anything moves" (`land.rs:20-24`). Split it: preserve the uncommitted work to `refs/baaz/preserved/<id>`
  first (non-destructive), remove the folder only after the commit. Order at the end is commit, remove folder,
  `branch -D` (git refuses to delete a branch a worktree has checked out).
- Say which comments this makes false (rule 12): `land.rs:20-24`.
- Also raise or stream every other `run_git` that a 284-file change can overflow: `change_of`'s
  `diff --name-only -z` (`:223`) and `dirty_paths` (`:91`).

### F3 and F5 · waiting on the person: merge them

F5's cause is not given, and I think it is the same as F3's. A lead's `task_land` tool call stays open while
the person's card waits (`landing.rs:60-71`), so the lead's turn is busy and every worker message queues
behind it (`send_or_queue`). "Sent, not read yet" is that queue.

One rule fixes both: **no orchestration tool call stays open waiting for a person.** `task_land` and
`delegate` answer within a few seconds with `waiting_for_you: <step>`, the lead's turn ends, and Baaz wakes
the lead when the person answers. Then F5's "deliver into a turn that is waiting on a card" (provider-specific
steering, hard to test) is not needed. Cut it.

Also fix the tool text that lies: `task_wait` says "end your turn and you will be woken when it is"
(`messages.rs:544`). Under today's rule that is false whenever a sibling is still running.

### F4 · waking the lead

Cause confirmed (`reports.rs:207-208`). Three corrections:

- **Use state, not a timer.** A debounce needs a clock in tests and loses wakes on restart. Put a
  `lead_told: Option<i64>` on the `Task` record (not on `Harness`). A wake lists the tasks whose settle is
  newer than `lead_told`, and names what still runs. If the lead is mid-turn, at most one wake is queued; its
  text is built when it is delivered. `task_wait` and `task_status` reading a settled task also set
  `lead_told`, so the lead is not woken for what it has read.
- **A wake is lost when the lead has no runtime.** `wake_lead` returns silently (`reports.rs:239`).
  `Effect::WakeLead` already exists (`tasks.rs:649`); write it with the settle and replay it on open.
- **An existing test asserts the old rule**: `the_verdict_catches_a_false_done_and_a_pipeline_wakes_the_lead_once`
  (`app/sessions/tests/orchestra.rs:267`, assertion at `:351`). The run must change it on purpose and say so
  in the commit, not treat its failure as a regression.

Cost to accept and state: each wake is a full lead turn on a large context. With `lead_told` and the single
queued wake it is one turn per burst.

### F6 · questions

- Continue: confirmed (`session/questions.rs:226-229`, `:241-247`).
- **Skip has no escalation branch at all.** `skip_question` (`:372-390`) goes straight to the provider lane.
  That is the "Codex couldn't do that".
- **Likely cause of the card that would not take typing (L8), unverified:** an open escalation lives only in
  the runtime's memory (`asks.escalations`, `:324`). If the worker's runtime was released and reopened, the
  card is still drawn but `escalation_of` is `None`, so every answer path falls through to the provider. Put
  the open question on the `Task` record and rebuild the card on open. The run should confirm this before
  building on it.
- **Routing by what a question "asks for" is a classifier. Make it a parameter:** `escalate(to: "lead" |
  "person")`, default `lead`. To the lead it is a message plus an urgent wake; the lead answers with
  `task_send` or passes it up. To the person it is the card, and the answer is also sent to the lead.
- `task_send` to a task whose escalation is open resolves it: reuse `escalation_answered`
  (`reports.rs:73-108`) so the task returns to `Running` and `report` is accepted (`tasks.rs:319`). Only when
  an escalation is open: `NeedsYou` also means budget stops and failed checks.

### F7 · budgets

Confirmed: both folds count cache reads, `charge_turn` sums in and out (`db/tasks.rs:23-24`), defaults at
`tasks.rs:188`, caps at `goals.rs:459-463`, the charge is at turn end (`db/turns.rs:57-59`).

- Uncached accounting is easy: `UsageRow` already has `cache_read_tokens` and `cached_tokens`.
- **Mid-turn charging is unproven.** Codex keeps running counts (`fold.rs:656`, `usage_for` `:1141`); I did
  not find a running count on the Claude Code side. Make it a separate, optional task with its own done-test
  from recorded frames (`tests/fixtures/conformance`). With uncached counting, warnings and a soft stop, the
  ninefold overshoot stops mattering.
- **Order matters:** change the accounting before picking new defaults, or the new numbers are tuned to the
  old unit.
- Two existing tests encode the hard stop: `worker_budget_stops_after_one_finished_turn_before_any_prod`
  (`:730`) and `worker_budget_interrupts_an_in_flight_turn_at_the_time_limit` (`:757`). Same note as F4.
- The grace turn must be bounded (one turn, a few minutes) and must not be charged into a second stop.

### F8 · stopped work

- **"Keeps the judged verdict" is not enough.** `stall_tick` only stops tasks that are `Running`
  (`stalls.rs:37`), and B4, Phase C and the C fix had never reported, so there was no verdict.
  At the stop, Baaz must itself count commits and run the check (the body of `judge`, without a report), and
  store that beside the reason. Then `unproven_why` (`landing.rs:80-84`) finds its commits.
- **Uncommitted files at the stop** (Phase C had two): do not commit on the worker's branch. Preserve them
  (the `refs/baaz/preserved/<id>` mechanism exists) and name the ref and the files in the verdict.
- **A stopped reviewer:** `rt.last_assistant_text()` is already read in `stall_tick` (`stalls.rs:24`).
  Store it as the report (`taken_from_reply`, as `settle_unreported` does) at the budget stop. That fixes
  L15. `session_read` with no `query` already returns the last turns according to its own description
  (`mcp-bridge/src/memory.rs:36`); check that, and if true drop the F10 bullet and fix the description.
- **"Merged outside Baaz":** ancestor-of-`HEAD` misses a squash or cherry-pick. Accept either an ancestor or
  "every path in `base..tip` has the tip's blob in `HEAD`". Otherwise refuse and list the differing paths.
- **Cut the tally change.** See §2.1.

### F9 · scope

- Item 2's real cost was the re-report round. The fix is: a verdict that fails only on scope is its own state
  (`out_of_scope: [files]`, criteria lines left as the check left them), and `task_send(amend.scope)` on such
  a task **re-judges it without a worker turn**.
- The base-branch case: `own_changes` (`worker_work.rs:163-193`) discounts only the lead's `HEAD`. Use the
  task's `after` writers' branches as the named bases; they are already resolved at `reports.rs:187-190`.
  No parsing of the brief.
- **Cut** "`delegate` warns when a scope list omits a path the brief's plan row names". It is text matching
  with no ground truth.

### F10 · reviewers

- Placement confirmed (`tasks.rs:399-408`). Add a `reviews: <task id>` parameter to `delegate` rather than
  detecting a task or branch name in the brief.
- "Commands the brief names as proofs": make it a `proofs: [command]` parameter, run under the same agreement
  rule as a declared check. Parsing commands out of prose and running them is a safety hole.
- The diff: `changes_read` is already a read-class tool (`mcp-bridge/src/pane.rs:49`). Give it a
  `task`/`base..tip` scope rather than adding a tool, plus the base version of a file.
- `browser_emulate` is class `act` (`classes.rs:146`), and Read-only refuses every `act` (`:306`). Codex also
  refuses any tool without `readOnlyHint` when its approval policy is never. Reclass `browser_emulate` as
  `read`: it changes one tab's viewport and nothing on disk. Update the ratchets (`mcp-bridge/tests/
  tool_classes.rs`, and the hard-coded lists in `provider-claude-code/src/argv.rs:1314-1326`).
- **Do not make `browser_run` a read.** It is arbitrary script. §2.4 gives the reviewer a fixed measuring
  tool instead.
- **Unverified but important:** a worker with no browser of its own borrows its lead's page
  (`page_tools.rs:397-413`). If reviewers work that way, a reviewer's `browser_emulate` resizes the tab the
  person is looking at, and two reviewers share one page. A review needs a tab of its own.

### F11 and F12

- F11 "flag a row number two branches both add": an Acme convention. Cut.
- F12: I did not read the composer, sidebar or workers-list code. The plan gives no cause for any of the
  seven items. Each needs a "find the cause first" step with a stop if it is not found. Keep Send/Stop and the
  buried card; move the sidebar reorder and the goal-offer wording to a follow-up list.

### Other risks in the code the plan relies on

- `judge` runs git through `lead_git`, a 2-second timeout that returns `None` on failure
  (`worker_work.rs:196-198`, `git_ops.rs:23`). On a slow repository, a timed-out `rev-list` reads as "there
  is no commit" and a timed-out `diff --name-only` as "nothing changed", so the scope check passes empty.
  Make a failed git call a distinct "Baaz could not read the worktree" cause.
- §1's cost table cites F13, F14 and F15, which do not exist.

---

## 2. The missing part: reviews passed a visibly broken milestone

### 2.1 Why Baaz let it through (all confirmed in code or evidence)

| Cause | Where |
|---|---|
| A reviewer's task passes if it filed any report. "Hold Phase C, 2 P0" is `Passed`, green. | `judge`, `worker_work.rs:208-213` |
| How a criterion is proven is guessed from its words. "No box inside a box" matches nothing, so it is "not proven, nothing checks it". "Looks calm" becomes "for you to judge". | `proof_for`, `reports.rs:392-403` |
| Once the check passes, every check-proven criterion reads "met by the check", whatever it says. A Pest run "proves" a visual rule if the rule's text contains "pass". | `criterion_line`, `tasks.rs:528-545` |
| `task_land` takes any `Passed` task. Unreviewed and reviewer-failed criteria do not stop or even mark the land. | `worker_work.rs:406` |
| A Read-only reviewer can open and screenshot a page but cannot set a width, click, or measure. Trip-sheet defects 01 and 02 sit behind a click. | `classes.rs:139-150`, `:306` |
| Nobody declared which screens were looked at. The reviews walked 320 and 390 px in two languages. The owner opened desktop English. No surface showed that desktop was never walked. | `baaz-run.md` rows 59, 95-104; `c-review.md` "Phone counts" |
| Every review was of one phase's branch. After five hand merges nobody walked the integrated result. | `baaz-run.md` |
| The person never saw a screen until the end. Baaz attaches no image to a task, a wake or a land. | no code: the absence |

So the tally "13 of 41" was correct, and the screen that showed it was the only place the truth appeared.
Change its wording ("28 criteria nobody has judged"), not its count.

### 2.2 V1 · a review has a result, and "passed" stops meaning "filed"

- `report` from a reviewer takes `outcome: "accept" | "hold"`, `findings: [{severity, criterion, where,
  evidence}]` and `not_checked: [..]`.
- The verdict stores them. Keep the status move as it is (chains release on `Passed`, and a fix worker is
  often chained after a review), but every surface words it from the verdict: "Review: hold · 2 P0 · 7 P1",
  never "Passed". Surfaces: workers row, summary, `wake_text`, `task_status`.
- `apply_review` (`tasks.rs:552-574`) already marks lines "not met" unless every claim is met. Make a `hold`
  do the same, and make it work through `reviews:` as well as `after`.
- `task_land` for a task with criteria still "no reviewer yet" or "not met (reviewer)" needs
  `accept_unreviewed: "<reason>"`. The reason is recorded and shown to the person in the land step. The lead
  can still decide; it cannot decide silently.

Tests: `a_review_that_holds_is_never_worded_passed`, `a_hold_marks_the_reviewed_criteria_not_met`,
`task_land_names_criteria_nobody_judged`. Tier V: `workers-review-hold` (new), `workers-summary`.

### 2.3 V2 · criteria say how they are proven

- `delegate` accepts a criterion as text (today's guess stays as the fallback) or as
  `{text, proof: "check" | "reviewer" | "screen" | "person"}`.
- `screen` is new. It is met only when a reviewer session, not the writer, claims it met **and cites at
  least one capture** from the task's walk (2.5), and Baaz has a record that the capture was delivered to
  that reviewer. Otherwise it reads "not proven: nobody looked at a capture".
- A `check`-proven line names the command that proved it, so "met by the check" can be read against what the
  check is.

Tests: `a_screen_criterion_is_not_proven_by_the_writers_word`,
`a_screen_criterion_needs_a_capture_the_reviewer_was_given`, `an_explicit_proof_overrides_the_guess`.

### 2.4 V3 · a reviewer can look at the app at any width, in its own tab

- `browser_emulate` becomes `read` (above).
- A reviewer or a walk gets a background tab of its own, opened on the task's preview. It never borrows the
  lead's page.
- Baaz serves the reviewed worktree: the project's `run` and `preview_url` already exist
  (`project_run.rs`). For a task with `reviews:` or a walk, Baaz starts `run` in that worktree on its ports
  and gives the reviewer the URL as an input. In M3.5 the lead kept servers on :8060, :8063 and :8064 by hand.
- Clicking to reach a state: allow `browser_act` for a reviewer **only on the task's own preview origin**
  (loopback, the worktree's port). Everywhere else Read-only refuses as today. This needs the socket to know
  the tab's origin; if that is not available where `answer_call` runs, stop and ask (see §3.4).
- New tool `browser_measure`, class `read`: fixed scripts written by Baaz, no code from the agent. It returns
  facts with selectors and rectangles, never a verdict. First four facts, each tied to an owner-round item:
  horizontal overflow; a word broken across lines (item 8); a bordered box directly inside a bordered box, and
  two parallel borders within 2 px (items 1, 2, 6); the count of filled buttons in the viewport (item 4).

### 2.5 V4 · walks: named screens, captured by Baaz, attached to the task

- A walk is a list of screens: `name`, `path`, `widths`, and optional steps to reach a state (click by
  accessible name, wait for text). It is declared in `.baaz/project.toml` (`[[walk.screen]]`) or passed to
  `delegate` as `walk`.
- Baaz runs it with no model: once on the lead's folder when the task is cut ("before"), once on the worker's
  worktree when it reports ("after"). Captures and a manifest (URL, width, commit, page errors, the 2.4 facts)
  are kept under the task in the state dir.
- The manifest is the coverage record. The verdict lists screens declared, captured, and delivered to a
  reviewer. "Desktop English: never opened" becomes a line in the summary.
- The wake, the task card and the land step carry the contact sheet path. The Workers summary gets a
  "Screens" row that opens the before/after pairs in the right pane (the pane already shows files and images).
- A lead tool `screens_walk` runs a walk on the lead's own folder after lands, so the integrated result is
  walked too, and the final summary to the person shows it.

Tests: matrix expansion and manifest (`walks::tests`), `a_walk_captures_before_at_cut_and_after_at_report`
with a fake page backend, `the_verdict_lists_screens_no_reviewer_opened`. Tier V: `workers-screens` (new),
`pane-show-screens` (new).

### 2.6 What is deliberately not in it

No pass/fail visual rules in Baaz, no pixel diffing of the project's pages, nothing about Acme's CSS.
Baaz supplies the screens, the measurements, the record of who looked, and the refusal to call unlooked-at
work proven. The judgement stays with the reviewer, the lead and the person.

---

## 3. Shape for an autonomous run

### 3.1 Stage order

| Stage | Contents | Depends on |
|---|---|---|
| 0 · Preflight | Gate green on `main`; disk; check whether `design/baseline` is still stale (AGENTS.md says it was on 19 Dec) and regenerate on `main` in its own commit if so; F1 log forensics; land the replay test file with every scenario failing (3.5) | none |
| 1 · Land safety | F1, F2, and F3+F5 merged ("no tool call waits on a person") | 0 |
| 2a · Stopped work stays reachable | F8 without the tally: judge at stop, preserve uncommitted, take as is, merged outside, reviewer's last words | 1 |
| 2b · Budgets | uncached accounting, then defaults, warnings, bounded grace, `amend.budget` | 2a |
| 3 · Lead awake, questions answerable | F4 (state-based), F6 (`escalate.to`, durable question, Skip, Continue, text field) | 1 |
| 4a · Reviews mean something | V1, V2, F10 (`reviews:`, `proofs:`, `changes_read` scope, `browser_emulate` read) | 2a |
| 4b · Screens | V3, V4 | 4a |
| 5 · Scope and worktree contents | F9 (re-judge on amend, `after` bases), F11 (skip summary, `.baaz` link) | 2a |
| 6 · Screens of Baaz itself | Send/Stop, buried card, workers list, failure notice | 3, 4a |

4a and 4b come before 5 and 6. They are the owner's first complaint, and stage 6 draws their states.
Mid-turn token charging, the sidebar reorder and the goal-offer wording go to a follow-up list.

### 3.2 Done-test for every stage

1. The stage's replay scenarios pass (3.5), and the named unit tests pass.
2. **Fail-first proof, recorded.** For each new test: with the source change reverted
   (`git stash push -- crates/*/src` minus the test file), the test fails. The failing output's last lines go
   in `docs/101-status.md`. A test that passes with the fix reverted is deleted or rewritten.
3. `GATE_LOG_DIR=<scratch> docs/99-build/gate.sh cu post` exits 0, and the log is read (rule 20).
4. `cargo build -p baaz` again (rule 2), then the stage's Tier V entries. Each image is opened and described
   in the status file in one line. New entries are added to `fixtures/uiprobe-entries.txt` and AGENTS.md, and
   `python3 scripts/uiprobe.py --check-docs` passes.
5. **An independent check.** A fresh reviewer session gets the evidence files, the stage's diff and the test
   output, and not the builder's summary. Its question: "name a failure in the M3.5 evidence this stage claims
   to fix and does not." Its findings are fixed or listed as open in the status file.
6. The commit message lists holders and enumerators of anything keyed by session or task id (rule 10) and the
   comments made false (rule 12).
7. `python3 scripts/check-architecture.py` ratchets did not rise; `Harness` and `SessionView` have no new
   field (rule 9). New state goes on `Task`, on `registry.orchestra`, or in `baaz-core`.

### 3.3 Size

One branch per stage in `~/Projects/c91-wt/`, merged to `main` only after its done-test. A rough ceiling per
stage: 800 changed source lines outside tests. A stage at twice that stops and reports rather than growing.
Prune `target/*/incremental` between stages (rule 7).

### 3.4 Stop conditions

Stop the stage, leave the branch unmerged, write the question in `docs/101-status.md`, and go on with stages
that do not depend on it, when:

- F1's log shows one land, not two.
- A cause the plan gives is not found in the code, for any item marked unverified in §1.
- A fix needs a new field on `Harness` or `SessionView`, or a ratchet to rise.
- The gate fails three times on the same cause.
- A Tier V capture will not settle, or shows an unscripted screen.
- A change would alter what an existing Read-only session may do beyond `browser_emulate` (the
  `browser_act`-on-preview rule in 2.4 is the likely case).
- Anything needs a real CLI turn, a push, a download, a password or a macOS prompt.
- The on-disk task record needs a migration that cannot read older rows. New `Task` fields must be
  `#[serde(default)]`.

Never stop for: an existing test that asserts behaviour this plan changes on purpose (three are named in §1).
Change it and say so.

### 3.5 The end-to-end proof: an offline replay of M3.5

One file, `crates/baaz/src/app/sessions/tests/m35_replay.rs`, built on the harness the orchestration tests
already use (`scripted_factory`, `tests/support.rs:11`; a temp git repository; the `Sent` recorder). A
scripted lead and scripted workers; no CLI, no network. The test drives only what a person would have to
decide, and counts those. It is written in stage 0 with every scenario failing, and each stage turns its own
green.

| # | Scenario (from the run) | Passes when |
|---|---|---|
| R1 | A review reports while a writer still runs | the lead receives a wake naming the review; zero prompts |
| R2 | Three tasks settle while the lead is mid-turn | one queued wake names all three |
| R3 | A writer is stopped at its budget with commits and a green check | the verdict holds commits and the check; the person's one yes lands it; the chained review starts |
| R4 | A writer is stopped at its time limit with two uncommitted files | the files are in a preserved ref the verdict names |
| R5 | A reviewer is stopped at its budget | its last words are its report and are in the wake |
| R6 | A change of 300 binary files over the old limit | lands; a land refused for a conflict leaves the worktree |
| R7 | `task_land` twice while the first waits | the second says already landing; tree clean; change in `HEAD` once |
| R8 | The first `delegate` needs the setup agreed | answers `waiting_for_you` within seconds; `task_status` says the same |
| R9 | A worker escalates; the lead answers with `task_send` | task runs; both cards settle; `report` is accepted |
| R10 | Continue with typed text and no option; Skip on an escalation | both reach the worker |
| R11 | A scope-only failure, then `amend.scope` | re-judged passed with no worker turn; criteria lines unchanged |
| R12 | A worker merges its `after` task's branch | passes scope |
| R13 | A task merged by hand | closes when merged; refuses, naming paths, when not |
| R14 | A review reports "hold, 2 P0" | never worded passed; reviewed criteria "not met"; land names them |
| R15 | A screen criterion the writer claims met | "not proven" until a reviewer cites a delivered capture |
| R16 | A reviewer delegated with `reviews:` and no `after` | opens in the writer's worktree with the diff as an input |

Final assertion: across R1 to R16 the person acted only on R3's yes and the one question R9 sends up, and
Baaz, not the test, sent every wake.

### 3.6 What rule 4 lets the run test, and what it cannot

**Offline, fully:** everything in `baaz-core` (land, tasks, budgets, walks' matrix and manifest); the
orchestration flow in gpui tests with scripted providers; token accounting from recorded provider frames in
`crates/baaz/tests/fixtures/conformance`; tool classes and the per-mode answers; card and workers states as
Tier V captures.

**Not offline. The run must list these as unproven, not certify them:**

- That Codex and Claude Code, as shipped, now let a Read-only reviewer call `browser_emulate` and
  `browser_measure`. The annotation is testable; the CLI honouring it is not.
- Real page rendering. Captures use an in-memory browser, and I found no test that drives real CEF, so the
  `browser_measure` scripts and real walk screenshots cannot be checked by this run. Add a small static
  fixture site with the four planted defects (`fixtures/walk-site/`) so the owner's first live check is one
  command.
- Mid-turn running token counts from live streams.
- Whether Send/Stop mis-clicks and the moving card are gone for a real hand. A capture shows the layout only.
- Accessibility as a screen reader or computer use sees it, beyond what `a11y_ratchet` checks in source.

The owner can approve a small number of Codex turns for one live pass (rule 19) before the run starts. Without
that, the run ends with these five lines in its report under "not proven".

---

## 4. Cut, merge, reorder: the short list

- **Merge** F5 into F3.
- **Split** F8 from F7, and do F8 first. Stranded work is the blocker; budget tuning is not.
- **Cut** the F8 tally change, F5's "deliver into a waiting turn", F9's plan-row warning, F11's row-number
  flag, F7's mid-turn charge (to follow-ups), F12's sidebar reorder and goal-offer wording (to follow-ups),
  and F10's `session_read` change if the no-query form already works.
- **Replace** three text classifiers with parameters: `escalate.to`, `delegate.reviews`, `delegate.proofs`.
- **Add** V1 to V4 (§2), the post-land invariant, the durable escalation, the durable wake, judging at a
  budget stop, re-judging on `amend.scope`, and the distinct "git could not read" cause.
- **Fix** the §1 table's F13 to F15, and the "Done when" at the end: "measure it on M4" is not something an
  unattended run can do. Its done-test is the replay (3.5) plus the not-proven list (3.6).

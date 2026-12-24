# 101 · The Baaz improvement run after Acme M3.5

Written 24 Dec 2026, revised the same day after an independent review by Fable (kept in full as
[101a-fable-advice.md](101a-fable-advice.md); read it for the code traces behind each item). This plan is
built for an **autonomous Opus run**: nobody watches it, and the owner reads the result. §0 tells that run how
to work. §1 says what went wrong. §2 is the work, stage by stage. §3 is the end-to-end proof. §8 is the
kickoff prompt.

## 0. How the run works

**Inputs.** Read these first, in this order:

1. `AGENTS.md`. Its rules 1–20 bind every stage.
2. This file.
3. `101a-fable-advice.md`.
4. Plan 100 §13, the evidence list (items 1–30).
5. The run's own record, all under `acme-10x/docs/revival/10x/evidence/m3.5/` (read-only):
   - `baaz-notes.md`, the lead's notes L1–L15;
   - `baaz-run.md`, `triage.md` and `milestone-report.md`;
   - `owner-round/`, the owner's ten screenshots and their list.

**Where to work.**
- One branch per stage, in a worktree under `~/Projects/c91-wt/`.
- Merge a stage to `main` only after its done-test passes. Remove the worktree once it is merged.
- Never push.

**Status file.** Keep `docs/101-status.md` current. Give each stage:
- what it changed (commits);
- each test's fail-first output;
- one line per Tier V image, describing what the image shows;
- the independent check's findings, and what was done about each;
- open questions.

The owner reads this file first.

**The done-test, the same for every stage.**

1. The stage's unit tests pass, and its replay scenarios pass (§3).
2. **Fail-first proof is recorded.** Revert the stage's source changes but keep its tests: every new test must
   then fail. Paste the last lines of each failure into the status file. A test that passes without the fix is
   rewritten or deleted.
3. `GATE_LOG_DIR=<scratch> docs/99-build/gate.sh cu post` exits 0. Read the log (rule 20), then run
   `cargo build -p baaz` again (rule 2).
4. Run the stage's Tier V entries. Open each image and describe it in one line. Add new entries to
   `fixtures/uiprobe-entries.txt` and to the AGENTS.md groups, and pass `python3 scripts/uiprobe.py --check-docs`.
5. **An independent check.** Start a fresh session with the M3.5 evidence, the stage's diff and the test
   output, but not the builder's summary. Ask it: "Name a failure in this evidence that the stage claims to fix
   and does not." Fix each finding, or list it as open.
6. The commit message lists the holders and enumerators of anything keyed by session or task id (rule 10), and
   the comments the change made false (rule 12).
7. The ratchets in `scripts/check-architecture.py` did not rise, and `Harness` and `SessionView` have no new
   field (rule 9). New state goes on `Task` (with `#[serde(default)]`), on `registry.orchestra`, or in
   `baaz-core`.

**Size.**
- Aim for about 800 changed source lines per stage, tests not counted. A stage at twice that stops and reports.
- Prune `target/*/incremental` between stages (rule 7).

**Stop conditions.** Leave the stage unmerged, write the question in the status file, and go on with stages
that do not depend on it, when:

- a cause this plan marks **unverified** is not what the code shows;
- F1's log forensics show one land, not two;
- a fix needs a new field on `Harness` or `SessionView`, or a ratchet to rise;
- the gate fails three times on the same cause;
- a Tier V capture will not settle, or shows an unscripted screen;
- a change would widen what a Read-only session may do beyond what this plan names (V3 names two widenings);
- the `Task` record needs a migration that cannot read older rows;
- anything needs a real CLI turn, a push, a download, a password or a macOS prompt.

**Never stop for** an existing test that asserts behaviour this plan changes on purpose. Three are named below:
change them, and say so in the commit.

**The final report** goes to `docs/101-status.md` and back to the owner. It covers:
- stages merged and stages left, with their questions;
- the replay table (§3) with each scenario's result;
- the not-proven list (§4), word for word, with anything this run added to it.

## 1. What went wrong in M3.5

M3.5 Calm ran end to end through Baaz on 23–24 Dec 2026: one Claude Code lead, about 20 workers on both
providers, five phases. It finished green (Pest 942/942), but only with a person watching throughout. Then
the owner opened the finished site and found ten obvious visual defects in minutes. Five reviews had passed
them all.

| What it cost | How often | Fixed by |
|---|---|---|
| The lead sat idle beside a finished result until prompted | 9 times, up to 32 min | F4 |
| A finished, green worker could not land; merged by hand | 5 tasks | F2, F8, F9 |
| A question card that could not be answered on the card | 3 | F6 |
| A land left the lead folder reverting what it had just landed | once, caught by the lead | F1 |
| A tool call waited silently on a card; the lead retried it blind | twice | F3 |
| A reviewer stranded at its budget, findings lost | once (11.7M tokens) | F8 |
| A review said "hold, 2 P0" and showed as Passed | every hold | V1 |
| Visual criteria counted proven with nobody looking | every phase | V2, V4 |
| Reviewers could not resize, click or measure; nobody walked desktop English | every review | V3, V4 |
| The person stopped the lead's turn by accident | twice | F12 |

## 2. The work

"Confirmed" means Fable or I read the code. **Unverified** means the run must confirm the cause before
building on it, and stop if the code says otherwise.

### Stage 0 · Preflight

- The gate is green on `main`, and the disk has room.
- `design/baseline/` and the agentic-ui gallery baselines have been stale since 19 Dec (AGENTS.md). If they
  still are, regenerate them on `main`, each in its own commit, before anything else.
- **F1 forensics.** Search `logs/baaz.log` in the state directory for 23 Dec around commit `a9916a6`. Look for
  two land sequences for one task, or "git refused to apply" beside a landed step. Record what you find. If it
  shows a single land, F1's cause is something else: stop F1 and report.
- Create `crates/baaz/src/app/sessions/tests/m35_replay.rs` with all sixteen scenarios (§3), each failing.
  Each stage turns its own scenarios green.
- Done when: the gate is green, the forensics are recorded, and the replay file compiles with 16 failures.

### Stage 1 · Land safety (F1, F2, F3)

**F1 · One land per folder, and a land never undoes another.**
- *Evidence:* L6; §13 item 14. After `a9916a6` landed, the lead folder held `check-guide.mjs` at its pre-fix blob.
- *Cause (confirmed in code; that it happened is unverified until stage 0):*
  - `task_land_call` awaits the project check card before `land_tasks` (`orchestra/landing.rs:44-74`), and each
    call puts up its own card (`agent_checks.rs:80-89`).
  - `land_skipping` (`baaz-core/src/land.rs:233`) holds no lock.
  - The task still reads `Passed` until `land_skipping` returns (`worker_work.rs:414-429`).
  - So two lands can interleave. B's `put_back` (`land.rs:205`) checks out the old `HEAD` while A's change is
    applied but not committed. A then commits from a private index (`land.rs:119-134`), and the file is left
    behind. Fable's trace has the steps (101a §1).
- *Fix:*
  - A per-root lock around the whole of `land_skipping`, keyed by `rev-parse --show-toplevel`. Take the land
    lock before the check lock.
  - `put_back` restores a path only when the file still holds what its own replay wrote, and reports the rest.
  - After each commit, run `git diff --quiet HEAD -- <landed paths>`, and report any difference as
    `left_modified`.
  - A set of in-flight task ids on `registry.orchestra`. A second `task_land` for a task in the set answers
    `already_landing: <what it waits for>`.
- *Tests (fail first):*
  - `land::tests::a_second_land_of_one_root_waits_for_the_first`: A's check blocks on a sentinel, and B must not
    return within 300 ms;
  - `land::tests::put_back_leaves_a_path_it_did_not_write`;
  - `orchestra::a_second_task_land_for_a_landing_task_says_so`.

**F2 · Lands of any size; the work is saved before anything moves.**
- *Evidence:* L12; item 22. 284 files ran into "git output exceeded the read limit".
- *Cause (confirmed):*
  - The patch is read whole (`land.rs:291-296`), and `run_git_bytes` refuses truncated output
    (`git_ops.rs:284-286`).
  - The worktree is archived first (`land.rs:280-289`).
- *Fix:*
  - Use `git diff --output=<temp>` and `git apply <temp>`.
  - Raise or stream the other reads a large change can overflow: `change_of` (`:223`) and `dirty_paths`
    (`:91`).
  - Split the archive step. Save the uncommitted work to `refs/baaz/preserved/<id>` first, without touching the
    folder. Remove the folder only after the commit, then delete the branch.
  - Rule 12: this makes `land.rs:20-24` false; reword it.
- *Tests:*
  - `land::tests::a_change_of_300_binary_files_lands`;
  - `land::tests::a_refused_land_keeps_the_worktree`.

**F3 · No orchestration tool call waits on a person.** This absorbs the old F5.
- *Evidence:* items 8, 12 and 18; L2.
- *Cause (confirmed):*
  - `task_land` and the first `delegate` hold the lead's tool call open while a card waits
    (`landing.rs:60-71`).
  - The lead's turn stays busy, so worker messages queue as "Sent, not read yet".
- *Fix:*
  - Both answer within seconds with `waiting_for_you: <the step>`, and the lead's turn ends.
  - Baaz wakes the lead when the person answers, and the lead calls again.
  - One card per command: a repeat request joins the open card.
  - Correct `task_wait`'s promise of a wake (`messages.rs:544`); it is true only once F4 lands.
- *Tests:*
  - `orchestra::task_land_answers_waiting_for_you_while_the_check_card_is_open`;
  - `orchestra::two_lands_needing_one_check_show_one_card`;
  - `orchestra::the_lead_is_woken_when_the_person_agrees`.

*Replay:* R6, R7, R8. *Tier V:* none.

### Stage 2a · Stopped work stays reachable (F8)

- *Evidence:* items 6, 10 and 27; L5, L13 and L15. Five hand merges.
- *Cause (confirmed):*
  - `stall_tick` replaces the verdict with a stop reason (`stalls.rs:40-44`).
  - B4, Phase C and the C fix had never reported, so there was no verdict to keep.
  - `unproven_why` (`landing.rs:80-84`) needs commits in the verdict, and `task_land` needs `Passed`
    (`worker_work.rs:406`).
- *Fix:*
  - At a budget or time stop, Baaz judges what is committed. It runs `judge`'s writer body with no report:
    commits, scope and the check. It stores the result beside the stop reason.
  - Uncommitted files at the stop go to a preserved ref. The verdict names the ref and the files, and Baaz
    never commits them on the worker's branch.
  - A stopped reviewer's `last_assistant_text()` (already read at `stalls.rs:24`) becomes its report, as
    `settle_unreported` does.
  - "Take the work as it is" (the person's yes) counts as passed for the `after` chain.
  - "Merged outside Baaz", for the lead (a tool) and the person (the card). It closes the task when the tip is
    an ancestor of `HEAD`, or when every path in `base..tip` has the tip's blob in `HEAD`. Otherwise it refuses
    and lists the differing paths.
  - Separate failed git reads from empty results. Today `judge`'s `lead_git` calls time out silently into "no
    commit" (`worker_work.rs:196-198`). Make that "Baaz could not read the worktree".
  - Check whether `session_read` with no `query` already returns the last turns (`mcp-bridge/src/memory.rs:36`).
    If it does, fix only its description.
- *Not done:* the "13 of 41 criteria" tally stays. It was true: 28 criteria were judged by nobody. Reword it
  to "28 criteria nobody has judged". V1 makes the count useful.
- *Tests:*
  - `orchestra::a_budget_stop_judges_the_commits_it_finds`;
  - `orchestra::a_time_stop_preserves_uncommitted_files_in_a_ref`;
  - `orchestra::a_stopped_reviewers_last_words_are_its_report`;
  - `orchestra::merged_outside_baaz_closes_only_merged_work`;
  - `worker_work::a_timed_out_git_read_is_not_no_commit`.
- *Replay:* R3, R4, R5, R13. *Tier V:* `workers-block`, `workers-summary`, new `worker-stopped-budget`.

### Stage 2b · Budgets that fit a phase (F7)

- *Evidence:* items 3, 3b and 13; L7 and L13. Workers ran to 8.9M and 47.5M against caps of 2M and 5M, and
  wall-clock stops stranded work.
- *Cause (confirmed):*
  - Both provider folds count cache reads.
  - `charge_turn` sums input and output (`db/tasks.rs:23-24`) at turn end (`db/turns.rs:57-59`).
  - The defaults (`tasks.rs:188`) and caps (`goals.rs:459-463`) are guesses.
- *Fix, in this order:*
  1. Charge uncached input plus output. `UsageRow` already has `cache_read_tokens` and `cached_tokens`.
  2. Only then set new defaults and caps, from M3.5's measured phases in the new unit.
  3. Warn the worker and the lead at 50% and 80% of either limit, at turn end.
  4. At the limit, give one bounded grace turn of a few minutes to commit and report. It is not charged into a
     second stop.
  5. Add `amend.budget` for the lead and a "Give it more" button for the person.
- *Changed on purpose:* `worker_budget_stops_after_one_finished_turn_before_any_prod` (`:730`) and
  `worker_budget_interrupts_an_in_flight_turn_at_the_time_limit` (`:757`).
- *Tests:*
  - `db::tasks::cache_reads_are_not_charged_as_input` (from recorded frames in `tests/fixtures/conformance`);
  - `orchestra::the_lead_is_warned_at_80_percent`;
  - `orchestra::a_worker_at_its_limit_gets_one_grace_turn`;
  - `orchestra::amend_budget_resumes_a_stopped_task`.
- *Follow-up, not this run:* charging mid-turn. Codex keeps running counts; no running count was found on the
  Claude Code side.

### Stage 3 · The lead stays awake, and every question can be answered (F4, F6)

**F4 · Wake the lead when any task settles.**
- *Cause (confirmed):* `task_settled` wakes the lead only when the task is urgent or every task has settled
  (`reports.rs:207-208`). A wake for a lead with no runtime is dropped (`reports.rs:239`).
- *Fix:*
  - Add `lead_told: Option<i64>` on `Task`. A wake lists the tasks that settled after `lead_told` and names
    what still runs.
  - While the lead is mid-turn, queue at most one wake, and build its text when it is delivered.
  - `task_wait` and `task_status` set `lead_told` for what they return.
  - Persist the wake with the existing `Effect::WakeLead` (`tasks.rs:649`), and replay it on open.
- *Changed on purpose:* `the_verdict_catches_a_false_done_and_a_pipeline_wakes_the_lead_once`
  (`app/sessions/tests/orchestra.rs:267`, assertion at `:351`).
- *Tests:*
  - `orchestra::a_review_settling_wakes_the_lead_while_a_writer_runs`;
  - `orchestra::three_settles_mid_turn_give_one_wake`;
  - `orchestra::a_wake_for_a_closed_lead_is_delivered_on_open`.

**F6 · Questions.**
- *Cause (confirmed):*
  - Continue sends only the ticked options (`session/questions.rs:226-247`).
  - `skip_question` (`:372`) has no escalation branch, so Skip goes to the provider. That is where "Codex
    couldn't do that" comes from.
- *Cause (unverified; confirm first):* the card that would not take typing. An open escalation lives only in
  runtime memory (`asks.escalations`, `:324`). A reopened runtime draws the card, but no answer path finds the
  escalation.
- *Fix:*
  - Add `escalate(to: "lead" | "person")`, default `lead`. To the lead, it is a message and an urgent wake.
    To the person, it is the card, and the answer is copied to the lead.
  - `task_send` to a task with an open escalation resolves it, through `escalation_answered`
    (`reports.rs:73-108`).
  - Skip resolves an escalation.
  - Continue sends typed text as `other`.
  - The open question lives on `Task`, and the card is rebuilt on open.
  - "Other…" becomes a real text field with a role and a label (rule 15).
- *Tests:*
  - `orchestra::an_escalation_to_the_lead_is_a_message_and_a_wake`;
  - `orchestra::task_send_resolves_an_open_escalation_and_report_is_accepted`;
  - `questions::skip_on_an_escalation_settles_it`;
  - `questions::continue_sends_typed_text_with_nothing_ticked` (on the button path);
  - `questions::an_escalation_survives_a_runtime_reopen`.
  - Also extend the a11y ratchet for the card's text field.

*Replay:* R1, R2, R9, R10. *Tier V:* `workers-needs-you`, new `worker-question-typed`.

### Stage 4a · A review means something (V1, V2, F10)

This is the owner's first complaint: ten visual defects passed five reviews (owner-round; item 30).

**V1 · A review has a result.**
- *Cause (confirmed):* `judge` passes a reviewer that filed any report (`worker_work.rs:208-213`), so "hold, 2
  P0" is green.
- *Fix:*
  - A reviewer's `report` takes `outcome: accept | hold`, plus `findings: [{severity, criterion, where,
    evidence}]` and `not_checked`.
  - The status move stays, so chains still release. But every surface words it from the outcome: workers row,
    summary, wake, `task_status`. For example: "Review: hold · 2 P0 · 7 P1".
  - A hold marks the reviewed criteria "not met", as `apply_review` (`tasks.rs:552-574`) does for unmet claims.
  - `task_land` of a task with unjudged or reviewer-failed criteria needs `accept_unreviewed: "<reason>"`.
    The reason is recorded and shown to the person.

**V2 · Criteria say how they are proven.**
- *Cause (confirmed):* the proof is guessed from the criterion's words (`proof_for`, `reports.rs:392-403`), and a
  passing check marks every check-proven line met (`criterion_line`, `tasks.rs:528-545`).
- *Fix:*
  - `delegate` accepts `{text, proof: check | reviewer | screen | person}`. Plain text still falls back to the
    guess.
  - A `screen` criterion is met only when a reviewer session (not the writer) claims it, citing a capture from
    the task's walk (V4) that Baaz recorded as delivered to that reviewer.
  - A check-proven line names its command.

**F10 · A reviewer opens on the work and can read it.**
- *Fix:*
  - Add `delegate(reviews: <task id>)`, placed like `after` (`tasks.rs:399-408`).
  - Add `delegate(proofs: [command])`. Baaz runs the commands in the reviewed worktree, under the check's
    agreement rule, and gives the reviewer the output. Never parse commands out of prose.
  - Scope `changes_read` (already a read tool, `mcp-bridge/src/pane.rs:49`) to a task's `base..tip`, plus the
    base version of a file.
  - Reclass `browser_emulate` as `read` (`classes.rs:146`). Update `mcp-bridge/tests/tool_classes.rs` and the
    lists in `provider-claude-code/src/argv.rs:1314-1326`.
  - `browser_run` stays `act`.

*Tests:*
- `a_review_that_holds_is_never_worded_passed`;
- `a_hold_marks_the_reviewed_criteria_not_met`;
- `task_land_names_criteria_nobody_judged`;
- `a_screen_criterion_is_not_proven_by_the_writers_word`;
- `an_explicit_proof_overrides_the_guess`;
- `a_reviewer_with_reviews_opens_in_the_writers_worktree_with_the_diff`;
- `browser_emulate_is_allowed_read_only`.

*Replay:* R14, R15, R16. *Tier V:* new `workers-review-hold`, `workers-summary`.

### Stage 4b · Screens: Baaz looks, measures and records who looked (V3, V4)

**V3 · A reviewer looks at the app in its own tab.**
- *Unverified; confirm first:* a worker with no browser borrows its lead's page (`page_tools.rs:397-413`). If
  so, give a review its own background tab instead.
- Baaz serves the reviewed worktree. It starts the project's `run` there (`project_run.rs`) on its own ports,
  and passes the URL as an input. In M3.5 the lead kept three servers running by hand.
- Allow `browser_act` for a reviewer **only on the task's own preview origin**. If the origin is not known
  where `answer_call` runs, stop and ask (a stop condition).
- New tool `browser_measure`, class `read`. It runs fixed scripts written by Baaz, never agent code, and returns
  facts with selectors and rectangles, never a verdict. It reports four facts, each traced to the owner round:
  - horizontal overflow;
  - a word broken across lines (item 8);
  - a bordered box directly inside a bordered box, or two parallel borders within 2 px (items 1, 2, 6);
  - the count of filled buttons in view (item 4).

**V4 · Walks: named screens, captured by Baaz, attached to the task.**
- A walk lists screens: name, path, widths, and optional steps to reach a state (click by accessible name, wait
  for text). Declare it in `.baaz/project.toml` as `[[walk.screen]]`, or pass it to `delegate` as `walk`.
- Baaz runs it with no model:
  - "before", on the lead's folder, when the task is cut;
  - "after", on the worktree, when the task reports.
- A manifest of URL, width, commit, page errors and V3's facts sits with the captures under the task in the
  state directory.
- The verdict lists the screens declared, captured, and delivered to a reviewer. "Desktop English: never opened"
  becomes a line the lead and the person see.
- The wake, the card and the land step carry the contact sheet. The Workers summary gets a "Screens" row that
  opens before/after pairs in the right pane.
- A lead tool, `screens_walk`, walks the lead folder after lands, so the merged result is seen too.
- Add a static fixture site with the four planted defects, `fixtures/walk-site/`, so the owner's first live
  check is one command.

*Tests:*
- `walks::tests` (matrix expansion, manifest);
- `a_walk_captures_before_at_cut_and_after_at_report` (with the in-memory page backend);
- `the_verdict_lists_screens_no_reviewer_opened`;
- `browser_measure` fact tests against fixture HTML, where the page backend allows.

*Tier V:* new `workers-screens`, new `pane-show-screens`.

*Deliberately not in it:* no pass/fail visual rules, and no pixel diffing of a project's pages. Baaz supplies
the screens, the measurements and the record of who looked. The judgement stays with the reviewer, the lead and
the person.

### Stage 5 · Scope and worktree contents (F9, F11)

**F9 · Scope.**
- A verdict that fails only on scope becomes its own state: `out_of_scope: [files]`, with the criteria lines
  left as the check left them.
- `task_send(amend.scope)` re-judges the task with no worker turn.
- `own_changes` (`worker_work.rs:163-193`) also discounts the branches of the task's `after` writers, which are
  already resolved at `reports.rs:187-190`. No parsing of the brief.
- *Tests:*
  - `a_scope_only_failure_keeps_the_check_lines`;
  - `amend_scope_rejudges_without_a_turn`;
  - `merging_an_after_branch_passes_scope`.

**F11 · Worktree contents.**
- Summarise skipped files by reason, and warn when a skipped path is named in the brief or the project's docs.
- Add a `.baaz` `link`/`copy` for ignored paths that every worktree needs (plan 100 §4).
- *Tests:*
  - `a_brief_naming_an_ignored_file_gets_a_warning`;
  - `a_baaz_link_reaches_the_worktree`.

*Replay:* R11, R12.

### Stage 6 · Baaz's own screens (F12)

None of these causes has been read in code yet. **Each item starts by finding its cause, and stops if it
cannot.**

- **Send turns into Stop in place.**
  - Send stays Send and queues while busy, as Enter already does. Stop is its own control.
  - On a lead with running workers, Stop asks first.
- **A card buried under banners and queued rows.**
  - The waiting banner opens the card.
  - Queued rows collapse into one count.
  - "Needs you" lists the questions themselves.
  - The card keeps its place while it is answered.
- **The workers list cuts off its last row** at 13 or more workers.
- **A failure notice names neither the action nor the cause**, e.g. "Claude Code couldn't do that".

*Tier V:*
- `workers-sidebar`, `workers-pane`, `workers-needs-you` and `steer-mid-turn`;
- new `composer-busy-send`, `workers-many` (14 rows) and `card-under-banner`.

*Interaction tests:*
- Send while busy queues the message.
- Stop with running workers asks first.

### Stage 7 · The UI audit (docs/101b)

A live walk and a design-engineer review of the captures found 25 UI problems in Baaz. The worst:
- the banner band lets the transcript show through and covers cards;
- the two approval footers order their buttons in reverse;
- the workers block takes over the conversation;
- the counts disagree across four surfaces;
- the sidebar's workers show no state;
- a worker's own screen has no task context.

The ranked list, its overlaps with Stages 2a–6, and how the stage runs are in
[101b-baaz-ui-audit.md](101b-baaz-ui-audit.md). Run it after Stage 6, under the same §0 done-test.

### Added during the run (24 Dec)

- **Into Stage 2a: `delegate(base: <task or branch>)`.** A continuation worker was cut from `tenx`, not from the
  stopped worker's branch, and the lead had to tell it to merge that branch by hand. Add a replay scenario.
- **Into Stage 6: links relative to another folder.** A transcript file link resolves only against the
  workspace root (`resolve_link_path`, `session/render.rs:1089`, toast at `:1106`). The lead wrote a path
  relative to the evidence folder, and the link toasted "No such file". Try the folders the session touched,
  then a unique suffix match. Test: `a_relative_link_resolves_against_a_folder_the_session_touched`.

## 3. The end-to-end proof: an offline replay of M3.5

`crates/baaz/src/app/sessions/tests/m35_replay.rs` builds on the harness the orchestration tests already use:
`scripted_factory` (`tests/support.rs:11`), a temporary git repository, and the `Sent` recorder. A scripted
lead and scripted workers; no CLI and no network (rule 4). The test drives only what a person would decide,
and counts those decisions.

| # | Scenario from the run | Passes when | Stage |
|---|---|---|---|
| R1 | A review reports while a writer still runs | the lead is woken, naming the review; no prompt | 3 |
| R2 | Three tasks settle while the lead is mid-turn | one queued wake names all three | 3 |
| R3 | A writer stops at its budget with commits and a green check | the verdict holds both; one yes lands it; the chained review starts | 2a |
| R4 | A writer stops at its time limit with two uncommitted files | the files are in a preserved ref the verdict names | 2a |
| R5 | A reviewer stops at its budget | its last words are its report, and appear in the wake | 2a |
| R6 | A change of 300 binary files | lands; a land refused for a conflict keeps the worktree | 1 |
| R7 | `task_land` twice while the first waits | the second says already landing; tree clean; change in `HEAD` once | 1 |
| R8 | The first `delegate` needs the setup agreed | `waiting_for_you` within seconds, and the same in `task_status` | 1 |
| R9 | A worker escalates and the lead answers with `task_send` | the task runs; the card settles; `report` is accepted | 3 |
| R10 | Continue with typed text and nothing ticked; Skip on an escalation | both reach the worker | 3 |
| R11 | A scope-only failure, then `amend.scope` | passes with no worker turn; criteria lines unchanged | 5 |
| R12 | A worker merges its `after` task's branch | passes scope | 5 |
| R13 | A task merged by hand | closes when merged; refuses, naming paths, when not | 2a |
| R14 | A review reports "hold, 2 P0" | never worded passed; criteria not met; the land names them | 4a |
| R15 | A screen criterion the writer claims met | not proven until a reviewer cites a delivered capture | 4a/4b |
| R16 | A reviewer delegated with `reviews:` and no `after` | opens in the writer's worktree with the diff | 4a |

**Final assertion:** across R1–R16, the person acts only on R3's yes and the one question R9 sends up, and Baaz
(not the test) sends every wake.

## 4. What this run cannot prove

Under rule 4 the run can test everything in `baaz-core`, the orchestration flow with scripted providers,
token accounting from recorded frames, tool classes, and card and workers states as Tier V captures. It
**cannot** prove the items below. The final report lists them, word for word, under "not proven":

1. That Codex and Claude Code, as shipped, let a Read-only reviewer call `browser_emulate` and
   `browser_measure`.
2. Real page rendering. Captures use an in-memory browser, so the `browser_measure` scripts and real walk
   screenshots are unchecked. `fixtures/walk-site/` is the owner's one-command first check.
3. Mid-turn token counts from live streams (deferred anyway).
4. That Send/Stop mis-clicks and the moving card are gone for a real hand. A capture proves the layout only.
5. Accessibility as a screen reader or computer use sees it, beyond the a11y ratchet.

If the owner approves a few Codex turns before the run (rule 19), one live pass can retire items 1 and 2.

## 5. Follow-ups, not this run

- Charging tokens mid-turn on the Claude Code side.
- The sidebar reordering under the pointer (item 21).
- The goal offer misreading "has passed" (item 11).
- Owner-question numbers colliding across worktrees (item 23): a project convention, not Baaz's.
- A warning when a scope list omits a path the plan names: text matching with no ground truth.

## 6. Project-side, not Baaz (tell the owner)

- Acme's `.baaz/setup.sh` never migrates the worker database (L10). Add
  `php artisan migrate --env=testing --force`.
- Clear the view and config caches after a rebuild in a worktree, before trusting a test (L14).
- Plan 100 §4 should show a `setup` example that migrates.

## 7. Stage order

```
0 ─ 1 ─┬─ 2a ─┬─ 2b
       │      ├─ 4a ─ 4b ─┐
       │      └─ 5        ├─ 6
       └─ 3 ──────────────┘
                          6 ─ 7
```

Run 2a before 2b: stranded work blocks a run, while budget tuning does not. 4a and 4b come before 5 and 6.
They answer the owner's first complaint, and stage 6 draws their states.

## 8. Kickoff prompt for the autonomous Opus run

> Run plan 101 in `~/Projects/harness` (`docs/101-m35-fix-run.md`) from Stage 0 to the end, without stopping
> to ask me. Read AGENTS.md, the plan, `docs/101a-fable-advice.md`, and the M3.5 evidence it lists, in that
> order.
>
> - Work one stage at a time, each on its own branch in `~/Projects/c91-wt/`.
> - Meet every point of the done-test in §0 before merging a stage to `main`. That includes the recorded
>   fail-first proof and the independent check by a fresh session.
> - Keep `docs/101-status.md` current as you go.
> - When a stop condition in §0 fires, leave that stage unmerged, write the question in the status file, and
>   carry on with the stages that do not depend on it.
> - Never push, never run a real provider CLI, and never answer a macOS prompt.
>
> When you finish, put the replay table, the stages merged and left, and the not-proven list at the top of the
> status file.

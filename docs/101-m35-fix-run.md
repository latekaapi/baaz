# 101 · The Baaz fix run after Acme M3.5 (24 Dec 2026)

This plan fixes every Baaz problem the Acme M3.5 Calm run turned up (23–24 Dec 2026). That run drove a real
milestone end to end through Baaz: one Claude Code lead, 20 workers on both providers, five phases, every review
and every fix. It finished: `tenx` ends at `9e9e6f78`, full Pest 942/942, Node 78/78. But it only finished
because a person watched it the whole time. That person prompted the lead 9 times, answered 7 cards, routed 3
answers round Baaz, and merged 5 tasks by hand that Baaz could not land.

The goal of this run is that the next milestone needs the person only for real decisions.

**Sources.** Three sources feed this plan; each item cites the ones that evidence it:

- Plan 100 §13 items 1–8 (written during Phase A), and items 9–29 added in the same commit as this plan.
- The lead's own notes, `acme-10x/docs/revival/10x/evidence/m3.5/baaz-notes.md` §1–15, cited as **L1–L15**.
- The run log beside those notes, `baaz-run.md`.

## 1. What it cost

| Cost in the run | How often | Items |
|---|---|---|
| The lead sat idle beside a finished result until the person prompted it | 9 times, up to 32 min each | F4 |
| A finished, green worker could not land and was merged by hand | 5 tasks (A, B4, B-fix, C, C-fix) | F2, F12, F13, F14 |
| A worker's question could not be answered on its card | 3 cards | F10, F11 |
| A land left the lead's folder silently reverting what it had just landed | once; caught by the lead | F1 |
| A reviewer could not see, run or measure what it reviewed | every review (5) | F15 |
| A reviewer's findings were lost at its budget stop | once (C review, 11.7M tokens) | F12, F15 |
| The person stopped the lead's turn by accident | twice | F8 |

## 2. Rules for this run

- Harness rules 1–20 apply (`AGENTS.md`). In particular: never `cargo fmt`, tests never reach a real CLI, and no
  new field on `Harness` or `SessionView`. Anything keyed by session or task id lists every holder and every
  enumerator in its commit.
- Every fix gets a test that fails before the fix: the M3.5 lead's strongest lesson was that a test written
  beside a change tends to freeze the change. Write the failing case first, from the run's evidence.
- A change to a screen runs relay Tier V on its entries and adds a probe entry for the new state. The workers
  entries (`workers-*`) and the card entries are named in each stage below.
- Each stage ends with the full gate (`docs/99-build/gate.sh cu post`), log read, build again.
- Nothing is pushed without the owner's OK.

## 3. The fixes

Each item says what happened, the cause in code where it is known, the fix, and the test.

### F1 · One land at a time per folder, and a land never writes over what it did not apply (safety)

**Happened.** After `task_land` committed the Phase A P1 fix (`a9916a6`), the lead folder held
`scripts/tenx/check-guide.mjs` at its pre-fix blob as an uncommitted change (L6; §13 item 14). The lead caught
it before merging Phase B. A `git commit -a` would have reverted the fix silently.

**Cause (likely).** The lead called `task_land` twice: the first call was waiting on the "Run this command?" card
for the project check, and the lead took the silence for a failure (§13 item 12). Nothing serialises lands on
one root: `land_tasks` (`crates/baaz/src/orchestra/worker_work.rs:388-422`) calls `land_skipping` directly, and
`baaz-core/src/land.rs` holds no lock. One land committed (`Landed::commit`). The other, refused or failing,
ran `put_back` (`land.rs`). `put_back` restores paths with `checkout HEAD --` or `without_change` against the
state *before its own replay*, which can rewrite a path the first land had just committed.

**Fix.**
- One land per root at a time (a per-root lock around `land_skipping`). A second `task_land` for a task
  already landing answers `already landing: waiting for <what>` instead of starting again.
- `put_back` never writes a path whose `HEAD` blob changed since its replay began; it leaves the path and
  reports it.
- Every land result lists the paths it wrote, and ends by checking that `git status --porcelain` holds no path
  it touched that it did not intend to leave.

**Test.** Two concurrent `land_skipping` calls for the same item on a temp repo; a second call while the first
waits on a check that blocks; after both, the working tree is clean and `HEAD` has the change exactly once.

### F2 · Land changes of any size, and archive only after landing

**Happened.** `task_land` refused the B-fix worker: "git output exceeded the read limit" (176 baseline PNGs plus 93
screenshots, 284 files) (L12; §13 item 22). The worktree had already been archived, so a refused land had removed
it; the branch survived.

**Cause.** `land_skipping` archives the worktree first (`land.rs:280-283`), then reads the whole
`git diff --binary` into memory (`land.rs:291-296`) through `run_git_bytes`, whose output reader truncates and
fails (`git_ops.rs:284-285`).

**Fix.** Write the diff to a temp file and pass it to `git apply` by path, or land binary paths by blob with
`update-index`, as `Landed::commit_on` already does. Archive the worktree only after the land commits. A refusal
names the limit and the size.

**Test.** A worker branch with 300 binary files over the old limit lands. A land refused for a conflict leaves the
worktree in place.

### F3 · Say when Baaz is waiting for the person, and ask once

**Happened.** The first `delegate` waited on the person agreeing to the project's setup and said only `queued`,
which the tool calls "not a stall" (§13 item 8; L2). Later `task_land` waited 20 minutes on the project-check
card while the lead saw only "Landing…" (§13 item 12).

**Fix.**
- A `waiting_for_you: <the step>` state in the results of `delegate`, `task_land` and `task_status`.
- One card per command: a second request for a command already on a card joins it.
- At the first `delegate` in a project, ask for the setup and the check together.

**Test.** `delegate` and `task_land` with an unanswered agreement both return the waiting state. Two lands
needing the same check show one card.

### F4 · Wake the lead when any task reports, not only when all have settled

**Happened.** The lead slept beside finished work nine times: the A review, the B review, the D/E review, the
D/E fix worker (32 min), the C fix worker and others. Each time the person had to prompt it (§13 items 9 and 9b).
This was the run's biggest cost in wall-clock time.

**Cause.** `task_settled` (`crates/baaz/src/orchestra/reports.rs:166-208`) wakes the lead only when the task is
urgent (needs you, failed, stopped without reporting) or when *all* the lead's tasks have settled:
`let wake = (urgent || all_settled)`. With a long writer still running, a finished review never wakes it.

**Fix.** Wake the lead whenever a task reports, passes or fails, with one wake per settle burst (a short debounce
so three tasks settling together give one wake). The wake message names what settled and what is still running.
Keep `all_settled` as the moment the wake says "nothing else is running".

**Test.** A lead with one long-running writer and one reviewer that reports: the lead is woken by the review.
Three tasks settling within the debounce give one wake.

### F5 · A worker's messages reach its lead while the lead waits on a card

**Happened.** Five messages from the D/E worker sat "Sent, not read yet" while the lead's turn was blocked on a
card for the person (§13 item 18).

**Fix.** Messages from a lead's own workers are delivered into a turn that is waiting on a card. Otherwise, a
lead's turn does not block on a worker's card at all: the card belongs to the worker.

**Test.** A lead turn waiting on a worker's question card receives a later `task_send` from another worker.

### F6 · Questions: the lead answers its own worker's question, and every card can be answered

**Happened.** Three things kept cards from being answered:

- A worker's question addressed to the lead reached the person instead. The person's answer went to the
  worker, never to the lead, which is the one that acts on it (§13 item 1; L8).
- On a Codex worker, once the lead had answered with `task_send`, Skip on the card gave "Codex couldn't do
  that". The task stayed needs_you, and the worker could not call `report` (§13 item 19).
- Continue drops typed text (§13 item 5). The "Other…" answer is an `AXButton`, not a text field, so neither a
  screen reader nor automation can type an answer (§13 item 16).

**Fix.**
- A question that asks for an amend, a scope change or anything the lead decides goes to the lead as a message.
  A question that needs the person reaches the lead with the person's answer attached.
- A lead's `task_send` that answers an open escalation resolves it. Skip always resolves the card. An open card
  never bars `report`.
- Continue sends the typed text as `other` whether or not an option is ticked (`session/questions.rs:226-247`).
  Check `answer_provider_question` for the same gap.
- "Other…" becomes a real text field with an accessibility role and label (rule 15).

**Test.**
- A worker's amend question becomes a message to the lead.
- `task_send` clears the open escalation, and `report` succeeds after Skip.
- Continue with typed text and no ticked option delivers the text, on the button's path.
- An accessibility test finds a text field in the card.
- Tier V: `workers-needs-you` and a new `worker-question-typed` entry.

### F7 · Budgets that fit a phase, that warn, and that keep the work

**Happened.**
- Tokens: A ran to 8.9M against 2M, and B4 to 47.5M against a 5M cap, overshooting ninefold before the stop.
  Phase C and the C fix hit the 180-minute ceiling with good work uncommitted (§13 items 3, 3b, 13; L7, L13).
- The C reviewer used 11.7M and was stopped before reporting, losing its findings (§13 item 27; L15).
- The lead cut B4 at 141 of 180 minutes to save the by-eye round, which is scope shaped by a cap (§13 item 13).

**Cause.** Both providers' `tokens_in` include cached input (Codex `fold.rs:2450`, Claude Code `fold.rs:1295-1297`),
and `charge_turn` (`baaz-core/src/db/tasks.rs:23`) sums it. The charge lands only at turn end, and `stall_tick`
(`orchestra/stalls.rs:40-44`) compares after the fact. The default and cap (`tasks.rs:188`, `goals.rs:459-463`)
are guesses.

**Fix.**
- Budget on uncached input plus output, or weight cache reads at their price.
- Charge from the provider's running counts during the turn.
- At 50% and 80% of either limit, tell the worker and the lead: the worker can commit what it has, and the lead
  can raise the limit.
- At the limit, ask the worker for its report before stopping, with a short grace window. A reviewer's stop
  captures its last assistant turn as the report.
- Let the lead and the person raise a task's limits (`amend.budget`). Set the default and cap from what M3.5
  measured: a phase used 3–10M uncached tokens and 2–4 hours. Allow up to 6 hours on a subscription.

**Test.**
- A turn with 90% cache reads is charged mostly as cache.
- The 80% warning fires mid-turn.
- A worker at its limit commits and reports in the grace window.
- A stopped reviewer's last turn becomes its report.
- `amend.budget` raises a stopped task's limit and resumes it.

### F8 · A stopped task's work stays reachable; a task merged outside Baaz can be closed

**Happened.**
- A writer stopped at its budget, with its check green, could never pass, land or release its `after` chain
  (§13 item 6; L5).
- Five tasks were merged by hand. Each then stayed "Needs you" for good, its worktree locked, with nothing to
  dismiss it (§13 item 10).
- The summary read "13 of 41 criteria met" because every review criterion counts as "Not proven, nothing checks
  it" (§13 item 26).

**Cause.** The stall verdict replaces the judged verdict (`stalls.rs:40-44`). `task_land_unproven` needs commits
in the verdict (`orchestra/landing.rs:80-84`), and `task_land` needs `Passed` (`worker_work.rs:406`).

**Fix.**
- A budget or time stop keeps the judged verdict beside the stop reason.
- The card offers "Take the work as it is" (the person's yes, as an unproven land; it counts as passed for the
  `after` chain) and "Give it more" (F7).
- A third action, "Merged outside Baaz", is for the lead (a tool) and the person (the card). It checks that the
  branch tip is an ancestor of the root's `HEAD`, then closes the task and releases its worktree.
- Review criteria get their own state: judged by the reviewer, accepted by the lead. Closed tasks drop out of
  the tally.

**Test.**
- A budget-stopped task with commits can be landed unproven and releases its chain.
- "Merged outside Baaz" refuses when the tip is not merged, and closes the task when it is.
- The tally counts a passed review as met.
- Tier V: `workers-block`, `workers-summary` and a new `worker-stopped-budget` entry.

### F9 · Scope that follows the person's approvals and the plan

**Happened.** Scope rules blocked finished, green work four times:

- Files the person approved were still out of scope. The card then showed every criterion as "Not met by the
  check" although the check had passed (§13 item 2; L3).
- Scope lists were narrower than the plan row they encoded (L9, twice).
- A worker told to build on another task's branch merged it and was refused, because the merged files fall
  outside its scope (§13 item 29).

**Fix.**
- When the person's answer approves named files, add them to the scope (`amend.scope`), and say so.
- A scope-only refusal shows as just that, with the criteria left as the check left them.
- The scope diff runs from the task's starting point, plus any branch the brief names as a base. Files whose
  content equals a named base branch are not counted.
- `delegate` warns when a scope list omits a path that the brief's own plan row names.

**Test.**
- An approval adds the files to scope.
- A scope-only refusal keeps "Met by the check" on the criteria.
- A worker that merges its declared base branch passes scope.

### F10 · Reviewers can see, run and measure what they review

**Happened.** Every review needed a workaround (§13 items 4 and 25; L4, L11):

- The A reviewer opened in the project folder, which still held the pre-change code. It could not diff the
  work.
- A reviewer can't run the proofs the writer claims.
- The C reviewer's `browser_emulate` and `browser_run` were refused: "approval policy is never".
- `session_read` returns a stranded reviewer's brief, not its findings (L15).

**Cause.** `place_for` (`baaz-core/src/tasks.rs:399-408`) puts a reviewer in the writer's worktree only when it is
chained `after` it. Reviewers run Read-only with Bash and the terminal denied, and browser scripts count as
writes.

**Fix.**
- A reviewer opens on the reviewed branch whenever its brief names a writer's task or branch.
- Baaz puts the base-to-tip diff, the commit list and the changed files' base versions in front of the reviewer
  as inputs.
- Baaz runs the task's check, plus any commands the brief names as proofs, in the reviewed worktree, and gives
  the reviewer the output.
- `browser_emulate` and read-only page scripts join the reviewer's set: they change nothing on disk.
- `session_read` returns the last assistant turns, not the brief.

**Test.**
- A reviewer delegated without `after`, but naming a writer's task, opens in that worktree with the diff as an
  input.
- A proof command's output reaches the reviewer.
- A reviewer's `browser_emulate` is allowed.
- `session_read` on a stopped session returns its last turn.

### F11 · Worktrees carry what the brief needs

**Happened.**
- Acme's approved reference screens are git-ignored JPGs, so no worker had them (§13 item 7; L1). The skip
  list named all 49 among 13,224 skipped paths.
- Workers in separate worktrees each took the "next free" owner-question number from their own copy, so two
  workers both used 34 (§13 item 23).

**Fix.**
- Summarise skipped files by reason, and warn when a skipped path is named in the brief or the project's docs.
- Let `.baaz` mark ignored paths that every worktree needs: `copy` or `link`, plan 100 §4.
- At land time, flag a new heading or table row number that two branches both add to the same file.

**Test.**
- A brief that names an ignored file gets a warning.
- A `.baaz` `link` puts the file in the worktree.
- Two branches adding row 34 to one file are flagged at land.

### F12 · The composer and the sidebar stay where the person expects

**Happened.**
- The Send button becomes Stop in the same place once a turn starts. Twice the person pressed Send just as the
  lead started a turn, and stopped it (§13 items 15 and 15b).
- The workers list cut off its newest row at 13 or more workers (§13 item 20).
- The sidebar reordered under the pointer and opened the wrong session (§13 item 21).
- The question card moved while the person answered it, so one click ticked the wrong option (§13 items 17 and
  28).
- The "waiting for you" banner and five "Sent, not read yet" rows covered the card (§13 item 17).
- A failure notice ("Claude Code couldn't do that") said neither what was tried nor why (§13 item 24).
- A goal offer misread a plain statement ("has passed") as a condition (§13 item 11).

**Fix.**
- Send stays Send and queues while the session is busy, as Enter already does. Stop is its own button, and on a
  lead with running workers it asks first.
- The workers list scrolls to its last row.
- The sidebar holds its order while the pointer is over it.
- The waiting banner opens the card, or a sheet with it. Queued rows collapse into one count. "Needs you" lists
  the questions themselves.
- A failure notice names the action and the cause.
- The goal offer does not fire on a past-tense statement.

**Test.** Tier V before and after on:

- `workers-sidebar`, `workers-pane` and `workers-needs-you`;
- new entries `composer-busy-send`, `workers-many` (14 rows) and `card-under-banner`;
- `steer-mid-turn`.

Interaction tests:

- Send while busy queues the message.
- Stop with running workers asks first.

## 4. Project-side, not Baaz

These came up in the run but are fixed in Acme's own files, which belong to the owner. Tell the owner;
don't change them from this run:

- `.baaz/setup.sh` creates each worker's database but never migrates it, so 8 tests fail with 500 errors in every
  worktree (L10). Add `php artisan migrate --env=testing --force` after creating the database.
- After any rebuild in a worker's worktree, run `php artisan view:clear && php artisan config:clear` before
  trusting a test result (L14).

Plan 100 §4 should give a `setup` example that migrates, so other projects don't repeat this.

## 5. Stages

Ordered by what blocks a run, safety first. Each stage is one branch, one gate and one merge.

| Stage | Items | Why this order | Tier V |
|---|---|---|---|
| 1 · Safety | F1, F2, F3 | A land must never revert work, and must never be retried blind | none (no screen) |
| 2 · Budgets and stopped work | F7, F8 | Five hand merges; nothing finishes without this | `workers-block`, `workers-summary`, new `worker-stopped-budget` |
| 3 · The lead stays awake and answerable | F4, F5, F6 | Nine idle waits and three unanswerable cards | `workers-needs-you`, new `worker-question-typed` |
| 4 · Reviewers | F10 | Every review needed a workaround | none beyond the transcript entries |
| 5 · Scope and worktree contents | F9, F11 | Wasted rounds, not blockers once Stage 2 lands | none |
| 6 · Screens | F12 | Accidental stops and misclicks; needs the earlier states to exist | new `composer-busy-send`, `workers-many`, `card-under-banner` |

Stages 4 and 5 are independent of each other and can run side by side after Stage 3. Stage 6 waits for Stages 2
and 3, because it draws their new states.

**Done when.** A rerun of an Acme-sized milestone with the same lead prompt needs the person only for
decisions the lead escalates, with:

- no hand merges;
- no prompts to wake the lead;
- no card that can't be answered on its own surface.

Measure it on the next milestone (M4) and record the counts against §1's table.

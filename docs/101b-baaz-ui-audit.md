# 101b · Baaz UI audit after the M3.5 run (24 Dec 2026)

There are two passes:
- **Live:** I drove the installed Baaz as a user during the Acme owner round. One lead had 24 workers.
  Clicks went through accessibility, in the background.
- **Captures:** a design-engineer review of about 45 checked-in captures in `design/baseline/` (orchestration,
  cards, transcript, sidebar, composer, right pane, settings sample, palette, dialog). The captures predate
  v0.7.46's transcript type change and the always-shown "Needs you" row, so neither is reported.

Both full write-ups are in §3 and §4. File:line references marked *unverified* are guesses from labels. Two
claims were spot-checked in code:
- the banner band has no background (`session/render.rs:1927-1934`);
- the two approval footers order their buttons in reverse (`aui transcript/approval.rs:315-344` against
  `:544-566`).

This is **Stage 7 of plan 101**. It follows the plan's §0 done-test and stop conditions. It runs after Stage 6,
because several items share code with F12. An item already covered by an earlier stage is marked, and is not
built twice.

## 1. Ranked list

| # | Finding | Sev | Where | Overlaps |
|---|---|---|---|---|
| 1 | The banner band between the transcript and the composer has no background: replies, the jump pill and the billing banner overlap through it, and it covers a card's Continue button | P1 | `session/render.rs:1927-1934`, `:222-240` | F12 "buried card" |
| 2 | The two approval footers order their buttons in reverse ("Once · Always here · Deny" against "Deny · Always allow · Allow"), so a learned "rightmost approves" lands on Deny | P1 | `aui approval.rs:315-344` vs `:544-566` | — |
| 3 | The workers block takes over the conversation: no height cap (the 13+ cut-off), about 45% of the column at 24 rows, sorted by creation so the running tasks sit below the fold, and unaligned columns | P1 | `aui workers.rs:192-235` | F12 "workers list" |
| 4 | Counts and verdicts contradict: "9 needs you" in the summary, 3 on the sidebar's Needs you, "3 running" on the lead row and "2 working" in the summary; "3 passed" next to criteria marked "Yours to judge" | P1 | `aui workers.rs:347-355` | V1 wording |
| 5 | "Needs you" never clears: five tasks merged by hand days ago are still amber, and the list doesn't fold settled rows | P1 | workers list | F8 "Merged outside Baaz" |
| 6 | Sidebar workers: a flat list of 20+ truncated rows, not folded under their lead; every child shows the same spinner whatever its state; the worker that needs you gets no dot; the selection doesn't follow the open worker; one worker is listed twice under two names | P1 | `sidebar.rs:488` `split_workers` (unverified) | — |
| 7 | A worker's own screen has no task context: only its title and branch show, with no brief, budget used, criteria, scope, status or way back to the lead | P1 | worker session header | V4 "Screens" row |
| 8 | Two pending cards each draw a white primary and an amber border; the status line names only the approval; Stop shows while the turn waits on the person; a busy session gives no visible way to queue a typed message | P1 | cards, composer | F12 Send/Stop |
| 9 | A card's "Other…" is a button styled as a text field | P1 | `aui question.rs:480-493` | F6 |
| 10 | A card moves under the pointer while it is answered; an option press landed on "Jump to latest", twice | P1 | transcript scroll and card | F12 |
| 11 | A sidebar hover card stays on screen over the Settings page after navigating | P1 | sidebar peek | — |
| 12 | Markdown shows raw in a collapsed "From your lead" row (`# …`, `**…**`) | P2 | message preview row | — |
| 13 | The workers summary line is truncated at its most useful number ("2 worki…"); the statuses ("Finished, not checked", "Stopped 0m") and the unlabelled time column are unclear | P2 | `aui workers.rs` | — |
| 14 | Two live-status rows show at once ("Messaging a worker +1 earlier 0.3 s" and "Messaging a worker… 37.0 s") | P2 | turn status row | — |
| 15 | The Tasks pane lists raw "cd /Users/…" commands truncated before the useful part, and an old "exited 1" stays red | P2 | Tasks pane | — |
| 16 | Model and effort labels differ between sessions ("Opus 5 · Default" against "Opus · High"); the composer placeholder is cryptic and varies by provider | P2 | `session/commands.rs:579-580` | — |
| 17 | Settings has no orchestration section: worker budgets, the time limit, and who answers a worker's question can't be seen or set | P2 | Settings | F7 defaults |
| 18 | Pressing "Needs you" in the sidebar visibly did nothing (an accessibility press; confirm with a real click), and the Needs-you filter loses context | P2 | sidebar | — |
| 19 | Stray "Preview" chips among actions; the goal strip has a second Stop, a lower-case objective, and an icon slot that empties when met | P2 | workers and goal strips | — |
| 20 | An orphaned rule preview under the approval buttons; key-hint glyphs render as odd symbols; the edit approval uses the terminal icon and nests three boxes | P2 | approval cards | — |
| 21 | Menu items look disabled; toggles show no off state; slivers of rows show through | P2 | menus | — |
| 22 | Diff hunks are clipped at both edges in the Changes pane | P2 | right pane | — |
| 23 | Turn gaps are uneven; markdown tables are heavier than the prose; a progress bar shows "120%" | P2 | transcript | — |
| 24 | Hovering a sidebar row truncates its title further; the "1 page" badges and five header icons are unlabelled; the account footer truncates the email | P2 | sidebar, header | — |
| 25 | Provider names appear in Settings › General copy (rule 14) | P2 | settings | — |
| 26 | A lead's workers can't be folded: they nest under the lead (`nest_workers`, `sidebar.rs:506`), but only a whole project folds (`group.folded`, `:448`). One lead with 24 workers pushes every other session off the sidebar, and many leads would bury it (the owner, 24 Dec) | P1 | `sidebar.rs:488-530` | item 6 |
| 27 | The sidebar's loading spinner is janky: it stutters, stops, then starts again after a short gap (the owner, 24 Dec) | P1 | `aui-motion/src/looping.rs` | — |
| 28 | Baaz stops repainting in the background: while the person used another app, a capture showed a stale frame for minutes (an old hover card, an empty composer that held text), though the accessibility tree had changed | P2 | window drawing while inactive | S3 |
| 29 | Answering a card while the lead works picks the wrong option. The transcript grows under the card, so a press lands on the row that has moved under it: option 2 got selected, then option 3, before option 1 held (24 Dec, two wrong answers in one card). One wrong Continue would have reverted the owner's approved Tamil | P0 | card and transcript scroll | F12, C2, item 10 |
| 30 | "Claude Code couldn't do that." shows as a red banner over the composer with no cause, no action that failed, and no next step | P1 | composer error banner | F12 failure notices |
| 31 | A worker that finished well still shows its exploratory commands as red "✕ Ran … exit 1" rows at the top of its last turn. A person reads the run as failing | P2 | transcript tool rows | — |
| 32 | A command the session left running is missing from the Tasks pane. A serial Pest run the lead had started was still going 32 minutes later, holding the shared test database, through a finished turn and two Stops. Tasks listed six other commands and not this one, so a person can neither see it nor stop it (24 Dec) | P1 | Tasks pane; turn end and Stop | item 15 |
| 33 | Pressing Stop marks the running command as a red failure, and shows the provider's internal text: "The user doesn't want to proceed with this tool use. The tool use was rejected (eg. i…". The person stopped the turn; nothing was rejected and nothing failed. "Stopped" is already on the line below | P2 | transcript tool rows after Stop | item 31 |
| 34 | The composer can't be edited through accessibility once it holds text. The first write lands; after that, replacing the text, inserting at the caret and select-all all report success and change nothing. Someone using dictation or a switch control can't correct a draft. While a turn runs there is also no button that queues the draft, only Stop, so the message can't be sent without a keyboard | P1 | composer text area (`AXValue`, `AXSelectedText`) | item 8 |
| 35 | After Stop, the model label changed from "Opus 5" to "Opus 5 · 1M" and the context ring emptied, though nobody changed the model. It reads as if the session had switched model or lost its context | P2 | composer footer | item 16 |
| 36 | A question card can't be seen whole while the workers panel is open. The panel is pinned over the lower part of the transcript and leaves about 130 px for a card of about 250 px at an 868 px window height, so the chosen option and Continue are never on screen together, and "Jump to latest" covers part of the card too. The person has to scroll the choice away to press Continue, so they can't check it as they confirm (24 Dec) | P1 | transcript and pinned "workers" panel | items 10, 29 |

## 2. How Stage 7 runs

- **Find the cause first.** Items 1–11 are P1. For each, record the cause in code in `docs/101-status.md`
  before changing it. Stop on any item whose cause can't be found.
- **Visual changes:**
  - Each visual change takes a Tier V before/after on its named entries: `workers-block`, `workers-needs-you`,
    `workers-summary`, `workers-pane`, `sidebar-*`, `approval-*`, `plan-approval-card`, `jump-pill*`,
    `goal-*`, `right-changes*`, `settings-general`.
  - Add `workers-many` (24 rows, mixed states), `card-under-banner` and `sidebar-workers-nested`.
  - Library changes go through agentic-ui's own gate (`cargo test -p aui -p aui-tokens`,
    `scripts/gallery-baseline.py`), with a new tag and a pin (AGENTS.md).
- **Approval order (item 2).** Pick one order for every approval surface: the primary on the right, Deny far
  left. Add `approval_buttons_share_one_order` in aui.
- **Counts (item 4).** One function computes the counts that every surface shows. Add
  `every_surface_shows_the_same_counts`.
- **Item 26: fold a lead with its workers.**
  - A lead row with workers gets a disclosure chevron.
  - When folded, the row carries one compact summary: the number running and the number needing you.
  - A worker that needs the person stays visible while folded: lift its row out, or badge the lead.
  - A lead folds by itself once all its workers have settled.
  - The fold state persists per lead, through the sidebar's state owner (not `Harness`, rule 9).
  - The arrow keys fold and unfold. The row's tree role reports expanded or collapsed (rule 15).
  - Tests: `a_lead_folds_its_workers`, `a_needs_you_worker_shows_while_its_lead_is_folded`,
    `a_settled_lead_folds_itself`.
  - Tier V: new `sidebar-lead-folded` and `sidebar-lead-expanded`.
- **Item 27: the spinner.** Three likely causes, to confirm in this order and record:
  1. The loop wakes every 33 ms (`SMOOTH_TICK`, `looping.rs:24`), which is 30 fps on a 120 Hz display. Use the
     display's frame (`request_animation_frame`) while a spinner is on screen.
  2. A loop restarts at phase 0 whenever its element is mounted again (`LoopEpoch`, `looping.rs:74`). The
     sidebar rebuilds its rows as statuses change, so the arc snaps back. Key the epoch by session id, or use
     one shared clock (`synced`) for every spinner.
  3. Loops in one view share one pending wake (`PENDING`, `looping.rs:81`, `wake_after` `:156`). If a wake is
     dropped without a redraw, the entry stays and no loop in that view schedules again until something else
     repaints: the stop-then-restart gap.

  Tests:
  - `a_spinner_keeps_its_phase_when_the_sidebar_rebuilds`;
  - `a_dropped_wake_does_not_stall_the_view`;
  - a `--bench` frame-interval budget for a sidebar with 3 running rows: no gap over 50 ms.
- **Item 28: background drawing.** Find out whether gpui skips frames for an occluded or inactive window, and
  whether the a11y tree and the drawn frame can disagree. Fix only if a person can see the stale frame on
  return. Otherwise record it as a capture-tool limit.
- **Item 29 is the one P0.** While a card waits on the person, the transcript above it must not move it. Pin the
  card's position: new rows insert above the viewport, or the card leaves the scrolling transcript. Each option
  keeps a stable element id, so a press acts on the option the person saw.
  Test: `a_card_option_press_survives_transcript_growth`, which appends rows between the press's hit-test and
  its dispatch.
- **Stop for the owner on any choice of visual direction** this list does not settle, e.g. where the workers
  list should live once it is capped. Leave the item open, with the options shown as captures.

## 3. Live walk (full notes)


Driven like a user through background accessibility clicks. Window 1388×868. Lead session with 24 workers.

### Orchestration surfaces
- **W1 · The workers list takes over the conversation.** A 24-row table sits between the transcript and the
  composer, taking ~45% of the column's height. The lead's actual answer scrolls away above it. It is sorted
  by creation, so the 2–3 tasks that are running now sit at the bottom, below the scroll. Stale rows from
  two days ago sit at the top.
- **W2 · The summary line is truncated at its most useful number.** It reads "9 needs you · 2 stopped · 3
  finished, not checked · 6 landed · 2 passed · 2 worki…": the running count is cut off.
- **W3 · Counts disagree.** The workers summary says "9 needs you" and "2 working", the sidebar's Needs you says
  3, and the lead's sidebar row says "3 running". Four places, three answers.
- **W4 · "Needs you" never clears.** Five tasks merged by hand days ago still show amber Needs you. The badge has
  lost its meaning: the person learns to ignore it (plan 101 F8 adds the means to close them; the list also
  needs to fold settled-but-stale rows).
- **W5 · Statuses and the time column are unclear.** The statuses include "Finished, not checked", "Stopped 0m",
  and "Stopped" with no time. The column holds "16m", "2h 42m" and "1h 39m", unlabelled. Is that time
  worked, time since, or time left?
- **W6 · Two live-status rows at once.** "Messaging a worker +1 earlier 0.3 s" and, below it, "Messaging a
  worker… 37.0 s" show at the same time.
- **W7 · Pressing "Needs you" in the sidebar visibly does nothing.** No view opens, and the row is not selected.
  Seen via an accessibility press; confirm with a real click.
- **W8 · A worker session has no task context.** Its header shows the title and the branch only. Nothing shows
  the task's brief, budget used, criteria, scope, status or a way back to the lead. Everything that decides
  whether the worker passes is invisible on the worker's own screen.
- **W9 · Markdown shows raw in collapsed lead messages.** "From your lead · # Fold the trip plan's…" and
  "…: **English "More", Tamil "மேலும்"**." show the `#` and `**` characters.

### Cards and the composer (adds to plan 101 F6/F12)
- **C1 · Continue sits under the banner.** On the lead's question card, the "Claude Code is waiting for you"
  banner and the workers list cover the card's Continue button. Continue was pressable only through
  accessibility, at y=370, under the list.
- **C2 · The card moves while it is answered.** An option press landed on "Jump to latest" after the transcript
  scrolled under the card. This happened twice today.
- **C3 · A busy session offers no visible way to queue a message.** Send becomes Stop. The placeholder says
  "↵ queues for the next turn", but Return reaches the field only with keyboard focus. A draft typed while the
  lead works sits until the turn ends.

### Sidebar and chrome
- **S1 · The worker list is flat.** 20+ worker sessions are listed as flat rows under the project, each
  truncated ("Fold Trip Commands on M…", "M3.5 Calm Phase C Rev… 1 page"). They are not grouped or folded
  under their lead. The coloured dots (amber, blue) and spinners have no legend.
- **S2 · Hovering a row truncates its title further.** Hover adds "now ···" or "3 running 1 page ···" over the
  title, leaving "M3.5 Calm Impl" or "Fold Trip Commands on M".
- **S3 · The hover peek stays up after navigating.** A sidebar hover card ("Fold Trip Commands on Mobile",
  branch, folder) stayed on screen over the Settings page after Settings opened. It covered the settings
  content.
- **S4 · "1 page" badges on rows are unexplained.** The header's "1 page" button is unexplained too.
- **S5 · Five header icons have no visible labels** (branch, folder, globe, terminal, more). The account row at
  the bottom is truncated to "bharani91…".
- **S6 · The Tasks pane lists raw commands.** Each row is "cd ~…" truncated before the useful
  part. A row should show what the command is (the server and port, the test run) and its folder. An old
  "exited 1" stays in red.

### Consistency
- **K1 · Model and effort labels differ between sessions.** The lead's composer shows "Opus 5 · Default" and a
  worker's shows "Opus · High". The same model is named two ways, and "Default" doesn't say what it defaults.
- **K2 · Settings has no orchestration section.** Worker budgets, the default time limit, and who answers a
  worker's question can't be seen or set anywhere a person would look.

## 4. Capture review (full notes)


Reviewer: design-engineer pass over the checked-in probe captures (1440×900). The captures are about a week old. I did not
count the v0.7.46 transcript type change or the always-shown "Needs you" row as bugs. Fixture content (titles like
`synthetic-plan-approval.jsonl`, "echo:" replies, a Muse dialog over a Claude account) was ignored too, except where
the layout itself is the problem.

All paths are under `~/Projects/harness/design/baseline/<entry>/shot.png`.

### What I looked at

- **Orchestration (all):** workers-block, workers-block-cost, workers-needs-you, workers-summary, workers-sidebar,
  workers-pane, right-maximised-worker. (`workers-summary-folded` is listed in AGENTS.md but has no baseline folder.)
- **Goals:** goal-running, goal-met, goal-offer.
- **Cards:** plan-approval-card, approval-edit, approval-vocabulary, acp-approval, steer-mid-turn.
- **Shell and transcript:** signed-in, shell-populated, shell-populated-light, transcript-full, transcript-full-top,
  transcript-full-mid, jump-pill-plan-banner, child-lost-banner.
- **Composer:** composer-menu-model, composer-codex.
- **Sidebar:** sidebar-needs-you, sidebar-row-menu, menu.
- **Right pane:** right-changes-full, pane-show-tasks, right-pr-details, terminal-dock.
- **Settings:** settings-general, settings-providers, settings-usage.
- **Other:** palette-populated, dialog, connect-first-run.

Not looked at: browse-\*, skills-\*, desktop/CU, most settings-\*, the light variants apart from shell-populated-light,
and field-\*.

---

### A. Orchestration surfaces (highest priority)

### A1. Floating banners let the transcript show through, and they cover the cards. P1
- **Entries:** transcript-full-mid, jump-pill-plan-banner (also seen live with the waiting banner).
- **What I see:**
  - The "Muse is waiting for you." banner sits about 8 px above the composer. Transcript content scrolls *through* that
    gap: `$ echo hi && ls … live` shows between the banner and the composer in transcript-full-mid.
  - In jump-pill-plan-banner it is worse. The billing banner wraps to two lines, `muse-spark-1.3 · 2.3 s` bleeds under
    it, and the "Jump to latest" pill sits right on top of the body line ("docs/02-app.md").
- **Why it matters:** three layers (prose, pill, banner) overlap with no backdrop. It reads as broken. It is also the
  mechanism behind the known bug where a card is buried under the waiting banner plus the queued "Sent, not read yet"
  rows: the band stacks upward over the transcript instead of taking room from it.
- **Fix direction:**
  - Make the band above the composer one solid region, `bg = surface`, padding included, so nothing scrolls under it.
  - Reserve its height in the list's bottom inset, so the last card can always scroll fully clear of it.
  - Hide the jump pill whenever any banner is up. It already hides for waiting-on-you, but not for the billing banner.
- **Source:**
  - `crates/baaz/src/session/render.rs:1927-1934`: the `render_needs_you` wrapper is a bare `div().pb(SP_3)` with no
    background.
  - `render.rs:222-240`: `render_jump_pill` is lifted by `stack_h`, but hides only on `waiting_on_you`.
  - Queued rows: `render.rs:80-91`.

### A2. Workers block: columns don't align, and there is no height limit. P1
- **Entries:** workers-block, workers-needs-you, workers-block-cost.
- **What I see:**
  - Provider, state and elapsed are separate `flex_none` text runs after a `flex_1` title, so they float right
    together. "Claude Code Passed 6m" and "Codex Needs you Use baaz/session_search? · 3m" do not line up in any
    column.
  - In workers-needs-you the question text is jammed into the elapsed slot.
  - The body is an unbounded `v_flex` with no max height and no scroll. That is the known cut-off of the last row at
    13+ workers: the block grows up into the transcript, and the composer band clips it.
- **Why it matters:** this is the lead's dashboard. A person scanning for "who needs me" must read every row end to end.
- **Fix direction:**
  - Use fixed-width trailing columns: state about 84 px, elapsed about 40 px, provider as a muted mark.
  - Move the pending question to a second line under the title, in caption weight.
  - Cap the open body at about 6 rows (`max_h(6 × H_MD)`) with an internal scroll. Pin needs-you rows to the top.
- **Source:** `~/Projects/agentic-ui/crates/aui/src/transcript/workers.rs:192-235` (row build; no `max_h` anywhere in the
  file).

### A3. The sidebar's worker children don't show their state, and selection doesn't follow the open worker. P1
- **Entries:** workers-block, workers-needs-you, workers-summary, workers-pane, right-maximised-worker.
- **What I see:**
  - The nested children ("Write 15 questions", "Review them", "Import the approved ones") all show the *same* idle
    spinner ring. That holds when the block says Passed / Needs you / Waiting, and in workers-summary when all three
    passed.
  - The worker that needs the person ("Review them") has no warning dot in the sidebar. The rest of the sidebar uses
    the dot for exactly that.
  - In right-maximised-worker the main area shows "Review them", yet the sidebar still highlights the *lead*. The
    child row is not selected.
- **Why it matters:** the sidebar is where people look for attention. Here it says "everything is spinning", which is
  false, and it hides the one row that needs them.
- **Fix direction:**
  - Use the same `mark()` vocabulary the workers block uses: dot for needs-you, spinner only while running, empty slot
    otherwise, and the "Failed" word as on top-level rows.
  - Select the worker row when its transcript is the one shown.
- **Source:** nesting is in `crates/baaz/src/sidebar.rs:488-560` (`split_workers`, `nest_workers`). The child mark comes
  from the row renderer (unverified which state it reads; it looks hard-wired to a running state).

### A4. The same worker is listed twice under two names. P1 (may be partly the fixture)
- **Entries:** workers-pane, right-maximised-worker.
- **What I see:**
  - The worker appears nested under the lead as "Review them".
  - It *also* appears as a top-level row under the harness project as "Review the 15 questions in ques…".
- **Why it matters:** the person cannot tell whether these are two sessions, and they will archive or answer the wrong
  one.
- **Fix direction:**
  - Any session with a lead nests under it. Never list it twice.
  - Show the task title everywhere, with the prompt as a tooltip or subtitle.
- **Source:** `split_workers` keeps a worker as its own row when "its lead is not listed". Check whether the lead id
  passes the `listed` filter in this state (unverified).

### A5. The verdicts contradict each other: "3 passed" while a criterion is "Yours to judge". P1
- **Entry:** workers-summary.
- **What I see:**
  - The workers header reads "3 workers · 3 passed", with a green "Passed" on the chain.
  - Directly above, the criteria card shows "Not proven — nothing checks it" (amber), and "The wording suits Quiz —
    Yours to judge by you", with an attention dot.
  - The tally reads "3 of 5 criteria met". This is the shape of the known "13 of 41 met": the count mixes criteria
    nobody *can* prove with ones that failed.
  - "Yours to judge by you" is redundant.
- **Why it matters:**
  - The person sees green "Passed" and moves on, missing the one judgement that was theirs.
  - "13 of 41 met" reads as failing work when most of the gap is unchecked criteria.
- **Fix direction:**
  - A task with a YourCall criterion is *not* Passed. Show "Needs you" (or "Passed · 1 for you").
  - Split the headline: "3 met · 1 for you · 1 not checked".
  - Drop "by you" when the state is YourCall.
- **Source:** `~/Projects/agentic-ui/crates/aui/src/transcript/workers.rs:347-355` (`criteria_headline`), `:296-305`
  (`proof_words`).

### A6. Two attention cards, two primaries and a third "waiting" line, all on one screen. P1
- **Entries:** shell-populated, workers-\*, goal-\*.
- **What I see:**
  - An approval card (white "Once") and a question card (white "Continue") are both pending. Both carry amber
    borders.
  - Under them sits "Waiting for approval…", which says nothing about the question.
  - The composer then shows a Stop button for a turn that is blocked on the person.
  - With a workers block and a goal strip added, there are four bordered boxes stacked above the composer, plus the
    composer's own border.
- **Why it matters:**
  - It is unclear which card ⏎ answers.
  - The Stop button suggests the agent is busy, when it is waiting on the person.
  - It violates the flat rule of one primary per area and no borders on borders.
- **Fix direction:**
  - Only the *front* pending card gets the primary fill and amber border. The others go quiet, with "1 more waiting".
  - The status line should name the thing ("Waiting for your answer" or "2 things wait for you").
  - While the turn is blocked on the person, show the send arrow with a "Stop turn" item in a menu, or a quieter
    stop. This is the known Send→Stop swap in the same place.
- **Source:** `crates/baaz/src/session/render.rs:1468, 1632` ("Waiting for approval…" chosen for any pending card).

### A7. The question card's "Other…" is a button that looks like a field. P1 (known; confirmed in source)
- **Source:** `~/Projects/agentic-ui/crates/aui/src/transcript/question.rs:480-493`. It has `role(Button)`, a well
  background, `cursor_text()` and a pencil icon, so it looks typeable, but clicking only fires `on_other`.
- **Fix direction:** render a real single-line input inline, with the placeholder "Type your own answer". Focus it on
  click, or on the digit after the last option. ⏎ submits.

### A8. Workers and goal strips carry a bare "Preview" chip. P2
- **Entries:** workers-block, goal-running, goal-offer, settings-providers.
- **What I see:** a grey "Preview" pill floats in the header, or in the bottom-right corner of the goal strip, with no
  explanation.
- **Why it matters:**
  - In a goal row it reads like a *button* ("Preview the result"). On goal-offer it sits next to "Keep going", the
    primary.
- **Fix direction:**
  - Show it once per surface, as a tooltip-bearing tag after the title.
  - Never put it in the action cluster.
- **Source:** `~/Projects/agentic-ui/crates/aui/src/data/pill.rs:67`, `workers.rs:224`.

### A9. Goal strip: lower-case objective, two Stops, and the icon slot empties when met. P2
- **Entries:** goal-running, goal-met.
- **What I see:**
  - The objective "the failing date tests pass" has no label, starts lower case, and reads like a stray fragment.
  - The strip has its own "Pause · Stop" while the composer below has a Stop too, about 60 px apart.
  - In goal-met the spinner slot goes blank, so the text keeps its indent with no icon.
  - The strip touches the composer: a gap of 0–4 px against 8–12 px elsewhere.
- **Fix direction:**
  - Prefix "Goal:", or capitalise.
  - Show a check mark when met.
  - Make the goal's Stop the composer's stop while a goal runs, so there is only one.
  - Add the standard SP_2 gap.

### A10. Workers pane header: the provider is doubled and a text button sits among icons. P2
- **Entries:** workers-pane, right-maximised-worker, composer-codex.
- **What I see:**
  - "Codex · Read-only" plus "Open in centre" as text, next to icon-only maximise and close buttons.
  - The footer reads "Codex · Codex · Default · Read-only": the provider and model share a name. The same happens with
    "ACP agent · ACP agent" (acp-approval).
- **Fix direction:**
  - Hide the model picker label when it equals the provider label.
  - Make "Open in centre" an icon with a tooltip, or move it into the pane's ⋯ menu.

### A11. The lead's worker children get clipped behind the account footer. P2
- **Entry:** workers-sidebar.
- **What I see:** the active lead is the last group. Its first child "Write 15 questions" is half hidden under the
  footer, with no fade or divider. The same happens in child-lost-banner ("Migrate the billing table").
- **Fix direction:**
  - Scroll the active session and its children into view on selection.
  - Add a top hairline or fade on the footer when the content scrolls under it.

### B. Approvals, plans and cards

### B1. Two approval layouts with reversed button order and different words. P1
- **Entries:** approval-vocabulary and shell-populated, against steer-mid-turn.
- **What I see:**
  - The choices path renders **Once · Always here · Deny**, with the primary on the *left*.
  - The built-in path renders **Deny · Always allow · Allow**, with the primary on the *right*.
  - Both are for the same "Run this command?" card.
- **Why it matters:** this is a misclick trap. Muscle memory says "rightmost = approve", and in one layout the rightmost
  button is Deny.
- **Fix direction:**
  - Use one order everywhere: Deny on the left as text, Always here as text, Once as the primary on the far right.
  - Use one vocabulary.
- **Source:** `~/Projects/agentic-ui/crates/aui/src/transcript/approval.rs:315-344` (choices row, pushed in provider
  order), against `:544-566` (built-in footer). Provider order comes from `crates/provider/src/approval.rs:37-39`.

### B2. The rule preview sits orphaned under the buttons. P2
- **Entries:** every approval with "Always here".
- **What I see:** "Always allow in this workspace: echo ..." is right-aligned in mono on its own line *under* the
  button row, with no visual tie to "Always here".
- **Fix direction:** show it as the Always-here button's tooltip, or as a caption line under the command block ("Always
  here allows: `echo …`").
- **Source:** `approval.rs:345-370`.

### B3. Key-hint glyphs render as odd symbols. P2
- **Entries:** all cards.
- **What I see:** "⏎ allow · ⎋ deny" and "⇅ move · ⏎ continue" are in the mono face. The ⏎ and ⎋ glyphs fall back to a
  font where they look like a quill and a ⊘. They read as decoration, not keys.
- **Fix direction:** draw keycaps (as the palette footer already does), or use the UI font with SF Symbols-style glyphs.
- **Source:** `key_hints(...)` in `approval.rs:322-324, 559`.

### B4. Edit approval uses the terminal icon and nests three boxes. P2
- **Entry:** approval-edit.
- **What I see:**
  - "Edit this file?" uses the `>_` shell icon.
  - The path sits in a filled box, and the diff in a second filled box, inside the bordered card.
- **Fix direction:**
  - Use a file or edit icon.
  - Merge the path into the diff header (the Changes pane already does this).

### B5. The composer hint is cryptic and changes between sessions. P2
- **Entries:** shell-populated ("⏎ adds to this turn"), plan-approval-card and approval-edit ("⏎ queues for the next
  turn").
- **What I see:**
  - The placeholder *replaces* "Ask …" with a key glyph and jargon.
  - The two variants depend on provider capability, which is invisible to the person.
- **Fix direction:** "Message Muse — sent when this turn is ready". Keep "Ask …" as the lead, with the timing as a muted
  suffix.
- **Source:** `crates/baaz/src/session/commands.rs:579-580`.

### C. Transcript

### C1. The goal or plan progress shows "120%". P2
- **Entry:** transcript-full-mid.
- **What I see:** the bar is full and the label reads 120%, next to "wrapping up".
- **Note:** this is deliberate (`~/Projects/agentic-ui/crates/aui/src/transcript/item.rs:196-198`), but to a person it
  reads as a bug.
- **Fix direction:** show "100%+" or just "wrapping up", and keep the raw number in the tooltip.

### C2. Gaps between turns are uneven. P2
- **Entry:** transcript-full-mid.
- **What I see:** about 100–120 px of empty space before each user bubble, against 24 px between a reply and a card.
  The page looks half empty and the turn boundaries feel random.
- **Fix direction:** use one turn gap token (about 32–40 px), and do not add a fold row's height when the fold is
  hidden.

### C3. Markdown tables are heavier than the prose. P2
- **Entry:** transcript-full-top.
- **What I see:** the table sits in a filled block with 47 px rows and a bold header. It outweighs the heading above it.
  The code-block header reads "code rust", which is not a label a person would write.
- **Fix direction:**
  - Use hairline rows at body height, a medium-weight header and no fill.
  - Label the code block "Rust" (or show the file name when known).

### D. Sidebar and menus

### D1. Status marks mix three systems. P2
- **Entries:** shell-populated, workers-sidebar.
- **What I see:** amber dots (needs you), grey spinners (running, some of them stuck, as in A3) and a red "Failed"
  word, all in the same column.
- **Fix direction:** use one mark slot: dot, spinner or red dot, with the word in the tooltip. Alternatively, use words
  for all states.

### D2. Menu items look disabled, and toggles show no off state. P2
- **Entries:** sidebar-row-menu, menu.
- **What I see:**
  - Enabled items render in a mid grey, dimmer than the sidebar rows behind them.
  - "Show empty projects" and "Show archived" have no checkbox when off. Only the on state shows a ✓ ("Search all
    projects").
  - The menu's 8 px inset lets slivers of the rows underneath show at its left edge: "S", "I", "C" in sidebar-row-menu,
    and "Rotate the API…" in menu.
- **Fix direction:**
  - Use the fg token for enabled items.
  - Reserve a check column on toggle items.
  - Anchor the menu flush to the sidebar edge, or give it a scrim.

### D3. The Needs-you filter loses context. P2
- **Entry:** sidebar-needs-you.
- **What I see:** the filtered list has no heading or "Clear filter", and its rows do not say what each one needs
  (approval or question). The main area meanwhile says "acme-internal · Pick a session".
- **Fix direction:**
  - Add a header "Needs you · 3", with ✕ to clear.
  - Give each row a caption ("1 approval").
  - Make the empty main state say "3 sessions need you".

### D4. The account footer truncates the email. P2
- **Entries:** signed-in, composer-codex, sidebar-\*.
- **What I see:** "ada@exa… · Claude Max". The email gets cut while the plan label keeps its full width.
- **Fix direction:** truncate the plan first, or move the plan to the tooltip.

### E. Right pane, settings and others

- **E1. Diff hunks run flush to the pane edge (right-changes-full), P2.**
  - The line numbers touch the left border (the first digit is clipped), and code runs off the right edge ("label:
    Shar") with no fade.
  - The file rows above them are inset 12 px.
  - **Fix:** apply the same inset, add a horizontal scroll affordance, or soft-wrap.
- **E2. The Tasks pane has no columns (pane-show-tasks), P2.**
  - State, port, elapsed and Stop are ragged on every row, and Stop shows on only one row, with no reserved slot.
  - **Fix:** use a grid with fixed trailing columns.
- **E3. The PR pane repeats "Send to agent" six times (right-pr-details), P2.**
  - **Fix:** reveal it on row hover, or as one action per selection. Comments truncate with no expand.
- **E4. Usage (settings-usage), P2.**
  - The limit cards have unequal heights.
  - "amount not reported" is drawn in the strongest text colour on each row, louder than real figures. Make it muted.
  - Two unlabelled segmented controls sit side by side (range, and group by). Label the second "By".
- **E5. Settings › General (settings-general), P2.** The first row's description is five lines of per-provider detail.
  That also breaks rule 14 (no provider name in app copy except on that provider's own row). Move the detail to each
  provider's page, and keep one line here.
- **E6. Settings › Providers (settings-providers), P2.**
  - There are two white primaries stacked ("Sign in", "Install").
  - "Set up providers…" is paired with an unrelated footnote.
  - **Fix:** show one primary, for the first actionable row, and make the rest secondary.
- **E7. Palette and dialog scrims stop at the sidebar (palette-populated, dialog), P2.** The sidebar stays fully bright
  and looks clickable under a modal. Dim the whole window. The palette list is also clipped at "/usage" with no scroll
  hint.
- **E8. Model menu badges (composer-menu-model), P2.** A row can carry "default", "active" *and* a ✓ (selected). These
  are three overlapping ideas. Every row's subtitle also repeats "A sample catalog row for captures." (that part is
  fixture). Pick one meaning per mark.
- **E9. The empty-state hero duplicates the placeholder (composer-codex), P2.** "Ask Codex, or type / for commands"
  appears in the hero *and* in the composer. Drop it from the hero.
- **E10. Light mode (shell-populated-light): parity is good.**
  - Primaries invert properly.
  - The amber card border is faint on white. Check its contrast (about 1.8:1 by eye) against the ≥3:1 non-text
    contrast target.

---

### Ranked top 15

1. **A1** (P1): the banner band lets the transcript scroll through, and covers cards and the jump pill. Make it a solid,
   inset-reserved band. `session/render.rs:1927-1934, 222-240`.
2. **B1** (P1): two approval layouts with reversed button order (Deny ends up where Allow was). `aui approval.rs:315-344`
   against `:544-566`.
3. **A5** (P1): "Passed" alongside a criterion that is "Yours to judge", and a tally that mixes unchecked criteria with
   failed ones. `aui workers.rs:347-355`.
4. **A2** (P1): workers block with no height cap (the 13+ cut-off) and unaligned columns. `aui workers.rs:192-235`.
5. **A3** (P1): sidebar worker children all show a spinner, the needs-you worker has no dot, and selection doesn't
   follow the open worker.
6. **A6** (P1): two pending cards with two primaries, a status line that names only approvals, and Stop shown while
   blocked.
7. **A7** (P1): the "Other…" pseudo-field is a button. `aui question.rs:480-493`.
8. **A4** (P1): the same worker is listed twice under two names. `sidebar.rs:488` `split_workers`.
9. **B5** (P2): a cryptic composer placeholder that varies by provider. `session/commands.rs:579-580`.
10. **A9** (P2): two Stops in the goal strip and composer, an unlabelled objective, and the strip touching the composer.
11. **A8** (P2): stray "Preview" chips placed among actions.
12. **B2 + B3** (P2): an orphaned rule preview line, and key-hint glyphs that render as odd symbols.
13. **D2** (P2): menu items that look disabled, toggles with no off state, and slivers of rows showing through.
14. **E1** (P2): diff hunks clipped at both edges in the Changes pane.
15. **C2 + C3** (P2): uneven turn gaps, and heavy tables in the transcript.

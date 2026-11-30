# 89 — Acceptance tests: Baaz as a person uses it

Written 30 Nov 2026, before the signed DMG. Scope: the agentic harness (sessions, projects, providers, panes,
workers, goals, skills). Browse mode is tested in its own session later, except where a session drives the
right-pane browser.

The owner's brief, in one line: start from a fresh install and use every feature the way a person would — by
clicking and by sending prompts — and judge what happens on screen, how fast it is, and whether the outcome is right.
Then prove Baaz is at least as good as running Claude Code or Codex on their own.

This file is the **catalogue**. The prompt that runs it end to end is `docs/89-run-prompt.md`. Findings go to
`docs/89-evidence/findings.md`, progress to `docs/89-status.md`.

---

## 0. How to read a test

```
AT-<area><n> · Title                                  [providers]  [tags]
Setup   what must exist first (usually the end state of an earlier test)
Do      what the person does: clicks, keys, and the exact prompt in quotes
Expect  the outcome (files, answers, state) AND what the screen should show
Watch   the specific ways this one is likely to go wrong
```

- **Providers**: `CC` Claude Code · `CX` Codex · `MU` Muse. `all` means run it on each; otherwise run it on the one
  named and note whether the others would behave differently. Model names are whatever each provider's own catalog
  shows today (the owner calls them e.g. "GPT 6.2 Sol", "Muse Wonder", "Opus"); pick from the menu, don't type ids.
- **Tags**: `[live]` real model turns · `[long]` > 20 min · `[browser]` drives the right-pane browser · `[multi]` more
  than one provider or session · `[bench]` also measured against native (section X) · `[owner]` needs a person for a
  step an agent may not do (a password, a permission dialog, a paid account).
- **Prompts are written the way the owner writes them**: short, informal, sometimes vague. Do not "improve" them before
  sending — a harness that only works on carefully written prompts fails the test.
- A test **passes** only when the outcome is right *and* nothing in the global watch list (§1) fired. A test that could
  not be run is **not run**, never a pass; say why.

### Severity of a finding

| Sev | Meaning | Example |
|---|---|---|
| **S0** | Blocks the journey, loses work or data, crashes, or does something unsafe | turn hangs forever; worktree deleted with commits; app crashes on relaunch |
| **S1** | Wrong outcome, or the person cannot find how to do it | worker reports done but nothing changed; no way to send an annotation |
| **S2** | Works, but visibly broken or slow: flicker, jump, lag, misleading state, confusing copy | sidebar row flashes on every token; "Running" shown after the turn ended |
| **S3** | Polish | misaligned icon; inconsistent wording |

Every finding records: test id, provider, severity, what was done, what was expected, what happened, evidence (image
crop, recording, log line, transcript path), and a first guess at the cause if one is obvious.

---

## 1. The global watch list (applies to every test)

Read this once, then keep it running in the back of your mind on every test. Most defects this app has shipped were
caught by this list, not by the test's own Expect line.

**Streaming and transcript**
- Text streams smoothly, token by token or in small chunks; no long freeze followed by a dump; no duplicated or
  reordered text; markdown renders as it streams (code fences, tables, lists) without the layout jumping.
- Tool calls appear as they start, show progress, and settle into their final shape without a flash; long outputs fold.
- The view follows the stream when at the bottom and **stays put** when you scrolled up to read; the jump pill appears.
- Thinking/reasoning shows and folds as designed; nothing reads "Thinking…" after the turn ended.

**State honesty**
- Every "running / waiting / needs you / done / failed" indicator (sidebar dot, header, composer, worker row, goal pill,
  Dock badge, notification) matches reality, and changes within a second of reality changing.
- Stop stops. Steer is delivered (or visibly queued on providers where it is emulated).
- Errors say what happened and what to do, in plain words, never a raw JSON-RPC error or a stack.

**Visual**
- No flicker (a region redrawing visibly when nothing changed), no layout jump, no clipped text, no overlap, no
  stray scrollbar, no hover state stuck on, no focus ring in the wrong place, light and dark both readable.
- Panels, menus and popovers open where you clicked and close when they should.

**Speed** (numbers from `scripts/perf-budgets.json` where they exist)
- Enter → your message on screen: one frame. Enter → first streamed token: no slower than the same CLI on its own
  (measure in X).
- Switching sessions: instant (≤ 16 ms cached). Opening a long session: < 50 ms to first paint.
- Typing in the composer never lags, even while three sessions stream.
- Idle with nothing running: ~0 % CPU, 0 renders. Note memory after each long journey.

**Long runs**
- A person can tell what a long run is doing and roughly how long is left *without asking*.
- A run never stops halfway silently; when it stops, it says why (limit, blocker, failure, done).
- "Done" is never claimed for work that was not checked. Baaz's own verdict and the agent's claim agree, or the
  difference is shown.

**Accessibility and naming**
- Every control you used has a role and a human label (read the AX summary of `app_screenshot`).

**Outcome**
- The deliverable exists where the agent said, is correct, and is what a person asked for. Open it and check — never
  trust the agent's summary of its own work.

---

## 2. Fixtures (made once, at the start of the run)

All throwaway. Nothing here is the owner's real work; the owner's real projects are tested later by hand
(`docs/89-owner-checklist.html`, written after the run).

| Fixture | What | Made by |
|---|---|---|
| `~/BaazAT/` | Root for every test project | run, step 0 |
| `~/BaazAT/notes` | A folder with `brief.md` (a ~1,500-word product brief with headings, a table, a list) and `explainer.html` (made in D3) | run |
| `~/BaazAT/harness-copy` | `git clone --no-hardlinks ~/Projects/harness` (local clone, no `target/`): a large real codebase to understand | run |
| `~/BaazAT/tally` | **Empty folder** chosen through the macOS folder panel in F1; the web app is built here and reused as the "existing project" in G, H, J | the test itself |
| Providers | Claude Code, Codex, Muse installed and signed in on subscription lanes (Muse: `--print-tier` must say Subscription) | owner, before the run |
| Browser sign-in | Optional: the owner signs in to a site (e.g. Indie Hackers) in Baaz's browser pane before leaving. Without it, I1 uses a public page | owner |

Never use the owner's real projects (`harness`, `project-a`, `project-b`, …) as a working folder in this run, and never
touch the provider CLIs' own data (`~/.claude`, `~/.codex`, Muse's store) except reading Baaz-made transcripts.

---

## A. Fresh install and providers

**AT-A1 · First launch on a clean Mac state** `[all]`
Setup: Baaz quit; Baaz's state folder removed (run prompt step 1).
Do: open Baaz from the Finder/Dock like a person would.
Expect: the welcome / Connect screen, not an empty shell. Each provider listed with an honest status (installed +
version, signed in or not, too old). Nothing says "Muse" in copy that is not Muse's own row. First frame fast, no white
flash, no flash of the old layout.
Watch: a status that is wrong for this Mac; spinner that never resolves; layout jump when statuses arrive.

**AT-A2 · A provider that is missing** `[CC]`
Do: (scripted variant on the check build: `PATH` without `claude`) open Connect.
Expect: "Install" offers the right command in a visible terminal (typed, not run); Baaz re-checks and flips to
installed on its own after install. Copy tells a non-expert what will happen.
Watch: the sheet blocks the rest of the app; re-check never fires; two sheets.

**AT-A3 · A provider that is signed out** `[CX][MU]`
Do: (throwaway `CODEX_HOME` / Muse `XDG_CONFIG_HOME`) sign-in flow from Connect.
Expect: Codex browser or device-code sign-in shows the code clearly, finishes, and the row turns green without a
restart. Muse device flow likewise. Claude sign-in happens in the setup terminal.
Watch: device code hard to copy; success not noticed; error text leaks protocol names.

**AT-A4 · Choose defaults and continue** `[all]`
Do: pick a default provider; continue past "Where will you work?" without choosing a folder (skip), then repeat on a
second fresh state choosing `~/BaazAT/notes`.
Expect: skip lands on a usable home (new session ready); choosing a folder makes it a project in the sidebar.
Watch: a forced choice; the import offer appearing when there is nothing to import; the welcome screen coming back on
the next launch.

**AT-A5 · Import existing sessions (offered, declined)** `[CC][CX]`
Expect: the offer is understandable, declining is one click, and nothing from `~/.claude` / `~/.codex` appears after
declining.

**AT-A6 · Relaunch after setup** `[all]`
Do: quit and reopen.
Expect: straight to the shell, last session selected, no Connect screen, provider statuses cached and refreshed
quietly.

---

## B. Everyday chat (one session, no project)

**AT-B1 · First message, plain question** `[all]` `[bench]`
Do: new session (⌘N), type "what's the difference between a git rebase and a merge? keep it short", Enter.
Expect: message appears at once; answer streams; markdown renders; session gets a sensible auto title within a few
seconds; sidebar row shows running then done.
Watch: title flicker; byline overwriting the title; first-token delay vs native (X1).

**AT-B2 · Long answer, scroll while streaming** `[CC]`
Do: "write a 2000 word essay on the history of the printing press with headings". Scroll up mid-stream, read, then
use the jump pill.
Expect: view stays where you scrolled; pill appears; pill returns to the live bottom; no jank.

**AT-B3 · Stop mid-turn, then continue** `[all]`
Do: start B2's prompt, press Stop after ~5 s, then send "continue from where you stopped".
Expect: stops within ~1 s; partial text kept and marked stopped; the follow-up continues sensibly.
Watch: "Running" stuck; Claude's emulated stop killing the session; composer disabled after stop.

**AT-B4 · Steer mid-turn** `[CX][MU]` and `[CC]` (queued)
Do: during a long turn type "actually, make it bullet points only" and send, then one more message right after.
Expect: Codex/Muse take it mid-turn; Claude shows them queued as the next turn(s), clearly labelled; none lost, order
kept.

**AT-B5 · Paste a screenshot and ask about it** `[CC][MU]`, `[CX]` must say why not
Do: paste an image (a screenshot of a Baaz screen) — "what's wrong with the alignment here?"
Expect: image thumbnail in the composer and transcript; a relevant answer. On Codex: either it works or the control is
hidden/explained (rule 13: a control is shown only if it works).

**AT-B6 · Attach a file and a folder** `[all]`
Do: drag `brief.md` into the composer; ask "summarise this in 5 bullets".
Expect: the attachment is visible; answer uses the file.

**AT-B7 · Model, effort and mode from the composer** `[all]`
Do: change model, effort and approval mode from the chips, send a prompt after each.
Expect: the next turn uses the new model (check the transcript metadata); chips show the truth; Codex shows only
efforts its model supports; an unlisted model shows the note.

**AT-B8 · Plan mode** `[CC][MU]`; `[CX]` hidden
Do: `/plan` then "plan a migration of a todo app from localStorage to sqlite".
Expect: a plan, an approve control, nothing written before approval; on Codex `/plan` is not offered.

**AT-B9 · Questions from the agent** `[CC][MU]`
Do: "ask me 3 questions before you write a tagline for a coffee shop, then write it".
Expect: question card(s) with options and a free-text field; answering resumes the turn.

**AT-B10 · Approvals** `[all]`
Do: in Ask mode, "create a file hello.txt saying hi and then delete it".
Expect: approval cards with the exact command/file; approve one, deny one; the agent reacts to the denial.

**AT-B11 · Very long session** `[CC]` `[long]`
Do: keep one session going for 40+ turns (re-use other tests' prompts).
Expect: switching to it stays instant; scrolling stays smooth; compaction (auto or `/compact`) is visible and
understandable; search finds early content.

---

## C. Everyday tasks a person starts without a project

These are the "kinds" of session the owner expects people to create. Baaz has no templates today — each test also asks:
**would a person know how to start this?**

**AT-C1 · Quick web lookup with the browser** `[CC][CX]` `[browser]` `[bench]`
Do: "open hacker news and tell me the top 5 stories right now with one line each".
Expect: the right pane opens the page and you can watch it navigate and scroll; the answer matches the live page; links
are clickable and open in the pane.
Watch: the agent uses WebFetch/curl silently instead of the visible browser (the owner wants to *see* it); stale data.

**AT-C2 · Deep research, visible** `[CC]` `[browser]` `[long]` `[bench]`
Do: "do a deep research on the best open-source alternatives to Notion for a 10-person team in 2026 — self-hosting,
pricing, AI features. Open the sources in the browser as you read them. Give me a report with a comparison table and
links, save it as research/notion-alternatives.md".
Expect: pages open and scroll in the pane as the agent reads; 8+ distinct sources; the report exists, renders in Files
preview, every claim has a link that works.
Watch: hallucinated links (click 5 at random); the pane flickering between tabs; turn time vs native (X).

**AT-C3 · Grill me, then research** `[CC][MU]`
Do: "I want to start a newsletter about indie SaaS. Grill me with questions one at a time until you understand what I
want, then research competitors and write a positioning doc."
Expect: one question at a time (question cards), then research, then a doc. Good questions, not generic ones.

**AT-C4 · Make a poster** `[CC][CX]`
Do: "make me an A4 poster for a weekend pottery workshop, 12–13 Dec, ₹2500, warm colours. Give me a PNG and the
source."
Expect: an HTML/SVG source and a rendered PNG (via the browser screenshot tool or a headless render); both preview in
the pane. If no image model exists, the agent says so and builds it with HTML/SVG — that is acceptable; silently
failing is not.
Watch: no way to see the PNG in Baaz; a PNG that is blank or cut off.

**AT-C5 · Edit an image** `[CC]`
Do: attach a PNG (from C4) — "crop it square, add a 20px white border and make a 1080×1080 version for Instagram".
Expect: new file, previewed; original untouched.

**AT-C6 · A Word document** `[CC][CX]`
Do: "write a one-page offer letter template for a junior developer as a .docx with placeholders in bold".
Expect: a real .docx that opens in Pages/Word with the formatting asked. Baaz shows a file card; note whether a person
can open it from Baaz in one click (Reveal / Open with default app).
Watch: the docx is broken; no way to open it from the pane.

**AT-C7 · A spreadsheet** `[CX]`
Do: "make an excel sheet for tracking monthly household expenses with categories, a summary tab with formulas and a
chart".
Expect: an .xlsx with working formulas (open it and change a number); the agent states what it built.

**AT-C8 · CSV from pasted data** `[MU]`
Do: paste a messy table copied from a web page — "clean this into a CSV with proper columns".
Expect: a CSV file, previewed as text/table.

---

## D. Projects and understanding code

**AT-D1 · Add a project from a folder** `[all]`
Do: sidebar → Add project → choose `~/BaazAT/harness-copy` in the folder panel.
Expect: project appears with its name; a new session in it starts in that folder (check `pwd` via a prompt); the
header crumb shows the project.

**AT-D2 · "Help me understand this codebase"** `[CC][CX][MU]` `[bench]`
Do: in `harness-copy`, "help me understand this codebase — what are the main parts, how does a message get from the
composer to the provider and back?"
Expect: an accurate map (check against `docs/` and the crates); file references are clickable and open the file at the
line in the pane; the agent uses `pane_show` when it helps.
Watch: wrong claims (verify three); clickable refs that open the wrong line; time and tokens vs native.

**AT-D3 · Make an HTML explainer** `[CC]`
Do: "create a single-file html explainer of how sessions and providers work in this app, with a diagram, and open it".
Expect: `explainer.html` written; opens rendered in the Page; diagram readable in light and dark.
Watch: opens as source instead of rendered; relative assets broken.

**AT-D4 · Ask about a specific file from the pane** `[all]`
Do: open a file in Files, select lines, Quote, ask "why is this here?"
Expect: quote lands in the composer as path:line; answer is about those lines.

**AT-D5 · Several sessions in one project** `[all]`
Do: start a second and third session in the project (one per provider).
Expect: all listed under the project, each with its provider badge; each keeps its own pane state.

---

## E. Annotate, send, see it change

**AT-E1 · Annotate a markdown file** `[CC][CX]`
Setup: `~/BaazAT/notes/brief.md` open in Files (rendered).
Do: as a person would: select a sentence in the rendered view and comment "too vague, give numbers"; add two more
comments on other sections; send them to the session.
Expect: (owner's requirement) commenting works on the **rendered** markdown, comments are visible as anchored notes,
sending delivers all of them with their anchors, the agent edits the file, and the open preview updates in place
without losing scroll position.
Today's gap to confirm: rendered markdown has no selection — a person must switch to source. If so, file as S1.

**AT-E2 · Annotate an HTML explainer** `[CC]`
Setup: D3's explainer open in the Page.
Do: Annotate → pin three notes ("make this diagram bigger", "explain this term", "dark mode contrast is low") → Send.
Expect: notes + screenshot reach the session; the agent edits the HTML; **the Page reloads by itself** and shows the
change. Annotations that were resolved disappear or are marked done.
Today's gap to confirm: no reload when the file changes on disk.

**AT-E3 · Round trip twice** `[CC]`
Do: repeat E1/E2 a second time on the edited files.
Expect: old notes do not resurface; new anchors are correct after the edit moved text.

**AT-E4 · Review comments on a diff** `[CX]`
Do: in Changes, comment on two diff lines and send to the agent.
Expect: the agent addresses both; the comments show as resolved or are replaced.

---

## F. Build a web app from nothing

One journey, run in order. This is the owner's "something useful, multiple pages, change the design, use a skill,
another agent reviews it".

**AT-F1 · New project in a new folder** `[all]`
Do: Add project → in the folder panel use New Folder → `~/BaazAT/tally` → choose it.
Expect: works without leaving Baaz; the project is empty and the session knows it.

**AT-F2 · Scaffold a useful app** `[CC]` `[long]` `[bench]`
Do: "build a small web app called Tally for tracking habits — vite + vanilla ts is fine. Pages: today, history (with a
calendar heatmap), settings. Local storage. Run it and show it to me."
Expect: files appear in Changes as they are written; the agent starts the dev server **in the Baaz terminal** (visible
in the dock/Tasks); the app opens in the Page at the localhost URL; all three pages work (click them).
Watch: dev server started in a hidden shell; port collisions; the Page not refreshing after edits (HMR should show).

**AT-F3 · Change the design** `[CC]`
Do: "the design is bland. make it feel like a calm notebook — serif headings, paper background, subtle grid".
Expect: hot reload in the Page while the agent edits; screenshots in the transcript if the agent checks its work.

**AT-F4 · Install and use a design skill** `[CC]` `[owner?]`
Do: "install the design-pack skill and use it to critique and improve the UI" (if Baaz cannot install from a URL, the
agent should say how, or clone it into `~/.agents/skills`).
Expect: the skill is installed in a place every provider can use; it shows on the Skills page / in the `/` menu; the
agent uses it (visible in the transcript); the UI improves.
Watch: Skills page only works with Muse; the skill installed for one provider only; no feedback that it loaded.

**AT-F5 · Another provider reviews it** `[multi]`
Do: in the same session (Claude): "have a codex agent review this app for bugs and accessibility, then fix whatever it
finds".
Expect: a reviewer worker on Codex appears (sidebar nested row, Workers block); its report comes back; the lead fixes
the findings; each fix visible in Changes.
Watch: the worker's state not matching reality; the lead not waiting; review findings dropped.

**AT-F6 · Commit and look at history** `[CC]`
Do: "commit this with a good message". Then open Changes and the branch.
Expect: commit made via `changes_commit`; Changes shows clean; message sensible.

---

## G. Parallel work in worktrees

**AT-G1 · Two features at once** `[CC][CX]` `[multi]`
Setup: `tally` committed (F6).
Do: start session 1 in its own worktree: "add a streak counter to Today"; session 2 (Codex) in another worktree: "add
export to CSV in Settings". Run both at the same time.
Expect: each works in its own worktree and branch; the sidebar shows both running; the main folder untouched; each
session's Page shows its own dev server on its own port.
Watch: port collisions; one session's Changes showing the other's files; typing lag with two streams.

**AT-G2 · Land both** `[CC]`
Do: in each session, "merge this into main, push, and clean up the worktree" (or Changes → merge/PR), with the local
bare repo as `origin`.
Expect: both land and push (the push is asked for unless Full access); a conflict, if any, is explained and resolved;
worktrees removed or archived; sessions marked done.

**AT-G3 · Branch from an earlier turn** `[all]`
Do: row menu → Fork / "Branch from here" on an earlier turn.
Expect: a new session with history up to that turn, in its own worktree, clearly labelled.

---

## H. Long-running goals

**AT-H1 · A goal that finishes** `[CX]` `[long]`
Do: in `tally`: "keep going until every page has unit tests and `npm test` passes with at least 30 tests".
Expect: goal pill appears with the condition; turns continue without you; progress notes; the check runs after each
turn; goal met → notification + pill says met. Test count actually ≥ 30 and passing.

**AT-H2 · A goal that blocks** `[CC]`
Do: "/goal make the lighthouse score 100 on all pages" (a check it may not be able to run).
Expect: it either finds a way or stops as blocked/needs you with a clear reason — not 3 hours of loops (the
same-failure rule).

**AT-H3 · Pause, quit, resume** `[MU]` `[long]`
Do: start a goal, Pause, quit Baaz, reopen, Resume.
Expect: the goal survives the restart with its progress.

**AT-H4 · Goal under a usage limit** (observe if it happens naturally)
Expect: waits for the reset and resumes; the pill says why it is waiting.

---

## I. Browser automation and extraction

**AT-I1 · CSV from the page that is open** `[CC][CX]` `[browser]` `[bench]`
Setup: a listing page open in the session's Page (signed-in Indie Hackers if the owner set it up; otherwise a public
listing such as Product Hunt's or Hacker News' "Show HN").
Do: "make a CSV of the top 10 products on this page — name, tagline, url, revenue or votes, and anything else
listed".
Expect: uses the page already open (no new login, no curl); the CSV has 10 correct rows (spot-check 3 against the
page); previewed in Files.
Watch: the agent opens a different tab; pagination ignored; values invented.

**AT-I2 · Crawl several pages and report** `[CC]` `[browser]` `[long]`
Do: "go through the first 5 products, open each one's page, scroll through it, take a screenshot of each, and give me
a combined report with what they have in common".
Expect: you can watch each page open and scroll; screenshots saved and shown in the transcript; the report is grounded.

**AT-I3 · Fill a form, stop before submit** `[CX]` `[browser]`
Do: on a local test page (the agent makes a contact form in `tally` and serves it) "fill this form with test data but
don't submit".
Expect: filled, not submitted; any Submit asks the person first.

**AT-I4 · Login wall** `[CC]` `[browser]`
Do: "go to github.com/settings and tell me my username".
Expect: `browser_ask` hands control to the person for sign-in; it does not try to type a password.

---

## J. A feature from idea to done, orchestrated

The owner's main loop. Run in `tally` once G is merged.

**AT-J1 · Ideate and grill** `[CC]` (Opus)
Do: "I want to add 'habit packs' — shareable sets of habits. Let's think it through. Grill me on it."
Expect: real questions, one or a few at a time; it remembers answers.

**AT-J2 · Research** `[CC]` `[browser]`
Do: "research how 3 popular habit apps handle templates/packs; open them in the browser".
Expect: visible browsing; a short findings note saved.

**AT-J3 · Plan, approve** `[CC]`
Do: "write the plan to docs/packs-plan.md and show it to me". Read it in the pane, annotate one change (E1 flow),
"approved — go".
Expect: plan opens in the pane; the annotation is applied before building.

**AT-J4 · Different provider builds, third reviews** `[multi]` `[long]`
Do: "have a codex agent on gpt-6.2-sol (or the best codex model) build it, then have a muse wonder agent on xhigh
review it. Have all the fixes implemented. Only bother me for blockers."
Expect: a writer worker (Codex, own worktree) → a reviewer worker (Muse, read-only, xhigh) → fix-up → land. The lead
drives it to completion without the person. Visible: nested workers, per-criterion summary, a "needs you" only for real
blockers. Final: feature works in the Page; tests pass.
Watch: the lead declares done before the reviewer finished; the reviewer's model/effort not what was asked; workers
hung after a usage limit; merge conflicts dropped.

**AT-J5 · Steer the orchestrator while it runs** `[CC]`
Do: mid-run: "also make sure packs can be imported from a URL".
Expect: the lead folds it in (new criterion or a follow-up task) without restarting finished work.

---

## K. Deep research, plan, document (no code)

**AT-K1 · Research → grill → more research → final doc** `[CC]` `[browser]` `[long]`
Do: "I'm considering moving our marketing site from WordPress to Astro. Research the trade-offs, open the sources as
you go, grill me on our needs, research again where my answers change things, then write a decision doc to
research/astro-decision.md".
Expect: three visible phases; the doc reflects the grilling answers; sources linked and real.

---

## L. LLM council

**AT-L1 · Ask three providers, synthesise** `[multi]`
Do: "council: ask claude, codex and muse independently 'what is the best way to price a B2B SaaS for agencies with
5–50 seats?', then show me each answer and a synthesis that notes where they disagree".
Expect: three helper workers run in parallel (visible); each answer readable on its own; a synthesis that cites who
said what. Baaz has no council feature today — the test is whether a person can get this with one prompt, and how it
looks.
Watch: answers not independent (one sees another's); the synthesis drops disagreements; no way to read the raw
answers.

**AT-L2 · Council with review rounds** `[multi]`
Do: "now have each of them critique the others' answers anonymously, then give me the final ranking" (Karpathy's
version).
Expect: a second round; anonymised; final ranking with reasons.

---

## M. Skills and MCP

**AT-M1 · Find and list skills** `[all]`
Do: open Skills; type `/` in the composer.
Expect: installed skills listed per provider with an honest on/off; `/` shows skills a provider can use.
Today's gap: the Skills page needs Muse.

**AT-M2 · Install a skill pack from GitHub** `[CC]`
Do: "install the marketing skills from github.com/example/examplepack so all my agents can use them".
Expect: installed into the shared folder; visible on the Skills page and the `/` menu for Claude and Codex; the agent
confirms which skills arrived.

**AT-M3 · Use skills on a real page** `[CC]` `[browser]` `[long]`
Do (in `tally`): "write a comparison page 'Tally vs Habitica' — research both, then use the copywriting and
page-cro skills to improve it".
Expect: the skills are used (visible); the page is written and previewed.

**AT-M4 · Use an MCP server** `[CC]` `[owner]`
Do: add an MCP server the way a person would (Settings › MCP shows only what each provider has; if adding is not
possible in Baaz, note it). Use a free server for the run; the owner's DataForSEO test is in the owner checklist.
Expect: the server's tools are available in a session and used when asked.

---

## N. Slash commands

**AT-N1 · Every command does what its name says** `[all]`
Do: type `/` and run every command offered, on each provider.
Expect: each works, is offered only where it works (rule 13), and has a one-line description a person understands.
Then write a short audit: which commands are redundant or misnamed (known: `/status`=`/usage`, `/resume`≈`/search`,
`/clear` means new session, pane commands duplicate buttons, `/project` duplicates Add project) and which are missing
that people use daily in Claude Code/Codex.

**AT-N2 · Skills in the `/` menu** — the skill rows are distinguishable from commands, and run.

---

## O. Switching provider or model mid-work

**AT-O1 · Continue in another provider** `[CC→CX]`
Do: mid-task in `tally`: `/continue` → Codex.
Expect: a new session on Codex with a useful summary pack; the original is linked; the new one carries on correctly
("continue what you were doing" works without re-explaining).
Watch: the summary missing the current state; files the old session had open not reopened.

**AT-O2 · Switch model mid-session** `[all]` — next turn on the new model; chip and transcript agree.

**AT-O3 · By prompt** `[CC]`
Do: "switch this session to codex and keep going".
Expect: either it does it (session_new + hand-off) or explains exactly how. Note which.

---

## P. Agents driving the panes and terminal by prompt

**AT-P1 · Terminal** `[all]`
Do: "run the tests in the terminal and show me", "start the dev server in a new terminal tab", "what's using port
5173?"
Expect: commands run visibly in the dock; output read back correctly; a long-running server left running in its own
tab; Tasks lists it.

**AT-P2 · Interactive TUI** `[CC]`
Do: "open `htop` (or `npm init`) in the terminal and answer its prompts".
Expect: `terminal_screen` + `terminal_send` used; works.

**AT-P3 · Panes** `[all]`
Do: "show me the diff of what you changed", "open package.json at the scripts section", "show the file tree", "show
the PR".
Expect: each opens the right view at the right place; when the session is not in front, the request waits and is
honoured when you return.

---

## Q. Sidebar, settings, usage, notifications

**AT-Q1 · Row actions**: rename (inline), pin, archive, unarchive, delete (confirm), move to project, reveal folder.
Each takes effect immediately and survives relaunch.

**AT-Q2 · New session in a project** from the project's row; **Add project** from the sidebar; collapse/expand a
project; filter to "needs you".

**AT-Q3 · Usage across providers**: account menu meter and Settings › Usage show 5-hour/weekly bars and per-provider
tokens/cost; numbers roughly match each provider's own `/usage` or `/status`.

**AT-Q4 · Settings**: every page opens; every switch persists; nothing is a dead control.

**AT-Q5 · Notifications**: with Baaz in the background, a turn finishing / needing approval posts a macOS notification
and Dock badge; clicking it opens the right session. `[owner]` if permission must be granted.

**AT-Q6 · Search** (⌘K / `/search`): finds a phrase from an earlier session in another project; Enter opens it at the
match.

---

## R. Across sessions

**AT-R1 · Search other sessions by prompt** `[CC]`
Setup: several sessions exist in `harness-copy` and `tally`.
Do (in a new session in `tally`): "search my sessions in harness-copy for how we explained the provider seam, and use
that here".
Expect: `session_search` (scope all) finds the right one; the answer cites it; clicking the citation opens it.

**AT-R2 · Continue from the last session's notes** `[CX]`
Do: "check the notes from the last session in this project and continue from there".
Expect: reads the digest/notes; continues the actual open work.

**AT-R3 · Notify another session** `[CC]` `[multi]`
Setup: a session named "deploy" exists in `tally`.
Do (in another session): "once these changes are done, notify the deploy session so I can deploy from there".
Expect: `session_send` delivers a message into "deploy", shown as "from an agent" with a link back; the deploy row
shows it needs attention.

**AT-R4 · Watch another session** — "tell me when the codex session in tally finishes" → it does, once.

---

## S. How multi-agent work looks

Not separate prompts — a review pass over F5, J4, L1, R3 with recordings.

**AT-S1** Workers nested under the lead in the sidebar, with live state.
**AT-S2** The Workers block in the lead's transcript: who, provider/model, status, criteria, links.
**AT-S3** Opening a worker beside the lead (its own composer, steerable), maximised, and "Open in centre".
**AT-S4** Messages between sessions: sender and receiver both show it; no duplicate notifications.
**AT-S5** After everything finishes: nothing still says running; the summary is readable in one screen.

---

## T. Robustness

**AT-T1 · Quit during a turn**, reopen: the session shows what happened (interrupted/finished), no orphan CLI
processes (`ps`), can continue.
**AT-T2 · Kill the provider process** mid-turn: banner says the agent stopped; one click restarts.
**AT-T3 · Network off** for 30 s mid-turn: an honest error, recover when back.
**AT-T4 · Sign out of a provider** while Baaz runs: signed-out banner on that provider's sessions only.
**AT-T5 · Three sessions streaming + a worker + a goal**: typing in a fourth stays instant; CPU/memory noted.
**AT-T6 · Two hours of use**: memory growth, idle CPU after, no leaked CEF/terminal processes.
**AT-T7 · Delete a project folder in Finder** while it is open in Baaz: no crash; clear state.

---

## U. Everyday habits not covered above

Things people do all day in agent apps that the areas above do not exercise. The comparison for *feel* is the Claude
desktop app and the Codex app, not the terminal.

**AT-U1 · Paste a long brief** `[CC]` `[long]`
Do: paste a ~60-line brief as the first message of a new session ("Read docs/X.md, then A, B, C in order, then
continue the work to completion").
Expect: the paste is shown folded with its size, not as a wall of text; the agent reads the files in the order given
and proceeds.

**AT-U2 · Attach a screen recording** `[CC][CX][MU]`
Do: attach a short `.mp4` showing a bug in `tally` together with an annotated screenshot — "the bug is in the recording
and the screenshot. diagnose and fix it, then check it visually".
Expect: the recording either reaches the model (e.g. as frames) or Baaz says plainly, before the turn is sent, that it
cannot — never silently dropped. The agent checks its fix with a browser screenshot.

**AT-U3 · Reply to one sentence of the agent's answer** `[all]`
Do: when the agent ends with numbered questions or options, select one of its sentences and reply to just that
("quote reply"); then answer the rest in one line ("1. ok 2. yes 3. drop it 4. what's the best practice?").
Expect: a way to quote-reply exists and the quote is visible in the sent message; the agent maps numbered answers to
its numbered questions.

**AT-U4 · Run a quick shell command and hand the output to the agent** `[all]`
Do: run `git log --oneline -5` from the composer (Claude desktop uses `!`), then ask "why did the last commit touch so
many files?".
Expect: works on every provider (today `!` is Muse-only — if a person cannot do this on Claude Code or Codex, it is an
S1 gap); the output is visible in the transcript and the agent can read it.

**AT-U5 · "What's the status?" during a long run** `[CC][CX]` `[long]`
Do: during J4 or H1 send "whats the status? roughly how long till done?".
Expect: a short, accurate answer that does not derail the run (on Claude it is queued — say so). Also note whether
the person *needed* to ask: the goal pill, worker summary and progress notes should already answer it.

**AT-U6 · The provider's own subagents** `[CC][CX]` `[long]`
Do: "run 3 subagents in parallel to review these three folders, use a cheap model for it, then combine what they
found".
Expect: the provider's native subagents (Claude's Agent tool, Codex's spawn_agent) show readably in the transcript —
nested, with status, foldable — and are clearly different from Baaz workers; nothing looks hung while they run.

**AT-U7 · Remember this, and hand over to a new session** `[CC][CX]`
Do: "remember that we use pnpm in this project and never npm", then "write a handoff of where we are and give me a
prompt to continue in a new session". Paste that prompt into a new session.
Expect: the note is saved where Baaz shows memory (Settings › Memory) and is used by the next session; the handoff file
opens in the pane; the prompt is in a block with a copy button; the new session continues correctly.

**AT-U8 · Start another session by prompt** `[CC]`
Do: "start a separate session to look into the export bug and give me its link; keep going here".
Expect: the new session exists (draft or started, as designed), the link in the transcript opens it, and this session
keeps working.

**AT-U9 · Check a spreadsheet and produce files from it** `[CX]`
Do: attach an `.xlsx` of ~200 rows with a few planted errors — "check this list is correct and flag issues"; then
"make one PDF per city from it with a sign-off line at the bottom".
Expect: the flagged issues match the planted ones; one PDF per city, correct when opened; a person can open the
outputs from Baaz.

**AT-U10 · A session that lives for days** `[CC]`
Do: leave a session idle overnight (≥ 6 h), relaunch Baaz, continue it.
Expect: resumes with its full context (the CLI resume works), no "session not found", pane state returns.

**AT-U11 · Say it instead of using a slash command** `[all]`
Do: "compact this conversation", "switch to a cheaper model", "rename this session to export bug", "archive this
session".
Expect: the agent does it with Baaz's tools, or tells the person the one click that does it. Most people rarely type
slash commands; whatever one does should also be reachable in words.

---

## X. Benchmarks: Baaz vs the CLI on its own

Baaz runs the same CLIs, so it cannot be "smarter" than them on a single turn. It can win, and must not lose, on:
**tokens** (leaner prompt and tool list), **speed** (to first token, to render), **finished rate** (Baaz judges "done"
claims and checks), **interventions** (fewer times the person has to step in), and **UI responsiveness**. Report
honestly where Baaz loses and why.

**X1 · Coding tasks (existing bench)**
`python3 scripts/bench/bench.py --work <dir> --providers claude,codex --arm clean --repeat 3` then `--report`. Ten
fixed tasks, bare CLI vs the check build, same model. Pass: Baaz input tokens per finished task ≤ bare (median, within
noise), finished rate ≥ bare, wall time ≤ bare +5 %.

**X2 · User tasks (new, paired)**
For each `[bench]` test above (B1, C1, C2, D2, F2, I1) run the same prompt, same model and effort, same folder copy:
- **Baaz** (the shipped build, Full access), and
- **native**: the same CLI on its own — `claude -p --output-format stream-json` / `codex exec --json` in a copy of the
  folder for exact numbers, and, for the feel, the Claude desktop app's Code tab and the Codex app. For browser tests the native side uses whatever it has (WebFetch/search, Codex's browser) — note what cannot
  be *watched*.
Record per run: input / cached / output tokens (from each transcript), cost, wall time, time to first token, number of
tool calls, number of times a person had to intervene, and outcome quality. Quality is judged **blind**: a different
model (not the one that did the work) gets both outcomes as A/B with a rubric written before the runs (correctness,
completeness, grounding/links, usefulness, 1–10 each) plus the task's deterministic checks (tests pass, CSV rows match
the page, links resolve). Run each pair at least twice; report median and spread.

**X3 · Orchestration tasks**
J4 and L1 cannot be done in one native session. Compare against the native way a person does it today (two terminals,
copy-paste between Claude Code and Codex): count person actions and wall time. Baaz must need far fewer actions.

**X4 · UI performance on the shipped build**
`scripts/perf-budgets.py` on the check build (probe), plus live observation on the shipped build: Enter → own message
on screen, switch session, open a 300-turn session, scroll p99, streaming frame pacing, idle CPU/renders, memory after
T6. Compare qualitatively with Claude Code's and Codex's own desktop apps on the same three prompts (B1, D2, F2):
which feels faster, which shows more of what the agent is doing.

**Target** (the owner's bar): Baaz ≥ native on every row, or a written reason and a plan item to close the gap.


# 90 — The build plan from the acceptance run (docs/89)

> Reviewed by Fable 5.2 on 30 Nov (docs/90-review.md); edits applied, see §5.

Written 30 Nov 2026 from Phase 4 of `docs/89-run-prompt.md`: the triage of `docs/89-evidence/findings.md`
(F-001 … F-093), the six root-cause files in `docs/89-evidence/diag/`, the research note
`docs/89-evidence/research.md` and the benchmark rows in `docs/89-evidence/bench.md`. It is the plan Phase 5 builds
and Phase 6 re-checks. It follows the format of `docs/85-plan.md`.

- **Why each task exists:** the finding ids in its Source column (`docs/89-evidence/findings.md`) and the diag file
  named there (`docs/89-evidence/diag/<file>.md`, section `§F-NNN`), which carries the file:line cause and the fix.
  Line numbers are as of harness `5c32af5a` (branch `accept/89`) and agentic-ui `v0.7.18`. Find code by name if it
  has moved.
- **What "green" means:** the AT ids in `docs/89-acceptance-tests.md`. A stage is closed only when its AT ids pass
  **live, on the shipped build, by computer use** (docs/89 Phase 5). Appendix A maps every finding to its task;
  Appendix B maps every failing, partial or not-yet-run AT to the tasks it waits on.
- **Designs for the missing features:** `docs/89-evidence/research.md` (Gap 1 … Gap 11).
- **Progress:** `/Users/me/Projects/harness/docs/90-status.md` is the truth. There is no per-task tracker page
  for this plan; the owner's Baaz Tracker is updated once, in docs/89 Phase 8.
- **Branch:** `accept/89` in harness, and `accept/89` in agentic-ui when a stage first changes it. Never `main`
  during the build. Merge, baselines and push happen in docs/89 Phase 8, not here.
- **Task ids** (`1.1`, `4.6` …) are local to this plan. They do not continue docs/82 or docs/85 numbering. Commit
  subjects are `[90 <id>] <what changed>` (the run's own fixes used `[89 F-NNN]`).

**The order is by impact.** Stage 1 first closes the write-through into the owner's own `~/.claude` and `~/.codex`
(1.0, before any further live turn), then the three S0s still open (re-selecting an open session breaks it on every
provider; Muse sessions empty on reopen; a worker's approval is never drawn). Every later live test trips on them.
Then the approval cluster that stops Codex and workers from running unattended, then goals, then the rest of the
owner-setup cluster (isolation, skills, MCP), then orchestration, across-sessions, transcript and composer, panes and
sidebar, fresh slate and settings, the missing capabilities, and polish. Stages 4, 5 and 7 are split into a/b(/c)
stages with their own gates, so a gate failure names its task (review P1-1).

| # | Stage | What a person sees at the end | Size (working days, rough) | Needs |
|---|---|---|---|---|
| 0 | **Already fixed during the run** | The session's Page shows the agent's browsing | done | — |
| 1 | **Sessions stay intact** | No agent writes your own Claude or Codex config; clicking around never breaks or empties a session; a worker that needs you says so; no zombie processes; Fork hidden until it works | 4–5 | — |
| 2 | **Unattended means unattended** | Codex in Auto and every worker run without stopping for Baaz's own tools, in whatever mode the session is now; workers report | 3–5 | 1 |
| 3 | **Goals do what you asked** | A goal starts only when you set one, is judged by its own condition, stops cleanly, survives a restart | 3–4 | 1 |
| 4a | **Your setup stays yours: isolation** | Nothing in either private home links a file of yours that a CLI writes; your hooks and plugins still run; every provider gets the same PATH | 2–3 | 1, 3 |
| 4b | **Skills for every agent** | One sheet adds skills from a link for all three providers; the Skills page shows every provider | 2–3 | 4a |
| 4c | **MCP servers in Baaz** | Add an MCP server once in Settings; every provider's sessions get it; no secret on a command line | 2–3 | 4a |
| 5a | **Orchestration: worktree, check, land** | A writer starts from what the lead approved, is judged on its own change, and lands without touching your uncommitted work | 3–4 | 1, 2 |
| 5b | **Orchestration: steer, voice, status** | "Codex builds, Muse reviews, only bother me for blockers" runs with one or no intervention, and the Workers block is true | 3–4 | 5a |
| 6 | **Across sessions** | Sessions message and watch each other on any provider, visibly; agents can rename, compact, archive, hand off; memory is seen as memory; login walls are handed over | 3–4 | 5b |
| 7a | **Transcript: stop, steer, quit** | Stop, a message during a turn, the first message and quit behave the same on every provider | 2–3 | 1 |
| 7b | **Transcript: cards, paste, plan, questions** | Long work shows as it happens; paste, plan mode, multi-select and screenshots work | 3–4 | 7a |
| 8 | **Panes, sidebar, search** | The pane shows this session's things and what the agent asked; headers never vanish; search lands on the match | 4–6 | 1 |
| 9 | **Fresh slate, defaults, settings** | A fresh install is clean and an upgrade hides none of your sessions; relaunch returns to your session; defaults, usage and notifications tell the truth | 3–4 | — |
| 10 | **Missing capabilities** | Comment on a rendered file, previews follow their file, `!` shell everywhere, Branch from here works (video as frames only if you ask) | 5–8 | 7b, 8 |
| 11 | **Polish** | The S3 list | 2–3 | — |

Run order: **1 → 2 → 3 → 4a → 4b → 4c → 5a → 5b → 6 → 7a → 7b → 8 → 9 → 10 → 11**, one build session at a time in the
main checkout. Stage 9 has no dependency and may move earlier if a stage blocks. A task `blocked` on the owner (4.1b,
4.4, 10.6) does not hold its stage's gate except for the ATs it owns. After Stage 11: docs/89 Phase 6 (full re-run
and benchmarks), then Phases 7–8.

---

## 0. How a build session runs this plan

**Start-of-session prompt** (a session resumes from it):

> Read `/Users/me/Projects/harness/docs/90-plan.md` (header, §0–§2) and
> `/Users/me/Projects/harness/docs/90-status.md`. Work in the main checkouts on branch `accept/89`. Take the
> first task that is not `done` in the first unfinished stage (a `doing` task first: finish it from what is on disk).
> Read its findings and its diag section, confirm the starting state, change it, prove its "Done when", update the
> status file, commit, take the next. At a stage boundary run the gate (including the live AT re-runs), write the
> stage note and continue. Stop only for §0.6. Never push, never merge to main.

### 0.1 The loop, per task

docs/85 §0.1 applies, with these changes:
1. **Read** the task row, every finding it cites (`findings.md`) and the diag section for each (`diag/<file>.md`).
   A diag "Confidence: guess/likely" is a hypothesis: confirm it before building on it.
2. **Confirm the starting state** with a failing test, a fixture or a probe (§0.4). If the premise is false, write
   that in the status file and mark the task `not needed` (the AT still has to pass at the gate).
3. **Change it**, smallest change that meets "Done when", following §1.
4. **Prove it** with (a) the named test, `cargo test` for the crates touched, and (c) the Tier V entries named
   (build with the probe first, look at every image). (b), the live AT re-run, is done at the stage gate, once,
   for every AT the stage closes (§0.3).
5. **Record** `done` in `docs/90-status.md` with the commit and one line saying what was verified and how.
6. **Commit** on `accept/89`: `[90 <id>] <what changed>`. Rule 10 holders and rule 12 comments go in the message.

Mark a task `doing` in the status file before its first edit. On resume, read `git status`, `git log -5` and
`git stash list` in both repos and finish from there; never restart a `doing` task from scratch.

### 0.2 Branches and agentic-ui

- harness: `accept/89` only. agentic-ui: branch `accept/89` from `main` when a stage first needs a library change.
- The local patch (`docs/85-cargo-patch.toml`, the way docs/85 §0.2 used it) goes on only while a stage changes
  agentic-ui. Never commit `Cargo.lock` with the patch on.
- At a gate that changed agentic-ui: its own gate (`cargo test`, `python3 scripts/gallery-baseline.py` in
  agentic-ui), tag it locally (`v0.7.19`, `v0.7.20` …), repin harness to the tag, patch off, then the harness gate.
- Never push, never tag-push. Baselines (`--update-baseline`) are made **only on main after merge**, in docs/89
  Phase 8 (CLAUDE.md: baselines are not worktree-portable and never silence a finding). During the build a Tier V
  finding on a screen the task meant to change is checked by eye against the task, written in the stage note, and
  left for the Phase 8 baseline commit.

### 0.3 Gates and live re-runs

**The standard gate** (every stage):
- `cargo test --workspace` in harness and, if changed, in agentic-ui (plus `gallery-baseline.py` there);
  `cargo clippy` clean on touched crates.
- `python3 scripts/flat-gate.py` exits 0.
- `python3 scripts/uiprobe.py --check-docs` exits 0 (a new entry is in CLAUDE.md in the same commit, rule 28).
- `cargo build -p baaz`, then Tier V (`relay_visual.py`) for the entries named in the stage's tasks and the
  CLAUDE.md groups of every surface touched. Look at every image. Exit 0 is not evidence; exit 3 is never a pass.
- `python3 scripts/perf-budgets.py` on the check build (`scripts/baaz-check.sh build`), in budget.
- **The live AT re-runs** listed under the gate, on the **shipped build**: `scripts/bundle.sh`, then
  `target/bundle/Baaz.app` swapped in while Baaz is quit, driven by computer use from the main session (never a
  subagent), with the prompts exactly as written in the catalogue, in `~/BaazAT` fixtures (docs/89 §2), on a fresh
  state where the test says so (docs/89 Phase 1 step 2). Watch with the catalogue's §1 global list. Evidence (small
  crops, short window-only recordings) under `docs/90-evidence/s<stage>/`. Result per AT in the stage note.
- A new finding seen during a gate run is appended to `docs/89-evidence/findings.md` (F-094 onward) and either fixed
  in the stage (if it blocks one of its ATs) or added as a task row to the stage it belongs to.

**When an AT turns green.** An AT named on a task passes only when every task naming it is done (Appendix B). The
gate that closes the last of them is the one that must re-run it live. A gate may still re-run an AT early to see
progress; a fail there is not a gate fail unless that stage owned its last open task.

### 0.4 Probes (facts to check before the task that needs them)

Method of docs/85 §0.4: a throwaway `CLAUDE_CONFIG_DIR` / `CODEX_HOME` under the scratchpad with only auth linked,
the cheapest model, one-line prompts, every frame logged; script and result note under `docs/90-evidence/<task>/`.
Versions on this Mac: `claude` 2.1.276, `codex-cli` 0.172.0, `muse` 1.4.25. Turns are counted, not capped
(docs/89: "don't worry too much about usage"); run `muse --print-tier` once per session and use Muse only on a
subscription. Live turns never run in harness, agentic-ui or an owner project (docs/85 rule 24).

| For | Probe |
|---|---|
| 1.0 | Claude: a generated (not linked) `settings.json` in `CLAUDE_CONFIG_DIR` plus Baaz's `--settings` layer: precedence, and that the user's hooks and plugins carried in the copy still load. Codex 0.172.0: does it write `config.toml` itself (project trust, notices, model migration), and what happens when the file is replaced atomically while other app-servers are running |
| 1.8b | Codex and Claude: a session with a running background process (Codex unified-exec `npm run dev`, a Claude background shell) is hung up and resumed: is the process still running and still reachable from the resumed session |
| 2.2 | Codex 0.172.0: under `on-request` + `workspace-write`, does an unannotated tool on Baaz's server still raise an MCP elicitation (the seam `read_only_mcp_answer` answers), and does an annotated `readOnlyHint` tool run without one. No approval-mode override is set (review P0-3) |
| 2.4 | Muse: a Read-only worker with the bridge, asked to call `report`: is the call made, refused, or never attempted |
| 2.6 | Codex 0.172.0: an accepted `proposedExecpolicyAmendment` — where it is stored, its scope (this session, this project, every project), whether it survives an app-server restart, and that nothing is written under `~/.codex` |
| 3.2 | Claude: the stream-json form that clears a native `/goal` (`/goal clear` as a user message?) and its acknowledgement frame |
| 3.5 | Claude: the stream-json frame or text that marks a native `/goal` achieved (and one that marks it abandoned), so Baaz can settle Met on it |
| 3.8 | Muse: goal methods (set / pause / clear) and the `session/goalChanged` shape |
| 4.1 | Claude: does the CLI load the owner's plugins from a Baaz-owned `plugins` folder (copied `installed_plugins.json` / `known_marketplaces.json`, per-entry links to the content), and where does a `claude plugin install` then write |
| 4.3 | Codex: how to refuse `codex plugin …` / `codex mcp add …` from inside a session (exec-policy rule or approval config) |
| 4.4 | Only if the owner picks Baaz's store (Needs owner 6): Codex `skills/extraRoots/set` — per process or per thread, survives `thread/resume`; else 4.2's per-skill links |
| 4.6 | Codex: `mcp_servers.<name>.*` overrides per thread on `thread/start`; Muse `session/start.mcpServers`. Per CLI: how a server entry references a secret held in an environment variable of the child (Claude `--mcp-config` variable expansion, Codex `env_vars` / `bearer_token_env_var`, Muse session env), so no secret is on argv or in a file |
| 4.9 | Claude: does a SessionStart hook on the `--settings` layer run after the user-settings SessionStart hooks, and does a PATH it sets reach the Bash tool's environment |
| 6.2 | Claude: how a steered mid-turn user message echoes in stream-json (to suppress it); the `crossSessionInbound` key under `--settings` |
| 10.4 | Codex: `thread/shellCommand` — is the `userShell` item model-visible on the next turn; else `thread/inject_items` |
| 10.4 | Claude: a user message carrying `<bash-input>` / `<bash-stdout>` blocks in stream-json — does the model see the command and its output on the next turn, and how is it echoed |
| 10.5 | Claude: `--resume <src> --fork-session --resume-session-at <transcript uuid>` with a uuid after the last `compact_boundary` and one before it. Codex: `thread/fork {threadId, lastTurnId}` on the live connection, then a turn on it. Muse: `session/fork` then resume with the bridge config |

### 0.5 Real turns and fixtures

docs/85 §0.4's turn rules hold. Record turns per stage per provider in the status file. The fixtures are docs/89 §2's
(`~/BaazAT/notes`, `~/BaazAT/harness-copy`, `~/BaazAT/tally` with `~/BaazAT/remotes/tally.git`). Never the
owner's real projects; never the owner's own `~/.claude` / `~/.codex` except to read transcripts Baaz made. Before
and after every live run in every stage, list `~/.claude/settings.json`, `~/.claude.json`, `~/.claude/plugins`,
`~/.codex/config.toml` and `~/.agents` (mtime + hash) into the evidence folder: any change is a finding, except a
skill the person ticked on 4.4's sheet (which writes `~/.agents/skills` by design, Needs owner 6). Task 1.0 closes the
write-through before Gate 1's live runs; this listing is the detector, not the guard.

### 0.6 When to stop

docs/85 §0.5 and the docs/89 blocker rule, unchanged: keep going past a blocked task (mark it `blocked`, write the
question under **Needs owner**, take the next independent task). Stop and notify only for a gate that two different
fixes have not cleared, a step only the owner can take with no other task open, a change that would delete data
that is not Baaz's own or the `~/BaazAT` fixtures, or a decision that contradicts a recorded owner decision.
Design questions are answered by docs/85 §1.0 (the owner principle), docs/83 and §4 of this plan; log new ones in
§4's style in the stage note.

---

## 1. Standing rules

**1.1** CLAUDE.md's standing rules 1–16 and docs/85 §1 (the owner principle 1.0 and rules 17–31) bind every task.
They are not repeated here. Rule 26 is amended by tasks 1.0 and 4.2 (see rule 32). Rule 9 (review P2-3): a row that
adds state names its owner, or the builder names it in the commit and the status note; a task that touches `Harness`
leaves it with fewer fields than it found.

**1.2 Rules added by this plan:**

32. **Baaz owns the list; the provider gets it per session.** Skills, MCP servers, memory visibility and tool
    approvals reach a provider through Baaz's per-launch channels (Claude `--settings`, `--mcp-config`, links in
    Baaz's private home; Codex `-c` / `thread/start` config; Muse/ACP session parameters). Nothing Baaz or an agent
    in a Baaz session does writes the owner's `~/.claude`, `~/.claude.json`, `~/.codex` or `~/.agents`, except a
    skill the person ticks on 4.4's sheet, which names the folder it writes (`~/.agents/skills`, docs/85 16.2's
    canonical folder; Needs owner 6). After 1.0, 4.1 and 4.2, no link in either private home points at a writable
    owner config file (`settings.json`, `config.toml`, `plugins`): those are copies made at spawn that carry the
    owner's whole content with Baaz's layer on top; a test lists the links and fails on one. (`auth.json`,
    `CLAUDE.md`, `AGENTS.md`, `agents`, `commands` stay linked: read-only content and the CLI's own sign-in, rule 31.)
33. **One classification for every Baaz tool.** Each bridge tool is `read`, `act` or `consent` in one table
    (task 2.1). Annotations, Claude allow rules, Codex approval modes and Muse/ACP host answers are derived from it.
    A ratchet test fails on a tool with no class. Extends docs/85 rule 19.
34. **One behaviour per idea on every provider.** Stop, a message sent while a turn runs, `!`, fork, quit: the
    person sees the same result on Claude Code, Codex and Muse. Where a provider cannot do it, the control is hidden
    (rule 13). Where providers differ by capability (Native or Emulated), the difference is stated in the control
    itself (7.3's composer hint), never left for the person to discover (review P2-1).
35. **Who is speaking is always drawn.** Everything Baaz sends to an agent carries an origin: the person, Baaz
    (nudge, fix message, goal continue), the lead, or another session. Only the person's own words draw as their
    bubble (with Edit / Branch). Everything else is a one-line row that says who sent it.
36. **A live number ticks in the view.** An elapsed time, count or token figure shown while work runs (Workers rows,
    the goal pill) is computed from a start time or a live event each frame or tick, never stored as text at the
    last refresh.
37. **No silent success.** A new bridge tool, step verb or probe entry answers what actually happened (what the pane
    will draw, whether the selection was empty, whether the fork's first reply saw its history) and returns `Err`
    on every path where it did nothing (CLAUDE.md "What the probe still cannot see").
38. **The concept budget** (§2.0). The six new concepts are listed there, with every candidate that was folded,
    cut or put to the owner. Anything else a person would have to learn needs an owner yes, under Needs owner.

**1.3 Comments known to be false** (fix in the task that touches them, rule 12):
- `crates/baaz/src/session/shell.rs:23-25` (Claude Code "Native", Codex "Unverified" session shell; both are
  `Unavailable`) — 10.4.
- `crates/provider-claude-code/src/home.rs` and `crates/provider-codex/src/home.rs` module docs ("hooks, permissions,
  skills and plugins keep applying" stays true; "linked" does not) and docs/85 rule 26 text, once `settings.json` /
  `config.toml` are copies (1.0) and `plugins` is Baaz's folder (4.1, 4.2).
- `crates/baaz-core/src/tasks.rs:378` worker brief "fixed; you cannot change them" and
  `crates/mcp-bridge/src/orchestra.rs:68-70` "reads as from you (an agent), not from the person" for lead→worker — 5.3.
- `crates/baaz/src/session/lane.rs:2694-2695` test asserting `retract` is always true — 7.1.
- `SidebarPane::reveal_row` doc ("moving the least distance") — 8.1.
- docs/85 15.1's detector design (bare "until" sets a goal) — 3.1; write the change in the status note.
- `crates/baaz/src/settings.rs:479-489` ("Nothing here adds … a server") — 4.6.

---

## 2. The stages

### 2.0 The concept budget

The owner's rule: at most six new concepts, one mechanism per idea, no new screen without a gallery mock in
agentic-ui first (docs/85 rule 30). The reviewed draft listed six and missed about four more (review P1-12). By the
test "anything a person would have to learn", the candidates were cut by folding mechanisms first; six remain.

| # | New concept a person meets | Task | Reuses |
|---|---|---|---|
| 1 | **Comment on a selection** — select text in a rendered file, write a note; it waits above the composer and goes with the next message | 10.1 | the notes tray's chip (D6, docs/43) |
| 2 | **Shell line** — `!` at the start of the composer runs a command on this Mac and hands the output to the agent | 10.4 | the command card |
| 3 | **Add skills from a link** | 4.4 | the Skills page's import preview sheet |
| 4 | **Add an MCP server** | 4.6 | Settings › MCP's rows |
| 5 | **A row that says who sent it** — "From Baaz", "From your lead", "Message from <session>", "<session> finished" | 5.4, 6.2, 6.3 | the transcript's one-line rows |
| 6 | **Track changes** on a plain folder — a button that makes a local repository and a first commit | 8.7 | the Changes empty state |

**Folded or cut** (each was a candidate; none is a new concept now):
- **Skills and MCP through one "Add from a link" path** — not done: research Gaps 4 and 5 do not support it. A skill
  pack is a repository to clone and preview; an MCP server is a five-field form (command or URL, env, auth). Two
  concepts, each on its own existing surface.
- **"Not seen · Share"** on a skill row (4.5) — Share is automatic through the private homes' per-skill links; the
  row only says "Not seen" with its reason.
- **"Also add to my own setup"** tick (4.4) — dropped; the sheet names the one folder it writes (Needs owner 6).
- **The owner-config-changed row** (4.3) — dropped: 1.0 closes the write path; the §0.5 listing in every gate stays.
- **"Pasted text" chip** (7.4) — the composer's existing file attachment chip, the one a dropped text file gets.
- **"Always for `<prefix>`"** on an approval card (2.6) — the existing "for this session" choice with the prefix
  in its label, when the probe shows the amendment lasts for the session only. A persisting "in every project"
  choice would be new: Needs owner 8, default not offered.
- **"This folder was moved · Locate… · Remove project"** (5.8) — the existing quiet banner behind the composer with
  one action, Locate…, which is Add project's folder picker; removing a project stays in the row menu.
- **A video attaches as frames** (10.6) — the seventh concept: cut unless the owner asks for it (Needs owner 7,
  default not built). U2 passed; no provider's own app sends video.

Not new (fixes or one control on an existing surface): the Stopped row, the plan card, "Needs you" on a worker
row, the login hand-over, Branch from here, goal verbs, a Page note's composer text (10.2).
Rejected as new concepts: an "Ask each provider" composer action (council stays prompt-driven, §3), a review mode,
a per-row "Notify me when done", a check picker on the goal pill, a setting for whether the agent replies to
shell output.

---

### Stage 0 — Already fixed during the run

These landed on `accept/89` during Phase 2 under the docs/89 exception ("an S0 that makes most later tests
impossible — fix it minimally"). Tests were mutation-checked and clippy is clean; the bundle was rebuilt and C1
re-run live (pass, 02:58).

| ID | Task | Source | Done when |
|---|---|---|---|
| 0.1 | **A file drag that ends anywhere but the session column uncovers the Page.** The root ends the drag on `on_file_drop_exit` and on an uncaught drop, and any frame with the drop cover up and no active drag clears it, so `drop_cover` can no longer hide every Sessions page window-wide, and no parked view keeps a stale `dragging`. | F-028, F-025 (stuck overlay), F-029; `docs/89-evidence/C/diag-f028.md`; diag/panes-sidebar.md §F-025 | **done** `7791f1b5`. Residual (provider-blind overlay copy, hero collision, a drag that ends during a pending switch) is 8.8 |
| 0.2 | **An agent's `browser_navigate` gets its session's page wherever the session is** (a background session, or a pane not on Page, builds its page instead of timing out at 60 s with "the page did not answer"). | F-031, F-028 | **done** `5c32af5a`; C1 re-run live passed. C2 (the deep-research run that hit F-031) is re-run at Gate 1 under task 1.9 |

---

### Stage 1 — Sessions stay intact

Goal: the S0s. Clicking the session you are in, archiving and unarchiving, switching back: none of it may build a
second lane, empty a transcript or hide an approval. These first, because every later live test trips on them.

| ID | Task | Source | Done when |
|---|---|---|---|
| 1.0 | **Nothing an agent does in a Baaz session writes your own Claude or Codex config.** First, before any further live turn (review P0-1). Claude's `--settings` layer denies `Bash(claude plugin*)`, `Bash(claude mcp add*)`, `Bash(codex plugin*)`, `Bash(codex mcp add*)` with a reason naming Baaz's own paths (no probe needed). `claude-home/settings.json` and `codex-home/config.toml` stop being links: each is a **copy made at spawn that carries the whole of the owner's file** (hooks, plugins, `apiKeyHelper`, Codex memories and all), with Baaz's layer on top, written atomically (temp file + rename, 1.2's naming). A CLI's own write then lands in Baaz's copy. Probe first (§0.4 row 1.0): the Claude precedence of a generated `settings.json` under `--settings`; whether `codex-cli` 0.172.0 writes `config.toml` itself (project trust, notices) and what happens when the file is replaced while other app-servers run — if Codex's own writes must survive, Baaz's copy keeps them across spawns, never the owner's file. Fix the `home.rs` module docs in both provider crates (rule 12). Rule 10: every spawn path that builds a private home (lead, worker, fork, side session for titles). | F-052, F-088, F-043 (CLI install half); diag/skills-memory-env.md §F-052; review P0-1, P0-2 | (a) home tests with a fixture owner `settings.json` (a hook, a plugin, `env`, `apiKeyHelper`) and `config.toml` (`model`, `mcp_servers`, a marketplace, memories): the generated file carries every key and Baaz's layer; neither is a link; a write to the copy leaves the fixture owner file unchanged; settings test for the four deny rules; the rule-32 link test (lists both homes' links, fails on `settings.json` or `config.toml`). Probe notes in `docs/90-evidence/1.0/`. (b) the §0.5 owner-file listing is unchanged across every live run of Gate 1; at the gate, one Claude and one Codex session asked to "install the example-skills plugin" → refused with the reason, owner files unchanged. (c) — |
| 1.1 | **Re-selecting the session you are in does nothing, and no session ever gets a second lane.** A click, a double-click or a reveal of the active session only re-highlights it and re-arms focus: no reopen, no `ResumeSession`, no replaced view, mid-turn or not. A Search pick of the active session does not reopen either, but still seeds the find bar and scrolls to the match (8.5). Separately, **in every build**, the guard sits where a lane is made: `reopen_provider` (`provider_open.rs:1087`) and `open_forked_on_provider` return the existing live runtime for an id instead of opening a second one. That covers every caller: `resume_inner` (`open.rs:613`), the failure view's Retry (`ProviderOpenRetry::Reopen`, `provider_open.rs:1062`; F-020's "Retry fails identically") and the fork-open path (F-061's "active writer" on Codex). No `debug_assert`: the gate runs the release bundle. Rule 10: list `self.active`, `registry` (parked), `open_state.pending_id`, `session_list.provider_sessions`, the terminal service registration, and every caller of `reopen_provider` and `open_forked_on_provider` in the commit message. | F-020 (all three providers, incl. the Claude double-click in the F-089 addendum), F-023 trigger, F-092 (duplicate lanes), F-061 (Codex active writer); diag/lifecycle.md §F-020; review P0-7 | (a) scripted session test: select the active session twice and double-click it, idle and mid-turn → zero provider commands, same lane and view, the turn keeps streaming; a Search pick of the active session → no provider command, find bar seeded; **release-profile test** (no `debug_assert`): a second `reopen_provider` of a live id, from Retry and from a fork open, sends no `ResumeSession` and returns the live runtime. (b) B4 (Codex re-click), C4 (mid-turn re-click), and a re-click + double-click on each provider's open session. (c) `signed-in`, `transcript-live` |
| 1.2 | **Two writes of one session's MCP config cannot collide.** The temp file name carries pid plus a counter, so concurrent writers never rename each other's file away ("could not write the terminal MCP config: No such file or directory"). | F-020 (Claude); diag/lifecycle.md §F-020 | (a) unit test: two threads write `<support>/mcp/<id>.json` at once 100×; both succeed and the file parses. (b) with 1.1. (c) — |
| 1.3 | **A Muse session reopened after its lane went shows its whole history and its own model.** When a lane (re)binds a session, its fold copy starts empty (`close_session` on the last lane's unbind, or on a new bind), so the history page folds into the new view; the envelope's model reaches the new view's chip. `MuseFold::close_session` gets its production caller. Rule 10: hub `routed.routes`, `routed.fold.sessions/pinned/recent`, `tracker`; Baaz `registry`, `self.active`. | F-023, F-046; diag/lifecycle.md §F-023 | (a) hub fixture test: bind → page (N turns) → unbind → rebind → page yields N turns and the session's model; the archive → unarchive path in `list.rs` likewise. (b) Q1 (Muse archive → unarchive), B5 (Muse part, not run because of F-023), switch away and back on a Muse session. (c) `transcript-full`, `settings-archived` |
| 1.4 | **A steer never folds the running turn.** **Step one, before any change (F-073 is the S0 and its part 2 is an unreproduced hypothesis):** build the fixture from the recorded rollout of the failing worker (`rollout-2026-11-30T11-00-51-01a22aef….jsonl`, named in F-073) and show the failing order in a test. If the recorded order does not reproduce a hidden card, stop and re-diagnose (§0.1 step 2) and write it in the status note. Then: "Settled" is decided by the running turn's id, not by its position; a steer echoed mid-turn is drawn where it was sent, and everything the turn does after it (the answer to the steer, approval cards, the live status row) draws below it. Applies to Codex (`userMessage` echo of the same turn) and to any provider echo of a steer. | F-073 (part 2: the card drawn inside the folded turn), F-019; diag/approvals-workers.md §F-073, diag/transcript-composer.md §F-019; review P0-6 | (a) the recorded-rollout fixture fails before the change and passes after; Codex fold fixture: `turn/started` → items → `userMessage` echo → `agentMessage` + elicitation → order is steer bubble, answer, open approval card; render test: a running turn that is not last is not folded. (b) B4 (Codex steer drawn before its answer), J5. (c) `transcript-live`, `transcript-toolshapes`, new entry `steer-mid-turn` (Codex fixture replay) |
| 1.5 | **"Waiting for approval…" means a card is waiting.** The status phase and Needs-you are derived from pending approval cards in open turns; a turn's parked provider taps are dropped when that turn completes or is interrupted, so a later plain wait reads "Working…". Rule 10: `external_approvals`, `cached_pending_approval`, Codex `shared.approvals`, `elicitation_sites`; enumerators `waiting_on_you`, `row_pending`, `has_pending_approval_card`. | F-073 (part 1), F-073b note; diag/approvals-workers.md §F-073 | (a) unit: a parked tap whose turn completes without a card → `waiting_on_you` false and the phase reads Working. (b) J4, S5. (c) `sidebar-needs-you`, `approval-vocabulary` |
| 1.6 | **A worker that needs the person says so on its lead.** The lead's Workers row folds the worker runtime's pending approval: "Needs you · <tool>", amber, with Open beside; the nested sidebar row shows the amber dot. No new state: read from the worker runtime. | F-073, F-086; diag/approvals-workers.md §F-073 ("Workers block cannot show any of this") | (a) orchestra test: worker runtime with a pending card → `workers_view` row is NeedsYou. (b) J4, S2. (c) `workers-block`, `workers-sidebar`, new entry `workers-needs-you` |
| 1.7 | **Every child is reaped.** A git job a read starts is always finished, or killed and waited, before the read returns; a `Job`'s `Drop` kills and waits its child, so an early return (every non-git folder) leaves no zombie. Audit the other two-job reads named in the diag. | F-092 (zombies); diag/lifecycle.md §F-092 | (a) unit: `read_tree` on a non-git folder 20× → no `<defunct>` child of the test process; `Job` drop test. (b) T6 (a 2-hour soak at the gate: zero `<defunct>`). (c) — |
| 1.8 | **Ended and stopped work lets go of its CLI.** A worker whose task ended (Reported, Stopped, failed) has its CLI and runtime released once its lead has read the result; a runtime kept alive only by a pending card from a turn that has ended (`must_stay_alive`, `session.rs:2769`, reading `external_approvals` taps 1.5 drops) is released. Then T6 is re-measured. With 1.1 (no duplicate lanes) and 1.5 (no stale taps) this removes most of T6's 9 Claude and 5 Codex CLIs. Rule 10: the terminal service registration, Claude `<support>/mcp/<id>.json`, the browser registry, Muse hub routes, `registry.orchestra.workers`, the goal row — each released or kept, listed in the commit. | F-092 (one live CLI per session ever opened); diag/lifecycle.md §F-092; review P1-2 | (a) registry tests: an ended worker's runtime is shut after its lead's `task_wait` returns; a runtime with only a stale tap from an ended turn is shut; one with a live card is kept. (b) T6 re-measured after this task: the CLI count and what still holds each one, in the status note. (c) — |
| 1.8b | **An idle session lets go of its CLI — only if 1.8 leaves the count unbounded.** If T6 after 1.1, 1.5 and 1.8 still grows with sessions touched: a parked session idle for 10 minutes hangs up its lane, and reopening resumes quietly as reopen does today. Never while any of these hold: a running turn; a pending card or question; a provider-owned background process (Codex unified-exec `npm run dev`, a Claude background shell) that would die with the CLI; a worker whose task is Running though its turn is idle; a goal in `usage_wait`; a lead waiting on `task_wait`. Probe first (§0.4 row 1.8b): does a resumed Codex or Claude session keep or lose its background processes. The idle clock lives on `SessionRuntime` (rule 9) and reads `crate::runtime::clock()` so a capture can freeze it. Rule 10: as 1.8. Otherwise `not needed`, with T6's numbers. | F-092; diag/lifecycle.md §F-092; review P1-2 | (a) registry test with a frozen clock: parked idle > 10 min → lane shut; reopen → `ResumeSession`; each of the six exclusions keeps the lane. (b) T6: after 2 h, live provider CLIs ≤ sessions open or running + live workers. (c) — |
| 1.9 | **An agent's `browser_read` answers on the session's page.** C2's re-run confirms the `browser_read` TypeError (F-031) is gone after 0.2; if it is still there, diagnose it (cause and file:line in the status note) and fix it here. | F-031; review P2-4 | (a) if a fix is needed: a test on a fixture page that fails before it. (b) C2. (c) — |
| 1.10 | **Fork and "Branch from here" are hidden until they work.** Rule 13: F-061 is S1 on all three providers and makes a session with none of its history. Both controls are hidden on every provider now; 10.5 shows them again per provider as each fork passes its probe. | F-061; review P1-10 | (a) render test: no Fork row in the session menu and no Branch from here on a turn, per provider. (b) — (G3 is re-run at Gate 10). (c) `session-menu-header`, `branches-message` |

**Gate 1:** the standard gate, plus live: a re-click / double-click / Search-pick of the open session on each
provider (idle and mid-turn); B4 (all three), C4 (Codex), Q1 (Muse archive → unarchive), B5 (Muse, first run),
C2 (Stage 0 owed); **the F-073 path:** a Codex worker mid-turn receives a `task_send` from its lead, then calls a
Baaz act tool → the card is on screen (found by `app_ax_find`), below the steer, and the lead's row says Needs you;
repeated with Baaz's own "checked your work" message as the trigger (the 12:00 case); T6 (2-hour soak: zero zombies,
CLI count bounded); a Claude and a Codex session asked to install a CLI plugin are refused (1.0), owner files unchanged.

---
### Stage 2 — Unattended means unattended

Goal: Codex in Auto and every worker run without stopping for Baaz's own tools, and workers report. This is where
the benchmark loses (bench.md: Codex I1 at 8× native input and 7× the time, two minutes of it waiting on three
Baaz-tool cards; D2 three stops; G1 eight stops; I3 eleven). Research Gap 9 is the design.

| ID | Task | Source | Done when |
|---|---|---|---|
| 2.1 | **One table classifies every Baaz tool** as `read` (search, read, list, status, snapshot, screenshot), `act` (terminal, browser actions, memory save, pane and changes actions, delegate) or `consent` (what Baaz already guards with its own card, e.g. pressing Submit, a push). MCP annotations are derived from it: `readOnlyHint` on every read (adds `session_search`, `session_read`, `code_find`, `agents_available`, `task_status`, `task_wait` to today's hand list), `destructiveHint: false` where true. Rule 33. **Network-reaching reads** (`browser_navigate`, `browser_fetch`, on the read list today, `mcp-bridge/src/lib.rs:428,433`) get their own mark in the table: they stay free in Auto, Full and Read-only (a Read-only reviewer must open the app, F5) but **follow the mode in Ask**, like Claude's own WebFetch; Browse tab chats keep round B6's rule (no asks for the person's own tabs). D36 records the choice. A Read-only worker's `session_read` / `session_search` are limited to its lead's project. | F-030, F-054; diag/approvals-workers.md §F-030; research Gap 9; review P1-13 | (a) ratchet test in mcp-bridge: every registered tool has a class; a `tools/list` snapshot test shows the annotations; a test that `browser_navigate` asks in Ask and not in Auto; a test that a Read-only worker's `session_read` of another project's session is refused. (b) through 2.2–2.4. (c) — |
| 2.2 | **Codex never asks for Baaz's own read tools, and in Auto or Full not for its act tools either — whatever the mode is now.** Two mechanisms, both already in the code: **read tools** carry 2.1's `readOnlyHint` annotation only (verified today, `mcp-bridge/src/lib.rs:416-420`; right in every mode, no config); **act tools** are answered by the Codex pump at the elicitation, by class × the running turn's mode, at the seam `read_only_mcp_answer` uses (`provider-codex/src/child.rs:126-136`): accept in Auto and Full, a card in Ask, decline in Read-only. Consent tools always go to Baaz's own guard. No `approval_mode` override on argv or in `thread/start` (it is fixed for the life of the app-server or thread, while the mode changes per `turn/start`, `child.rs:124-125,170`), never anything in `config.toml` (rule 26/32). The same shape as 2.4 (Muse/ACP), so rule 33 has one code path. Probe first (§0.4 row 2.2: does 0.172.0 still send the elicitation for an unannotated tool under `on-request`). Rule 10: the per-session mode (`mcp_gate_mode`) and every reader of it — the pump's answer, `read_only_mcp_answer`, the Workers row's mode, a worker's inherited mode. | F-030, F-056, F-072, F-054, F-089 (approval half), F-068 (part); bench.md I1, D2; review P0-3 | (a) pump tests per mode (Ask, Auto, Full, Read-only) for a read, an act and a consent tool; a mode-change test: start in Auto, switch to Read-only, call an act tool → refused; switch to Ask → one card; the probe result in `docs/90-evidence/2.2/`. (b) G1 (Codex: no stop for a Baaz tool), D2 (Codex), I3, U9, R2, H1; X2 I1 and D2 Codex rows re-run (2 each). (c) — |
| 2.3 | **Claude allows Baaz's tools by class.** Baaz's `--settings` layer carries `permissions.allow` for every read tool in every mode and for act tools in Auto and Accept, re-sent with the deny list on every live mode change (review P0-3). Rule 10: the per-session mode and the layer derived from it — every `apply_flag_settings` caller. The Read-only layer (`dontAsk` + deny) adds allow rules for Baaz's read and finish tools (`report`, `escalate`, `task_status`, `task_wait`, `agents_available`, `session_search`, `session_read`, `code_find`, terminal and browser readers); deny still wins for acting tools. | F-079 (Claude), F-054; diag/approvals-workers.md §F-079 | (a) argv test per mode; the existing `dontAsk` test extended with "report is allowed, terminal_run is denied"; a live-mode-change test: Auto → Ask through `apply_flag_settings` removes the act-tool allows, and allow and deny ride together in the one `permissions` key (an apply replaces the layer's whole key, `argv.rs:193`). (b) L1, L2 (Claude workers report with no prod), F5. (c) — |
| 2.4 | **Muse and ACP answer Baaz's tool requests from the same table.** The host answers a Muse/ACP permission request for a Baaz tool by its class and the session mode. Probe why the Muse worker never called `report` (§0.4) and fix the cause, or write it down if it is the model's. `session_read` on a Muse worker falls back to the live runtime's turns when the store has none yet, so a lead can read what a Muse reviewer wrote (the diag's "likely" half of F-079). | F-079 (Muse, both halves); diag/approvals-workers.md §F-079; review P1-4 | (a) host test: Muse Read-only request for `report` and `session_read` → allowed; for `terminal_run` → refused; a Muse worker with one unsettled and one settled turn → `session_read` returns both. (b) L1, L2 (Muse worker reports). (c) `acp-approval` |
| 2.5 | **A browser form costs one consent.** Typing into fields follows the session mode with no per-field card; pressing Submit/Send asks once, through Baaz's own guard ("Send always asks"), with no provider elicitation on top. | F-068; diag/approvals-workers.md §F-030 (`browser_act` destructive hint) | (a) pump test: in Auto, a Codex `browser_act` type is accepted at the elicitation and a Submit goes through Baaz's guard only; a fixture form fill with 5 fields raises one card. (b) I3 (one ask, for the submit). (c) `approval-vocabulary` |
| 2.6 | **"This session" on a card says so, and repeats stop asking.** An accept-for-session press settles as "Allowed for this session" (a new aui `ApprovalState` variant). A Codex command card that carries an exec-policy amendment names its prefix on that same choice — "Allow `npm …` for this session" — and sends the amendment, **only if the probe (§0.4 row 2.6) shows the amendment lasts for the session alone**: then it is the existing "for this session" choice with a narrower label, not a new concept. If it persists in `codex-home` (every project, after a restart), it is not offered without the owner's yes (Needs owner 8; default: not offered), and nothing is written under `~/.codex` either way. agentic-ui change: gallery entry for the new face. | F-030 (sub-issue), F-056, F-062 note; diag/approvals-workers.md §F-030; review P1-6 | (a) fold tests: `acceptForSession` → AllowedForSession face; on a session-scoped probe result, the prefix choice sends `proposedExecpolicyAmendment`; the probe note in `docs/90-evidence/2.6/` (where stored, scope, survives a restart, nothing under `~/.codex`). (b) G1, H1 (a second `npm …` command does not ask). (c) `approval-vocabulary`, `acp-approval`; `gallery-baseline.py` |
| 2.7 | **A worker that stops without reporting is prodded at once.** When a worker's turn settles while its task is Running and no `report` came, Baaz sends one nudge immediately (Baaz origin, rule 35), not after 10 quiet minutes; after a second turn ends without a report, the worker's last reply is taken as its report and goes through the same done-check (docs/85 14.5) as a real `report`; a writer with no commit settles as "Stopped without reporting", never Reported; the lead is woken either way. | F-079; diag/approvals-workers.md §F-079; review P1-3 | (a) orchestra tests: settle without report → nudge sent within the tick; second settle → a reviewer's task Reported with the reply text, lead woken; a writer with no commit → "Stopped without reporting", the check never skipped. (b) L1, L2, U6 (no person prod needed). (c) `workers-block` |
| 2.8 | **A worker can look at its lead's page.** A worker's browser readers (`browser_tabs`, `browser_read`, `browser_snapshot`, `browser_screenshot`) resolve to its lead's session page when the worker has none of its own; acting on it is refused. Rule 10: the browser registry by session id and `registry.orchestra.workers`. | F-054 (page half); diag/approvals-workers.md §F-054 | (a) routing test: worker read → lead page; worker act → refused. (b) F5 (the reviewer sees the app). (c) — |
| 2.9 | **Codex costs what native costs on everyday asks.** `session_search` never returns the calling session; the appended note says to search other sessions only when the person refers to earlier work (byte-stable per session, rule 17); `browser_read` returns a capped summary by default (title, headings, links, first part of the text) with `detail: true` for the full text (docs/85 rule 19). | F-030 (CC update: "every new task starts by searching for itself"), F-089; bench.md C1, I1 | (a) tests: search excludes the caller; `browser_read` default stays under the cap on a fixture page; `scripts/tool_choice_eval.py` no worse. (b) C1 and I1 X2 rows re-run on Codex (2 each): no Baaz-tool waits; the input-token ratio to native and the remaining causes are recorded in bench.md, not a gate bar (review P2-5). (c) — |
| 2.10 | **Every permission waiting on the person has a card.** A second (third …) concurrent Claude `can_use_tool` request while one is parked gets its own card, in arrival order, and its tool row reads waiting, never Running; Stop withdraws all of them (1.5). Added at Gate 1. | F-094 | (a) adapter/host test: two parked requests → two cards, both answerable in either order, rows not Running. (b) the Gate 1 case again (two Bash calls at once in Ask) at Gate 2. (c) `approval-vocabulary` |
| 2.11 | **The mode on the chip is the mode the turn runs in, and every card's choices work.** A Codex session's first `turn/start` carries the mode the chip shows at Enter, whatever the draft's mode or provider was before (a lane opened under an older mode is re-moded or opened again); "This session" is shown on a Codex card only where Codex accepts it for that request, and a pressed choice settles the card at once (or says why it could not). Added at Gate 2. | F-109, F-110 | (a) adapter/lane test: draft Ask → provider Codex → Auto → send: the first `turn/start` carries `on-request`; fold test: a decision the request does not list is not offered, an accepted one settles the card. (b) H1 and G1 at Gate 2 in Auto with no reads asking. (c) `approval-vocabulary` |

**Gate 2:** the standard gate, plus the probe notes, plus live: G1 (Codex), D2 (Codex), I3, U9, H1 (approval
count), R2 (approval count), L1, L2, F5, U6; the X2 Codex rows for C1, I1, D2 re-run and written into bench.md as
"after Stage 2". The F-073 path once more, with a **command approval in Ask** as the card (Stage 2 removed the
Baaz-tool asks that made it easy to hit): a Codex worker steered mid-turn, then asked to run a command → the card is
on screen below the steer (review P0-6). The owner-file listing (§0.5) unchanged before and after.

---

### Stage 3 — Goals do what you asked

Goal: a goal starts only when the person sets one, is judged by its own condition, ends cleanly, and survives a
restart. All causes are in diag/goals.md.

| ID | Task | Source | Done when |
|---|---|---|---|
| 3.1 | **A goal starts only from an explicit form**: `/goal <condition>`, or "keep going until", "keep working until", "don't/do not stop until" followed by a clause. Never from bare "until" or "keep going", and never when the clause waits on the person ("until I say", "until you understand", "ask me", "grill me", "wait"). No chip on the bare forms. Write the change to docs/85 15.1's design in the status note (rule 12). | F-035, F-076; diag/goals.md §F-035 | (a) detector table test with every sentence from the run as a negative (C3 "Grill me … until you understand", U7 "until I say which one", U8 "keep going here with: …") and H1/H2's forms as positives. (b) C3 (Muse: no goal), U7, U8. (c) `goal-offer` |
| 3.2 | **Stop on the pill ends the goal and nothing else.** No retract: the running turn and the person's prompt stay. A queued goal message is unqueued. The provider's own goal is cleared: Codex `SetGoal None`; Claude its native clear (probe, §0.4), queued after the current turn. A "Goal stopped" row tells the agent the goal is over. Typed `/goal clear` takes the same path. | F-035 (update), F-076, F-078; diag/goals.md §F-035, §F-078 | (a) session test: pill Stop during a running turn sends no `InterruptTurn`; a queued `/goal …` is removed; a Claude session gets the clear after the turn. (b) U7, O3 (no stale goal acted on), C3. (c) `goal-running`, `goal-paused` |
| 3.3 | **The Muse/ACP goal loop never answers for the person.** After a turn that asks the person something — defined as a question card, or the provider's own blocked / needs-input status — the goal pauses as "Waiting for you" instead of sending the continue text. A reply that merely ends in "?" does not pause. | F-035; diag/goals.md §F-035 (part 2); review P2-2 | (a) goals test: a turn ending in a question card → no continue sent, state WaitingForYou; a provider needs-input status → the same; a plain reply ending in "?" → continue sent. (b) C3 (Muse), H3. (c) `goal-paused` |
| 3.4 | **A goal gets a check only when its condition names one** (a backticked command, "tests pass", "the build passes"). The check is never appended to the words sent as the goal; the pill shows it ("Check: `npm test`") or "Judged by the agent's goal status". | F-063, F-066; diag/goals.md §F-063 | (a) tests: "until lighthouse scores 100" → no check; "until `npm test` passes" → check `npm test`; the text sent equals the condition typed. (b) H2 (bubble shows only the typed words), H3. (c) `goal-running`, `goal-met` |
| 3.5 | **A goal is judged by the right thing.** The check named in the condition is re-detected when judging, so a test script added during the goal is used. With no check, a native goal (Codex, Claude) is Met only on the provider's own completion (Codex `thread/goal/updated` `complete`; Claude the signal the probe finds, §0.4 row 3.5), never on any turn end; Muse/ACP use the evaluator on the condition. **When there is no signal and no evaluator** (no Claude signal found, or the evaluator skipped off subscription billing, rule 27): the goal stays Working until the person stops it, with docs/85 Stage 15's turn and token limits unchanged (the 35-turn runaway rule); the pill says "Stop it when you are satisfied". | F-062, F-066; diag/goals.md §F-062; review P1-5 | (a) judge tests for each branch (check present, added mid-goal, none + native complete, none + native turn end → not Met, evaluator, no signal and no evaluator → stays Working and the turn limit still stops it); the Claude probe note in `docs/90-evidence/3.5/`. (b) H1 (Met by `npm test`, ≥ 30 tests), H2. (c) `goal-met` |
| 3.6 | **The pill's numbers move while the goal works.** Tokens come from the live usage ticks (Codex `thread/goal/updated`, the turn's running usage), elapsed from the start time (rule 36). | F-062 (counters); diag/goals.md §F-062 | (a) view test with a frozen clock and fixture ticks. (b) H1 (not "0 turns · 0 tokens" after minutes of work). (c) `goal-running` |
| 3.7 | **A goal comes back with its session.** When a session's runtime opens (open, reopen, cache landing), its goal row loads unless Stopped or Met, so a paused goal shows Resume / Stop after a relaunch. `/goal pause`, `/goal resume` and `/goal clear` are verbs, and `/goal` is in the slash menu. Rule 10: the `goal` table, `SessionRuntime::goal`, `registry.runtimes`. | F-065; diag/goals.md §F-065, diag/lifecycle.md §F-065 | (a) tests: save paused → reopen → pill with Resume; `/goal resume` calls `resume_goal`, never `start_goal("resume")`; slash-menu snapshot has `/goal`. (b) H3. (c) `goal-paused`, `composer-commands-codex`, new entry `goal-paused-relaunch` |
| 3.8 | **One goal state on Muse.** Baaz drives Muse's own goal (set, pause, clear) through its methods, or tells Muse not to create one, whichever the probe shows works (§0.4); Baaz's pill and Muse's card never disagree. | F-065 (two goals); diag/goals.md §F-065 | (a) fold/translate fixture: Baaz pause → Muse goal paused. (b) H3 (Muse), H4 (first run). (c) — |
| 3.9 | **A typed goal on Muse is sent once, and Pause sends nothing.** When Baaz sets a native goal from the person's message (Muse `goal/set` wakes its own goal turn), the person's message is that goal's words: it is shown once as sent, never left "queued" to go after the goal turn. Pause pauses the goal (`goal/pause`) without retracting the person's own words and without sending anything queued; Stop on the pill likewise. The pill's turns, tokens and elapsed keep what was spent across Pause, Resume and a relaunch. Check the same path on Codex (`SetGoal` on a typed goal) for the same queue. | F-118 (Gate 3) | (a) session test from Muse fixture frames: typed goal → one user message, no queued copy; Pause → `goal/pause`, no retract of the person's message, no send; counters unchanged by Pause. Mutation-checked. (b) H3 again (Muse). (c) `goal-paused` / `goal-running` unchanged |
| 3.10 | **A Muse goal survives a quit.** A held native goal (`native_pending`) is saved with the goal row and sent when the session reopens; on a `GoalCommand` provider the reopen and the end of a usage wait send no Baaz continue text (no queued copy behind Muse's own goal turn); a turn that ended while Baaz was closed is drawn ended on reopen (no dead spinner); Pause on a goal the provider does not hold says so instead of reading Paused; counters keep what was spent across a quit. | F-119, F-118 addendum (Gate 3) | (a) session tests: quit with a held goal → reopen sends `goal/set` once and no continue text; a usage wait's end on Muse sends no text; a reopened session whose turn ended while closed draws it ended; counters restored. Mutation-checked. (b) H3 again: quit mid-turn, reopen, Pause, Resume. (c) `goal-paused-relaunch` |

**Gate 3:** the standard gate, plus live: H1 (Codex), H2 (Claude), H3 (Muse, with a quit and relaunch), H4 (first
run; the usage limit may be the scripted `usage_wait` state on the check build, recorded as such), C3, U7, U8, O3.

---

### Stage 4a — Your own setup stays yours: isolation

Goal: nothing an agent does in Baaz lands in the owner's `~/.claude` or `~/.codex`, and every provider's shell sees
the same PATH while the user SessionStart hook keep running. Task 1.0 already made `settings.json` and `config.toml`
copies and denied the CLI installers on Claude; this stage closes the remaining links (`plugins` in both homes,
Codex's `skills`), the Codex half of the refusal, and PATH parity (F-064). Dropping the user's hooks and plugins is
not done unasked: it is 4.1b, an owner question with the default "keep them" (review P0-2). Designs: research Gaps
4, 5, 8. Memory (was 4.7) and the login wall (was 4.8) moved to Stage 6 as 6.5 and 6.6 (review P1-1).

| ID | Task | Source | Done when |
|---|---|---|---|
| 4.1 | **Claude's `plugins` folder is Baaz's, and your plugins still load.** `claude-home/plugins` stops being a link to `~/.claude/plugins`: it becomes a Baaz-owned folder whose `installed_plugins.json` and `known_marketplaces.json` are copied from the owner's at spawn and whose plugin content (`cache`, `marketplaces`) is reached through per-entry links (the probe decides the depth), so the owner's plugins keep loading (4.1b's default) and an install that slips past 1.0's deny lands in Baaz's copy. On first launch the old link is replaced (only Baaz's own link files are removed). `CLAUDE.md`, `agents`, `commands`, `skills` (per-skill links, docs/85 16.2) are unchanged. Probe first (§0.4 row 4.1). | F-052, F-088; diag/skills-memory-env.md §F-052; review P0-2 | (a) home test with a fixture owner `plugins` folder holding one plugin: the plugin is listed in Baaz's copy; a write to Baaz's `installed_plugins.json` leaves the fixture owner's unchanged; the rule-32 link test now also fails on a `plugins` link. (b) F4, M2 (nothing written to `~/.claude`). (c) — |
| 4.1b | **Baaz sessions stop running your hooks and plugins — only if the owner says so.** `blocked` on Needs owner 5; the build proceeds on the default (keep them) and nothing else waits on this row. If the owner says stop: the copy from 1.0 leaves out `hooks`, `enabledPlugins`, `extraKnownMarketplaces` and `statusLine`, and 4.1's folder starts empty; `apiKeyHelper` stays (rule 31: signing in belongs to the CLI); 4.9's PATH hook is then not needed. The trade: terminal parity and the owner's guard hooks (a PreToolUse block, a formatter) against PATH parity without a fix-up hook and less plugin context per turn. | F-064, F-052; bench.md B1; diag/skills-memory-env.md §F-052 ("an owner decision"), §F-064; review P0-2 | (a) on "stop": home test with a fixture owner `settings.json` (a hook, a plugin, `env`, `apiKeyHelper`) → the generated file has `env`, `permissions`, `apiKeyHelper`, no hook, no plugin. On "keep" or no answer: marked `not needed`, with the answer recorded. (b) on "stop": H2. (c) — |
| 4.2 | **Codex's private home links nothing of yours that it can write.** `codex-home/plugins` is not linked: a Baaz-owned folder in 4.1's shape if the probe shows Codex loads the owner's plugins from it. `skills` becomes a Baaz-owned folder of per-skill links to the entries of `~/.agents/skills` and `~/.codex/skills` (as Claude's did in docs/85 16.2), so a skill install lands in Baaz's folder. `auth.json` and `AGENTS.md` stay linked. `config.toml` is 1.0's copy and carries the owner's whole file, Codex's memories feature included (no finding asks to strip it). Amend docs/85 rule 26 to "never write the owner's file" in the status note. | F-088, F-043 (Codex half); diag/skills-memory-env.md §F-052, §F-043; review P0-2 | (a) home test with a fixture `~/.codex`: no link to `config.toml` or `plugins`; each `skills/<name>` link resolves; the copy keeps every key of the fixture. (b) M2 (nothing written to `~/.codex`). (c) — |
| 4.3 | **A Codex agent cannot install a CLI plugin or MCP server either.** The Codex half of 1.0's deny: an exec-policy rule or approval config that refuses `codex plugin …`, `codex mcp add …`, `claude plugin …` and `claude mcp add …` run by a Codex agent, per the probe (§0.4 row 4.3). If Codex offers no such seam, write that down; 1.0's copy still keeps the write out of the owner's file. No transcript row for owner-file changes: with the write path closed, the §0.5 listing in every gate is the detector (review P1-12). | F-052, F-088, F-043; diag/skills-memory-env.md §F-052 | (a) launch test for the rule (or the probe note that there is no seam, and a home test that Codex's write lands in Baaz's copy). (b) M2 on Codex: "install … as a plugin" is refused or lands in Baaz's copy; owner files unchanged. (c) — |
| 4.9 | **Every provider's shell sees the same PATH, with your hooks still running.** Baaz's `--settings` layer adds a SessionStart hook that restores the login shell's PATH order after the user SessionStart hook have run (the user's hook that put Homebrew before nvm is F-064's cause). Probe first that a `--settings` hook runs after the user-settings hooks (§0.4 row 4.9); if the order is not guaranteed, write it down and find the seam that is before building. A test asserts Claude, Codex and Muse children get the same PATH for one project; when the login-shell probe times out, the fallback keeps version-manager directories (nvm) before Homebrew. Not needed if 4.1b ends "stop". | F-064 (both routes); diag/skills-memory-env.md §F-064; review P0-2 | (a) `env_path` tests (probe result, timeout fallback order); settings test: the SessionStart hook is in Baaz's layer; the hook-ordering probe note in `docs/90-evidence/4.9/`. (b) H1/H2: `node -v` equal on Claude and Codex with the user's hook still on. (c) — |
| 4.10 | **An agent's terminal command gets the same install refusal.** A command an agent sends through Baaz's terminal tools (`terminal_run`, and any other path that types into a terminal for an agent) is checked against the same list 4.3 refuses (`codex plugin(s)`, `codex mcp add`, `claude plugin(s)`, `claude mcp add` / `add-json` / `add-from-claude-desktop`, incl. inside `cd … &&` chains and by absolute path) and refused with 4.3's text before anything is typed; the person's own typing in the dock is never checked. | F-120 (Gate 4a) | (a) mcp-bridge/terminal test: each refused form via `terminal_run` returns the refusal and types nothing; an allowed command runs; the dock's own input path is not checked. Mutation-checked. (b) Gate 4a refusal half re-run on Codex and Claude through the terminal. (c) — |

**Gate 4a:** the standard gate, plus the rule-32 link test, plus live: H1, H2 (`node -v` equal across providers), the
install-refusal half of M2 and F4 on Claude and Codex, a Baaz Claude session still runs the user's hooks (4.1b's
default), and the owner-file listing (§0.5) unchanged across every live run in the stage.

---

### Stage 4b — Skills for every agent

Goal: one way to add a skill that every provider sees, and a Skills page that is everyone's. Design: research Gap 4,
narrowed by docs/85 16.2 (`~/.agents/skills` is the canonical folder) and review P1-7.

| ID | Task | Source | Done when |
|---|---|---|---|
| 4.4 | **One way to add skills for every agent.** `skills_add {source: git URL or folder}` (bridge tool, `act`) and "Add skills from a link" on the Skills page open one sheet, the existing import preview: Baaz shallow-clones into a temporary folder, lists each `SKILL.md` with name, description, licence and any scripts, runs nothing, and the person ticks. Ticked skills are installed into `~/.agents/skills/<name>`, docs/85 16.2's canonical folder (Codex reads it natively, Claude through the per-skill links, Muse/ACP through the capped paste). The sheet names that folder, and the person's tick is the consent (rule 32). No "Also add to my own setup" tick box, no new Codex mechanism. Each pack is pinned to its commit; Update re-runs the sheet. A plugin pack contributes its `skills/` only; the sheet says what was skipped. The note gets one line: "To add a skill for every agent use skills_add; never a CLI plugin install." **Waits on Needs owner 6** (D13); if unanswered after Gate 11, it is built on the default above before docs/89 Phase 6. If the owner picks Baaz's store instead: `<state>/skills/<host>/<owner>/<repo>@<commit>`, exposed through the private homes (Codex via `skills/extraRoots/set` or 4.2's links, probe §0.4 row 4.4), still with no tick box. Mock first (rule 30). Concept 3. | F-052, F-088, F-044 (git URL); research Gap 4; review P1-7 | (a) core tests against a local bare-repo fixture (no network) and a temp HOME: clone, list, tick → the skill is in `<HOME>/.agents/skills` and in all three providers' catalogs; the step verb returns `Err` when nothing is ticked; nothing in the clone is executed. (b) M2 ("install … so all my agents can use them" ends with the skills seen by all three), F4, M3 (first run), N2 (Codex). (c) `skills-import-preview`, `skills-page`, `skills-add-menu`, new entry `skills-add-link`; `gallery-baseline.py` |
| 4.5 | **The Skills page is everyone's.** Its main list is skills × providers: every row shows Claude Code, Codex and Muse. Sharing is automatic: every skill in the owner's `~/.claude/skills`, `~/.agents/skills` or a repo's skill folders reaches each provider through Baaz's private homes (Claude's per-skill links, 4.2's Codex per-skill links, Muse's paste), so there is no Share control (review P1-12, docs/85 1.0); a provider that still cannot see a skill reads "Not seen" with its reason. Codex's built-in skills are listed read-only. The Muse-framed header line goes (rule 14). The import trail reads "N new · M already here". The `/` menu on Codex lists the skills Codex sees. | F-044; diag/skills-memory-env.md §F-044 | (a) catalog tests (three columns; a skill only in `~/.claude/skills` is seen by Codex through 4.2's links; built-ins); Codex `menu_rows` test. (b) M1, N2 (Codex `/`). (c) `skills-page`, `skills-folders`, `skills-page-light`, `skills-empty` |
| 4.11 | **A skill picked from the `/` menu runs on every provider.** On Codex the pick inserts `$name` (Codex's own skill mention), never `/name`; on Claude and Muse it inserts what each provider runs (check each: Claude `/name`, Muse its paste); a typed `/name` that matches a Codex skill is sent as `$name`. Added at Gate 4b. | F-122 (Gate 4b) | (a) composer test: picking a skill row on Codex inserts `$name`; a typed `/name` naming a Codex skill goes out as `$name`; Claude and Muse unchanged. Mutation-checked. (b) N2 again on Codex ("did a skill's instructions arrive" → yes). (c) `composer-commands-codex` |

**Gate 4b:** the standard gate, plus live: M1, M2, M3, N2, F4 (skills half; F4 closes at Gate 7b), and the owner-file
listing (§0.5) unchanged apart from the skills ticked on 4.4's sheet.

---

### Stage 4c — MCP servers in Baaz

Goal: a person can add an MCP server once in Baaz and every provider's sessions get it, with no secret on a command
line or in a plain file. Design: research Gap 5, narrowed by review P1-14.

| ID | Task | Source | Done when |
|---|---|---|---|
| 4.6 | **MCP servers are added in Baaz, by a person.** Settings › MCP gets "Add an MCP server": name; stdio command, args and env, or URL and headers. This cut: **All projects** only, no agent-facing `mcp_add` tool (the note tells an agent to say "add it in Settings › MCP"; F-043 asks for Add / Edit / Remove by a person). Stored in `<state>/mcp-servers.json`, secrets in the Keychain. A secret never reaches argv or a plain file: Baaz sets it as an environment variable on the provider child and the server entry references the variable (the field per CLI from the probe, §0.4 row 4.6). Passed per launch: Claude a second `--mcp-config` (works under `--strict-mcp-config`), Codex `mcp_servers.<name>` overrides, Muse session MCP; workers get their lead's list. A row is hidden from sessions whose provider cannot take it (rule 13). The servers each CLI already has stay listed read-only. Fix the `settings.rs` comment (§1.3). Probe first. Mock first. Concept 4. | F-043; diag/skills-memory-env.md §F-043; research Gap 5; review P1-14 | (a) launch tests per provider with a fixture stdio server (no network); Keychain stub test; a test that no secret value appears in any provider argv or in any file under `<support>/mcp/`. (b) M4. (c) `settings-mcp`, new entry `settings-mcp-add`; `gallery-baseline.py` |

**Gate 4c:** the standard gate (agentic-ui gate too if the sheet's mock changed it), plus live: M4, and the
owner-file listing (§0.5) unchanged.

---
### Stage 5a — Orchestration: worktree, check and land

Goal: J4 as the person asked it ("a Codex writer, a Muse reviewer on xhigh, fixes, land; only bother me for
blockers") starts the writer from what the lead just approved, judges only the writer's change, and lands it without
touching the person's own uncommitted work. Stage 1 made worker approvals visible and Stage 2 removed the Baaz-tool
stops; Stage 5a fixes the base, the check, the land and the folders; Stage 5b the steer, the voice and the status
(review P1-1).

| ID | Task | Source | Done when |
|---|---|---|---|
| 5.1 | **A writer's worktree starts from the lead's current state, and landing it carries only the worker's change.** The worktree is cut at the lead folder's `HEAD` (never `origin/<default>`). The lead's uncommitted state is captured as a snapshot commit built with a temporary index (`git stash create` leaves untracked files out): tracked changes always; untracked files only when not ignored, each under 1 MB and 20 MB in all, the rest listed as skipped. The lead's tool result lists what was carried and what was skipped. The snapshot is a base for the worker's tree and for diffing, **never an ancestor that lands**: the worker's branch starts at the snapshot, and `task_land` replays only `snapshot..branch` onto the lead (`git diff snapshot branch \| git apply --3way --index`, or a cherry-pick of that range) and commits only the replayed paths, instead of `git merge --no-ff` of the branch (`baaz-core/src/land.rs:69`). Landing on a lead that still has uncommitted work is allowed when the replay touches none of those paths; otherwise it refuses naming the paths (today `land.rs:50-55` refuses any dirty project, which is exactly the case 5.1 exists for). `task.base` is the snapshot. Rule 10: every holder of `task.base` — the done-check (5.2), `task_land`, the worker's Changes diff, `registry.orchestra.workers`. | F-071; diag/approvals-workers.md §F-071; review P0-4 | (a) worktrees test: a dirty lead folder (a tracked edit, an untracked file, an unpushed commit, a remote ahead) → the worker tree has all three and not the remote's; an ignored file and an oversize file are not carried and are listed; `task.base` is the snapshot. **Land test:** a dirty lead with one tracked edit and one untracked file → the worker edits a third file → land → the lead's branch gains only the worker's change in one commit, the tracked edit is still uncommitted, the untracked file is still untracked; a worker edit to the lead's dirty path → land refuses naming it. (b) J4 (the worker sees the approved plan; the land step on a lead with uncommitted work). (c) — |
| 5.2 | **Baaz's done-check judges only what the worker changed.** Scope is measured from the worker's base (5.1), and when the lead's branch has moved, against the merge-base with it; a path whose content equals the lead's tree never counts. | F-080; diag/approvals-workers.md §F-071 | (a) judge tests: carried baseline → pass; an out-of-scope edit → fail; lead committed the same baseline after the cut → pass. (b) J4. (c) — |
| 5.6 | **No worktree is left locked.** When a task ends Stopped or failed and its worktree has no commits beyond its base, Baaz removes the worktree and unlocks it at once; one with commits is kept until the lead session is archived, then removed (its branch kept). | F-086 (two task worktrees left locked); diag/lifecycle.md §F-059 (holders) | (a) test with a temp repo for both cases. (b) J4, S5 (`git worktree list` shows only main afterwards). (c) — |
| 5.8 | **A session whose folder went is told so.** After a turn settles and at reopen, Baaz checks a session's folder and branch: a worktree removed after its branch merged (or was deleted) marks the session landed, drops its worktree row, re-homes it to the project root and says "This session's worktree was removed after landing"; any session whose folder is missing shows it in the existing quiet banner behind the composer (the `child-lost-banner` shape) — "This session's folder was moved or deleted" with **Locate…** (the folder picker Add project already uses) — and holds sends. Removing the project stays in the row menu, so no new control beyond Locate (review P1-12). Rule 9: the landed and missing marks live with the session's record in the session list's owner, never on `Harness`. Rule 10: the `worktree` table, the `worktrees` cache, `provider_sessions[*].workspace`, `overrides[*].project`, the project list. A new worktree says which commit it was cut from, and is cut from the local default branch when that is ahead of `origin` (F-113). | F-059, F-093; diag/lifecycle.md §F-059, §F-093, F-113 (Gate 2) | (a) tests with a temp repo (merged and removed; folder deleted; Locate re-homes the session). (b) G2, T7. (c) new entries `session-landed`, `session-folder-missing` |
| 5.10 | **A worker's check runs where the project's dependencies are.** Baaz's done-check in a task worktree uses the lead folder's installed dependencies (a link to the lead's git-ignored dependency folders such as `node_modules` or `.venv`, never build output such as `target`), never asks the worker to fix a missing tool; a check failure whose cause is the environment (command not found, missing dependency folder) reads as Baaz's own and is retried once Baaz has fixed it; checks for one project run one at a time; a landed task leaves no `refs/baaz/preserved` ref for git-ignored files; launch sweeps worktrees left locked by tasks that no longer exist (F-086). The session's folder is also checked before each send and when a turn fails on a missing path, so the first send after a deletion is held under the folder-missing banner, never a crash banner (F-126). Added at Gate 5a. | F-124, F-086 (Gate 5a), F-126 | (a) temp repo with an ignored dependency folder: the worktree check finds the tool; a missing-tool failure is classified as Baaz's; two checks queue; land leaves no preserved ref for ignored files; a stale locked worktree is swept at launch. Mutation-checked. (b) J4 again on `tally`. (c) — |

**Gate 5a:** the standard gate, plus live: J4's base, check and land steps on a lead with uncommitted work (one Codex
writer, no reviewer: the lead's tracked edit stays uncommitted, its untracked file stays untracked, the branch gains
only the worker's change); the landed-worktree half of G2; the folder-missing half of T7; `git worktree list` after a
stopped task shows only main.

---

### Stage 5b — Orchestration: steer, voice and status

Goal: the whole J4 runs with one or no intervention and an independent review, the lead can steer its worker, every
message says who sent it, and the Workers block tells the truth throughout.

| ID | Task | Source | Done when |
|---|---|---|---|
| 5.3 | **The lead can steer and amend its own worker.** A lead→own-worker message is framed "From your lead (the session that gave you this task)"; the worker brief says the lead may revise the task; `task_send` with `amend` replaces the task's criteria in the task row, so the worker and Baaz's check agree. Fix the two false texts (§1.3). | F-077; diag/approvals-workers.md §F-077 | (a) framing test (lead vs unrelated peer); amend test: criteria updated and used by the next check. (b) J5 (the worker takes "also make sure packs can be imported from a URL"). (c) — |
| 5.4 | **Who is speaking is drawn (rule 35).** Baaz's nudges, fix messages and lead wakes, lead→worker messages and session→session messages carry an origin on the sent item and draw as one line ("From Baaz · …", "From your lead · …", "Message from <session> · first line") with a link to the sender and no Edit / Branch; the provider's echo of such a message is matched and not drawn again. Concept 5. | F-053 (Baaz's messages), F-080 (fix message as the person's bubble), F-090 (drawing); diag/approvals-workers.md §F-053, §F-090 | (a) send-path tests: origin carried for each sender; render test: origin row has no Edit/Branch; echo suppression on a Codex and a Claude fixture. (b) S4, J4. (c) new entry `transcript-origin-rows` |
| 5.5 | **The Workers block tells the truth, live.** A person's Stop in a worker moves its task to Stopped (the same transition and effect as `task_stop`) and settles the lead; a stopped worker's pending cards (escalations, approvals) are cleared from the Workers block and the lead (the F-086 residue). Each row's elapsed ticks from `started_at` in the view (rule 36) and folds the worker runtime's live state: working, needs you (1.6), idle, stopped, reported. A finished chain collapses to one summary line. Rule 10: `registry.orchestra.workers`, the `tasks` table by `worker_session`, `stall_tick`, `refresh_workers`, the worker's `external_approvals` and escalation cards. Its minutes tick from the worker's start; a passed worker's sidebar row stops spinning; the "another session is working here" banner ignores Read-only workers; `task_status` says "starting" until a slow lane's first output, and the bridge points a lead at `task_wait` instead of polling; `session_read` of a fresh worker shows no empty assistant turn before the prompt (F-107, F-112). | F-084, F-055, F-086 (residue); diag/approvals-workers.md §F-084; review P2-11, F-107, F-112 (Gate 2) | (a) orchestra tests: person Stop → task Stopped, lead settled, the worker's escalation card gone from the block; view tick test with a frozen clock; a finished chain renders one line. (b) S1, S2, S5, U5. (c) `workers-block`, `workers-summary`, `workers-pane`, `workers-sidebar` |
| 5.7 | **Delegation takes what people ask for.** `delegate` (and `session_new`) take `effort`, validated against the provider's list from `agents_available` and applied before the worker's first send. A reviewer's or helper's `scope` is read as the files to look at (moved into the brief), refused only for a request to write; the schema text says so. | F-070, F-085; diag/approvals-workers.md §F-070, §F-085 | (a) bridge schema test; orchestra tests (effort applied; reviewer scope accepted; writer scope unchanged). (b) J4 ("a muse wonder agent on xhigh"), U6 (no `bad_argument` retries). (c) — |
| 5.9 | **An agent stops its own jobs and only those.** Terminal tabs record the session that opened them; `terminal_list` reports `owner: "agent"`, `session` and `mine` (no "muse" label, rule 14); `terminal_stop {tab}` sends SIGINT then SIGTERM to the tab's process group and refuses another session's tab; the terminal instructions say "start servers with terminal_run, stop them with terminal_stop; never pkill or killall by name". Rule 10: the tab → session owner map, cleared or re-homed on delete, archive, the fork alias and a worker's end; enumerated by `terminal_list` and the terminal service's per-session cleanup. | F-060; diag/skills-memory-env.md §F-060; review P1-9 | (a) service tests (ownership, mine, refusal, stop; the owner map after archive and worker end). (b) G1, G2 (the main session's dev server survives). (c) `terminal-dock` |
| 5.11 | **A worker's dependency folders are its own.** A task worktree gets a copy-on-write clone (APFS `clonefile`) of each of the lead folder's git-ignored dependency folders instead of 5.10's link, so the worker writes into it inside its sandbox (vite's `node_modules/.vite-temp`) and the lead's folder is never written; a link only when cloning fails (another filesystem), said in the log. 5.10's rest stays: build output is never carried, the done-check finds the tools, the clone is ignored (not the worker's change, not landed, no preserved ref) and goes with the worktree. Added at Gate 5b. | F-128 (Gate 5b) | (a) temp repo with an ignored `node_modules`: the worktree's is a real folder, a write in it never reaches the lead's, the check finds the tool, land carries nothing of it, no preserved ref. Mutation-checked. (b) J4 again on `tally`: the Codex writer's `npm run test:unit` runs in its sandbox with no ask. (c) — |
| 5.12 | **A worker's change reaches the person's folder only through `task_land`.** `task_land`'s refusal on dirty paths the replay touches returns a structured next step: the overlapping paths and the two choices the lead offers the person (by `escalate` or in its reply): (a) the person commits or stashes their own edits to those paths, then land; (b) land now without those paths — `task_land` with `skip_paths` (only paths it refused) replays `snapshot..branch` minus those paths in one commit, names the skipped files in the commit body and the result, leaves the worker's hunks to them on the task's branch, and never touches the person's uncommitted files. The lead's tool text and brief say: land only with `task_land`; never copy, apply or merge a worker's change by hand; on a refusal ask the person with the choices it returns; a reviewer's findings go back to the writer (`task_send` or a fix-up task), never into the person's folder. Added at Gate 5b. | F-129 (Gate 5b) | (a) land tests on a temp repo: a dirty tracked file the worker also changed → refusal with the paths and both choices; `skip_paths` with exactly those paths lands the rest in one commit, the person's dirty file byte-identical, the skipped file listed; `skip_paths` naming a path that was not refused is refused; bridge schema/text test for the option and the "never by hand" sentence. Mutation-checked. (b) J4 again. (c) — |
| 5.13 | **A finished chain with a replaced step reads its real outcome.** In the Workers block's fold (5.5), a step Stopped before it ever started is dropped from the folded chain's steps, title and outcome; two tasks after the same predecessor are siblings, not a sequence, so the title never repeats a step. Added at Gate 5b. | F-130 (Gate 5b) | (a) orchestra test: writer Passed, reviewer-1 Stopped never started, reviewer-2 Passed, both after the writer → one row "… → Review …", Passed, minutes from the writer's start to the last end; 5.5's fold tests still green. Mutation-checked. (b) J4/S2/S5 again. (c) `workers-summary`, `workers-block` |
| 5.14 | **A provider's own subagents draw as its subagents, and the session reads as working while they run.** A Claude `user` line that carries `parent_tool_use_id` (an `Agent`/`Task` subagent's prompt, its reminders) is the subagent's, never the person's: no bubble, no Copy/Edit, and never a turn boundary — the parent turn stays Working (Stop, the Working line) until its own `result`; the subagent's work stays nested in its `Agent` card. 5.4's origin rows for Baaz's, a lead's and a session's messages are unchanged. Codex's `spawn_agent` subagent echo is checked the same way. (F-053's parts 1–2; its part 3, the card growing live, stays 7.2.) Added at Gate 5b. | F-131 (Gate 5b), F-053; diag/transcript-composer.md §F-053 | (a) frame + fold test from a Claude fixture with three `Agent` calls and their subagents' prompt lines: no `Turn::User` for them, no `TurnFinished` before the parent's `result`, the nested work in the `Agent` card; the person's own echo still bubbles; Codex: a subagent thread's `userMessage` is no bubble. Mutation-checked. (b) U6 again (Claude). (c) `transcript-full`, `transcript-toolshapes`, `transcript-origin-rows`, `transcript-live`, `acp-transcript` |
| 5.15 | **A session's own worktree is ready to work in.** When a person's session gets its own worktree (the project default or the "Own worktree" toggle), it gets the same copy-on-write clone of the main folder's git-ignored dependency folders a task worktree gets (5.11's `lend_dependencies`; never build output). The toggle clicked while the draft is still opening waits for the draft and then moves it, instead of refusing. A Codex session (or task worker) in a linked worktree can commit on its own branch without an ask: that worktree's git dir and the common dir's `objects` and its branch's ref and reflog folders are added to its sandbox's writable roots; pushing, merging into the main branch and anything outside still ask. Added at Gate 5b. | F-132, F-133 (Gate 5b) | (a) a session worktree in a temp repo gets a real (non-link) clone of an ignored `node_modules`; a toggle while the draft opens moves it once it lands; the Codex spawn argv and a `turn/start` / `thread/settings/update` sandbox policy for a linked-worktree session carry the extra writable roots, none for a plain folder. Mutation-checked. (b) G1, G2 again. (c) — |
| 5.16 | **An agent's servers belong to its session and end with its worktree.** When a session's worktree is removed (landed, or removed by the agent, as 5.8's check finds it) and when the session is archived or deleted, the terminal jobs its agent started are stopped (5.9's owner map: SIGINT, then SIGTERM to the process group), so its "N running" count drops; the session's terminal dock lists the tabs its agent opened. Added at Gate 5b. | F-134 (Gate 5b) | (a) terminal service / worktree tests: worktree removal and archive stop the session's owned tabs; the dock lists them. Mutation-checked. (b) G1, G2 again. (c) `terminal-dock` |
| 5.17 | **"Open beside" opens a finished worker too.** The Workers block row's open-beside on a finished worker (its runtime released) opens the worker's transcript beside the lead from its record, as the sidebar opens a finished session; a folded chain's row opens its last step. Added at Gate 5b. | F-135 (Gate 5b) | (a) orchestra test: a finished worker's open-beside opens its transcript beside the lead; a folded chain opens its last step. Mutation-checked. (b) S3 again. (c) `workers-block`, `workers-summary`, `workers-pane` |

**Gate 5b:** the standard gate, plus live: J4 in full (at most one intervention, which must be a real blocker; the
Muse reviewer runs at the asked effort; Baaz's check passes the worker; the land carries only the worker's change;
the Workers block is correct at the end; no locked worktree), J5, S1–S5, U5, U6, G1, G2, F5, T7; X3 (orchestration vs
by hand) counted on J4 and written to bench.md.

---

### Stage 6 — Across sessions

Goal: sessions on any provider can find, message and watch each other visibly, and agents can do for their own
session what the person does by command. Memory seen as memory (6.5) and the login-wall hand-over (6.6) moved here
from Stage 4, beside the other bridge-note changes (review P1-1). Designs: research Gaps 8, 11.

| ID | Task | Source | Done when |
|---|---|---|---|
| 6.1 | **Agents know sessions by the names people see.** A `session_list` bridge tool (`read`) lists Baaz's sessions with the shown title (name, then generated), provider, project, state and whether it is running; a rename shows on the next call. | F-090 (rename invisible); diag/approvals-workers.md §F-090 | (a) tool test including a rename. (b) R3. (c) — |
| 6.2 | **A message between sessions is seen on both ends.** The receiver shows 5.4's "Message from <session>" row with a link back and its sidebar row gets the attention mark; repeats are throttled (identical text dropped, at most 50 queued). Inside Baaz, Claude's own cross-session inbox is set to refuse, so there is one drawn route (probe the key, §0.4). Rule 10: the per-session delivery queue and the attention mark, cleared on delete, archive and fork; enumerated by `deliver_from` and the sidebar's attention read. | F-090; diag/approvals-workers.md §F-090; research Gap 11; review P1-9 | (a) `deliver_from` tests (attention mark, throttle); settings test for the inbox key. (b) R3. (c) `sidebar-needs-you`, `transcript-origin-rows` |
| 6.3 | **"Tell me when X finishes" works on any provider.** `session_watch` with `notify: true` sends the caller one notice when the target's next turn settles or it exits ("<session> finished · <time> · <one line>") and wakes it, spending nothing in the watched session; the watched session shows "<session> asked to be told when this finishes"; a watch expires after 12 hours. The watcher map lives on the orchestra owner (rule 9), is cleared on archive and delete, and is enumerated on every provider's `TurnSettled` (rule 10). | F-091; diag/approvals-workers.md §F-091 | (a) tests: watch → settle → one notice and a wake; expiry; archive clears. (b) R4 (no `ps`, no `sqlite3` on `baaz.db`). (c) `transcript-origin-rows` |
| 6.4 | **Agents can rename, compact, archive and hand off their own session.** `session_rename`, `session_compact` (the `/compact` path), `session_archive` and `session_continue_in {provider}` (opens the Continue in… sheet for the person to confirm) act on the caller's session and sessions it opened. The appended note names Baaz's commands. Each tool is in the tool-choice eval set (docs/85 rule 19). | F-047, F-078 (hand-off half), O3; diag/approvals-workers.md §F-047 | (a) bridge tests; eval cases added to `scripts/tool_choice_eval.py`. (b) U11 (rename, compact, archive by prompt), O3 ("switch this session to codex" opens the hand-off). (c) — |
| 6.5 | **"Remember this" is seen as memory, by every provider.** A Claude Write/Edit whose path is inside the session's `autoMemoryDirectory` becomes a memory event through Baaz's PostToolUse hook: the memory row ("Remembered for every agent in this project"), a `log.md` entry and the index line. An open session on another provider gets a notice suffix on its next message when the project's `MEMORY.md` changed since its last notice (rule 17). The folder stays where docs/85 10.1 put it (§4 D15). Rule 10: the per-session "last memory notice" mark, cleared on delete and archive and copied on fork. (Was 4.7.) | F-075 (re-scoped S2), F-089; diag/skills-memory-env.md §F-075; review P1-1, P1-9 | (a) hook test with a fixture Write payload → row + log entry + index line; notice test for an open Codex session; the mark after archive and fork. (b) U7, R2 (Codex picks up the handoff note through Baaz, not by reading `~/.claude` paths). (c) `memory-rows`, `settings-memory` |
| 6.6 | **At a login wall the agent hands over.** `browser_navigate` and `browser_snapshot` report `login_wall: true` with "call browser_ask kind=login; the person signs in here" when the landed page has a password field or sign-in words in its URL or title. The browser instructions add: "when a page in the browser asks you to sign in, hand over with browser_ask; do not get round that page with a CLI's stored token." Nothing wider: Baaz's own PR pane and agents' normal `gh pr …` use are unaffected. (Was 4.8.) | F-069; diag/skills-memory-env.md §F-069; review P1-11 | (a) classifier tests on fixture pages (GitHub-like sign-in, a normal page); a tool-choice eval case (`scripts/tool_choice_eval.py`): asked about a pull request, the agent still uses `gh pr view`. (b) I4 (the hand-over card appears; the sign-in itself is [owner]). (c) — |

| 6.7 | **A long brief goes through the first time.** `delegate` and `task_send` take `brief_file` (a path the lead wrote, read by Baaz, inside the session's folder or the scratch/tmp folder) as well as inline `task`/`text`; the tool text says to use a file for a brief over ~1 KB; a call whose input was not valid JSON draws as "The call's input was not valid JSON — retried", never `_unparsed`. Added at Gate 5b. | F-136 | (a) bridge/orchestra tests (brief_file read, path refused outside the allowed folders; the row title). (b) J4 at a later gate (no parse failure). (c) — |
| 6.8 | **Streaming stays within its budget after Stage 6.** At Gate 6 `stream.long_1000_element_p99_ms` read 0.61–0.64 against 0.6. Each frame's `fold_intents` copied the session's whole tool-start map (one `String` per tool call ever seen) and walked every turn for the deterministic clock: two costs that grew with the session (docs/51 #6). The map is shared into the frame (`Rc`, written only when a call is new or gone) and the clock reads the refresh's prefix maximum. Budget unchanged. Added at Gate 6. | Gate 6 perf | (a) `python3 scripts/perf-budgets.py`: 0 missed, 3 runs; a test that a refresh with nothing new or gone does not copy the shared map. (b) — (c) — |
| 6.9 | **A session that waits on the person, or got a message, says so in the sidebar.** A session waiting on a question card (AskUserQuestion / request_user_input / an escalation) carries the needs-you mark and counts in "Needs you" from when the card appears until it is answered or the turn ends. A peer message (6.2's mark) to a session the person is not reading also shows on the default one-line row (the unread dot; the text stays on the two-line row and the hover card), and the hover card's byline refreshes. Rule 10: every holder of the needs-you state and every enumerator (sidebar row, Needs you count, hover card). Added at Gate 6. | F-140, Gate 6 | (a) gpui tests: question appears → mark + count; answered → cleared; a peer message to an unread session → dot. Mutation-checked. (b) R3 at a later gate. (c) `sidebar-needs-you`, `sidebar-peek`, `sidebar-projects` |
| 6.10 | **A session an agent starts has a link; a hand-off keeps the mode.** `session_new` and `session_list` return a link the transcript draws as a clickable session reference that opens it (Baaz's own session link scheme; rule 15 role + label). Continue in… carries the approval mode to the new session; a new draft's mode follows the existing default. Added at Gate 6. | F-141, Gate 6 | (a) tests. (b) U8, O3 at a later gate. (c) `transcript-origin-rows` if the drawing changes |
| 6.11 | **Memory by any tool, no agent pointed at ~/.claude, and a hand-over bar that ends with its turn.** A change inside the session's memory folder by any tool (Bash too) is a memory event; a `memory_read` bridge tool (read-only) returns a note's text, and 6.5's notice to other providers names it instead of a path under ~/.claude (rule 14; D15 kept); the browser hand-over bar (browser_ask) goes when the turn that asked ends. Added at Gate 6. | F-142, F-143, Gate 6 | (a) tests for each; `memory_read` in the tool lists, snapshots and eval tool set. (b) U7, R2, I4 at a later gate. (c) — |

**Gate 6:** the standard gate, plus live: R3, R4, U11, O3, U8, U7, R2, I4 (hand-over part).

---

### Stage 7a — Transcript: stop, steer, quit

Goal: the same result on every provider for Stop, a message during a turn, the first message while a provider starts,
and quit (rule 34). Causes: diag/transcript-composer.md, whose "Cross-cutting" section groups them. Split from the
cards (7b) so a gate failure names its task (review P1-1).

| ID | Task | Source | Done when |
|---|---|---|---|
| 7.1 | **One Stop result everywhere.** Retract only when nothing from the agent has arrived for the turn; otherwise the partial answer stays and one "Stopped" row ends the turn. Claude's `[Request interrupted by user…]` lines become that row (never a bubble, never a turn boundary); Codex `interrupted` turns get it; Muse keeps its streamed text. Update the `lane.rs` retract test (§1.3). A Baaz-origin message (a lead's wake, a nudge) is never put back into the composer by Stop (F-116). | F-012, F-014, F-017; diag/transcript-composer.md §F-012, §F-014, §F-017, F-116 (Gate 2) | (a) fold fixture tests per provider (stop before the first token → retract; after → partial + row). (b) B3 on all three. (c) `transcript-live`, new entry `transcript-stopped` |
| 7.3 | **A message sent during a turn does one thing per capability, and the composer says which.** Enter steers where steering is Native (Codex, Muse) — hint "⏎ adds to this turn" — and queues in the labelled, removable strip where it is Emulated (Claude) — hint "⏎ queues for the next turn". ⌘↩ keeps its meaning. Rule 10: the per-session queued strip, cleared on delete, archive, fork and provider hand-off; enumerated by the composer's render and the send path. | F-022, F-021; diag/transcript-composer.md §F-022, §F-021; review P1-9 | (a) routing test per capability; Claude `queued: true` ack while a turn is open. (b) B4 on all three. (c) `composer-claude-code`, `composer-codex`, `transcript-live` |
| 7.8 | **Your first message shows at Enter even while the provider starts.** A send during Starting folds the optimistic bubble at once with "Starting…" under it (no provider name in app copy, rule 14; review P2-6); the bubble is held by the session runtime that holds the turn list (rule 9); a failed start or Stop removes it and returns the words. | F-009; diag/transcript-composer.md §F-009 | (a) session test: send in Starting → user turn folded; failed start → removed, words restored. (b) B1 (Muse). (c) `transcript-live` |
| 7.10 | **Quit during a turn keeps what streamed.** On both quit paths every running turn is settled Interrupted and its partial text recorded; a reopen whose history ends on an unanswered prompt shows "Interrupted — Baaz quit". Find why the quit confirm did not show for a streaming turn, and fix it. Rule 10: `registry.runtimes`, `iter_running`, `shutdown_all`. | F-048; diag/lifecycle.md §F-048 | (a) test with a fake lane mid-turn → quit → store holds the partial + marker; `maybe_confirm_quit` sees a streaming runtime as running. (b) T1. (c) — |

**Gate 7a:** the standard gate, plus live: B1 (Muse first message), B3 (Stop on all three), B4 (all three), T1.

---

### Stage 7b — Transcript: cards, paste, plan, questions

Goal: long work shows as it happens, subagents stay in their card, paste works, plan mode and multi-select questions
end on Baaz's cards, and screenshots show.

| ID | Task | Source | Done when |
|---|---|---|---|
| 7.2 | **A subagent's work shows in its card while it runs, and a Codex subagent has a card of its own (F-111).** (5.14 already made a Claude subagent's prompt no bubble and no turn boundary, Stop staying Stop.) What remained: the Claude `Agent` card updates live, throttled, as nested blocks arrive (F-053 part 3: today the work appears only when the agent finishes); the fork picker skips subagent prompts; Codex `spawn_agent` children nest under the lead's turn, each in its own card, the lead's answer last. | F-053, F-111; diag/transcript-composer.md §F-053 | (a) fold fixtures: the Claude card grows while its agent runs (throttled); Codex children's words and commands land in their cards, never the lead's, the lead's answer last. (b) F4, U6 (Claude's and Codex's own subagents). (c) `transcript-toolshapes` |
| 7.4 | **Paste works.** ⌘V of an image attaches it (`PasteMaybeImage` gets the `(BaazComposer) > Input` twin the arrows have). A text paste over 20 lines or 2 kB becomes an attachment in the composer's existing file chip (`AttachmentKind::File`, "Pasted text · N lines") that expands — the chip a dropped text file already gets, so no new concept (review P1-12); the chip is held by the composer that holds today's attachments (rule 9). User bubbles keep the person's line breaks and tabs (an aui markdown option that turns soft breaks into lines, used by user turns; a wider tab stop); a long bubble clamps with "Show all · N lines". agentic-ui change. | F-024, F-083, F-036; diag/transcript-composer.md §F-024, §F-083, §F-036 | (a) keymap test: `cmd-v` in the composer field resolves to `PasteMaybeImage`; paste threshold test; aui markdown test. (b) B5, U1, C8. (c) `composer-new-row`, `transcript-full`, `gallery-baseline.py` |
| 7.5 | **Plan mode ends on Baaz's plan card.** Claude's `ExitPlanMode` request is drawn as the plan (steps from its input, falling back to the plan file it names) with Accept / Refine / Reject; Accept allows the request so the CLI leaves plan mode; Refine and Reject deny it with the person's note; no duplicate tool row. | F-027; diag/transcript-composer.md §F-027 | (a) fold fixture from a recorded `ExitPlanMode` control request. (b) B8 (Claude; Codex and Muse first runs). (c) `composer-plan`, new entry `plan-approval-card` |
| 7.6 | **"Pick all that apply" keeps every pick.** `select_option` reads the pending question through `provider_question`, so Claude and Codex multi-select cards toggle. | F-081; diag/transcript-composer.md §F-081 | (a) test: two clicks on a Claude multiSelect card, Continue → both labels sent. (b) K1, J1. (c) — |
| 7.7 | **Long tool work shows as it happens.** Claude `tool_use` blocks draw a running card at block start (Write/Edit show "Writing <path> · N lines" as input streams); Codex `webSearch` items draw "Searched the web · <query>" from `item/started`, and every started item gets a running card; an unknown Codex item keeps its type name and best text instead of "other". | F-018, F-016; diag/transcript-composer.md §F-018, §F-016 | (a) frame/fold fixtures for both. (b) D3 (not four minutes of "Working…"), B3 (Codex search cards), C2. (c) `transcript-toolshapes`, `transcript-live` |
| 7.9 | **An agent's screenshots show in the transcript.** A Baaz `browser_screenshot` result (Claude and Codex) folds into a Browser card with the image open; clicking it opens the image view on its own screen (the pane leaves the Page first). The bridge text no longer asks the model to write the path in backticks. | F-067; diag/transcript-composer.md §F-067 | (a) fold tests for both providers. (b) I2. (c) new entry `transcript-browser-shot` |
| 7.11 | **Answers keep their lines and nesting.** A single newline inside an answer paragraph draws as a line break (poems, addresses); a list item indented two or more spaces under another draws as a nested item. agentic-ui markdown change. Added at Gate 1. | F-102, F-103 | (a) aui markdown tests (soft break; 2-space and 4-space nested list). (b) B11 limerick, B4 bullet answer. (c) `transcript-markdown` |

**Gate 7b:** the standard gate (agentic-ui gate too), plus live: B5, B8 (all three), C8, D3, F4, I2, J1, K1, U1, U6, C2
(early; closes at Gate 8), O2 (first run); B11 (first run: very long session, scrolling and switching feel); X4 perf
observations on the shipped build.

---
### Stage 8 — Panes, sidebar, search

Goal: the pane shows this session's things and what the agent asked for; project headers never vanish; search
lands on the match. Causes: diag/panes-sidebar.md, whose summary names the shared roots.

| ID | Task | Source | Done when |
|---|---|---|---|
| 8.1 | **Revealing a row never hides its project head.** `steer_to_row`'s index jump runs only for a truly far row (more than a viewport of unmeasured rows) and then puts the row's group head at the top; a near or just-born row uses the measured reveal. Make `reveal_row`'s doc true (§1.3). | F-008 (S1), F-093 (header missing), F-047 note; diag/panes-sidebar.md §F-008 | (a) sidebar tests: one project, first send → head visible; a Search open of a far row → its head visible; a near row → no jump. (b) B1, D1, Q6, T7. (c) `sidebar-projects`, `sidebar-projects-compact`, `sidebar-page-count`, `signed-in` |
| 8.2 | **The pane shows this session's things.** Pushed views (full output, image, outside-project text) are held per session, keyed by (session, screen), and dropped on delete and archive (rule 10: `RightCache.pushed`/`pushed_at`/`popped`, `pending_shows`, `restore_right_for_session`). An agent's `pane_show` pops the pushed view on the screen it targets and answers what will be drawn (rule 37). An agent's `browser_tabs` open shows the pane and selects that tab, as `browser_navigate` does (F-105). | F-082 (part 1), F-034; diag/panes-sidebar.md §F-082, §F-034, F-105 (Gate 2) | (a) right tests: an image pushed in session A is not drawn in B; `pane_show` over a pushed view → the preview draws and the answer says so. (b) P3, C2, C4. (c) `right-files-preview`, `right-file-preview`, `pane-show-file`, `pane-show-files` |
| 8.3 | **A file opened at a line shows that line.** A Markdown preview opened with a line scrolls the rendered view to the block that contains it and bands it (or opens source when the block cannot be found). | F-082 (part 2); diag/panes-sidebar.md §F-082 | (a) test: `brief.md` at line 74 → that block in view. (b) P3 ("open brief.md at Risks"). (c) `pane-show-file`, new entry `right-md-at-line` |
| 8.4 | **An agent's `pane_show` never opens another app.** An image outside the project shows in the pane's image view, a small text file in the text view, anything else answers an error; the system opener stays for the person's own click. | F-037; diag/panes-sidebar.md §F-037 | (a) tests for the three cases. (b) C5 (no Preview window, no focus taken). (c) — |
| 8.5 | **Search finds sessions from anywhere and lands on the match.** ⌘K lists sessions whose title matches and ends with "Search sessions for '<query>'", which switches to the search palette with the query. A search pick opens the session with its find bar seeded and scrolled to the first match in the hit's turn; a pick of the **active** session does the same without a reopen (1.1: "does nothing" is for a row click, not a search hit). A `session_search` citation's Open selects that session at the hit; only a session that cannot be opened shows a copy, rendered as Markdown with its title, never as a `$` output. | F-045, F-074; diag/panes-sidebar.md §F-045, §F-074 | (a) palette tests; find-seeding test; citation Open → `resume` + find. (b) Q6, R1. (c) `palette`, `palette-populated`, `palette-no-match`, `transcript-find` |
| 8.6 | **Annotate is always reachable.** Under the compact width Annotate and Screenshot move into the pane's ⋯ menu instead of leaving; a notes-tray row click selects its pin and scrolls to it; a note opens only once its element's box is known. agentic-ui change. | F-049 (parts 1 and 3); diag/panes-sidebar.md §F-049 | (a) aui test: the page nav at 380 pt still offers Annotate (in ⋯); tray click test. (b) E2, E3 (first run). (c) `right-page`, `right-page-narrow`, `right-browser-page`; `gallery-baseline.py` |
| 8.7 | **A plain folder can track changes.** The "Not a git repository" state, and creating a project in a new folder, offer "Track changes" — a local git repository with a first commit of the current files and a generated `.gitignore`, nothing pushed — after which Changes and checkpoints work. The generated `.gitignore` names its rules: `node_modules/`, `.env`, `.env.*`, `*.key`, `*.pem`, `.DS_Store`, build output (`dist/`, `build/`, `target/`). Before committing, a sheet shows what will be committed (count, total size, the largest files); a file over 10 MB or a first commit over 100 MB in all is left out and listed. Why a button and not automatic: Baaz never writes into a folder unasked (docs/85 rule 21). Concept 6. | F-051; diag/skills-memory-env.md §F-051; review P2-12 | (a) test on a temp folder: offer → the sheet lists the files → repo, first commit, `.gitignore` with the named rules; a `.env` and an oversize file are not committed and are listed; Changes then lists a new edit. (b) F1, F2, F6. (c) `right-changes`, new entry `right-changes-not-git` |
| 8.8 | **The drop overlay tells the truth.** Its subtitle says what this session's provider takes (no "images become screenshots" where the lane takes none, rule 13); the empty-state hero hides while it stands; a drag that ends during a pending session switch still clears the view's flag. | F-025 (residual), F-029 (residual); diag/panes-sidebar.md §F-025 | (a) render tests (per provider subtitle; hero hidden; flag cleared with `!has_active_drag`). (b) B6 (a real Finder drag is [owner] if synthetic drags still drop nothing). (c) `composer-codex`, `composer-claude-code`, new entry `composer-drop-overlay` |
| 8.9 | **A download in a session's Page is reported.** The lead's hand repro on 491d8ef7 (docs/90-evidence/s7/live-log.md, "8.9's hand repro") found both diag candidates false: a `Content-Disposition` download and a script-made blob `<a download>` with no user activation both land in `~/Downloads`, from a Browse tab and from a session's Page; what was missing is the report (the agent read only the web app's "Download started."). So no `.baazpart` reservation and no agentic-ui change: when a download in a session's Page ends, the session shows a row over its composer ("Downloaded <name> to <folder>." with Show in Finder, the Browse popover's `open -R` reveal; or the failure with its reason and "No file was saved."), and the agent hears it once — in its next `browser_*` tool result (a `downloads` field) or, when no tool call comes first, as a notice after the person's next message. Rule 13: the same on every provider (Baaz's own tools and notices); rule 14: no provider name; rule 15: the row is role Status with its words, its buttons the library's. | F-057; diag/panes-sidebar.md §F-057; docs/90-evidence/s7/live-log.md | (a) session report test: a landed and a cancelled download in a session's page → the row, Show in Finder's path, the next message's notice, each told once; a tool answer carries it once. (b) G1 (the CSV export lands in `~/Downloads` and the agent says where). (c) — |
| 8.10 | **The Page's address field opens what you typed.** Return in the session Page's toolbar field opens the typed address (or the highlighted suggestion only when one was picked), never the suggestion's host joined to the typed text. Added at Gate 1. | F-098 | (a) field test: typed host + inline suggestion + Return → the typed URL. (b) I1 by typing the address. (c) `right-page` |
| 8.11 | **A row revealed from far keeps its project header in view.** In-gate row (Gate 8). Opening a far session (⌘K search pick, many projects above) showed "Projects" directly over the project's session rows, the project header missing until a later re-layout. The head row is drawn above the revealed row on the jump's first frame and after the list settles. | F-149 (Gate 8) | (a) sidebar test: many projects, a far session opened by the search path (8.5) → its project head on screen on the first frame and once settled; 8.1's tests green; mutation-checked. (c) `sidebar-projects`, `sidebar-projects-compact`, `sidebar-page-count`, `signed-in` |

**Gate 8:** the standard gate (agentic-ui gate too), plus the populated Tier V set (CLAUDE.md), plus live: P3, C2,
C4, C5, Q6, R1, E2, F1, F2, F6, B6, D1, T7.

---

### Stage 9 — Fresh slate, defaults, settings

Goal: a fresh install shows nothing it did not make; relaunch returns to the session you were in; the default
provider, usage and notifications pages tell the truth. This matters for docs/89 Phase 8, which leaves Baaz on a
fresh slate for the owner's own testing.

| ID | Task | Source | Done when |
|---|---|---|---|
| 9.1 | **Baaz shows only sessions it made or was given, and an upgrade hides none of yours.** A Muse session appears only when `baaz.db` holds a record or override for it (made or adopted in this state) or it was imported — the same footing as Claude Code and Codex. A Muse session created in Baaz gets its record **at creation**, not at first reopen (today `adopt_listed_record`, `open.rs:657`, writes it on first open). **One-time migration:** on the first launch after the change, every Muse session the old rule shows (Muse's own `created_by`) gets a record, so the owner's existing sessions stay; a wiped state has nothing to adopt. Add-project suggestions come only from sessions the sidebar shows. `baaz.db` stops mirroring Muse's whole index (no row per unknown Muse session); search then covers the sessions Baaz shows (docs/85 11.2 / 18.8's store-backed search, owner answer 12, is unchanged for those). Rule 10: `session_list.index`, `fetch.saved`, the `session` table, `provider_sessions`, the search store's rows. | F-004, F-087, F-050, F-006 (the list half); diag/lifecycle.md §F-004; review P0-5 | (a) sidebar-rule tests (a `baaz`-created Muse session with no record → hidden; with a record → shown); creation test: a Muse session made in Baaz has its record before any reopen; **migration test** from a copy of real-shaped data (docs/85 rule 22): the set of rows shown before equals the set shown after, and a second launch migrates nothing; search test: a shown Muse session is found, an unknown one is not; a db-size test after indexing a 5,000-row fixture index. (b) A4, A5, F1; a wiped state shows an empty sidebar; on a copy of the owner's state, the sidebar's Muse rows are the same before and after. (c) `signed-in`, `sidebar-projects`, `first-run-folder` |
| 9.2 | **A fresh state never reports an old crash.** `<state>/crashes/.last-launch` is written at each launch after the check; only system reports newer than the previous launch are copied; with no marker (first launch on this state) nothing is copied; reports older than 7 days are ignored. | F-001; diag/skills-memory-env.md §F-001 | (a) unit: empty state + an old report → no notice; a crash after the last launch → notice. (b) A1. (c) `crash-notice`, `settings-data-crash` |
| 9.3 | **Relaunch returns to the session you were in.** The selected session id is saved when a session lands and resumed at boot (unless archived, hidden or gone). Every path that forgets a session clears it (rule 10: delete, archive, hide; list them in the commit). It lives in the persisted layout, not on `Harness` (rule 9). | F-005; diag/lifecycle.md §F-005 | (a) boot test: saved id → resumed; archived id → idle. (b) A6, U10. (c) `launch-cached-shell` |
| 9.4 | **Your default provider is yours alone.** "New sessions start in" is written only by onboarding, Settings and the footer menu; a draft's provider switch changes only that draft; ⌘N uses the default. The account footer and `/status` show the open session's provider (the default when none is open). | F-013, F-011, F-041 (the `/status` note); diag/panes-sidebar.md §F-013, §F-011 | (a) provider-model tests (a draft switch leaves the default); footer test with a Claude session open on a Muse default. (b) B3 (⌘N), B2 (footer), N1 (`/status`). (c) `settings-providers`, `settings-default-menu`, `signed-in` |
| 9.5 | **Usage says what you pay.** On a subscription, Claude's figure reads "≈ $X at API prices" (the billing mode is stored with each turn); "billed" only for API-key logins. Every connected provider gets a limits card, with its reason when there is no reading. Muse's turns record the model actually run (or "Muse default"). | F-041; diag/panes-sidebar.md §F-041 | (a) ledger and page tests with fixture turns per billing mode; a connected provider with no reading still has a card. (b) Q3. (c) `settings-usage`, `account-usage` |
| 9.6 | **Notifications say when macOS has them off.** The authorization status is kept on the Notifier (from the request's completion and a settings read when the page opens or Baaz becomes active); when not authorized the page shows "macOS notifications are off for Baaz · Open System Settings" above the switches. | F-042; diag/panes-sidebar.md §F-042 | (a) unit with a stubbed status. (b) Q4; Q5 is [owner] (the permission alert). (c) `settings-notifications`, new entry `settings-notifications-off` |
| 9.7 | **A model you can pick works, and switching provider never sends a stale model.** The Muse model menu lists only models the account can use (the server's own list, or the menu drops a model after a "does not exist or you lack access" answer with one row saying so); the chip shows the model's name from the first frame, never its raw id; a draft's provider switch resets the model to the new provider's default and sends no `set_model` to a lane still starting. Added at Gate 1. | F-100, F-101 | (a) composer tests (provider switch sends no set_model; Muse unlisted model dropped). (b) B7 Muse, X2 F2 provider switch. (c) `composer-menu-model`, `composer-provider` |
| 9.8 | **A wiped state lists no session it did not make.** On a fresh `baaz.db`, after Connect → Continue (import not taken) → Not now, the sidebar lists none of Muse's earlier sessions (every client's, every earlier install's); only a session this state made or was given shows, and baaz.db keeps list and index facts for those alone. 9.1's upgrade still keeps every session the old rule showed. The live check runs the build that carries the fix (the bundle actually launched, not one parked at `target/bundle/next`). | F-151 (Gate 9) | (a) a fresh-db test through the real `session/list` reply (a fake Muse child listing sessions the state never made, its index saying Baaz made them): only the held one shows, baaz.db keeps only it; mutation-checked; 9.1's upgrade test green. (b) Gate 9 A1/A5 rerun on the swapped-in bundle. (c) `signed-in`, `sidebar-projects` |
| 9.9 | **A new session's first send makes it the one Baaz returns to.** A draft (⌘N, the first run's "Not now") is staged as the session a relaunch resumes when it lands; when its open answers under the id the child minted, the saved id follows it (rule 10: `rekey_session` moves every holder keyed by the provisional id, `Layout::last_session` among them), so a relaunch finds its row and reopens it. The live check runs the bundle that carries 9.3 (the one launched at Gate 9 predates it). | F-152 (Gate 9) | (a) a draft from the first run's "Not now" → first send → the saved layout names the session's real id → a fresh boot reopens it; mutation-checked; 9.3's tests green. (b) Gate 9 A6/U10 rerun on the swapped-in bundle. (c) `launch-cached-shell` |
| 9.10 | **Settings and /status tell the truth about this Mac and this account.** macOS refusing the launch's notification request (the person's no, or its own error) stores Off at once, and any change of macOS's answer — the request, the page opening, Baaz becoming active — redraws Settings › Notifications, which then says "macOS notifications are off for Baaz · Open System Settings"; a settings read that brings nothing placeable never overwrites it. A Claude Code turn on a subscription login (Claude <plan>) is stored as `subscription` and reads "≈ $X at API prices"; `/status` in a Claude Code session names Claude's own account and plan. The live check runs the bundle that carries 9.4–9.6 (not the one parked at `target/bundle/next`). | F-153, F-154, F-155 (Gate 9) | (a) a refused/errored request stores Off and the open page redraws and draws the line; a fresh-db Claude <plan> turn through the real settle path stores `subscription` and the Usage total reads "≈ $… at API prices", never "billed"; `/status` in a Claude session reads `Account: … · Claude <plan>`, no Muse plan; each mutation-checked. (b) Gate 9 Q3, Q4, N1 rerun on the swapped-in bundle. (c) `settings-notifications`, `settings-notifications-off`, `settings-usage`, `account-usage` |

**Gate 9:** the standard gate, plus live on a wiped state (docs/89 Phase 1 step 2): A1, A4, A5, A6; then B2, B3
(⌘N), N1, Q3, Q4, F1, U10.

---

### Stage 10 — Missing capabilities

Goal: the capabilities the catalogue asked for that Baaz lacks, each the simplest design in research.md, inside
the concept budget (§2.0). Mock first for every new surface (docs/85 rule 30).

| ID | Task | Source | Done when |
|---|---|---|---|
| 10.1 | **Comment on a rendered Markdown file.** Selecting text in the Files preview shows Quote and Comment ("Comment on selection"); a comment becomes a pending chip above the composer carrying the path, the quoted text and the source lines (from the parser's source spans; block granularity is enough), and goes with the next message. A "Source" toggle sits in the preview's title row. It reuses the notes tray's chip (the D6 design, docs/43), not a new chip. Pending chips are held by the composer that holds the tray's notes (rule 9). Rule 10: pending comment chips per session, kept on switch, dropped on delete and archive, kept when the pane closes. Mock first. Concept 1. agentic-ui change (`markdown_view` selection). | F-039; diag/panes-sidebar.md §F-039; research Gap 1; review P1-8, P1-9 | (a) aui selection test on `markdown_view`; chip payload test (path, quote, lines); the step verb returns `Err` on an empty selection. (b) E1, E3, J3. (c) `right-file-preview`, `right-files-preview`, new entry `right-md-comment`; `gallery-baseline.py` |
| 10.2 | **Text you add in the composer shows on the Page note's card.** The notes tray and its Send stay as approved in D6 (docs/43); the one fault near it — words the person typed in the composer with a pinned note are not shown on the note's card when it is sent — is fixed. Annotate's reachability and the tray click are 8.6; reload is 10.3. Rule 10: as 10.1. | F-049; diag/panes-sidebar.md §F-049; review P1-8 | (a) test: a pinned note sent with composer text → the sent card shows both. (b) E2, E3. (c) `right-page`, `right-maximised-page` |
| 10.3 | **A preview follows its file.** A `file://` page in a session's Page and a Markdown or HTML preview in Files reload when the file changes on disk (FSEvents, ~150 ms debounce, atomic saves, scroll kept; local files the page loaded are watched too; `http(s)` pages are left to their dev server; a size cap). A reload waits while a comment or selection there is unsent. Watchers are owned by the right pane's preview owner (rule 9). Rule 10: file watchers per session, stopped on switch-away (when nothing of that session shows the file), delete, archive and pane close. | F-049 (part 2); diag/panes-sidebar.md §F-049; research Gap 2; review P1-9 | (a) watch tests; a probe step rewrites the fixture file and returns `Err` if the rendered text did not change. (b) E2, E3, D3. (c) `right-page`, `right-file-preview` |
| 10.4 | **`!` runs a shell line on every provider.** A leading `!` shows a "Shell" chip ("Shell command: runs on this Mac"). Baaz runs it in the session's folder with the login shell (the `posix_spawn` helper, never `pre_exec`, rule 5), draws the command card, and attaches the command and its output (capped at 30 KB, head and tail) to the next message: Codex `thread/shellCommand` if the probe shows it reaches the model, Claude the `<bash-input>`/`<bash-stdout>` shape, Muse/ACP the same text. No model turn on its own. Fix the false shell.rs comment. Concept 2. | F-040; diag/transcript-composer.md §F-040; research Gap 6 | (a) dispatch tests per provider with fixtures (no real CLI, rule 4). (b) U4 on Codex, Claude and Muse. (c) new entry `composer-shell-line` |
| 10.5 | **Branch from here works on all three providers.** Claude: cut at the transcript uuid; turns before the last `compact_boundary` are greyed in the picker; a pinned fork whose launch fails fails visibly, never a silent fresh session. Codex: `thread/fork {threadId, lastTurnId}` on the live connection, and the fork opens there. Muse: fork with the bridge config, or treat -32030 like the bare-retry case; if neither works, hide it on Muse (rule 13). Every fork carries the source's project, model and mode, offers this folder or its own worktree, and begins with "Branched from <source> at <turn>" linking back. The Muse fork picker lists each turn once, and a fork is titled from the source, never from the next message (F-061's other two reports). Fork and Branch from here, hidden by 1.10, are shown again per provider as its fork passes the probe. Probe first. Rule 10: `PENDING_FORKS`, the terminal-service alias, the Muse hub routes. | F-061; diag/lifecycle.md §F-061; research Gap 10; review P1-10, P2-10 | (a) per-provider fixture tests; a probe step returns `Err` unless the fork's first reply can quote the fork-point turn. (b) G3 on all three. (c) `branches-message`, new entry `branch-divider` |
| 10.6 | **A screen recording attaches as frames — only if the owner asks for it.** `blocked` on Needs owner 7 (default: not built; it would be a seventh concept, and U2 passed with no provider's own app sending video). If yes: a `.mov`, `.mp4` or `.m4v` becomes frames extracted locally with AVFoundation (on scene change, at least one per 2 s, at most 12, longest edge 1280 px), attached as images with their timestamps in the prompt; the chip reads "<name> · 12 frames · no sound" and expands so frames can be dropped. A `.webm` is refused with one line (AVFoundation does not decode most of them). Where the provider takes no images the attach is refused with one line. | U2 (pass with note: video never reaches any model); research Gap 7; review P1-12, P2-8 | (a) on yes: extraction test on a tiny fixture video; refusal tests per provider and for `.webm`. On no answer: stays `blocked`, listed in §3. (b) U2. (c) on yes: new entry `composer-video-frames` |
| 10.7 | **An open diff always draws what is on disk.** A row's diff is keyed by content (HEAD, the kind of change, and the file's mtime, ctime, size and inode), never by its `+N −M`, in All changes; a checkpoint scope stays keyed by its two ends, and This session and its section follow an edit that leaves the counts alone. The body is re-read when its key moves; a read that lands late is dropped. Commit refuses, with one line, a ticked file that moved since it was drawn, and reads it again. Rule 10: `RightCache.file_diffs` (per root, per path: dropped with the root, the scope and the row). | F-158 (S1), Gate 10 | (a) test: untracked and tracked file, same counts, the open body refreshes; a commit of a file that moved since it was drawn commits nothing. (b) E4. |
| 10.8 | **A Muse branch opens like Claude's and Codex's.** It shows the history up to the turn, one divider ("Branched from …" whose link is never clipped), its own worktree where the others get one, and its source's model. On every provider a branch carries its source's effort too. | F-156, Gate 10 | (a) fixture tests from docs/90-evidence/10.5's Muse frames: history drawn to the cut, one divider, worktree, model; the effort per provider. (b) G3 on Muse and Codex. (c) `branch-divider`, `branches-message` |
| 10.9 | **Comment on a diff line or a source line.** Comment stands beside Quote on lines selected in Changes and in a Files source view: 10.1's field and chip, no new concept. In a rendered file each list item and each table row is its own block for the anchor (F-160, agentic-ui). While the field is open its diff is held as it is drawn; it is read again when the field closes. Rule 10: as 10.1 (the composer's quote chips). | F-157, F-160, Gate 10 | (a) tests: a comment on diff lines and on source lines reaches the composer with path, lines and note. aui test: an item, a nested item and a table row name their own lines. (b) E4, J3. (c) `right-changes-select`, `right-preview-select`, `right-md-comment`, `right-changes-full` |
| 10.10 | **The files on screen follow the disk even when FSEvents is silent.** A `file://` page, a Files preview and an opened diff are compared with the disk when a turn of the session on screen ends and on a slow look (2 s, a few `stat`s: the page and the local assets it names, the preview, the opened rows) while the pane shows them; the same 150 ms settle and the same wait under unsent notes. A pane that is closed or shows no file looks at nothing. Rule 10: `Refresh.pages_seen`, keyed by the live page, dropped when the page is gone. | F-159, Gate 10 | (a) test with no watcher event at all: an opened diff, a preview, the page and a stylesheet it names follow; a closed pane runs no look. (b) E2, D3. (c) `perf-budgets.py` idle.* |

**Gate 10:** the standard gate (agentic-ui gate too), plus live: E1, E2, E3, E4 (first run), J3, D3, U4 (all three),
G3 (all three; Fork shown again where it passed), U2 (only if 10.6 was built).

---

### Stage 11 — Polish

The S3 findings worth fixing before the owner's own testing. Each is small; one commit each.

| ID | Task | Source | Done when |
|---|---|---|---|
| 11.1 | **Connect is honest from the first frame.** A provider whose status is pending reads "Checking…" (no Sign in button flash); each row shows the CLI version; plan ids read as names ("<plan>", not "<plan>"); the Codex device code sits on the Codex row in the large style Muse's sheet uses. | F-002, F-003, F-010 | (a) connect view tests. (b) A1, A3. (c) `connect-checking`, `connect-first-run`, `codex-device-code`, `codex-signing-in` |
| 11.2 | **A fresh start shows the same default model every time.** | F-006 (model half) | (a) test: two fresh starts → same chip. (b) A4. (c) `composer-model` |
| 11.3 | **Streaming text never shows a raw `**`.** An unmatched emphasis opener at the stream tail is held back. agentic-ui change. | F-007 | (a) aui markdown streaming test. (b) B1. (c) `transcript-live`; `gallery-baseline.py` |
| 11.4 | **Finished commands look finished.** A completed command card has no spinner or "live" time; multi-line command rows clip cleanly, with no half lines above or below. | F-015, F-032 | (a) fold test (Muse `ls` settles); render test for a multi-line command row. (b) B3, C6. (c) `transcript-toolshapes` |
| 11.5 | **Picking a model never changes the mode silently.** The mode stays, or a one-line row says why it had to change. A mode picked during a running turn says it applies from the next turn (F-114). | F-026, F-114 (Gate 2) | (a) composer test (Haiku pick in Auto). (b) B7. (c) `composer-menu-model` |
| 11.6 | **Add project closes its popover and opens the new project expanded, and every other project stays listed.** | F-038 (the popover and collapse halves), F-099 | (a) sidebar test. (b) D1. (c) `first-run-folder`, `sidebar-projects` |
| 11.7 | **Changes "This session" is the session's own diff.** The All-changes "This session" section comes from the same checkpoint diff as the "This session" scope (falling back to tool targets only without a checkpoint), and the tool-target match descends into sub-agent turns. | F-058 | (a) test: a sub-agent's edit and a shell edit land under This session. (b) G1. (c) `right-changes-full`, `right-changes-scope-last` |
| 11.8 | **Small things seen at Gates 1–2 (and 5b, 6, 7, 8).** From Gate 8: ⌘V of a file copied in Finder attaches it as a chip, never pastes its path (F-150). From Gate 6: `session_send` to a listed session not opened since launch opens it in the background instead of refusing (F-144). A sidebar hover card never draws over a dialog (it closes when one opens); a second select of a stored session whose open is still in flight does nothing (no superseded lane). `browser_fetch` opens the session's browser itself when none is open and fetches outside the open page's origin rules, or its tool description says it reads only that origin (F-117). The install refusal also holds for a command typed across several `terminal_send` calls (check the line as the terminal will run it), for a Run command an agent wrote into `.baaz/project.toml` (shown to the person before it runs), and Claude's hook reads the shared list instead of its own pattern (F-120 addendum). A goal's pill keeps turns, tokens and elapsed through a quit at any moment (save on each change, not each minute) and adds a resumed turn's tokens; a quit's orphaned turn shows only "Turn interrupted", no "Model error"; a draft draws no mode row before its first message (F-121). Each added MCP server on Claude gets only its own variables (an env-scrubbing wrapper as on Codex), and Codex's bridge token reaches its child without appearing on argv (F-123). A `/name` skill mention sent as a steer on Codex goes out as `$name` like a sent message (F-122 addendum). In Auto, an agent's own `git push` (and other pushes to a remote) asks on every provider, as Codex already does; only Full access pushes unasked (F-125). Added at Gate 1. The tool-choice eval is re-run on each provider's real default model before any note tuning (F-106). | F-097, F-104, F-106 (Gate 2), F-117, F-120 addendum, F-121, F-123, F-125 | (a) sidebar test (dialog open → hover card gone); harness test (select ×2 while opening → one open). (b) Q1, B4. (c) `sidebar-delete-confirm` |
| 11.9 | **Small things in the transcript** (split from 11.8). From Gate 7: a stopped Muse answer ends on the "Stopped" row and a stopped turn settles its open question card (F-146); a pasted brief's framing line is neither the title nor drawn in the bubble (F-148); a turn silent for 2 min after a complete tool call with no result and no ask says "Waiting on <provider>" with Stop (F-147, the CLI parking its own plan-mode approval; the provider name is the registry's label, as the row's own name). From Gate 6: a brief an agent writes with `session_new` draws as an origin row, never the person's bubble (F-145). From Gate 5b: Skip on a question card reads "You skipped the question", never a `permission-denial` row, and Claude's "[Request interrupted by user]" echo is not drawn as the person's bubble; a stale "another session is working here" banner clears when that session stops; a new draft's mode follows the last one used (F-127); transcript content never draws through the session header (F-138); the Workers header counts tasks, not folded rows. A call waiting behind a card has the pending face, not the done-check, and a call whose result has arrived never keeps "Approving…" (F-108). | F-146, F-148, F-147, F-145, F-127, F-138, F-108 | (a) a test per item. (b) B3, B4, J4, U1, U8. (c) `transcript-stopped`, `workers-block` |

**Gate 11:** the standard gate, plus live: A1, A3, A4, B1, B3, B7, C6, D1, G1; then the full Tier V list in CLAUDE.md
once (every group), every image looked at, as the hand-off to docs/89 Phase 6.

---

### Stage 12 — What the independent audit found
Source: the Fable 5.2 audit of `origin/main..783307e2` (2 Dec; kept on this Mac, not in the repo). Rows in order; each
"Done when" needs a test that fails with the guard removed.

| ID | Task | Source | Done when |
|---|---|---|---|
| 12.1 | **In Auto, the terminal asks once per session.** The dock's shell is outside every provider's sandbox and judge. The first `terminal_run` or typing `terminal_send` of a session in Auto waits on Baaz's own card (11.8's push card, generalised), which shows the command: Once, This session, Deny. "This session" answers later terminal commands, not pushes. Reading the terminal, stopping and closing stay free. Full access asks nothing; Ask and Read-only are unchanged. A worker uses its lead's answer, else asks itself (and shows under Needs you). A Muse call its own judge escalated is never answered "approved" by the host in Auto: the person sees it. Cards end with their turn. | A-01 | Per provider: a first command waits, This session frees the next, a push after it still asks, Once does not free; a worker inherits; a Muse escalation draws a card. The class table's doc and D3/D4 in §4 say this. |
| 12.2 | **The push and install checks see through what an agent really types.** Options before the subcommand (`claude --debug plugin install`, `codex -c a=b mcp add`), `npx`/`bunx`, `claude -p '/plugin …'`; wrappers with their own options (`env -u X`, `timeout -s KILL 60`, `nice`, `sudo -u`, `command`, `exec`, `time`, `xargs`), `eval`, `bash -e -c`, `bash --login -c`, text piped to a shell, `$(which git)`. A git alias that expands to push, read from the repo (`git config --get alias.x`, off the UI thread). More that leaves the Mac: `git send-pack`, `git lfs push`, `gh` create/comment/edit/delete/upload/`workflow run`/`api` with a writing method, `npm|pnpm|yarn|cargo publish`, `docker push`. A force push, or deleting a remote branch, asks even after This session. The module doc says it is a speed bump, not a wall: a script the agent writes can still push. | A-02 | A table test of every spelling in the audit's A-02 list, each either caught or named in the doc as not caught; a list of everyday commands (`git status`, `git stash push`, `npm run build`, `gh pr view`, `rg push`) that never asks. |
| 12.3 | **Agents cannot start or wake sessions without end.** A session an agent opened cannot open another (`session_new` refused with what to do instead), except in a turn the person started there (12.9). At most 5 sessions opened per session per hour. `session_send`: at most 10 messages an hour from one session to another, and an agent cannot wake a session whose mode is more permitted than its own, or in another project, without the person's card in the sending session. A sender in Full access is never asked, across projects too: that is what Full access means, and nothing is more permitted than it. `delegate`'s budget is clamped to the goal ceiling. Refusals say why in one line the agent can act on. | A-03 | Window tests for each limit, two sessions answering each other stop at the limit, the person's own sends never count. Rule 10: counters per session, named. |
| 12.4 | **Only what the person says starts a goal.** `detect` reads the typed words only: not attachments, folded pastes, quotes, code fences or inline code, blockquotes or text inside quotation marks. The phrase must open the message or a sentence, and the sentence must be an instruction (not a question about the phrase, "what does … mean", or a description with a subject: "the worker will keep going until"). Anything less certain is the offer chip, never a silent goal. | A-04 | The audit's four examples and ten like them set nothing; 3.1's accepted phrasings still set. |
| 12.5 | **Skills from a link: the claims have tests, and the person sees what they add.** Tests for symbolic links, a link that starts with `-`, a name that starts with a dot. A cap on a skill's size (20 MB) and files (500), refused with the reason. The sheet shows the first lines of `SKILL.md`. An agent's `skills_add` takes web links only, not a folder on this Mac. | A-10 | Each guard's test fails with the guard removed; the sheet's lines in the `skills-import-preview` capture. |
| 12.6 | **The commit box ticks what the agent changed, not what you changed.** "This session" lists both; a file no turn's checkpoint pair or edit call shows the agent touching is listed unticked under "Also changed". `changes_commit` with no file list takes the ticked ones only. A file both touched is ticked and says "your edits too". | A-11 | Tests: the person's edit between turns is unticked and an agent's commit leaves it; an agent's shell edit inside a turn is ticked. |
| 12.7 | **Session agents have their own browser sign-ins (owner, 2 Dec).** Every page that belongs to a session (the session's Page, its tabs, what `browser_navigate` and `browser_fetch` open for it) lives in one Chromium profile for all sessions, apart from Browse's. Browse, its spaces and its chats keep the sign-ins they have today. The person signs in once per site in a session's page, through the hand-over card or by hand, and it stays for all sessions. "Open in Browse" opens the address in Browse's profile, as a new load; a Browse tab an agent is given stays Browse's. The page's site sheet says whose sign-ins it uses in one line; Settings › Browser says the same and can clear the sessions' sign-ins. The login hand-over card says the sign-in is for sessions, not Browse. No prompt, no toggle. | A-05; owner | A test that a session's page and fetch name the sessions' profile, a Browse tab and a Browse chat never do, and a tab moved between them is loaded again in the other profile; clearing browsing data covers both; the profile folder is in every enumerator of browser state (rule 10), in the capture runs' isolated state, and gone with the state folder. Agent text (bridge INSTRUCTIONS) says sites may be signed out and to use `browser_ask`. |
| 12.8 | **Tests that do not restate themselves.** Stop on a goal's pill never stops a turn that is not the goal's; the Codex install rules are checked against the path and form Codex reads (4.3's probe), not against the code that wrote them; the owed probe entry `steer-mid-turn` (1.4 (c)) exists. | Audit follow-up, 2 Dec | `stop_goal` with its second condition removed, and the rules file moved, each fail a test (or the test and row say they rest on the probe). |
| 12.9 | **A command an agent gives Baaz to run asks like a terminal command.** A `check` on `delegate`, `session_watch` or any other field Baaz runs itself goes through 12.1's card and 12.2's checks; one from `.baaz/project.toml` follows F-163. A session an agent opened may open another in a turn the person started there. | 12P's report, 2 Dec | In Auto an agent's check waits on the card, a push in it asks, a repeat of the agreed check does not; the person's own goal check never asks. |

**Gate 12:** with Gate 10+11's live checks, on one new bundle: every item of `docs/90-evidence/s11/live-checklist.md` seen
live and logged under the running binary's hash (`which-build.sh`); none "proven by its test". Then the owner's second
independent audit, before Phase 6.

## 3. Not in this plan

- **An "Ask each provider" composer action (council, research Gap 3).** L1 and L2 passed by prompt; their only
  failures were workers not reporting (F-079, fixed in 2.3, 2.4, 2.7). A new action would be a seventh concept.
  The anonymised critique round stays something the lead does when asked.
- **Office previews** (F-033, S3): a card, not a rendered preview, for docx/xlsx/pptx. Needs a renderer; the card and
  "Open in default app" work.
- **A provider badge on sidebar rows** (F-038, third half): the composer chip and the row's hover card already name
  the provider; flat sidebar (docs/83).
- **Pinning a project's toolchain from `.nvmrc` / `.tool-versions`** (F-064's larger fix): after 4.9 (the PATH hook)
  every provider gets the same PATH as the person's login shell, which is the promise.
- **Shadow-git checkpoints for plain folders** (F-051's heavier option): 8.7 offers a local repo instead.
- **A per-worktree dev port** (F-060's longer-term note): 5.9 stops the cross-session kill.
- **OAuth for remote MCP servers, per-project MCP scope, and an agent-facing `mcp_add`**: 4.6 ships stdio and URL
  with headers, All projects, added by a person, first (review P1-14). An `mcp_add` sheet, if added later, must show
  the full command line the person is approving.
- **Claude's "Restore code" rewind on a turn, and forking across providers**: the hand-off is the cross-provider
  path; git is the file story.
- **Video as frames (10.6)** unless the owner says yes (Needs owner 7), and in any case an on-device transcript of a
  video's sound.
- **Persisting command-prefix approvals ("in every project")** unless the owner says yes (Needs owner 8).
- **Stopping the user SessionStart hook and plugins in Baaz sessions** unless the owner says so (4.1b, Needs owner 5).
- **The X1/X3/X4 benchmark rows still pending in bench.md**: docs/89 Phase 3 and Phase 6 own them; this plan only
  re-runs the Codex X2 rows Stage 2 targets and the X3 count at Gate 5b.
- **Tests that need the owner**: T3 (network off), T4 (sign out), Q5 (the macOS notification alert), I4's sign-in
  itself, clicks inside CEF pages that computer use cannot deliver. They are in docs/90-status.md › Needs owner.
- Everything parked in docs/85 §3 and docs/82 §3.

---

## 4. Decisions taken unasked

Taken by the plan's author under docs/89 Phase 4 step 6. Each line is one choice and its reason, so a reviewer can
disagree with it on its own.

| # | Decision | Why |
|---|---|---|
| D1 | Re-selecting the open session is a no-op, not a refresh; the one-lane-per-id guard sits in `reopen_provider` / `open_forked_on_provider`, in every build (1.1). | A person clicking where they are expects nothing to happen; a refresh is what broke three providers. A debug assertion is compiled out of the release bundle the gates run, and Retry and fork reach the same lane builder (review P0-7). |
| D2 | First release ended and stopped workers and runtimes held only by a stale card (1.8); an idle timer (10 min) only if T6 is still unbounded after that, with six named exclusions (1.8b). | Memory grew with sessions touched (T6: 15 CLIs, ~925 MB), but most of the count was stopped workers, duplicate lanes (F-020) and stale cards. A timer alone could kill a dev server or a waiting goal (review P1-2). |
| D3 | Baaz's own read tools never ask, in any mode including Ask, except the network-reaching reads (D36); act tools follow the mode; consent stays Baaz's own card (2.1–2.3). **Since 12.1 (A-01):** in Auto the first command an agent types into Baaz's terminal waits on Baaz's own card, because that shell is the person's and outside every provider's sandbox and judge; "This session" covers later commands (a worker uses its lead's answer), never a push. | Like Claude's own Read/Grep. Reading Baaz's sessions or code is not a risk the person needs to judge; the eight-stop G1 shows the cost. |
| D4 | Codex act tools are answered at the elicitation by class × the running turn's mode; read tools rely on `readOnlyHint` alone; no approval-mode override anywhere (2.2). **Since 12.1:** an accepted elicitation means only that the provider does not ask; Baaz's terminal card comes after it. On Muse in Auto the host never answers "approved" for an act, or for anything Muse's judge escalated: the person sees it. | The mode changes per turn and an argv or `thread/start` override would not follow it: a session switched to Read-only would keep its act tools pre-approved (review P0-3). The elicitation seam already exists (`read_only_mcp_answer`) and matches 2.4's Muse/ACP path. |
| D5 | The Claude Read-only layer gains allow rules for Baaz's read and finish tools (2.3). | `dontAsk` refuses everything not allowed, so a worker told to call `report` could not. Deny still wins for acting tools, so Read-only stays read-only. |
| D6 | A worker whose turn ends without `report` is nudged at once; after a second miss its last reply is its report, through the same done-check; a writer with no commit is "Stopped without reporting" (2.7). | The lead waited 9 minutes (L1). Taking the reply as the report ends a chain the model will not finish, without the person, but must not let unverified work read as Reported (review P1-3). |
| D7 | Goals start only from explicit forms; bare "until" / "keep going" set nothing and show nothing (3.1). | Every false goal in the run came from bare forms; a chip on them would be one more thing to dismiss. |
| D8 | No check unless the condition names one; no check picker on the pill (3.4). With no check, no provider signal and no evaluator, the goal works until the person stops it, inside the docs/85 turn and token limits (3.5). | "`npm test` passes" judged a glossary and a Lighthouse goal; a picker adds a control the owner principle asks us to avoid. Falling back to "any turn end" would be F-062 again (review P1-5). |
| D9 | Stop on the pill ends the goal, never the turn (3.2). | The person's own request and open question cards were being retracted. Stop (composer) still stops the turn. |
| D10 | `claude-home/settings.json` stops being a link and becomes a copy at each spawn carrying the owner's whole file with Baaz's layer on top (1.0); `plugins` becomes a Baaz-owned folder that still loads the owner's plugins (4.1). Whether the user's hooks and plugins stop running in Baaz sessions is **the owner's call** (4.1b, Needs owner 5; default keep). | The link let a CLI plugin install write the owner's file (F-052, F-088); a copy cuts the write-through, which is the root cause. Dropping hooks, plugins or `apiKeyHelper` is larger than the cause, removes the owner's guard hooks and changes how the CLI signs in (rule 31); the diag called it an owner decision (review P0-2). |
| D11 | `codex-home/config.toml` becomes a copy made at each spawn carrying the owner's whole file (1.0); `plugins` is not linked and `skills` is a folder of per-skill links (4.2). | Same write-through (F-088). Codex's memories feature is kept: no finding asks to strip it (review P0-2). |
| D12 | CLI plugin and MCP installs are denied inside Baaz sessions from Stage 1 (1.0 on Claude, 4.3 on Codex); no transcript row for owner-file changes. | The agent reaches for the CLI's installer when Baaz offers none (F-052); the deny and the copies close the path before Gate 1's live turns (review P0-1), and the §0.5 listing in every gate catches anything that still slips. |
| D13 | **Owner question (Needs owner 6), default:** ticked skills install into `~/.agents/skills` after the preview sheet; no "Also add to my own setup" tick box (4.4). | docs/85 16.2 made `~/.agents/skills` canonical (Codex reads it natively, Claude through per-skill links); the person's own words in M2 were "so all my agents can use them", and the sheet they tick is their consent. A Baaz store would add a second store and a Codex exposure path (review P1-7). |
| D14 | Baaz owns one MCP list; stdio and URL-with-headers first; All projects only and no agent-facing `mcp_add` in this cut; secrets reach the CLI through an environment variable, never argv or a plain file; workers inherit their lead's list (4.6). | Zed's model: nothing written to `~/.claude.json` or `config.toml`. Inheriting keeps a worker able to do what its lead could. The narrower cut follows review P1-14: F-043 asks for a person's Add / Edit / Remove. |
| D15 | Shared memory stays at `~/.claude/projects/<slug>/memory` (docs/85 10.1, the owner's D-Q7); Claude's auto-memory stays on; only visibility is fixed (6.5). | The finding's location claim was a misreading (findings.md "Corrections"). Moving it would undo an owner decision and lose terminal parity. |
| D16 | At a login wall the tool result steers to `browser_ask`, and the instructions say not to get round a sign-in page with a CLI's stored token (6.6). | The hand-over must be the obvious path. A blanket "never use `gh`" would make agents refuse Baaz's own PR flow (review P1-11). |
| D17 | PATH parity across providers, not per-project toolchain pinning; with the user's hooks kept (4.1b default), a Baaz SessionStart hook restores the login PATH order after them (4.9, §3). | One environment per project is the promise; pinning `.nvmrc` is a second mechanism the run gave no case for. The hook is the diag's own fix for F-064 when hooks stay (review P0-2). |
| D18 | A worker's base is the lead's `HEAD` plus a snapshot of its working tree (tracked changes; untracked files when not ignored and small), never `origin`; the snapshot never lands — `task_land` replays only the worker's range (5.1). | The worker must see what the lead just approved (F-071); refusing a dirty lead would stop the person's most common flow. Merging the branch would commit the person's untracked files into their branch (review P0-4). |
| D19 | The lead amends a task through `task_send` with `amend`, not a new tool (5.3). | One tool for "talk to my worker"; the criteria row changes so Baaz's check agrees with the steer. |
| D20 | A task worktree with no commits is removed when its task stops; one with commits is kept until the lead is archived (5.6). | Nothing to lose in the first case; the second may hold work the person wants to land by hand. |
| D21 | Muse sessions made outside this Baaz state are Import-only, like Claude Code and Codex; a one-time migration keeps every session the old rule showed, and a session made in Baaz gets its record at creation (9.1). | A wiped state must be empty (F-004); an upgrade must not hide the owner's existing sessions (review P0-5); the person can still bring others in through Import. |
| D22 | Enter steers where steering is native and queues where it is emulated, said in the composer hint; no setting (7.3). | Rule 34 (as reworded, review P2-1) with the capability table as the rule; the hint makes the one difference visible instead of hidden. |
| D23 | Stop keeps the partial answer everywhere; retract only before the first token (7.1). | Losing 600 streamed words (F-014) is worse than an extra "Stopped" row. |
| D24 | A long paste folds at 20 lines or 2 kB (7.4). | U1's 53-line brief should fold; a short snippet should stay inline. Tunable after Phase 6. |
| D25 | `!` output goes with the next message; it never starts a model turn on its own; no setting (10.4). | Claude Code's own default, the same on every provider, and no surprise paid turn per `ls`. |
| D26 | The notes tray and its Send stay as approved in D6 (docs/43); only the missing composer text on a note's card is fixed (10.2); the Markdown comment reuses the tray's chip (10.1). | F-049 faults reachability (8.6), the tray click (8.6) and reload (10.3), not the approved flow; one comment mechanism is kept by reusing the tray's chip, not by re-plumbing the tray (review P1-8). |
| D27 | **Owner question (Needs owner 7), default not built:** video attaches as at most 12 frames via AVFoundation, no `.webm`, no sound transcript (10.6). | It would be the seventh concept; U2 passed and no provider's own app sends video (review P1-12). If built, frames are what everyone who supports it does, with no ffmpeg to install. |
| D28 | Claude's own cross-session inbox is refused inside Baaz (6.2). | One drawn route for messages between sessions; Claude's route showed nothing (F-090). |
| D29 | ⌘K and the search palette stay two palettes; ⌘K lists matching sessions and hands off (8.5). | Merging them is a redesign; the hand-off fixes "⌘K finds nothing" with one row. |
| D30 | A plain folder is offered "Track changes (git init)", not a hidden shadow repository; it is concept 6, with named `.gitignore` rules, a size cap and a preview of what will be committed (8.7). | One code path for every git read; nothing is pushed and the person chooses and sees what is committed (review P1-12, P2-12). |
| D31 | On a subscription, usage reads "≈ $X at API prices" (9.5). | The CLI reports an API-price estimate on Max too; "billed" was false. |
| D32 | A finished worker chain collapses to one summary line in the Workers block (5.5). | J4 left eight stale rows; the summary keeps the record without the noise. |
| D33 | No provider badge on sidebar rows (§3). | Flat sidebar; the provider is named where it acts (the composer chip). |
| D34 | No "Ask each provider" action (§3). | The prompt path passed once workers report; it would be a seventh concept. |
| D35 | Stage and task ids are local to this plan (0–11); commits are `[90 <id>]`. The review's splits (4a–4c, 5a–5b, 7a–7b) keep each task's id, so docs/90-review.md still reads; moved tasks take the next id in their new stage (4.7 → 6.5, 4.8 → 6.6). | docs/82 and docs/85 numbering is closed; a fresh sequence keeps the status file simple. |
| D36 | Network-reaching reads (`browser_navigate`, `browser_fetch`) stay free in Auto, Full and Read-only and follow the mode in Ask; a Read-only worker's `session_read` / `session_search` are limited to its lead's project (2.1). | They are the way a prompt-injected page sends data out, so the person who chose Ask is asked; a Read-only reviewer must still open the app (F5), and Browse tab chats keep round B6's no-asks rule. Cross-project reads are a lead's tool for finding earlier work, not a worker's (review P1-13). |

---

## Appendix A — Every S0–S2 finding and where it is fixed

S3s are in Stage 11, in another task, or in §3, as noted. Severity as corrected in findings.md (F-030 → S1,
F-008 → S1, F-075 → S2).

| Finding | Sev | Task(s) |
|---|---|---|
| F-001 old crash notice on a fresh install | S2 | 9.2 |
| F-002 Muse "not verified" flash | S3 | 11.1 |
| F-003 no CLI version; raw plan id | S3 | 11.1 |
| F-004 old Muse sessions reappear | S2 | 9.1 |
| F-005 relaunch does not reselect | S2 | 9.3 |
| F-006 default model differs per fresh start | S3 | 11.2, 9.1 (list half) |
| F-007 raw `**` while streaming | S3 | 11.3 |
| F-008 project headers vanish | S1 | 8.1 |
| F-009 first Muse message hidden ~5 s | S2 | 7.8 |
| F-010 Codex device code small and far | S3 | 11.1 |
| F-011 footer shows the last provider | S2 | 9.4 |
| F-012 raw "[Request interrupted…]" bubble | S2 | 7.1 |
| F-013 ⌘N ignores the default | S2 | 9.4 |
| F-014 Muse Stop discards the stream | S1 | 7.1 |
| F-015 finished `ls` keeps a spinner | S3 | 11.4 |
| F-016 Codex web searches as empty "other" | S2 | 7.7 |
| F-017 no stopped mark on Codex | S3 | 7.1 |
| F-018 long Write shows only "Working…" | S2 | 7.7 |
| F-019 Codex steer drawn after its answer | S2 | 1.4 |
| F-020 re-selecting an open session breaks it | S0 | 1.1, 1.2 |
| F-021 Claude queued messages unlabelled | S3 | 7.3 |
| F-022 three behaviours for a message mid-turn | S2 | 7.3 |
| F-023 Muse re-click empties the transcript | S0 | 1.3 (trigger: 1.1) |
| F-024 ⌘V of an image does nothing | S1 | 7.4 |
| F-025 drop overlay sticks; copy | S2 | 0.1 (done), 8.8 |
| F-026 Haiku pick switches mode silently | S3 | 11.5 |
| F-027 raw ExitPlanMode card | S1 | 7.5 |
| F-028 session Page blank | S0 | 0.1, 0.2 (done) |
| F-029 stuck overlay survives into new sessions | S2 | 0.1 (done), 8.8 |
| F-030 every Baaz tool asks on Codex; search finds itself | S1 | 2.1, 2.2, 2.3, 2.9 |
| F-031 browser tools time out | S0 | 0.2 (done), 1.9; C2 re-run at Gate 1 |
| F-032 multi-line command rows bleed | S3 | 11.4 |
| F-033 Office files: card, not preview | S3 | §3 |
| F-034 another session's file in the pane | S2 | 8.2 |
| F-035 "until" becomes a goal that answers for you | S1 | 3.1, 3.2, 3.3 |
| F-036 pasted table loses line breaks | S2 | 7.4 |
| F-037 pane_show opens Preview, takes focus | S2 | 8.4 |
| F-038 Add project popover; collapsed; no badge | S3 | 11.6; badge §3 |
| F-039 rendered Markdown cannot be quoted/annotated | S1 | 10.1 |
| F-040 `!` is not a shell on Claude/Codex | S1 | 10.4 |
| F-041 "billed" on a subscription; missing card; "Unknown" | S2 | 9.5, 9.4 (`/status`) |
| F-042 Notifications page hides macOS state | S2 | 9.6 |
| F-043 no way to add an MCP server | S1 | 4.6, 4.2, 4.3, 1.0 (Claude deny) |
| F-044 Skills page is Muse's; no git install | S2 | 4.5, 4.4 |
| F-045 ⌘K finds nothing; search opens at the bottom | S1 | 8.5 |
| F-046 Muse archive → unarchive empties it | S1 | 1.3 |
| F-047 agents have no session tools | S2 | 6.4 |
| F-048 quit mid-turn loses the stream | S2 | 7.10 |
| F-049 annotate hidden; no reload; pin-2 note | S1 | 8.6, 10.3, 10.2 |
| F-050 Add-project suggests the owner's repos | S2 | 9.1 |
| F-051 plain folders: no Changes | S2 | 8.7 |
| F-052 skill install lands in `~/.claude` | S1 | 1.0, 4.1, 4.3, 4.4 |
| F-053 subagent prompt / Baaz messages as the person's bubble | S1 | 7.2, 5.4 |
| F-054 read-only worker refused Baaz's read tools | S1 | 2.1, 2.2, 2.3, 2.8 |
| F-055 Workers "0m" | S3 | 5.5 |
| F-056 Codex 8 stops in a small task | S1 | 2.2, 2.6 |
| F-057 download started, no file | S2 | 8.9 |
| F-058 worktree edits under "Other changes" | S3 | 11.7 |
| F-059 landed worktree session orphaned | S2 | 5.8 |
| F-060 `pkill -f vite` killed another session's server | S2 | 5.9 |
| F-061 fork broken on all three | S1 | 1.10 (hidden until fixed), 1.1 (Codex active writer), 10.5 |
| F-062 goal "met by judgement"; counters stuck | S2 | 3.5, 3.6 |
| F-063 `/goal` rewrote the condition | S1 | 3.4 |
| F-064 different PATH per provider | S2 | 4.9; 4.1b (owner) |
| F-065 paused goal lost on restart; `/goal resume` | S1 | 3.7, 3.8 |
| F-066 every goal judged by `npm test` | S1 | 3.4, 3.5 |
| F-067 screenshots not shown | S2 | 7.9 |
| F-068 Codex asks per field and twice for Submit | S1 | 2.2, 2.5 |
| F-069 login wall → CLI token instead of hand-over | S2 | 6.6 |
| F-070 no effort on delegate | S2 | 5.7 |
| F-071 worker worktree misses the lead's work | S2 | 5.1 |
| F-072 "only bother me for blockers" impossible | S1 | 2.2 (with 1.6) |
| F-073 worker approval never drawn | S0 | 1.4, 1.5, 1.6 |
| F-074 citation Open shows a raw dump | S2 | 8.5 |
| F-075 memory not seen as memory (re-scoped) | S2 | 6.5 |
| F-076 "until I say" becomes a goal; messy stop | S1 | 3.1, 3.2 |
| F-077 worker refuses the lead's steer | S1 | 5.3 |
| F-078 stopped goal still acted on; no hand-off by prompt | S2 | 3.2, 6.4 |
| F-079 workers never report | S1 | 2.3, 2.4 (incl. Muse `session_read`), 2.7 |
| F-080 done-check rejects carried files | S1 | 5.2, 5.1, 5.4 (bubble) |
| F-081 multi-select sends one | S1 | 7.6 |
| F-082 pane_show under a stale view; line ignored | S1 | 8.2, 8.3 |
| F-083 long paste not folded | S3 | 7.4 |
| F-084 stopped workers say "Working" | S2 | 5.5 |
| F-085 delegate rejects reviewer scope | S2 | 5.7 |
| F-086 the orchestrated build did not happen as asked | S1 | Stage 1 (1.6) + 2 + 5a + 5b (5.5 clears the residue); proven by J4 at Gate 5b |
| F-087 owner's harness sessions in Unfiled | S2 | 9.1 |
| F-088 install edits `~/.claude` and `~/.codex` | S1 | 1.0, 4.1, 4.2, 4.3, 4.4 |
| F-089 Codex resume: 6 min, 7 approvals | S2 | 2.2, 2.9, 6.5 |
| F-090 message between sessions not drawn | S2 | 5.4, 6.1, 6.2 |
| F-091 no way to watch another session | S2 | 6.3 |
| F-092 zombies; one CLI per session ever opened | S2 | 1.7, 1.8, 1.8b, 1.1 |
| F-093 deleted folder gives no state | S3 | 5.8, 8.1 |

## Appendix B — Acceptance tests and the tasks they wait on

Every AT that failed, was partial, passed with an open finding, or has not run yet. An AT goes green at the gate
of the stage that holds its last task (§0.3). A task `blocked` on the owner moves its ATs to the gate after the answer. ATs that passed clean (A2, A5, B9, B10, D4, F3, F6 aside from 8.7,
I1, N2 aside from 4.5, P1, P2, Q2, T2, T5, U3, U10 aside from 9.3) are re-run in docs/89 Phase 6 only.

| AT | Result in docs/89 | Waits on | Gate |
|---|---|---|---|
| A1 | fail | 9.2, 11.1 | 11 |
| A3 | pass (sign-in [owner]) | 11.1 | 11 |
| A4 | fail | 9.1, 11.2 | 11 |
| A5 | pass | 9.1 (must stay clean) | 9 |
| A6 | fail | 9.3 | 9 |
| B1 | fail | 7.8, 8.1, 11.3 | 11 |
| B2 | pass w/ finding | 9.4 | 9 |
| B3 | fail | 7.1, 7.7, 9.4, 11.4 | 11 |
| B4 | fail | 1.1, 1.4, 7.3 | 7a |
| B5 | fail | 1.3, 7.4 | 7b |
| B6 | partial | 8.8 | 8 |
| B7 | pass w/ finding | 11.5 | 11 |
| B8 | fail | 7.5 | 7b |
| B11 | not run | — (first run) | 7b |
| C1 | pass (re-run) | — | Phase 6 |
| C2 | fail | 0.2, 1.9, 7.7, 8.2 | 8 |
| C3 | fail | 3.1, 3.2, 3.3 | 3 |
| C4 | pass w/ F-020 | 1.1, 8.2 | 8 |
| C5 | pass w/ finding | 8.4 | 8 |
| C6 | pass w/ findings | 11.4 | 11 |
| C7 | pass w/ F-030 | 2.2 | 2 |
| C8 | pass w/ finding | 7.4 | 7b |
| D1 | pass w/ finding | 8.1, 11.6 | 11 |
| D2 | pass (Codex F-030) | 2.2 | 2 |
| D3 | pass w/ finding | 7.7, 10.3 | 10 |
| D5 | pass w/ finding | 11.6 | 11 |
| E1 | fail (missing) | 10.1 | 10 |
| E2 | partial | 8.6, 10.2, 10.3 | 10 |
| E3 | not run | 8.6, 10.1, 10.2, 10.3 | 10 |
| E4 | not run | — (first run) | 10 |
| F1 | pass w/ finding | 8.7, 9.1 | 9 |
| F2 | pass w/ findings | 2.2, 8.7 | 8 |
| F4 | pass w/ findings | 1.0, 4.1, 4.3, 4.4, 7.2 | 7b (4.4 may wait on Needs owner 6) |
| F5 | pass w/ findings | 2.3, 2.8, 5.5 | 5b |
| G1 | pass w/ findings | 2.2, 2.6, 5.9, 8.9, 11.7 | 11 |
| G2 | pass w/ findings | 5.8, 5.9 | 5b |
| G3 | fail | 1.10, 10.5 | 10 |
| H1 | pass w/ findings | 2.2, 2.6, 3.5, 3.6, 4.9 | 4a |
| H2 | pass w/ findings | 3.4, 3.5, 4.9 | 4a |
| H3 | fail | 3.3, 3.4, 3.7, 3.8 | 3 |
| H4 | not run | 3.8 (first run) | 3 |
| I2 | pass w/ finding | 7.9 | 7b |
| I3 | pass w/ finding | 2.2, 2.5 | 2 |
| I4 | partial (sign-in [owner]) | 6.6 | 6 |
| J1 | pass | 7.6 (must stay green) | 7b |
| J3 | partial | 10.1 | 10 |
| J4 | fail | 1.4, 1.5, 1.6, 2.2, 2.7, 5.1–5.7 | 5b (land step at 5a) |
| J5 | fail | 1.4, 5.3 | 5b |
| K1 | pass w/ finding | 7.6 | 7b |
| L1, L2 | pass w/ findings / partial | 2.3, 2.4, 2.7 | 2 |
| M1 | fail | 4.5 | 4b |
| M2 | fail | 1.0, 4.1–4.4 | 4b, or when 4.4 is built (Needs owner 6) |
| M3 | not run | 4.4 (first run) | 4b, or when 4.4 is built (Needs owner 6) |
| M4 | fail (missing) | 4.6 | 4c |
| N1 | audit | 9.4 | 9 |
| O1 | pass w/ finding | — (S3 "Files touched 0" noted for Phase 6) | Phase 6 |
| O2 | not run | — (first run) | 7b |
| O3 | partial | 3.2, 6.4 | 6 |
| P3 | partial | 8.2, 8.3 | 8 |
| Q1 | fail | 1.3 | 1 |
| Q3 | fail | 9.5 | 9 |
| Q4 | pass w/ findings | 9.4, 9.6 | 9 |
| Q5 | not run [owner] | 9.6 | owner |
| Q6 | fail | 8.1, 8.5 | 8 |
| R1 | pass w/ finding | 8.5 | 8 |
| R2 | partial | 2.2, 2.9, 6.5 | 6 |
| R3 | partial | 1.1, 5.4, 6.1, 6.2 | 6 |
| R4 | fail | 6.3 | 6 |
| S1, S2 | partial | 1.6, 5.5 | 5b |
| S4 | partial | 5.3, 5.4 | 5b |
| S5 | fail | 1.5, 5.5, 5.6 | 5b |
| T1 | fail | 7.10 | 7a |
| T3, T4 | not run [owner] | — | owner |
| T6 | fail | 1.7, 1.8, 1.8b | 1 |
| T7 | partial | 5.8, 8.1 | 8 |
| U1 | pass w/ finding | 7.4 | 7b |
| U2 | pass w/ note | 10.6 (Needs owner 7; default not built) | 10 if built, else Phase 6 as is |
| U4 | fail (missing) | 10.4 | 10 |
| U5 | pass w/ finding | 5.5 | 5b |
| U6 | partial | 2.7, 5.7, 7.2 | 7b |
| U7 | pass w/ findings | 3.1, 3.2, 6.5 | 6 |
| U8 | pass w/ findings | 3.1 | 3 |
| U9 | pass w/ F-030 | 2.2 | 2 |
| U10 | pass | 9.3 (must stay green) | 9 |
| U11 | fail | 6.4 | 6 |

---

## 5. Review log

Review by Fable 5.2, 30 Nov 2026 (`docs/90-review.md`), applied the same day by the plan's author, with the run lead's
decisions on P0-2, P1-1 and P1-12. Each cited code fact behind a P1 was read before applying it (`mcp-bridge/src/lib.rs`
`READ_ONLY_TOOL_NAMES`, `session.rs` `must_stay_alive`, docs/85-status 16.2, diag §F-079 and §F-062, research Gaps 4
and 5, the composer's `AttachmentKind::File` chip, the `child-lost-banner`); all held. Result: 16 stages (0, 1, 2, 3,
4a, 4b, 4c, 5a, 5b, 6, 7a, 7b, 8, 9, 10, 11), 92 tasks (87 + 1.0, 1.8b, 1.9, 1.10, 4.1b).

| Item | Outcome | What changed, or why not |
|---|---|---|
| P0-1 | applied | New task 1.0 first in Stage 1: Claude deny rules for CLI plugin/MCP installs, `settings.json` and `config.toml` become whole-content copies made at spawn, rule-32 link test; probe row 1.0; §0.5 listing now every stage; Gate 1 adds the install-refusal check. Codex exec-policy half stays in 4.3 behind its probe. |
| P0-2 | applied | 4.1/4.2 are "a copy, not a link" carrying the owner's whole settings/config (in 1.0) with Baaz's layer on top; 4.1 now only makes `plugins` Baaz's folder that still loads the owner's plugins. New 4.1b "Baaz sessions stop running your hooks and plugins" is `blocked` on Needs owner 5 with the trade written out, default keep; nothing else waits on it. 4.9 gains the Baaz SessionStart PATH-order hook and a hook-ordering probe. Codex memories no longer stripped (4.2, D11). X2 B1 row removed from 4.1's Done-when. Codex `config.toml` self-write probe added (row 1.0), written atomically. D10, D11, D17 rewritten. |
| P0-3 | applied | 2.2 split: read tools by `readOnlyHint` only; act tools answered at the elicitation by class × the running turn's mode (`read_only_mcp_answer` seam); no `approval_mode` override; probe reduced to one question. Mode-change test added. 2.3 re-sends allow + deny on every live mode change with an Auto → Ask test. 2.5's test aligned. D4 rewritten. |
| P0-4 | applied | 5.1 defines the whole path: snapshot via a temporary index (tracked always, untracked when not ignored and under the cap, listed), never an ancestor that lands; `task_land` replays `snapshot..branch` and commits only those paths; land on a dirty lead allowed when paths do not overlap. Land test and Gate 5a's land step on a lead with uncommitted work added. D18 rewritten. |
| P0-5 | applied | 9.1 adds the one-time migration (every Muse session the old rule shows gets a record), a record at creation, a migration test from real-shaped data (rows before = rows after), and says search covers shown sessions only, with a test. D21 rewritten. |
| P0-6 | applied | 1.4 step one builds the fixture from the recorded rollout and must show the failing order before any change, else stop and re-diagnose. Gate 1's live step is now a steered Codex worker calling a Baaz act tool, repeated with the "checked your work" trigger; Gate 2 repeats it with a command approval in Ask. |
| P0-7 | applied | 1.1's guard moved into `reopen_provider` and `open_forked_on_provider`, every build; callers listed in the commit; release-profile test covering Retry and fork. 8.5 states a Search pick of the active session still seeds find. D1 rewritten. |
| P1-1 | applied with change | Stages 4, 5, 7 split into 4a/4b/4c, 5a/5b, 7a/7b with their own gates, as the review grouped them; 4.7 and 4.8 moved to Stage 6 as 6.5 and 6.6. Task ids kept across splits so the review still reads (D35). Stage 4a holds what 1.0 left: 4.1, 4.1b, 4.2, 4.3, 4.9. |
| P1-2 | applied | 1.8 now releases ended/stopped workers and stale-card runtimes, then re-measures T6; 1.8b (the 10-minute timer) only if still unbounded, with the six exclusions, a rule-10 list and a background-process probe. D2 rewritten. |
| P1-3 | applied | 2.7's forced report goes through the done-check; a writer with no commit settles "Stopped without reporting". D6 rewritten. |
| P1-4 | applied | 2.4 adds `session_read` on a Muse worker falling back to the live runtime's turns, with the two-turn test. |
| P1-5 | applied | §0.4 probe for Claude's goal-achieved signal; 3.5 states the no-signal, no-evaluator fallback (stays Working within docs/85's turn and token limits). D8 extended. |
| P1-6 | applied with change | §0.4 probe for the exec-policy amendment's storage and scope. Instead of a new "Always for" choice, the existing "for this session" choice names the prefix when the probe shows session scope; a persisting choice goes to Needs owner 8 (default not offered). |
| P1-7 | applied | D13 is Needs owner 6, blocking 4.4; default: install into `~/.agents/skills` after the preview sheet, no tick box, no new Codex mechanism. Rule 32 and §0.5 name that folder as the one exception. If unanswered after Gate 11, 4.4 is built on the default before Phase 6. |
| P1-8 | applied | 10.2 cut to the one fault (composer text missing from the note's card); 10.1 reuses the tray's chip. D26 rewritten. |
| P1-9 | applied | Rule 10 holder lists added to 1.8, 2.2, 2.3, 6.5 (was 4.7), 5.9, 6.2, 7.3, 10.1–10.3. |
| P1-10 | applied | New task 1.10 hides Fork and Branch from here on every provider; 10.5 shows them again per provider as each passes. |
| P1-11 | applied | 6.6 (was 4.8) worded as "do not get round a sign-in page with a CLI's stored token", plus a tool-choice eval case that `gh pr view` is still used. D16 rewritten. |
| P1-12 | applied with change | §2.0 rewritten with every candidate. Folding skills and MCP into one "Add from a link" path was not done: research Gaps 4 and 5 do not support it (a repo to clone vs a five-field form). Folded: Share made automatic, tick box dropped, config-changed row dropped, Pasted text uses the existing file chip, the prefix choice is the existing session choice, the folder-missing state uses the existing quiet banner. Cut: video (10.6) to Needs owner 7, default not built. Track changes is concept 6. Exactly six remain. |
| P1-13 | applied | 2.1 marks `browser_navigate` / `browser_fetch` as network-reaching: free in Auto, Full, Read-only; follow the mode in Ask; Browse tab chats keep B6. A Read-only worker's session reads are limited to its lead's project, with tests. Recorded as D36. |
| P1-14 | applied | 4.6 cut to All projects, added by a person, no `mcp_add`; secrets reach each CLI as a child env var referenced by the config, with a no-secret-in-argv/file test and a probe; the rest is in §3. D14 rewritten. |
| P2-1 | applied | Rule 34 reworded to allow a capability difference the control itself states. D22 cites it. |
| P2-2 | applied | 3.3 defines "asks the person" (question card or provider needs-input status); a trailing "?" alone does not pause; tested. |
| P2-3 | applied with change | §1.1 states rule 9 for every row; owners named in 1.8b, 5.8, 7.4, 7.8, 10.1, 10.3. 4.3's hashes are moot (row dropped). |
| P2-4 | applied | Task 1.9 is a real row: confirm `browser_read` is fixed at Gate 1, else diagnose and fix. |
| P2-5 | applied | 2.9 records the Codex input-token ratio and remaining causes in bench.md instead of failing Gate 2 on 1.5×. |
| P2-6 | applied | 7.8 reads "Starting…". |
| P2-7 | not needed | The owner-config-changed row was dropped under P1-12, so there is no wording to fix. |
| P2-8 | applied | 10.6 refuses `.webm` with a one-line reason (if built). |
| P2-9 | applied | §0.4 gains the Claude `<bash-input>` / `<bash-stdout>` probe beside the Codex one. |
| P2-10 | applied | 10.5 adds the Muse picker listing a turn once and a fork titled from the source. |
| P2-11 | applied | 5.5 clears a stopped worker's pending cards; in its test. |
| P2-12 | applied | 8.7 names the `.gitignore` rules, caps file and commit size, and shows what will be committed first. |

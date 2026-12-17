# 99 · M5–M8 · The phone as a full Baaz client (spec, 2026-12-17)

**Owner, 17 Dec:** "Claude's mobile app shows entire sessions and projects... you can add sessions to any projects. Why
are we not being ambitious enough?" Approved: "research and plan properly. Then have it implemented. Make sure there
are end to end tests and the whole functionality - everything is tested like a user would interact/use it".

This extends `mobile-spec.md` (M0–M4, shipped on main). Its rules all still hold: E2E encryption, the relay sees only
ciphertext, the phone never escalates trust, Harness gets methods only (rule 9), no provider names in copy outside a
provider's own row (rule 14), a11y roles and labels everywhere (rule 15), tests never reach a real CLI. New rows are
`MC01`–`MC30` in `mobile-tasks.json` (§9).

## 1. What the phone becomes

Today the phone is an inbox. It shows sessions that are working, need you, or finished unread; it can answer, send
and start. It cannot browse, it reads only sessions the Mac serves whole, and it changes nothing about a session.

After M5–M8 it is a full client for every paired Mac:

1. **Sessions tab:** every project on every Mac, each with all of its sessions, searchable, newest first.
2. **Any session readable:** the full conversation, folded as Baaz folds it, paged newest-first as you scroll up.
   It is cached on the phone, encrypted at rest, and readable offline.
3. **Talk to any session:** send, stop, answer approvals, questions and plans, and switch model, effort and mode
   where the provider supports it (rule 13: a control shows only if it works).
4. **Make and manage:** start a session in any project on any Mac (provider, model, effort, mode); rename, move to
   another project, archive and unarchive.
5. **Navigation**, as Claude's app does it: **Inbox · Sessions · Macs**. Inbox stays first.

## 2. Research: what to copy (full report in the lane's evidence folder)

Sources: Claude app (Code tab, Projects, Remote Control), Codex in the ChatGPT app, Copilot in GitHub Mobile, Cursor
agents, Happy, CloudCLI UI, Vibe Kanban.

**Adopted:**
- Attention first: needs you, then working, then the rest. Our Inbox already is this; the Sessions tab puts a
  needs-you dot on projects and rows.
- One list across Macs, with the project as a grouping you can enter. Each row shows the title, provider mark, state,
  branch, time and an unread dot that stays until opened.
- Mac presence everywhere. An unreachable Mac shows "Asleep · saved copy from 14:02", never an empty list. "No
  sessions" is never shown while a page is loading (a top Claude-app complaint).
- Cache-first open, newest page first, older pages as you scroll up (Happy, Cursor). Never the whole transcript.
- A status line in the session header (model · effort · mode) that opens one sheet with the three pickers (Happy).
  The phone never offers Full access (Claude and Happy both keep bypass off the phone).
- Each prompt kind keeps its own card; already shipped.
- Tools fold to a one-line chip. Changes are a `+N −M` card that opens the file list, then a unified diff per file.
- New session is one sheet: Mac, project, provider, model, effort (only if the model has levels), mode, prompt.
- Move and archive have Undo on the phone (a toast with Undo), as the Mac has.

**Pitfalls designed against:** relay health shown apart from Mac health; a stale list marked, not silent; no
"No sessions" while a page loads; one transcript (the phone is a view of the Mac's, never a copy that diverges); big
diffs summarised per file with "Open on the Mac" past a size; a dangerous mode never on the phone.

**Not adopted:** a relay that stores transcripts so they are readable while the Mac is off (Happy). Our relay stays
a forwarder; offline reading comes from the phone's own encrypted cache.

## 3. What exists today (inventory, file refs on main 170dcfc4)

- **Wire** (`baaz-remote/src/wire.rs`, `pwa/src/proto/wire.ts`): 8 ops. Rows carry id, title, project_id, provider,
  state, need, last_ask, updated, pinned; `archived` is always false.
- **The list is sent whole, unpaged** (`endpoint.rs:187`). The relay closes any frame over 128 KB (`room.ts:40`).
  A Mac with a few thousand shown sessions would break the phone's socket today. This is a live defect, fixed first
  (MC01).
- **Session snapshots** are paged by bytes but always carry every turn (`endpoint.rs:233`). There is no "older"
  request.
- **Stored sessions** (not open on the Mac) are read whole from `transcript.db` (`bridge.rs:442`). Sessions without
  a provider record (Muse) cannot be read at all.
- **`transcript.db`** keys turns by `(provider, session_id, seq)`, so a range read is one query. FTS5 search exists:
  `search::query_sessions`.
- **`SessionList.sessions`** holds every row of every project, including archived and hidden, flagged. Each row
  carries project, workspace, provider, updated, turns, archived, branch and last_ask.
- **Harness methods exist** for rename, archive, unarchive, move (`row_menu_offers` decides targets), open_worker
  and reopen_worker. Runtime methods exist for set_model, set_mode, set_plan, set_effort (`pub(super)`, needs a
  `pub(crate)` door), person_interrupt and send_or_queue. Gating goes through `capability_state(id, SessionConfig |
  ModelCatalog | TurnControl)`.
- **Diffs work only in the simulator.** The real Mac answers `unsupported` (`live.rs:55`).
- **The PWA cache is plaintext** (`cache.ts`); only `K_pair` is protected, as a non-extractable key. The text of a
  turn renders as a plain paragraph, not markdown. Todo states mismatch: the phone checks "completed"/"in_progress",
  the wire sends "done"/"running" (a defect, MC19).
- **No e2e drives a real Baaz.** All Playwright specs use `baaz-remote-sim`. A real Baaz with a scratch
  `BAAZ_STATE_DIR`, spawned lanes and the conformance stand-in (`tests/fixtures/conformance/fake_agent.py` through
  `BAAZ_CODEX`/`BAAZ_CLAUDE`) may reach a local relay. `allows_relay` blocks only captures and scripted lanes. It
  can pair through `--steps devices:relay-at/pair/confirm`. Not yet proven (MC24).

## 4. Wire additions (all additive inside `baaz-remote/1`)

An older phone ignores the new fields and gets today's behaviour. An older Mac answers new ops `unsupported`, and the
phone hides what the Mac's hello does not list in `features`.

### 4.1 Hello and features
`MacHello.features: Vec<String>`: `browse`, `older`, `manage`, `controls`, `diff`. The phone shows a feature only when
its Mac lists it (rule 13 across versions).

### 4.2 The live list stays small; browsing is paged
- **Live list** (`ListSnapshot`/`ListDelta`): only rows that are not idle, plus the 50 most recently updated. A
  snapshot that would pass `FRAME_CAP` is split into `part`/`parts`, as session snapshots are. This keeps the Inbox
  live and fixes the unpaged list (MC01).
- **`Project`** gains `sessions: u32` (shown, not archived), `updated: u64` (last activity), `needs_you: u32`, and
  `folder: String` (the folder's last component, never the full path).
- **New `PhoneMsg::Browse { req, project_id: Option<String>, archived: bool, query: Option<String>, after:
  Option<Cursor{updated,id}>, limit }`**:
  - limit at most 50; query at most 200 characters.
  - Answered by **`MacMsg::BrowsePage { req, rows, next: Option<Cursor>, total: Option<u32> }`** in one frame (rows
    trimmed to fit).
  - Rows are `SessionList.sessions` minus hidden and side rows, and minus archived unless `archived`, ordered by
    updated, then id.
  - `query` goes through FTS5 (`search::query_sessions`) and is intersected with the scope. The order is relevance,
    then updated.
- **`Row`** gains `branch`, `turns`, `archived` (real), `readable` (whether the phone can open it now) and `unread`.
- Browse rows are a snapshot. The phone merges live `RowUpsert`s for ids it holds, so a browsed row that starts
  working updates in place.

### 4.3 Sessions paged newest-first
- **`Subscribe`** gains `tail: Option<u32>`. The phone sends 30; a missing tail means everything, today's behaviour.
  `SessSnapshot` gains `first: u32`, the absolute index of its first turn (0 means nothing older).
- **New `PhoneMsg::Older { req, sid, before: u32, limit }`**:
  - `limit` is at most 30.
  - Answered by **`MacMsg::SessOlder { req, sid, first, turns }`** in one frame: as many turns as fit, ending just
    before `before`.
- **`SessOp::TurnUpsert`** gains `index: Option<u32>`, the absolute position. The phone places a turn by index and
  ignores one below the `first` it holds, so a changed old turn it never loaded is not appended in the wrong place.
  This fixes the class of bug behind MB41's order defect for good.
- **Stored sessions are read by range.** `transcripts::read_range(conn, provider, sid, before_seq, limit)` and
  `count`. The bridge keeps only what it has served, never a whole transcript in memory.
- **Sessions with no provider record** (Muse) are read through the Mac's existing Muse read path when it needs no
  turn. If that is not possible without a running Muse turn, the row says "Open it on the Mac to read it here"
  (`readable:false`). MC08 decides which, from the code.

### 4.4 Controls in the header
`SessHeader` gains `controls: Option<Controls>`:
- `models: Vec<{id,label}>`, `model` (shown only when `ModelCatalog` and `SessionConfig` are on);
- `efforts: Vec<String>`, `effort` (only when the current model has levels);
- `modes: Vec<{id,label}>`, `mode` (only when `SessionConfig` is on, and never including Full access);
- `plan: Option<bool>` (only when the provider has plan mode).

Controls come from the session's own runtime. A stored, not-live session has none; the phone says "Send a message
to wake it, then change these". `ProviderInfo` gains the same catalog for New session (`models`, `efforts`,
`modes`). With it, `caps` includes `models` on the real Mac (it is never sent today; MC12).

### 4.5 New ops (`Cmd`), each through `CommandGate`
| Op | Fields | Mac verb | Refused when |
|---|---|---|---|
| `SetModel` | sid, model | `rt.set_model` | not live; model not in the catalog; `SessionConfig`/`ModelCatalog` off |
| `SetEffort` | sid, effort | effort door (`pub(crate)`) | not live; level not offered |
| `SetMode` | sid, mode | `rt.set_mode` | not live; `allow_all` ever; wider than both the session's current mode and the project default |
| `SetPlan` | sid, on | `rt.set_plan` | provider has no plan mode |
| `Rename` | sid, name | `Harness::rename_session` | over 120 chars, control chars, empty (empty clears the name) |
| `Archive` / `Unarchive` | sid | `archive_session(None)` / `unarchive_session` | the Mac's own refusal (busy worktree, held by a worker), in its words |
| `Move` | sid, project_id | `move_session_to_project` | target not in `row_menu_offers().move_to` |
| `NewSession` | + `effort`, `mode` | `open_worker` | mode is `allow_all` or wider than the project default (eefb4e82's rule) |

- Each acting op shows its toast on the Mac ("Pixel renamed a session") and is logged without content (MB38's rule).
- Undo on the phone sends the opposite op.
- Rename's name is content: it travels sealed and is never logged.

### 4.6 Diffs on the real Mac
- `DiffFiles`/`DiffFile` are built from the session's own turns: Edit/Write tool diffs and approval `changes`, the
  same source `file_changes` uses. One entry per path, each capped at `DIFF_LINE_CAP`.
- Past 400 lines, the phone shows the per-file summary and "Open on the Mac for the whole diff".
- The Changes card in the transcript (`+N −M`) opens it.

### 4.7 Sizes (all bounded)
- Every new Mac message fits one frame (`FRAME_CAP` 96 KB plaintext), except snapshots, which use parts.
- Browse: ≤50 rows. Older: ≤30 turns, trimmed to fit. Query: ≤200 characters. Rename: ≤120 characters.
- The relay's limits are unchanged, and the relay code is unchanged: everything new is inside sealed frames.

## 5. The phone (PWA)

- **Tabs:** Inbox · Sessions · Macs. A deep link `/new?mac=&project=` opens a filled New session sheet.
- **Sessions tab:**
  - A search field, then Mac chips when there are two or more Macs, then projects.
  - Each project row shows the folder name, the Mac, the session count, the last activity and a needs-you dot.
  - A "Recent" group lists the latest 20 across projects.
  - A loading state shows skeleton rows, never "No sessions".
- **Project screen:**
  - Lists the project's sessions newest first and pages as you scroll (Browse with a cursor).
  - An Archived switch lists archived sessions.
  - "New session here" opens the New session sheet.
- **Session row:** title, provider mark, state, branch, relative time, unread dot. A long press or the ⋯ button
  opens Rename / Move to project / Archive.
- **Session screen:**
  - The header shows the title, the Mac with a presence dot, and a status line "model · effort · mode" that opens
    the controls sheet.
  - The ⋯ menu has Rename, Move, and Archive or Unarchive.
  - Older turns load as you scroll up, keeping the scroll position.
  - Turn text renders as markdown with a small safe renderer written for this, with no new dependency: paragraphs,
    emphasis, inline and fenced code, lists, headings, quotes, and links shown as text with their address.
  - Tools fold to a chip, with the Changes card as described in §4.6.
- **Cached and asleep:**
  - When the Mac is unreachable, the list and sessions show the saved copy under one line, "Asleep · saved copy
    from 14:02".
  - Controls and composer are disabled, with that reason.
  - Relay unreachable is a different line: "Can't reach the relay".
- **Encrypted cache:**
  - Every cache value is sealed with AES-GCM under a per-pairing, non-extractable key, derived by HKDF from `K_pair`
    with info `baaz-cache/1`.
  - The keys and the cache are removed with the pairing.
  - Old plaintext cache entries are dropped on first start.
  - Budget: the last 30 opened sessions (≤2 MB each, newest pages first), the list, and the last 5 browse pages per
    Mac.
- **Unchanged:** approvals keep their rules (MB44, "Approve from notifications" off by default), and Full access is
  never offered.

## 6. The Mac

- **No new screens.** The bridge (a gpui global, not a Harness field) gains a `Browse` and `Older` server, the
  controls catalog, the new ops and real diffs.
- **Harness changes are methods only (rule 9):**
  - `remote_rename`, `remote_archive` and `remote_move` wrap the existing verbs, so the toast and the refusal words
    stay the Mac's own.
  - `SessionRuntime` gets a `pub(crate)` effort door that writes the default, as the picker does.
- **Toast words** for the new ops go through `remote_action_words`, with a test that every acting op has its words.

## 7. Tests: everything as a person would use it

### 7.1 Rust (Mac side), one or more per new message
- **Endpoint** (`baaz-remote/tests`, sim and real share it):
  - Browse paging, cursor stability, archived scope, query through FTS, rows that fit one frame.
  - Older paging at the edges (0, exactly 30, fewer).
  - Upsert `index` placement.
  - The live list split into parts past `FRAME_CAP` (red today with 3,000 rows).
- **Gate:** every new op's refusals (§4.5 table), including `SetMode allow_all`, a mode wider than both caps, a
  rename too long, and a move to a target the menu does not offer.
- **Real bridge** (gpui `bridge_tests`/`sessions::tests::remote`): each op reaches the Mac's verb, and the toast says
  it only after it happened.
  - The stored session range read never holds more than it served.
  - Controls appear only when the provider's capability is on: a provider fake with each capability off shows none
    (rule 13).
- **`transcripts::read_range`/`count`:** unit tests on a seeded DB.

### 7.2 Playwright against the simulator (every flow, fast, runs in CI)
`baaz-remote-sim` implements every new message from fixtures, with three projects, a 400-turn session and archived
rows. Specs, one per flow, each driving the PWA by role and label:
- `browse`: projects, counts, search, Mac chips with two sims, archived switch, infinite scroll, no "No sessions"
  while loading.
- `history`: open the 400-turn session, scroll up twice, check order and scroll position, and that a changed old turn
  stays in place.
- `controls`: switch model, effort and mode. Full access is never listed, and no control shows for a provider without
  the capability.
- `manage`: rename, move with Undo, archive with Undo, and unarchive from the Archived list.
- `new-anywhere`: start a session in a chosen project on the second Mac, choosing provider, model, effort and mode.
- `offline-cache`: stop the sim, then check the saved copy is marked, controls are disabled, and the cache is
  unreadable in IndexedDB without the key.
- `markdown` and `todo`: rendering, plus the todo state fix.
- `a11y`: axe on every new screen.

### 7.3 Playwright against a real Baaz (the owner's ask: "like a user would")
A new `npm run e2e:mac` suite runs the PWA against the local wrangler relay and **the real Baaz app**:
- Baaz is the probe build, with a scratch `BAAZ_STATE_DIR` and spawned lanes.
- `BAAZ_CODEX`/`BAAZ_CLAUDE` point at the conformance stand-in replaying fixtures, so no real CLI ever runs.
- It pairs through `--steps devices:relay-at/pair/confirm`.

`e2e/support/baaz.ts` starts it, seeds `transcript.db` and the session list (two projects, a 400-turn stored session,
an archived one), waits for its log lines, and stops it.

Journeys:
- **J1:** pair, open Sessions, find a project, open the long stored session, scroll back three pages.
- **J2:** send to a live session and watch the stand-in's reply stream in.
- **J3:** the stand-in asks an approval; answer it on the phone; check the Mac's card settled (Baaz's log and
  `--steps` state, no screenshot needed).
- **J4:** start a session in the second project with a chosen model and mode; it appears in that project on both
  sides.
- **J5:** rename, move and archive from the phone; the Mac's session list shows each (read through a `--steps` dump
  verb that writes the list to a file).
- **J6:** quit Baaz (the Mac is asleep): the phone shows the saved copy, marked. Relaunch: it heals.
- **J7:** remove the phone on the Mac, re-pair, and check the old cache is gone.

These open a Baaz window. It runs only when the main session says the screen is free (the CU lane's Tier V comes
first). It never activates over the owner's work: a `BAAZ_NO_ACTIVATE=1` launch flag (MC25) skips `cx.activate`,
for this suite only.

### 7.4 Gates and review
- `gate.sh mobile post` must be green. Tier V is not expected to change, because no Mac screen changes; if a toast or
  Devices string changes, the devices-* entries are re-captured. `uiprobe --check-docs` must hold.
- **Security review before handing back:** a rationale-blind subagent reads the new wire messages and the bridge and
  gate code, against these questions:
  - Can the phone read more than a paired phone should?
  - Can it widen a session's trust?
  - Is anything new logged, or visible to the relay?
  - Is every size bounded?
  - Can it cause a denial of service through Browse/Older or a large FTS query?

  Every confirmed finding is fixed red-first.

## 8. Order and size

| Stage | Rows | What lands | Done when |
|---|---|---|---|
| **M5 wire + Mac** | MC01–MC14 | List parts (defect), features, Browse, Older + range reader, upsert index, controls, new ops, real diffs, sim parity | Rust tests green; the sim serves every new message |
| **M6 phone** | MC15–MC23 | Tabs, Sessions/project screens, history paging, controls sheet, manage + Undo, New session anywhere, markdown, todo fix, encrypted cache | Sim e2e (§7.2) green |
| **M7 real Mac** | MC24–MC28 | Real-Baaz e2e harness + no-activate flag, seeding, journeys J1–J7 | `npm run e2e:mac` green, run when the screen is free |
| **M8 close** | MC29–MC30 | Security review fixed; gate post; report | GATE PASS; report updated |

Real provider turns needed: **0** (fixtures only). The screen is needed for M7 only, about 10 minutes per full run.

## 9. Open points for the reviewer
1. **Muse stored sessions** (§4.3): readable without a turn, or "Open on the Mac to read"? MC08 decides from the code
   and records it.
2. **Delete** is out of scope (the Mac has no delete); Archive only.
3. **Move semantics:** Baaz moves the session's project label, never its folder (`move_session_to_project`). The
   phone follows the Mac. Claude's copy-and-archive is not adopted.
4. **Pushes for "finished"**: unchanged (needs-you and done, as today). Per-project mute is later.

## 10. Review (main session, 17 Dec): approved, with these folded in
- **§9 answers:** Muse is decided in MC08 ("Open it on the Mac to read it here" if a read would cost a turn); no
  Delete; Move changes the label only; push kinds unchanged.
- **`BAAZ_NO_ACTIVATE`** goes through `crate::runtime` under `#[cfg(feature = "probe")]` ("a capture is the runtime"),
  never a bare env check. `tests/probe_ratchet.rs` stays green, and the shipped build never honours it (MC25).
- **`e2e:mac` refuses to start** if its support dir resolves to `~/Library/Application Support/baaz` (MC24).
- **The Mac enforces every rule, whatever the phone sends.** Hand-crafted `SetMode(allow_all)` and
  `NewSession(mode: allow_all)` frames are refused (MC11). A Browse limit of 10,000 and an Older request for 10,000
  turns are clamped to the caps (MC04, MC07). The FTS5 query is quoted, so a crafted query raises no syntax error and
  runs no expensive pattern (MC05). Each has a Rust test.
- **The cache key is per pairing.** Removing the phone on the Mac, or "Forget this Mac" on the phone, wipes that Mac's
  cache, and J7 tests the wipe (MC22, MC28).
- **Screen:** ask before each `e2e:mac` run. Until cleared, use the sim e2e and Rust tests only.
- **Hand back:** the gate output, the security review, and the e2e:mac results with screenshots of each journey.

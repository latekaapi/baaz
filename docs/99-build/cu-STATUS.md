# 99 cu lane — status (the lane keeps this current; contract §5.4)

## Resume here
- Phase / stage / row: Phase B DONE; the audit round (2026-12-17) is fixed: 7 commits 6e0456ba..bc89c68f + Tier V entries 0b36b5ff, rows re-recorded
- Next actions: none in the lane; the owner's reviewer rechecks before the merge
- Rule 9 answered 17 Dec by the owner ("No, methods only"): no new Harness field, none retired; fields.Harness stays 26
- Half-done: none
- Based on main: 170dcfc4
- Real turns used: Codex 6 · Claude Code 1 · Muse 0 (the audit round used none)
- Owner decisions (15 Dec, via the owner's session): commits carry no Co-Authored-By, trailer `Row: <id>`

## Log
- 2026-12-15 baseline: mcp-bridge, provider-codex, transcript-core tests green on 3b13912f
- 2026-12-15 CU0.1 VERIFIED 52266849 — fixture + self-test
- 2026-12-15 CU0.5 VERIFIED 418b9920 — licence ratchet (name + cargo-metadata licence check), planted entry caught
- 2026-12-15 CU1.1 VERIFIED 0190331e — desktop-core tiers + hard refusals
- 2026-12-15 CU1.2 VERIFIED 857c8471 — tree text, paging, diff, snapshots
- 2026-12-15 CU0.2 VERIFIED e8ff3daa — cua git pin links; numbers in the row (spike doc later)
- 2026-12-15 CU1.3 VERIFIED b3727329 — NDJSON server, Scripted + Native backends; rpath finding logged
- 2026-12-15 CU1.6 VERIFIED 51874cb6 — computer-use/cua_repl disables tested on the argv; use-own-MCP gap logged
- 2026-12-15 CU1.4 VERIFIED 2b99d9b9 — desktop family in TOOL_TABLE (61) and the bridge; tool_words red until CU1.7 (agreed)
- 2026-12-15 CU1.5 VERIFIED c65b466c — screenshot image block + kept path
- 2026-12-15 spike prepared 3420247b — desktop-spike.sh (signed .app, exits 3 without BAAZ_SIGN_IDENTITY), spike_live.rs (3 ignored), serve --timings, cu-10-spike.md (UNPROVEN)
- 2026-12-15 CU0.3/CU0.4/CU0.7 BLOCKED-OWNER (CU-O1 then CU-O2a); CU0.6 DEFERRED (owner-approved) f4292047
- 2026-12-15 stage review (CU0+CU1, rationale-blind subagent): 12 findings; fixed 2ad393db (typing target, secure subrole, chord spelling, launch, refs per window, wait snapshot, screenshot bytes/refs, pixels, release, http browsers, descendants, menu items); security-prompt refusal → CU2.4, crop + launch-outside-root logged in cu-findings.md
- 2026-12-15 provider-codex pump test flaked once in the first gate under load (passes 3/3 alone; pre-existing, cu-findings.md)

- 2026-12-16 CU-O1 Apple Development part done (owner); Developer ID Application still pending (release only, row stays BLOCKED-OWNER)
- 2026-12-16 spike built + signed (target/cu0/BaazDesktopSpike.app); spike_starts_untrusted PASSED before any grant; CU0.3/0.4/0.7 now wait only on CU-O2a
- 2026-12-16 CU-O2a done (owner granted the spike app); live fixes 1493cde9 (launchd), 73f26bc5 (elements tree, text-only rows), 9685ca20 (timings, reply files)
- 2026-12-16 CU0.3 VERIFIED 73f26bc5 — 9/9 controls, window-shaped shot, medians 158/156/160/148 ms
- 2026-12-16 CU0.4 VERIFIED 9685ca20 — 20/20 clean background-input runs; 9 runs overlapping another lane's capture batch counted contaminated (cu-findings.md)
- 2026-12-16 CU0.7 VERIFIED aab7251f — cu-10-spike.md verdict GO
- 2026-12-16 review of the live fixes (rationale-blind): 3 findings fixed 1ee00a0d (reading order of text rows, one-pass merge, text-only refusal before any step); spike re-sign blocked: codesign errSecInternalComponent twice
- 2026-12-16 re-check on 1ee00a0d (re-signed, owner answered Keychain): reads PASS median 147 ms; input delivered (21/21 background, count 20, abc) but the frontmost check failed on the owner's own app switch (idle 0 s)
- 2026-12-16 clean idle re-run of spike_background_input on 1ee00a0d: PASS (8 earlier attempts overlapped Astra batches, not counted)
- 2026-12-17 Phase B: rebased on main c058641f (kit docs 00-contract/01-start taken from main; members line joins baaz-remote*, desktop-core); gate cu pre PASS

- 2026-12-17 CU1.7 VERIFIED ec915df0 — Desktop family routed to DesktopTools (worker thread; Server+Scripted now in desktop-core); tool_words green

- 2026-12-17 CU1.8 VERIFIED 56616f71 — runtime::desktop_backend(); ratchet pins the choice and desktop-fake behind the probe

- 2026-12-17 CU1.10 VERIFIED 02017f11 — ACP lists+calls desktop tools; Muse judges them by the tool they run; CU1.9 BLOCKED-OWNER (needs CU2.0, CU-O2b)

- 2026-12-17 CU2.1 IN-PROGRESS 565e96d2 — app grant card on Baaz's own ask path; waits on Tier V desktop-grant-card*
- 2026-12-17 CU2.2 VERIFIED 565e96d2 — This session covers one app; planted check

- 2026-12-17 CU2.3 VERIFIED 5d646ec9 — tiers through the socket and tool_run (pinned; planted check)
- 2026-12-17 CU2.4 VERIFIED 75f16536 — hard refusals before any card; security prompts wired

- 2026-12-17 CU2.5 IN-PROGRESS 2ecee100 — press ask + 10-minute limit; waits on Tier V desktop-ask-delete
- 2026-12-17 CU2.6 VERIFIED f1fba8d7 — one session per app, turn end releases
- 2026-12-17 CU2.7 VERIFIED c12cd27a — forget clears driver state, held calls, desktop-runs

- 2026-12-17 CU2.10 VERIFIED 5aa4dc2e — app text fenced at the source

- 2026-12-17 CU2.9 IN-PROGRESS 55236dbe — front card + reported delivery; waits on Tier V desktop-foreground-card

- 2026-12-17 CU2.11 IN-PROGRESS 1e8e66d5 — tools hidden below macOS 15; Settings half with CU2.8
- 2026-12-17 CU2.11 VERIFIED 1e8e66d5 1b345617 — Settings half landed; tools + section hidden below macOS 15
- 2026-12-17 CU4.7 IN-PROGRESS c86a2a06 — bundle ships baaz-desktop + notice; release signs it; check build pending
- 2026-12-17 CU4.6 VERIFIED 97caa2b6 — walk skill + test that every tool/action/param it names exists
- 2026-12-17 CU4.4 IN-PROGRESS c9f84639 — desktop shots fold into the picture card; waits on Tier V
- 2026-12-17 CU2.8 IN-PROGRESS 894c002e — Settings › Desktop; waits on Tier V + CU-O3
- 2026-12-17 CU3.1 IN-PROGRESS 894c002e — Desktop pane screen; waits on Tier V
- 2026-12-17 CU3.2 IN-PROGRESS 894c002e — Stop mid-act; waits on CU-O5
- 2026-12-17 CU3.3 IN-PROGRESS 894c002e — sidebar row says the app in use; waits on Tier V
- 2026-12-17 CU4.1 IN-PROGRESS 894c002e — outside-project launch asks; live waits on CU-O2b
- 2026-12-17 CU4.2 VERIFIED 894c002e — run-NNN.jsonl + JPEG per act
- 2026-12-17 CU3.4 IN-PROGRESS 9236bf9f — focus guard between steps; live waits on CU-O2b
- 2026-12-17 CU4.3 IN-PROGRESS 4ecaa4bb — replay by AX path; live waits on CU-O2b
- 2026-12-17 CU2.0 IN-PROGRESS 34f8c26f — signed local builds; live re-grant check waits on CU-O2b
- 2026-12-17 CU2.1 VERIFIED b5a1b926 — Tier V grant cards looked at
- 2026-12-17 CU2.5 VERIFIED 9fa8afe0 — Tier V press card looked at
- 2026-12-17 CU2.9 VERIFIED b5a1b926 — Tier V foreground card looked at
- 2026-12-17 CU3.1 VERIFIED b5a1b926 — Tier V Desktop pane looked at
- 2026-12-17 CU3.3 VERIFIED b5a1b926 — Tier V sidebar row looked at
- 2026-12-17 CU4.4 VERIFIED c9f84639 — Tier V transcript shot looked at
- 2026-12-17 CU4.7 BLOCKED-OWNER b5a1b926 — waits on the owner's release dry run
- 2026-12-17 CU2.0 BLOCKED-OWNER 34f8c26f — waits on the signed rebuild check
- 2026-12-17 CU2.8 BLOCKED-OWNER b5a1b926 — Tier V done; live waits on CU-O3
- 2026-12-17 CU3.2 BLOCKED-OWNER 9fa8afe0 — waits on CU-O5
- 2026-12-17 CU3.4 BLOCKED-OWNER 9236bf9f — waits on CU-O2b
- 2026-12-17 CU4.1 BLOCKED-OWNER 894c002e — waits on CU-O2b
- 2026-12-17 CU4.3 BLOCKED-OWNER 4ecaa4bb — waits on CU-O2b
- 2026-12-17 CU4.5 BLOCKED-OWNER 97caa2b6 — waits on CU-O6
- 2026-12-17 CU-O1 VERIFIED  — Developer ID Application exists with the same Team ID; notary profile works (owner)
- 2026-12-17 CU2.0 VERIFIED  — rebuilt check build keeps Accessibility and Screen Recording without re-granting
- 2026-12-17 CU4.3 VERIFIED  — live replay reaches the same end state
- 2026-12-17 CU3.4 BLOCKED-OWNER  — guard half live-verified; owner-switch half waits for CU-O5
- 2026-12-17 CU1.9 VERIFIED  — both providers list, read and click the fixture live
- 2026-12-17 CU4.1 VERIFIED  — desktop_launch leaves the frontmost app alone
- 2026-12-17 CU-O3 VERIFIED  — test capture row reads Done after a capture that worked
- 2026-12-17 CU2.8 VERIFIED  — test capture works live and says Done
- 2026-12-17 CU4.7 BLOCKED-OWNER  — release dry run blocked by main's notices check (baaz-remote-sim)
- 2026-12-17 CU4.7 VERIFIED  — release dry run passes with baaz-desktop signed and checked
- 2026-12-17 CU-O6 VERIFIED  — owner app for CU4.5: the agentic-ui gallery
- 2026-12-17 CU4.5 BLOCKED-OWNER  — agent walked the gallery with pictures; owner review left
- 2026-12-17 CU1.9 VERIFIED 2d17d782 — commit is the live-turn record (the row is a live check of CU1.3–CU1.8's code)
- 2026-12-17 CU-O2b VERIFIED  — owner granted the signed check build
- 2026-12-17 CU0.6 DEFERRED  — gpui AX question answered by the gallery walk (only window controls)
- 2026-12-17 CU-O5 VERIFIED  — owner pressed Stop live; the run ended within a second
- 2026-12-17 CU3.2 VERIFIED fd705e79 — Stop checked live (CU-O5)
- 2026-12-17 CU3.4 VERIFIED 9be4dc9b — owner's switch held during a live run
- 2026-12-17 CU-O5 VERIFIED  — owner confirmed: Yes, stopped
- 2026-12-17 CU3.4 VERIFIED 9be4dc9b — owner confirmed nothing jumped in front
- 2026-12-17 CU3.2 VERIFIED fd705e79 — Stop checked live (CU-O5)
- 2026-12-17 CU4.5 VERIFIED 5d0ae957 — owner reviewed the gallery walk: looks right
- 2026-12-17 CU1.3 VERIFIED 6e0456ba — audit fix 1: only baaz-desktop answers as Baaz (disclaim, ratchet, driver launch check, live proof)
- 2026-12-17 CU2.5 VERIFIED 61e27176 — audit fix 2: what a click/Return/Delete/typed line presses is read fresh
- 2026-12-17 CU3.2 VERIFIED 542e6fbd — audit fix 3: nothing of a stopped turn runs after Stop
- 2026-12-17 CU2.4 VERIFIED bff513b1 — audit fix 4: keys into a focused password field and every paste refused
- 2026-12-17 CU1.1 VERIFIED 24b4e2d3 — audit fix 5: app tiers and Finder opens
- 2026-12-17 CU4.1 VERIFIED b40d9436 — audit fix 6: launch args on the card and in the grant
- 2026-12-17 CU4.2 VERIFIED bc89c68f — audit fix 7: private files, redacted typing, pruned images
- 2026-12-17 CU1.3 VERIFIED 42f808d0 — audit round 2: trampoline, overrides, open shim, hardened runtime, helper seal, token removed
- 2026-12-17 CU2.5 VERIFIED 620b898f — audit round 2: Space and focused Return ask; one yes per step
- 2026-12-17 CU2.4 VERIFIED bd9f6d73 — audit round 2: screen-capture wording; typed refs need a text field
- 2026-12-17 CU1.1 VERIFIED 086ed46b — audit round 2: Finder by real filename; Dock and more apps refused
- 2026-12-17 CU4.4 VERIFIED 8b8b5e48 — audit round 2: pruned shot caption
- 2026-12-17 CU1.3 VERIFIED 22e5b2df — audit round 3: helper integrity, suspended checked driver start, account-home lock, library validation kept with an identity
- 2026-12-17 CU1.3 VERIFIED 409de22c — final check: browser helpers sealed, computer use only from an app agents can't change, CUA_* stripped

## Phase A checkpoint (2026-12-15)
- VERIFIED: CU0.1, CU0.2, CU0.5, CU1.1–CU1.6. BLOCKED-OWNER: CU0.3, CU0.4, CU0.7 (CU-O1 → CU-O2a). DEFERRED: CU0.6.
- Known red by agreement: crates/baaz tool_words (every_tool_baaz_gives_an_agent_has_words) until CU1.7 (Phase B).
- Verdict for Phase B: UNPROVEN until the spike runs; the lane stops here. (16 Dec: spike ran, verdict GO.)

## Stage CU1 checkpoint (2026-12-17)
- VERIFIED: CU1.7, CU1.8, CU1.10. BLOCKED-OWNER: CU1.9 (signed check build CU2.0, then grant CU-O2b; 1 Codex + 1 Claude Code turn).
- Rationale-blind review of c73cfead..96cef536: no high findings; fixed 1659679e (90 s call limit ends a hung child, rest after two stops, panic answers stopped, ChildProcess spawn + driver.log, native-lane tests, ratchet covers both drivers); three kept with reasons in cu-findings.md.
- gate cu post: every step PASS except cargo doc (a Phase A intra-doc link in mcp-bridge desktop.rs), fixed 11c1ed33 and re-run green; full gate re-runs at the next stage end.

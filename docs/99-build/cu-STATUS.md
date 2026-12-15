# 99 cu lane — status (the lane keeps this current; contract §5.4)

## Resume here
- Phase / stage / row: Phase A; CU1 pre rows all VERIFIED; preparing the CU0 spike (no row IN-PROGRESS)
- Order (owner-approved 15 Dec): CU0.1, CU0.5, CU0.2, CU1.1, CU1.2, CU1.3, CU1.6, CU1.4, CU1.5, then the spike
  rows CU0.3/0.4/0.7 once CU-O1 and CU-O2a are done (BLOCKED-OWNER until then); CU0.6 DEFERRED
- Next three actions: 1) spike app script + ignored spike tests (ready for CU-O1/O2a) 2) cu-10-spike.md 3) gate.sh cu pre + rationale-blind review, Phase A checkpoint
- Half-done: none
- Kit commit: 8d9d411a · HEAD: see git log · based on main: 173bfcd9
- Real turns used: Codex 0 · Claude Code 0 · Muse 0
- Owner decisions (15 Dec, via the owner's session): tool_words test may stay red from CU1.4 to CU1.7; commits
  carry no Co-Authored-By, trailer `Row: <id>`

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

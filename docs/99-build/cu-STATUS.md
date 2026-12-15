# 99 cu lane — status (the lane keeps this current; contract §5.4)

## Resume here
- Phase / stage / row: Phase A, CU1, CU1.6 in progress
- Order (owner-approved 15 Dec): CU0.1, CU0.5, CU0.2, CU1.1, CU1.2, CU1.3, CU1.6, CU1.4, CU1.5, then the spike
  rows CU0.3/0.4/0.7 once CU-O1 and CU-O2a are done (BLOCKED-OWNER until then); CU0.6 DEFERRED
- Next three actions: 1) CU1.6 Codex computer-use ratchet 2) CU1.4 desktop_* in TOOL_TABLE + bridge relay 3) CU1.5 screenshot image block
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

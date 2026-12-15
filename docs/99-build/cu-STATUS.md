# 99 cu lane — status (the lane keeps this current; contract §5.4)

## Resume here
- Phase / stage / row: Phase A, CU0, CU0.5 (licence ratchet) in progress
- Order (owner-approved 15 Dec): CU0.1, CU0.5, CU0.2, CU1.1, CU1.2, CU1.3, CU1.6, CU1.4, CU1.5, then the spike
  rows CU0.3/0.4/0.7 once CU-O1 and CU-O2a are done (BLOCKED-OWNER until then); CU0.6 DEFERRED
- Next three actions: 1) licence ratchet + its self-test 2) CU0.2 cua git dependency 3) CU1.1 desktop-core
- Half-done: none
- Kit commit: 8d9d411a · HEAD: see git log · based on main: 173bfcd9
- Real turns used: Codex 0 · Claude Code 0 · Muse 0
- Owner decisions (15 Dec, via the owner's session): tool_words test may stay red from CU1.4 to CU1.7; commits
  carry no Co-Authored-By, trailer `Row: <id>`

## Log
- 2026-12-15 baseline: mcp-bridge, provider-codex, transcript-core tests green on 3b13912f
- 2026-12-15 CU0.1 VERIFIED 52266849 — fixture + self-test

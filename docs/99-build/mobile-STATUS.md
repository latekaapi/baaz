# 99 mobile lane — status (the lane keeps this current; contract §5.4)

## Resume here
- Phase A · stage M2 (PWA) · next row MB21 (pairing UI + WebCrypto; sim serves pairing over the relay slot)
- Next three actions: 1) MB21 phone pairing (link, emoji, mismatch abort, non-extractable keys in IndexedDB) with the
  sim pairing over the relay 2) MB22 inbox across two Macs 3) MB23 session view + gap reducer
- Half-done: MB21 started: proto/ids.ts, proto/link.ts and the non-extractable key helpers in crypto.ts/seal.ts are
  written, uncommitted, untested.
- M1 closed: gate 2026-12-15 14:12 (logs gates/20261215-141217) all PASS but `npm run build`/`e2e`, which did not
  exist until MB20 (both PASS since); review (17 findings) fixed in 50656060 + f8c337c9, one declined, one moved to
  MB21 (mobile-findings.md).
- Kit commit: 6ff3cc4b · HEAD: f8c337c9 · based on main: 173bfcd9
- Real turns used: Codex 0 · Claude Code 0 · Muse 0
- Build: PATH=~/Projects/c91-wt/bin:$PATH (target in ~/.cache/c91-p99m). Helper: scratchpad rec.py sets row status/commit/evidence/notes + a log line.

## Log
- 2026-12-15 MB01 VERIFIED c67895ce: wire types + 22 goldens
- 2026-12-15 MB02 VERIFIED e4c422aa: projection
- 2026-12-15 MB03 VERIFIED 6e4583e3: row projection
- 2026-12-15 MB04 VERIFIED bfa469bc: asks
- 2026-12-15 MB05 VERIFIED 1ad00677: streams
- 2026-12-15 MB06 VERIFIED b1ed4863: command gate
- 2026-12-15 MB07 VERIFIED 3a6948cf: turn hashes
- 2026-12-15 MB08 VERIFIED 45ef2fcc: sim
- 2026-12-15 MB09 VERIFIED c17cf45e: test phone
- 2026-12-15 MB10 VERIFIED b0bdd740: sealing
- 2026-12-15 MB11 VERIFIED faab1e76: replay window
- 2026-12-15 MB12 VERIFIED 7deb3542: pairing
- 2026-12-15 M0 review: 9 findings (5 bugs, 3 rules, 1 missing test), all fixed in e0b8a33a
- 2026-12-15 MB13 VERIFIED 3c7fe462: MB13 VERIFIED 3c7fe462: SAS table + TS proto + vitest
- 2026-12-15 MB14 VERIFIED 0745e23f: MB14 VERIFIED 0745e23f: RFC 8291 push encryption
- 2026-12-15 MB15 VERIFIED c9791394: MB15 VERIFIED c9791394: relay Worker+DO auth/slots
- 2026-12-15 MB16 VERIFIED 26a797c7: MB16 VERIFIED 26a797c7: allow-list, revocation, limits
- 2026-12-15 MB17 VERIFIED 1cefa2b6: MB17 VERIFIED 1cefa2b6: hibernation round trip
- 2026-12-15 MB18 VERIFIED 9569a05a: MB18 VERIFIED 9569a05a: VAPID + forward + mock push
- 2026-12-15 MB19 VERIFIED ba0bc24b: MB19 VERIFIED ba0bc24b: sim over real WS, two Macs
- 2026-12-15 MB20 VERIFIED a56d5c24: MB20 VERIFIED a56d5c24: PWA scaffold
- 2026-12-15 M1 checkpoint: review fixes 50656060 (stream epochs ≤ 2^53) + f8c337c9 (relay caps, POST /cmd, enroll 403, presence names, VAPID subject)

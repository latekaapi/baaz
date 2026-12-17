# 99 mobile lane — status (the lane keeps this current; contract §5.4)

## Resume here
- Phase B: MB29–MB44 VERIFIED; MB-D1..D4 BLOCKED-OWNER (need the owner's Cloudflare account, hostname, wrangler
  login). The owner's deploy steps exist (912cac53: `npm run relay:keys`, `npm run deploy`, TODO-OWNER-HOST route).
- M3/M4 stage reviews done: 20 findings, 17 fixed or tested, 1 accepted limit (MB43 self-reported hash), 1 not a
  defect, and 1 partly (the decide toast through a live lane); see mobile-findings.md "Phase B stage reviews".
- DONE: `gate.sh mobile post` GATE PASS (logs gates/20261217-062750), progress.py PHASE DONE (46 VERIFIED, 4 BLOCKED-OWNER), report docs/99-build/mobile-90-report.md.
- Half-done: nothing. Code HEAD: 0ef70437 · based on main: 400a7093
- Real turns used: Codex 9 (MB41 live journeys) · Claude Code 0 · Muse 0
- Keychain test items from the live runs: all deleted. Local relay and preview: stopped.
- Build: the lane shim (~/Projects/c91-wt/bin first on PATH) into the lane cache; harness/target was removed after it reached 92 GB.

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
- 2026-12-15 MB21 VERIFIED 425d6201: pairing UI + WebCrypto + sim pairing
- 2026-12-15 MB22 VERIFIED 49d4aa3c: inbox across two Macs + presence
- 2026-12-15 MB23 VERIFIED 08d0a632: session view + gap reducer
- 2026-12-15 MB24 VERIFIED 17178f98: diff screen
- 2026-12-15 MB25 VERIFIED 6ac9b84a: new session flow
- 2026-12-15 MB26 VERIFIED 1a428045: SW push + actions
- 2026-12-15 MB27 VERIFIED a02182f6: offline cache
- 2026-12-15 MB28 VERIFIED 77edeaee: axe clean
- 2026-12-15 MB28a VERIFIED 3a49fe7e: security suite
- 2026-12-15 M2 checkpoint: gate PASS 15:35; review 12 findings fixed in 9989741d (pasted link, worker answer check, persisted m2p window, push_sub, clock offset, 4401 removal, Changes waits for socket, cache queue, ack ok, Once e2e, /cmd in content test, /v1/vapid GET only)
- 2026-12-16 MB29 VERIFIED ee04fe2e: rebased on 400a7093, gate PASS, CI remote job
- 2026-12-17 MB31 VERIFIED 794db07e: transport thread + keys in Keychain
- 2026-12-17 MB42 VERIFIED 2c18dc1a: demo Mac
- 2026-12-17 MB44 VERIFIED cde284de: require unlock to approve
- 2026-12-17 MB34 VERIFIED 06f8c867: phone commands map to the runtime's verbs
- 2026-12-17 MB39 VERIFIED b2015750: the bridge pushes moves to subscribed, unmuted phones when the person is away
- 2026-12-17 MB41a VERIFIED 566a9cf7: security items 2 and 8 run on the real bridge, each red on a plant
- 2026-12-17 MB30 VERIFIED 4305f086: window boots the bridge; plants red
- 2026-12-17 MB32 VERIFIED 4305f086: forgotten row + re-key tests; plants red
- 2026-12-17 MB35 VERIFIED 4305f086: endpoint + app tests; plants red
- 2026-12-17 MB36 VERIFIED 4305f086: app test; plant red
- 2026-12-17 MB38 VERIFIED 4305f086: app test; plant red
- 2026-12-17 MB37 VERIFIED 832a5dd3: Tier V devices-* looked at
- 2026-12-17 MB40 VERIFIED 4279aba2: Tier V keep-awake-offer looked at
- 2026-12-17 MB43 VERIFIED 64975cca: screenshot opened
- 2026-12-17 MB33 VERIFIED cd66f64c: Tier V identical to baseline
- 2026-12-17 MB41 VERIFIED ccbda9dc,2148feb0,12ee4eb9,1b5ec963: live journeys L1-L4, 9 Codex turns
- 2026-12-17 MB44 VERIFIED : MB44 e2e found flaky in Phase B (switch shown on before the setting was kept); fixed 084e7e4d
- 2026-12-17 checkpoint: M3/M4 reviews closed at 6c5fae56; findings recorded
- 2026-12-17 MB30 - : 
- 2026-12-17 MB35 - : 
- 2026-12-17 MB36 - : 
- 2026-12-17 MB40 - : 
- 2026-12-17 final: GATE PASS (mobile post) at 0ef70437; Devices Tier V re-captured, identical; report written

# 99 mobile lane — final report

## Outcome

The phone companion is built and tested end to end on this Mac. It still needs the owner to deploy it.
46 of 50 rows are VERIFIED; the four MB-D rows are BLOCKED-OWNER, because they need the owner's Cloudflare
account, a hostname and the owner's own phone.

- **What is built:**
  - an Android-first installable web app (`remote/pwa`);
  - an end-to-end encrypted relay Worker (`remote/relay`);
  - the Mac side: `crates/baaz-remote` (the protocol, shared with a simulator Mac) and `crates/baaz/src/remote` (the
    bridge, Keychain keys, push, the Devices settings page, keep-awake).
- **What a paired phone can do:** list sessions across Macs, read any session (open on the Mac or not), send, stop,
  approve or deny, answer questions and plans, start a new session, read diffs, and get a push when a session needs
  the person. It can also require the phone's screen lock to approve.
- **Live check:** four journeys were checked on the real app with real Codex turns: pair, send and stream, answer
  on the Mac, Mac asleep then healed.
- **Final gate:** `gate.sh mobile post` passes on the branch, which is based on main c058641f (the first merge). The
  workspace has 3959 tests, 0 failing; the remote checks ran 33 e2e tests. The Devices Tier V entries were
  re-captured after the last change to that page and are pixel-identical to the earlier set.

**Merge audit (17 Dec).** After the first merge (main c058641f), an audit found four items, and all are fixed on
this branch:

- **A phone could wake a session in Full access.** Fixed: a woken session is never wider than one the phone starts.
- **Approving from the lock screen was the default.** Fixed: notifications offer Open only until the person turns on
  "Approve from notifications".
- **The build hash was presented as tamper detection.** Fixed: it is now described as a version label, and a
  content security policy was added.
- **A fresh clone had no install icons.** Fixed: the icons are committed.

See "Security limits" below.

**Nothing was deployed, pushed or merged.** Before merging, note one thing: until 77ea9fd7, the branch's
`mobile-tasks.json` named the full home folder in its evidence paths. The current file uses `~`, but the older
commits still contain it (see "Findings").

## What the owner does next (the BLOCKED-OWNER rows)

All commands run in `remote/` in the owner's own terminal. The scripts are from 912cac53.

- **MB-D1, relay keys and host:**
  1. Run `npx wrangler login` and sign in to the owner's own account.
  2. Run `npm run relay:keys -- mailto:<an address>`. It writes `relay/.prod-secrets.json` (git-ignored, mode 600)
     and prints nothing secret.
  3. Run `npx wrangler secret bulk relay/.prod-secrets.json --config relay/wrangler.toml`.
  4. Note the `RELAY_ENROLL_SECRET` from that file, then delete the file.
  5. In `relay/wrangler.toml`, replace `TODO-OWNER-HOST` with the hostname, for example `baaz.<domain>` on a zone in
     that account.
- **MB-D2, deploy and point the Macs at it:**
  1. Run `npm run deploy` (try `npm run deploy -- --check` first). It refuses while the host is still the
     placeholder; otherwise it builds the app and deploys the relay and the app together on that one host.
  2. On each Mac, open Settings › Devices › Relay and enter `https://<host>` and the enroll secret.
- **MB-D3, real use:**
  1. Open `https://<host>` on the Android phone and install it.
  2. Pair two Macs (QR, then compare the emoji).
  3. Turn on Macs › This app › "Approve from notifications" (off by default).
  4. Approve a Codex ask from the lock-screen notification.
- **MB-D4, a week of use:** use it for a week and note anything that breaks.

## Rows

| Row | Stage | Status | Commit | Evidence |
|---|---|---|---|---|
| MB01 | M0 | VERIFIED | c67895ce | test baaz-remote::golden::golden_files_round_trip (red: 22 'missing golden' lines; gree… |
| MB02 | M0 | VERIFIED | e4c422aa | tests/project.rs: permission_projects_user_text_and_approval, edit_projects_tools_and_f… |
| MB03 | M0 | VERIFIED | 6e4583e3 | tests/rows.rs: hidden_and_side_rows_absent, needs_you_approval_maps, every_state_maps (… |
| MB04 | M0 | VERIFIED | bfa469bc | tests/asks.rs: permission_approval_is_an_ask_until_decided (fold of permission.jsonl up… |
| MB05 | M0 | VERIFIED | 1ad00677 | tests/stream.rs: gap_forces_snapshot, replay_after_seq, restart_epoch_snapshots, ring_i… |
| MB06 | M0 | VERIFIED | b1ed4863 | tests/command.rs: valid_commands_run, duplicate_replays_the_first_reply, dedupe_remembe… |
| MB07 | M0 | VERIFIED | 3a6948cf | tests/changes.rs: only_changed_turns_upserted, an_old_turn_with_a_pending_card_is_watch… |
| MB08 | M0 | VERIFIED | 45ef2fcc | tests/sim.rs: sim_approves_fixture_ask, sim_scripts_send_answer_plan_and_new_session, s… |
| MB09 | M0 | VERIFIED | c17cf45e | tests/catch_up.rs: client_catches_up_then_approves (compile red: no phone module; then … |
| MB10 | M1 | VERIFIED | b0bdd740 | tests/seal.rs: round_trip_each_direction, tampered_header_rejected, tampered_nonce_or_c… |
| MB11 | M1 | VERIFIED | faab1e76 | tests/replay.rs: replayed_frame_rejected, old_epoch_rejected, two_live_epochs_ok, windo… |
| MB12 | M1 | VERIFIED | 7deb3542 | tests/pairing.rs: matching_emoji_pair_both_sides, wrong_emoji_persists_nothing, bad_mac… |
| MB13 | M1 | VERIFIED | 3c7fe462 | cargo test -p baaz-remote --test sas (3 pass); npm test 11 pass; evidence/MB13/vitest.txt |
| MB14 | M1 | VERIFIED | 0745e23f | cargo test -p baaz-remote --test push (4 pass: Appendix A key schedule + message byte-e… |
| MB15 | M1 | VERIFIED | c9791394 | vitest relay (workerd) 11 pass incl. unauth_phone_rejected, slot_reused_rejected, slot_… |
| MB16 | M1 | VERIFIED | 26a797c7 | vitest relay/test/limits.test.ts 9 pass (allow versioning+sig, revoked 4401, 1009, 4429… |
| MB17 | M1 | VERIFIED | 1cefa2b6 | vitest relay/test/hibernation.test.ts 4 pass incl. survives_hibernation; evidence/MB17/… |
| MB18 | M1 | VERIFIED | 9569a05a | vitest relay/test/push.test.ts 5 pass incl. mock_push_receives_decryptable_body (Rust-e… |
| MB19 | M1 | VERIFIED | ba0bc24b | remote/scripts/two-macs.sh exit 0 'both online: x4mo… 4qwx…' (evidence/MB19/two-macs.tx… |
| MB20 | M2 | VERIFIED | a56d5c24 | npm typecheck/test/lint/build/e2e PASS; e2e installable (Page.getInstallabilityErrors [… |
| MB21 | M2 | VERIFIED | 425d6201 | evidence/MB21/pair-emoji.png, pair-done.png, pair-refused.png; e2e pairs_with_a_mac_and… |
| MB22 | M2 | VERIFIED | 49d4aa3c | evidence/MB22/inbox-two-macs.png, macs-asleep.png; e2e inbox_merges_two_macs + mac_offl… |
| MB23 | M2 | VERIFIED | 08d0a632 | evidence/MB23/session-*.png (approval, question, plan, edit, todo); vitest streams.test… |
| MB24 | M2 | VERIFIED | 17178f98 | evidence/MB24/diff.png; e2e diff_shows_hunks |
| MB25 | M2 | VERIFIED | 6ac9b84a | evidence/MB25/new-session.png, new-session-landed.png; e2e new_session_lands_in_view |
| MB26 | M2 | VERIFIED | 1a428045 | vitest pwa/test/sw.test.ts (6); e2e push_approve_goes_through_the_relay; relay cmd.test… |
| MB27 | M2 | VERIFIED | a02182f6 | evidence/MB27/offline-session.png, storage-evicted.png; e2e offline_mac_readable |
| MB28 | M2 | VERIFIED | 77edeaee | e2e a11y.spec.ts axe_every_screen + axe_pair_refused |
| MB28a | M2 | VERIFIED | 3a49fe7e | evidence/MB28a/README.md (eight tests + plants), plant-*.txt, plants.json |
| MB29 | M3 | VERIFIED | ee04fe2e | gate.sh mobile pre after rebase onto 400a7093: GATE PASS; evidence/MB29/gate-pre-after-… |
| MB30 | M3 | VERIFIED | 4305f086 | evidence/MB30/ |
| MB31 | M3 | VERIFIED | 794db07e | remote::transport::tests::{transport_authenticates_and_passes_frames_both_ways,transpor… |
| MB32 | M3 | VERIFIED | 4305f086 | evidence/MB32/ |
| MB33 | M3 | VERIFIED | cd66f64c | evidence/MB33/ + evidence/tierV/plan-approval-card.png, approval-vocabulary.png |
| MB34 | M3 | VERIFIED | 06f8c867 | lane tests phone_decide_is_the_cards_decision_and_a_settled_card_refuses, phone_send_st… |
| MB35 | M3 | VERIFIED | 4305f086 | evidence/MB35/ |
| MB36 | M3 | VERIFIED | 4305f086 | evidence/MB36/ |
| MB37 | M3 | VERIFIED | 832a5dd3 | evidence/MB37/ + evidence/tierV/settings-devices*.png |
| MB38 | M3 | VERIFIED | 4305f086 | evidence/MB38/ |
| MB39 | M4 | VERIFIED | b2015750 | push_tests (5: no_push_when_frontmost_active, muted_pair_skipped, finished_and_failed_p… |
| MB40 | M4 | VERIFIED | 4279aba2 | evidence/MB40/ + evidence/tierV/settings-devices-keep-awake-offer.png |
| MB41 | M4 | VERIFIED | ccbda9dc,2148feb0,12ee4eb9,1b5ec963 | evidence/MB41/README.txt+run3+run6 |
| MB41a | M4 | VERIFIED | 566a9cf7 | remote::bridge a_phone_pairs_then_its_sealed_hello_is_answered_once (item 2: replayed f… |
| MB42 | M4 | VERIFIED | 2c18dc1a | demo_mode_never_runs_a_turn (baaz-remote-sim tests/relay.rs), e2e demo_mac_serves_its_s… |
| MB43 | M4 | VERIFIED | 64975cca | evidence/tierV/settings-devices-list.png |
| MB44 | M4 | VERIFIED | cde284de,084e7e4d | e2e unlock.spec.ts {approve_needs_the_screen_lock_when_required, deny_never_asks_for_th… |
| MB-D1 | D | BLOCKED-OWNER |  |  |
| MB-D2 | D | BLOCKED-OWNER |  |  |
| MB-D3 | D | BLOCKED-OWNER |  |  |
| MB-D4 | D | BLOCKED-OWNER |  |  |

Evidence paths are relative to the lane folder outside the repo (`c91-wt/p99m/`).

## Last gate

```
disk free: 62 GB   logs: ~/Projects/c91-wt/p99m/gates/20261217-104621
PASS  cargo build --workspace                                                     Finished `dev` profile [optimized] target(s) in 2m 24s
PASS  cargo test --workspace                                                  test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
PASS  cargo clippy --workspace --all-targets -- -D warnings                       Finished `dev` profile [optimized] target(s) in 32.11s
PASS  cargo clippy -p baaz --no-default-features -- -D warnings                   Finished `dev` profile [optimized] target(s) in 22.16s
PASS  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps                 Generated ~/.cache/c91-p99m/doc/baaz/index.html and 13 other files
PASS  python3 scripts/check-architecture.py                                   ratchets: 11 counts and 9 big files held
PASS  python3 scripts/flat-gate.py --no-pixels                                  5 pixels           SKIPPED (--no-pixels)
PASS  python3 scripts/uiprobe.py --check-docs                                 uiprobe --check-docs: fixtures/uiprobe-entries.txt: 294 entries, 294 listed, 0 missing, 0 unknown
PASS  python3 scripts/perf-budgets.py --only store --slack 3                  perf-budgets (debug): 0 missed, 0 unmeasured
PASS  cd remote && npm run typecheck && npm test && npm run lint && npm run     33 passed (1.7m)
PASS  cargo build -p baaz                                                         Finished `dev` profile [optimized] target(s) in 0.65s
GATE PASS (mobile post, 11 commands)
```

The gate's cargo runs through the lane shim, which builds into the lane's own cache. `target` was a link to that
cache, so the perf budget found the binary that the gate's own last build made. The link was removed afterwards.

## Tier V images opened

These were taken on this branch with the fresh build, with the pointer parked, and none was unverified.

- **Settings › Devices** (three sets; the last after the last change to the page; all three pixel-identical):
  `settings-devices`, `settings-devices-qr`, `settings-devices-emoji`, `settings-devices-list`,
  `settings-devices-remove-confirm`, `settings-devices-keep-awake-offer`, `settings-devices-light`.
- **Surfaces next to the change:** `settings-general`, `settings-notifications`, `plan-approval-card`,
  `approval-vocabulary`, `signed-in`.
- **The phone:** MB43's `this-app.png` (Settings › This app, with the build hash), and after the audit
  `audit-C/this-app-switches.png` (both switches off on a fresh phone).
- **The live run** (MB41, run 6): `L3-phone-ask`, `L3-mac-ask`, `L3-answered-on-mac`, `L3-mac-after`,
  `L4-running`, `L4-mac-gone`, `L4-mac-after-relaunch`, `L4-healed`, and the pairing shots `pair-emoji`,
  `mac-pair-emoji`, `pair-done`, `mac-paired`.

These shots show the owner's account email, so they stay in the evidence folder and out of the repo.
No `right-files*` entry was captured, because this lane changed no files pane. New top-level folder: `remote/`.

## Real turns used

- Codex: 9 of a budget of 10, all for the MB41 live journeys.
- Claude Code: 0.
- Muse: 0.

Every test runs against recording or fake providers. `no_real_cli` passes.

## Owner decisions taken in Phase B

- **Rule 9** ("No, methods only", 2026-12-17): no Harness field was added or retired, so `fields.Harness` stays
  at 26. The phone work hangs off a gpui global (`RemoteBridge`) and Harness methods. This is recorded in the notes
  of MB30, MB35, MB36 and MB40.

## Findings

`docs/99-build/mobile-findings.md` has every finding in one or two sentences. These are the ones a reviewer should
know:

- **Stage reviews.** Each stage had a rationale-blind review: M0 found 9 issues, M1 found its own (fixed in
  50656060 and f8c337c9), M2 found 12, and M3 and M4 together found 20.
  - Every confirmed bug was fixed red-first, or proven with a plant.
  - In M3 and M4, one limit was accepted: MB43's build hash is self-reported. An altered app can claim the genuine
    hash, so the check catches a stale or corrupt build, not an attacker who controls the host.
  - One finding was not a defect.
  - One is covered only in part: the toast for a decide is not driven through a live lane, though its wording is
    tested.
- **Defects found live and fixed:**
  - a message sent from the phone showed twice and out of order;
  - "Answered on the Mac" never showed;
  - the QR was drawn inverted and too small to scan;
  - the phone went deaf after a relay reconnect;
  - pairing started while the relay was down.
- **Known and not fixed: a reset Mac state is refused for good (`stale_allow`).** The Mac's identity lives in the
  Keychain keyed by its state folder, and the relay keeps the old allow-list. The fix needs a decision on
  re-enrolment, so it is written down rather than built.
- **The live journeys ran on the WebKit-only build (`BAAZ_CEF=0`),** because this Mac's shared CEF is not the 158
  the bundle wants.
- **Disk.** The worktree's `target/debug` reached 92 GB and filled the disk during this run. The final gate used
  the lane shim's cache instead (5 GB).
- **The home path is in this branch's history,** in `mobile-tasks.json` up to 77ea9fd7. Rewriting history is not
  allowed in this lane, so a squash on merge, or leaving it, is the owner's call.

## Security limits the owner should know

- **Whoever controls the Cloudflare deployment controls the app.** The relay's Worker serves the app (`[assets]`), so
  whoever controls that deployment can ship altered JS. Altered JS can read the pairing keys, and it reports
  whatever build hash it likes, to Settings and to the Mac. The build hash is a version label, not tamper evidence.
  This is accepted for an owner-only tool (spec risks). Closing it would need a native app, or a hash published out
  of band. The content security policy stops injected inline script from running, but does not help against an
  altered deployment.
- **"Require unlock to approve" is enforced only on the phone.** The Mac never sees the WebAuthn assertion, so
  altered app code can skip the check. It protects against someone holding a locked phone, not against altered code.
- **Approving from a notification works on the lock screen** (on Android) once the person turns it on. That is why
  it is off by default, and why it switches off while unlock is required.
- **A session woken from the phone** comes back no wider than the project's default for that provider, and never in
  Full access. A session already live on the Mac keeps its mode.

## Changes to the spec

- **Relay auth:**
  - The phone's bearer goes in the WebSocket subprotocol (`bearer.<token>`), because browsers cannot set headers.
  - The enroll secret moved to the upgrade header `X-Baaz-Enroll`, so an unenrolled claim is refused 403 with
    nothing stored.
- **POST /cmd** (`cmd_http`) was added for the notification's Approve action. No row named it.
- **Push payload:** `ask.detail` was added, so the worker can judge whether the command fits on one line.
- **Notification approve** (§8 question 1): off by default, behind "Approve from notifications". The spec had
  proposed approve-without-unlock as the default; the merge audit chose the stricter one.
- **Build hash** (§9 risks): described as a version label, not as a way to see an altered build.
- **Pairing:** the phone has no in-app scanner. The camera app opens the `/pair#v1.…` link.
- **Large numbers:** epochs above 2^53 travel as decimal strings or are refused, so JavaScript reads them exactly.
- **Deploy (MB-D1):**
  - `relay:keys` writes a private file for `wrangler secret bulk` instead of printing the keys.
  - The relay also serves the app (`[assets]`, with `/v1/*` going to the Worker first), so the phone and the relay
    share one origin.

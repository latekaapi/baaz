# 99 cu lane — final report

## Outcome

Agents in Baaz can now read and drive other Mac apps: computer use for the owner's own apps. The work is built,
tested against an in-memory fixture app, and checked on screen with Tier V captures. It has not yet run on a granted
real Mac app end to end, because that needs the owner's grant (CU-O2b).
31 of 46 rows are VERIFIED, CU0.6 is DEFERRED, and 14 are BLOCKED-OWNER: the 6 owner steps and 8 rows whose live
check comes after one of them.

- **What is built:**
  - `crates/desktop-core`: tool parameters, app tiers and hard refusals, a request server over a `Backend` trait
    (with a scripted fixture backend for tests and captures), step logs and replay.
  - `crates/desktop-driver`: `baaz-desktop`, a child process that links cua-driver at a pinned revision (MIT,
    without the AGPL perception code) and serves the eight desktop tools over stdin and stdout.
  - Baaz's side: the tools are offered to Codex, Claude Code, Muse and ACP agents (macOS 15+ only), and Codex's own
    computer use stays off.
- **What the person controls:**
  - Cards on Baaz's own surface: before an agent first uses an app (per tier: read, click or full); before
    every press of a control that deletes, sends, pays, uploads or signs in; before an app is brought to the front;
    and before an app outside the project is launched.
  - The Desktop pane shows the last window image, the agent's pointer, a log line per step, and Stop. The sidebar
    row says which app is in use.
  - Settings › Desktop shows the Accessibility, Screen Recording and test-capture checks.
  - A held app that steals focus is put back behind the person's app.
  - Each run is logged and can be replayed (`baaz-desktop replay`).
- **Shipping:**
  - The bundle carries `baaz-desktop` and cua's MIT notice, and `release.sh` signs the driver.
  - Local builds signed with `BAAZ_SIGN_IDENTITY` keep their macOS grants across rebuilds.
  - A skill, `skills/desktop-app-walk`, walks one of the owner's Mac apps end to end.
- **Final gate:** see "Last gate" below. It ran on the branch rebased on main acd36875, after the last code change.
- **Real turns used:** Codex 0, Claude Code 0, Muse 0. CU1.9 needs 1 Codex and 1 Claude Code turn after CU-O2b.
- **Not done:** nothing was pushed, tagged, merged or released. Baselines for the new entries are for main after
  the merge (contract rule 3).

## What the owner does next (the BLOCKED-OWNER rows)

In this order. Steps 2–4 use the check build, built by the lane with `scripts/baaz-check.sh build`.

1. **CU-O1, Developer ID (half done).** The Apple Development identity exists; no Developer ID Application identity
   was found. In Xcode › Settings › Accounts, select the team, open Manage Certificates…, then + › Developer ID
   Application. Needed for CU4.7's release signing only.
2. **CU-O2b, grant the check build.** Ask the cu lane to build the check build with `BAAZ_SIGN_IDENTITY` exported,
   then open it by its path. In its Settings › Desktop, press each Open System Settings and turn on "Baaz"
   (sh.baaz.check) under Accessibility and under Screen Recording & System Audio, then press Relaunch Baaz.
3. **CU-O3, the one-time screen alert.** In Settings › Desktop press Take a test capture. On macOS's alert
   ("requesting to bypass the system private window picker"), choose Allow. This closes CU2.8.
4. **Tell the cu lane the grant is done.** It then runs the live checks that need it:
   - CU1.9: 1 Codex and 1 Claude Code turn, each lists apps, reads the fixture and clicks Increment.
   - CU2.0: rebuild and confirm Accessibility is still Allowed without re-granting.
   - CU3.4: focus guard, frontmost restored within 500 ms.
   - CU4.1: `desktop_launch` leaves the frontmost app unchanged.
   - CU4.3: record six steps, relaunch, replay, equal state.
   These are the ignored `spike_live` tests plus the turns.
5. **CU-O5, Stop live.** Watch a fixture run in the check build and press Stop in the Desktop pane mid-run.
   This closes CU3.2.
6. **CU-O6, the app to walk.** Name one of your own Mac apps (repo and build command) and a real-turn budget. The
   lane runs `skills/desktop-app-walk` on it and you review the report (CU4.5). If that app is a gpui app, it also
   answers CU0.6 (does gpui expose a usable AX tree).
7. **CU4.7, release dry run.** With `cargo-about` installed (the lane did not install it: a new tool), run
   `CEF_PATH=<CEF 158> scripts/release.sh --dry-run`. Its per-binary check covers `Contents/MacOS/baaz-desktop`.
   Then `--distribute` once CU-O1 is done.

DEFERRED: **CU0.6** (gpui AX tree). It is answered with CU-O6 if the owner's app is gpui; otherwise it stays open.

## Rows

| Row | Tier | Status | Commit | Evidence |
|---|---|---|---|---|
| CU0.1 | MUST | VERIFIED | 39d8ebc5 | crates/desktop-driver/tests/fixture_selftest.rs: self_test_writes_the_state_it_reached, the_bundle_names_the_fixture_and_is_a_normal_app (cd crates/desktop-driver && c… |
| CU0.2 | MUST | VERIFIED | 74c62383 | cd crates/desktop-driver && cargo build (ok) + cargo test --test licence_ratchet (3 passed over 505 locked packages: no perception/ort/onnx, no GPL/AGPL/unlicensed). N… |
| CU0.3 | MUST | VERIFIED | b8b46abe | evidence/CU0.3/run-pass-1.txt, run-1..3.txt, summary.txt, untrusted-start.txt |
| CU0.4 | MUST | VERIFIED | 2c1fbda5 | evidence/CU0.4/summary.txt, run-*.txt (round1/ = first 18/20 round) |
| CU0.5 | MUST | VERIFIED | 1c1b29a2 | crates/desktop-driver/tests/licence_ratchet.rs: the_lock_has_no_perception_code, no_package_declares_a_copyleft_or_missing_licence, the_ratchet_catches_planted_entries… |
| CU0.6 | SHOULD | DEFERRED | — | — |
| CU0.7 | MUST | VERIFIED | f201d640 | docs/99-build/cu-10-spike.md |
| CU1.1 | MUST | VERIFIED | e7c02db2 | cargo test -p desktop-core: safety::tests (12: tier_of_names_browsers_terminals_and_the_rest, an_app_that_claims_http_is_a_browser, system_security_surfaces_are_refuse… |
| CU1.2 | MUST | VERIFIED | 34c3d1a7 | cargo test -p desktop-core tree: one_change_in_a_400_node_tree_is_a_short_diff, a_huge_diff_is_capped_and_says_so, added_and_removed_elements_are_marked, a_read_page_f… |
| CU1.3 | MUST | VERIFIED | 08dcb77e | crates/desktop-driver/tests/ndjson_server.rs (spawns baaz-desktop serve --scripted, talks desktop_core::wire): every_desktop_tool_answers, refs_go_stale_after_a_new_re… |
| CU1.4 | MUST | VERIFIED | ff2d4f27 | cargo test -p mcp-bridge: tests/desktop_tools.rs (the_bridge_lists_the_drivers_eight_tools, reads_say_read_only_and_acts_say_destructive, tool_search_finds_the_desktop… |
| CU1.5 | MUST | VERIFIED | f61cbe92 | crates/mcp-bridge/tests/desktop_relay.rs (fake Baaz socket, real serve_loop): a_desktop_screenshot_reaches_the_model_as_an_image_and_its_kept_path, a_read_with_a_scree… |
| CU1.6 | MUST | VERIFIED | 2bd356b6 | crates/provider-codex/tests/computer_use_off.rs: every_codex_child_spawns_with_codexs_computer_use_disabled (1 passed; provider-codex all green, clippy clean). Planted… |
| CU1.7 | MUST | VERIFIED | bd3b546f | desktop_calls_reach_the_desktop_tools_and_nothing_else, desktop_rows_name_the_app, every_tool_baaz_gives_an_agent_has_words; cargo test -p baaz 1722 passed |
| CU1.8 | MUST | VERIFIED | d8bc0a35 | only_an_installed_plain_run_drives_the_real_desktop (baaz-core), the_desktop_backend_is_chosen_once_and_faked_only_under_the_probe (probe_ratchet) |
| CU1.9 | MUST | BLOCKED-OWNER | — | — |
| CU1.10 | SHOULD | VERIFIED | 9089770e | acp_agent_lists_and_calls_the_desktop_tools (mcp-bridge acp_relay), muse_reaches_the_desktop_tools_judged_by_the_tool_they_run (provider-muse) |
| CU2.0 | MUST | BLOCKED-OWNER | 4d38a74d | scripts/test-sign-local.sh pass with and without the identity |
| CU2.1 | MUST | VERIFIED | 8c98a448 | Tier V desktop-grant-card, -click, -read captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU2.2 | MUST | VERIFIED | c13b5c19 | an_app_is_asked_about_once_per_session_and_for_that_app_only (session lane tests): This session covers the app, another app still asks, Once covers one call, a new run… |
| CU2.3 | MUST | VERIFIED | a9b07fbc | an_apps_tier_limits_what_an_agent_may_do_there (baaz service), a_desktop_call_through_tool_run_reaches_baaz_as_itself (mcp-bridge desktop_relay) |
| CU2.4 | MUST | VERIFIED | 53e342a8 | hard_refusals_answer_an_error_and_draw_no_card (baaz service: helper of Baaz, sh.baaz.check, loginwindow, security prompt, secure field, cmd+q, menu Quit); an_app_the_… |
| CU2.5 | MUST | VERIFIED | 186d4e45 | Tier V desktop-ask-delete captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu); press fixes tested in desktop-core and service tests |
| CU2.6 | MUST | VERIFIED | 4f27794e | one_session_uses_an_app_at_a_time_until_it_lets_go (desktop-core), an_app_in_use_is_busy_for_other_sessions_until_the_turn_ends (service), a_turn_end_lets_go_of_the_ap… |
| CU2.7 | MUST | VERIFIED | ce22dd42 | forgetting_a_session_frees_its_apps_and_answers_its_waiting_calls (service; window enumeration), forgetting_offers_only_the_transcript_in_baazs_home (baaz-core forget_… |
| CU2.8 | MUST | BLOCKED-OWNER | 8c98a448 | Tier V settings-desktop, -ready, -relaunch captured and opened (evidence/tierv-cu) |
| CU2.9 | MUST | VERIFIED | 8c98a448 | Tier V desktop-foreground-card captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU2.10 | MUST | VERIFIED | 1f8dccd3 | the_instructions_say_app_text_is_data (mcp-bridge desktop_relay), what_an_app_shows_reaches_the_agent_fenced_as_data + app_text_is_fenced_with_a_marker_the_app_cannot_… |
| CU2.11 | MUST | VERIFIED | 15cfb33d 03a4785b | the_desktop_tools_are_offered_from_macos_15_only; desktop_section_is_registered_from_macos_15_only (894c002e) |
| CU3.1 | MUST | VERIFIED | 8c98a448 | Tier V right-desktop, -empty, -stopped captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU3.2 | MUST | BLOCKED-OWNER | 186d4e45 | stop_ends_an_act_part_way_and_frees_the_app (also checks the row clears) |
| CU3.3 | SHOULD | VERIFIED | 8c98a448 | Tier V sidebar-desktop-using captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU3.4 | SHOULD | BLOCKED-OWNER | 28df273f | a_held_app_is_guarded_until_it_is_let_go; ignored live spike_focus_guard_puts_the_front_app_back |
| CU4.1 | MUST | BLOCKED-OWNER | 245fab6e | launching_an_app_outside_the_project_asks_first |
| CU4.2 | MUST | VERIFIED | 245fab6e | each_act_is_logged_with_paths_and_an_image_beside_the_run; steplog resolve tests |
| CU4.3 | MUST | BLOCKED-OWNER | b27ed4d8 | replay tests incl. a_type_with_no_ref_replays_into_the_field_before_it; ignored live spike_run_replays_to_the_same_end_state |
| CU4.4 | MUST | VERIFIED | c0ca40ad | Tier V transcript-desktop-shot captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU4.5 | MUST | BLOCKED-OWNER | 5c608b10 | skills/desktop-app-walk/SKILL.md; walk_skill tests |
| CU4.6 | SHOULD | VERIFIED | 5c608b10 | desktop-core tests/walk_skill.rs |
| CU4.7 | MUST | BLOCKED-OWNER | 8c98a448 | check build (lane-local CEF 158): Contents/MacOS/baaz-desktop and Resources/THIRD_PARTY_NOTICES-cua.md present; driver re-signs with --options runtime and verifies --s… |
| CU-O1 | MUST | BLOCKED-OWNER | — | — |
| CU-O2a | MUST | VERIFIED | 0bf0590e | evidence/CU0.3/run-pass-1.txt and evidence/CU0.4/summary.txt (reads and background input that need both grants passed) |
| CU-O2b | MUST | BLOCKED-OWNER | — | — |
| CU-O3 | MUST | BLOCKED-OWNER | — | — |
| CU-O5 | MUST | BLOCKED-OWNER | — | — |
| CU-O6 | MUST | BLOCKED-OWNER | — | — |

## Last gate

`docs/99-build/gate.sh cu post`, run on the branch rebased on main acd36875 after the last code change (a0254043):

```text
disk free: 43 GB   logs: ~/Projects/c91-wt/p99cu/gates/20261217-125242
PASS  cargo build --workspace                                                     Finished `dev` profile [optimized] target(s) in 49.14s
PASS  cargo test --workspace                                                  test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
PASS  cargo clippy --workspace --all-targets -- -D warnings                       Finished `dev` profile [optimized] target(s) in 18.62s
PASS  cargo clippy -p baaz --no-default-features -- -D warnings                   Finished `dev` profile [optimized] target(s) in 8.02s
PASS  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps                 Generated ~/Projects/c91-wt/p99cu/harness/target/doc/baaz/index.html and 14 other files
PASS  python3 scripts/check-architecture.py                                   ratchets: 11 counts and 9 big files held
PASS  python3 scripts/flat-gate.py --no-pixels                                  5 pixels           SKIPPED (--no-pixels)
PASS  python3 scripts/uiprobe.py --check-docs                                 uiprobe --check-docs: fixtures/uiprobe-entries.txt: 307 entries, 307 listed, 0 missing, 0 unknown
PASS  python3 scripts/perf-budgets.py --only store --slack 3                  perf-budgets (debug): 0 missed, 0 unmeasured
PASS  cd crates/desktop-driver && cargo test && cargo test --test licence_ra  test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.23s
PASS  cargo build -p baaz                                                         Finished `dev` profile [optimized] target(s) in 0.55s
GATE PASS (cu post, 11 commands)
```

The workspace tests: 4057 passed, 0 failed, 6 ignored (the live `spike_live` tests that need the grant).
Getting here took two runs that failed on this lane's code against main's newer architecture ratchets
(`lock_unwraps`, `px_literals`, `small_roles`, `big_files`), a test-only re-export under no default features, and
two doc comments. All are fixed in 2518c8f8 and a0254043. The first run also had a timing flake in
provider-runtime's `a_timeout_kills_what_the_rc_started`; it passed alone and in the next two runs.

## Tier V

Captured with the probe build and looked at (image opened):

- The 13 entries for this lane, after the last change to each screen:
  - settings-desktop, settings-desktop-ready, settings-desktop-relaunch
  - desktop-grant-card, desktop-grant-card-click, desktop-grant-card-read
  - desktop-foreground-card, desktop-ask-delete
  - right-desktop, right-desktop-empty, right-desktop-stopped
  - sidebar-desktop-using, transcript-desktop-shot

  They have no baselines yet: those are made on main after the merge (rule 3). The first pass found two faults,
  both fixed in 8c98a448: right-desktop and right-desktop-stopped never settled, and the pointer was nearly
  invisible.
- **import-done, import-sheet, import-progress** differ from their baselines only in the Settings list, which now
  has Devices (the mobile lane, on main) and Desktop (this lane), so the rows below shift down. This is expected,
  and the baselines need regenerating on main.

The other entries before `right-page` in the CLAUDE.md first block and the `right-*` and `settings-*` groups
matched their baselines.

**Not captured.** 63 entries were refused because the owner was using the Mac, with the pointer
moving through the capture area. It happened in two runs, and screen work stopped under the contract's screen
rule. These need a capture on an idle screen before the merge (or on main as part of the baseline pass):

right-page, right-page-expand, right-page-narrow, right-page-recent, right-page-terminal, right-pr-details, right-pr-fix-ci, right-pr-merged, right-preview-select, right-tasks, right-tasks-empty, right-terminal, session-folder-missing, session-landed, settings-acp-add, settings-acp-card, settings-acp-remove-armed, settings-acp-removed, settings-acp-saved, settings-acp-signin, settings-appearance, settings-appearance-compact, settings-appearance-large, settings-appearance-light, settings-archived, settings-browser, settings-card-api-key, settings-card-details, settings-card-import, settings-claude-account-add, settings-claude-accounts, settings-data, settings-data-crash, settings-data-kept, settings-default-menu, settings-desktop, settings-desktop-relaunch, settings-devices, settings-devices-emoji, settings-devices-keep-awake-offer, settings-devices-light, settings-devices-list, settings-devices-qr, settings-devices-remove-confirm, settings-general, settings-general-light, settings-git, settings-mcp, settings-mcp-add, settings-mcp-added, settings-memory, settings-notifications, settings-notifications-off, settings-provider-codex, settings-providers, settings-shortcuts, settings-shot-picker, settings-sidebar, settings-site-permissions, settings-usage, sidebar-desktop-using, signed-in, transcript-desktop-shot.

## Findings (docs/99-build/cu-findings.md)

- **Stage review fixes (CU2–CU4).** A rationale-blind review found eleven problems; nine are fixed, each with a red
  test.
  - Presses that escaped their card: two presses in one act, a pixel click on Send, and Return or ⌘Delete.
  - Cards plus an act could outlive the bridge's read. All of a call's cards now share one 600 s limit, and the
    bridge reads for 720 s.
  - "Using" stayed after Stop.
  - Replay of a no-ref `type` step failed.
  - Turn-end races, the stop-line and request interleave, and a stop-set leak.
  - Left open: replay matches the first identical element, and a card stays up after Baaz answered its call.
- **Return asks in windows with a Delete or Send button.** This is safe but can be noisy; revisit after the live
  walk.
- **Release notices.** `release-notices.py` reads the app, bridge and helper graphs but not the driver's own lock.
- **Captures.** The Desktop pane's step times come from Baaz's frozen clock in captures. The pointer is drawn as
  aui's agent cursor.
- **Earlier findings** are in the file: the CU0 + CU1 stage reviews, shared-Mac interference, the flaky tests noted
  on main, fencing, shipping the driver, and the run log and Stop.

## Spec changes

None by the lane. The spec's only change after the kit is the owner's signing update (new row CU2.0). Rule 9
answered: methods only, no new `Harness` field, `fields.Harness` stays at 26.

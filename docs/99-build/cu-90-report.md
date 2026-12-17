# 99 cu lane — final report

## Outcome

Agents in Baaz can now read and drive other Mac apps: computer use for the owner's own apps. The work is built,
tested against an in-memory fixture app, checked on screen with Tier V captures, and run live on the granted, signed
check build. Live, one Codex turn and one Claude Code turn each launched the fixture, read it and clicked it. One more
Codex turn walked the agentic-ui gallery end to end with pictures.
45 of 46 rows are VERIFIED, CU0.6 is DEFERRED, and none are blocked. The owner reviewed the gallery walk (CU4.5): "gallery looks right".
The owner pressed Stop live (CU-O5): the run ended within a second ("Yes, stopped"). The owner's own app switch held during a live run
(CU3.4, "no, nothing jumped in front of finder").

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
  - The bundle carries `baaz-desktop` and cua's MIT notice.
  - `release.sh --dry-run` passes with the driver inside, signed with hardened runtime and covered by the app's
    strict deep verify. `--distribute` (Developer ID and notary) was not run; it waits for the owner's word.
  - Local builds signed with `BAAZ_SIGN_IDENTITY` keep their macOS grants across rebuilds (checked live, CU2.0).
  - A skill, `skills/desktop-app-walk`, walks one of the owner's Mac apps end to end.
- **A gate was loosened (owner approved).** The release path check (`scripts/count-release-paths.py`,
  `check-release-paths.sh`) now skips exactly the bytes "/Users/Shared/Applications/". This is a macOS system folder in
  cua-driver's app-search roots that is compiled into `baaz-desktop`, not a home path. Every other "/Users/" still
  counts, and tests prove it (c3d31e5e).
- **Fixed after the owner's live check:** the test capture worked but its row stayed at "Not taken yet", because the
  driver cannot read macOS's record of the alert's answer. A capture that worked is now the proof (CU-O3, checked
  live).
- **Correction:** the check build, opened by its path, uses Baaz's default support folder, which it shares with the
  owner's Baaz. It has no state of its own. The lane's live runs used `BAAZ_STATE_DIR` (temp folders, or the lane's own
  state folder).
- **Final gate:** see "Last gate" below. It ran on the branch rebased on main 170dcfc4, after the audit fixes.
- **Real turns used:** Codex 6, Claude Code 1, Muse 0, within the budget (Codex 8, Claude Code 1):
  - CU1.9: Codex 1, Claude Code 1.
  - CU4.5: Codex 2, one of them cut short by a ";" in the prompt.
  - CU-O5: Codex 3. Run 1 finished in 30 s because Codex scripted all 60 presses. Run 2 ended before the owner reached
    the Mac. Run 3 was stopped by the owner.
- **Not done:** nothing was pushed, tagged, merged, notarised or released. Baselines for the new entries are for main
  after the merge (contract rule 3).

## Audit fixes (2026-12-17)

An independent review at 03947bcd found one critical, two high, three medium and one low defect. Each is fixed in
its own commit with tests, on the branch rebased on main 170dcfc4:

1. **Critical: agents answered to macOS as Baaz** (Row CU1.3). Every child Baaz spawns now disclaims macOS
   responsibility (`responsibility_spawnattrs_setdisclaim`) through the shared posix_spawn helper, with no pre_exec:
   provider CLIs and their tool children, ACP agents, run commands and checks, and every plain command
   (`provider_runtime::run`). Terminal-tab shells start through an mcp-bridge trampoline that posix_spawns the real
   shell disclaimed. A ratchet test (`provider-runtime/tests/spawn_ratchet.rs`) fails on any other spawn in
   production code. Only `baaz-desktop` answers as Baaz. It serves only when its parent is the Baaz beside it and
   macOS counts it as that Baaz's (a per-launch token on fd 3, never compared, was removed in audit round 2); Baaz's
   pid joins its exclusions, and
   a request without `allow` is refused. cu-spec §5.1 says so. Live proof: see below.
2. **High: the destructive-action ask could be skipped** (Row CU2.5). The window and the keyboard (focus, the
   default button) are read fresh before a pixel click, a key or a typed line is decided, and again before every
   later step of an act. A step that would now press something not asked about stops the act. Return, a plain
   Delete with no text field in focus, ⌘ shortcuts other than copy/select/find/undo/move, and a typed newline ask when
   their target is unknown. New words: Empty Trash, Discard, Don't Save, Replace, Unsubscribe, Confirm (and their
   translations); Send, Pay, Buy and Purchase were already there.
3. **High: queued acts ran after Stop** (Row CU3.2). A stopped turn's calls are refused until its next turn begins,
   including one queued behind a hung act; no driver is started for them. `desktop_wait` stops at once.
4. **Medium: secure-field and clipboard bypasses** (Row CU2.4). The focused element is read just before a key or a
   ref-less type; character keys and typed text into a password field are refused. ⌘V and Paste menu items or
   buttons are refused outright.
5. **Medium: app tiers** (Row CU1.1). More terminals and editors are click-only. Script Editor, Automator, Shortcuts,
   Spotlight, Raycast, Alfred, LaunchBar, Notification Center and the password managers LastPass, Dashlane, Keeper,
   KeePassXC, Proton Pass and Enpass are refused (1Password and Bitwarden already were). In Finder, opening an app,
   script, workflow or installer asks.
6. **Medium: launch arguments** (Row CU4.1). The launch card shows the arguments, quoted as a shell would, and its
   yes covers that path with those arguments only. An app built in the project asks too, except in full access.
7. **Low: files, logs, images** (Row CU4.2). The driver runs under umask 077 and writes 0700 folders and 0600 files.
   Logs keep the length of typed text, never the text, and a replay stops at such a step for the person. Each
   session keeps its newest 50 images, none older than a day.

**Live proof (granted, signed check build, 0 real turns).** In the check build (sh.baaz.check, holding Accessibility
and Screen Recording), with the lane's own state folder, a stand-in `codex` on the login PATH started a probe as the
agent's child shell. Each probe asked macOS who answers for it, then ran
`osascript -e 'tell application "System Events" to get name of every process'` and `screencapture -x`:
- Both probes answered for themselves (responsible: the probe shell, or the stand-in agent Baaz spawned), never for
  Baaz's pid.
- osascript did not run. It hung on a consent alert until the probe's 15 s alarm (exit 142). The alert reads "“sh”
  wants access to control “System Events”": it names the probe's own process, not Baaz.
- screencapture failed: "could not create image from display" (exit 1). No file was written.
- The muse processes that Baaz spawned were responsible for themselves as well. Chromium's own Baaz Helper
  processes (the in-app browser, sandboxed, started by CEF rather than by Baaz's spawn helper) remain Baaz's.
- The run-command half did not run: the stand-in agent never answered `model/list`, so no session opened. The
  `run` step needs one. Run commands go through the same helper, and the ratchet and helper tests cover them.
- Evidence: ~/Projects/c91-wt/p99cu/evidence/audit-disclaim/ (probe outputs, the alert's picture). The alert stays
  on screen until someone answers it; the lane never answers macOS prompts.

## Audit round 2 (2026-12-17)

The recheck at 2a5d67c4 confirmed Stop, launch arguments, kept files and the disclaim core, and found ten new holes
in the new mechanisms. Each is fixed in its own commit with tests (agentic-ui **v0.7.44**, b818dfba on its
`plan/99-cu` branch, carries the two library parts; the tag is the owner's to push at the merge):

1. **High: trampoline link race** (CU1.3, cb4a9c92). No link: the pty starts the bridge by its absolute path as the
   shell's launcher (`PtyConfig::with_launcher`), keeping the shell's integration by its name. A test swaps a planted
   link at the old path in a loop while a tab starts; the bridge runs and the planted program never does.
2. **High: a second Baaz from an agent's shell** (CU1.3). The probe-free app drops every path, program and state
   override at start (b21740d2; the list is `baaz_core::runtime::PATH_OVERRIDES` and cu-spec §5.1). The open shim
   refuses any sh.baaz.* bundle by id, name, path or a renamed copy's Info.plist (ed8ecf50). Local and check builds
   are signed with the hardened runtime (ca23f794): `codesign -dv` on the check build shows `flags=0x10000(runtime)`
   on the app, mcp-bridge, baaz-desktop and the renderer helper. The check build keeps the probe, and so its
   overrides; it is a developer's build.
3. **High: Space pressed the focused button unasked** (CU2.5, a1bdffe7). Space, and Return with no default button,
   classify the focused control by its title as a click would; a nameless one asks. Test: tab to Delete all, then
   space, stops before the space.
4. **Medium: swappable helpers** (CU1.3, 9f41c5c1). Before baaz-desktop or a tab's trampoline starts as Baaz, Baaz
   verifies its own bundle once and the helper against the requirement its seal recorded (identity, or an ad hoc
   build's code hash). A swapped binary does not start.
5. **Medium: screen capture read as Camera** (CU2.4, 70a979d4). `PermissionKind::ScreenCapture` in the library; the
   strip says "share your whole screen" (Tier V browse-permission-screen).
6. **Medium: a typed ref skipped the focus check** (CU2.4, bd9f6d73). A type with its own ref must name a text field;
   a type without one is checked against the focus read just before it.
7. **Medium: Finder hid extensions** (CU1.1, 086ed46b). A double-click is decided by the item's AXURL or AXFilename
   (an unreadable one asks). The Dock, Strongbox, MacPass, Keyboard Maestro, Hammerspoon, Script Debugger, Installer
   and BetterTouchTool are refused.
8. **Low: an fd-3 token never compared** (CU1.3, 42f808d0). Removed with its docs; the parent and responsibility
   checks stay.
9. **Low: one yes covered a repeat press** (CU2.5, 620b898f). The yes covers the step that announced it, once.
10. **Low: pruned screenshots** (CU4.4, 8b8b5e48). The card says "Image removed after a day" (Tier V
    transcript-desktop-shot-pruned).

**Live proof, round 2 (signed check build with the hardened runtime, 0 real turns, no TCC call).** Evidence:
~/Projects/c91-wt/p99cu/evidence/CU1.3/round2-live (tree.txt, out/). Opening the dock started the project's shell
tab: Baaz's child is the bundle's own `mcp-bridge` (responsible: Baaz, before it disclaims), whose child `/bin/zsh`
is responsible for itself; no `baaz-shell-<pid>` folder exists. The shell starting at all shows the helper seal check
passing on the team-signed build. The stand-in agent's two probes were responsible for themselves. The probes made no
osascript or screencapture call this time, so no consent prompt was raised; round 1 showed what those calls do.

**Round 2 gate** (`docs/99-build/gate.sh cu post`, after the last code change; workspace tests 4097 passed, 0
failed, 6 ignored). Its first run failed on three things, each fixed in its own commit: the new replay fixture had
no goldens, clippy flagged a needless borrow in the trampoline tests, and the pruned-shot note pushed transcript.rs
past its size ratchet (moved to `crate::pruned_shot`).

```text
disk free: 39 GB   logs: ~/Projects/c91-wt/p99cu/gates/20261218-002424
PASS  cargo build --workspace                                                     Finished `dev` profile [optimized] target(s) in 55.55s
PASS  cargo test --workspace                                                  test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
PASS  cargo clippy --workspace --all-targets -- -D warnings                       Finished `dev` profile [optimized] target(s) in 15.12s
PASS  cargo clippy -p baaz --no-default-features -- -D warnings                   Finished `dev` profile [optimized] target(s) in 0.51s
PASS  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps                 Generated ~/Projects/c91-wt/p99cu/harness/target/doc/baaz/index.html and 14 other files
PASS  python3 scripts/check-architecture.py                                   ratchets: 11 counts and 9 big files held
PASS  python3 scripts/flat-gate.py --no-pixels                                  5 pixels           SKIPPED (--no-pixels)
PASS  python3 scripts/uiprobe.py --check-docs                                 uiprobe --check-docs: fixtures/uiprobe-entries.txt: 311 entries, 311 listed, 0 missing, 0 unknown
PASS  python3 scripts/perf-budgets.py --only store --slack 3                  perf-budgets (debug): 0 missed, 0 unmeasured
PASS  cd crates/desktop-driver && cargo test && cargo test --test licence_ra  test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.19s
PASS  cargo build -p baaz                                                         Finished `dev` profile [optimized] target(s) in 39.50s
GATE PASS (cu post, 11 commands)
```

**Round 2 Tier V** (opened): browse-permission (camera and microphone, 0 changed regions against its baseline),
browse-permission-screen (new: "example.com wants to share your whole screen"), transcript-desktop-shot (unchanged)
and transcript-desktop-shot-pruned (new: the card reads "Image removed after a day"). The pruned stand-in still
draws the click ring over the empty space; that is a cosmetic follow-up. The desktop entries draw from the scripted
backend and do not show the fixture's AX tree, so the "Log in" button changes none of them.

## Audit round 3 (2026-12-18)

The branch was rebased onto main 37c98dfd (the phone client) with no conflicts; the pre-rebase head is kept as
`backup/99-cu-pre-rebase-1218`. The third review confirmed the desktop-tool fixes and left helper integrity. Each item
is its own commit with tests (agentic-ui **v0.7.44** is now bb431c9d on its `plan/99-cu` branch; the tag is the
owner's to push at the merge):

1. **High: two as-Baaz spawns skipped the seal** (693027f5). Every as-Baaz spawn goes through
   `session_spawn::spawn_in_new_session_as`; its Baaz arm reads the launch seal and starts the child only through
   `spawn_sealed`, which checks first. `helper_check` is gone; outside an app nothing starts as Baaz. The spawn
   ratchet (`every_as_baaz_spawn_checks_the_seal_first`) holds the shape.
2. **High: the seal trusted the bundle on disk** (b9218e29). The seal is read at launch from the running code:
   `SecCodeCopySelf`'s cdhash must equal the on-disk main executable's; the CodeDirectory's SHA-256 must be that
   cdhash; its resource slot must be CodeResources' hash. Helpers are checked against the cdhash recorded there (the
   same for team-signed and ad hoc builds). Test: swap the driver and re-sign the whole bundle ad hoc after the seal
   was read; it is refused.
3. **High: check-then-exec race** (752eb372). The driver starts with `POSIX_SPAWN_START_SUSPENDED`; the kernel's
   cdhash for the new process (`SecCodeCopyGuestWithAttributes` by pid: our own unreaped, never-run child) must be
   the sealed one before it gets `SIGCONT`; otherwise it is killed and reaped. No pre_exec. Test: a rename loop
   swapping a signed `false` over the sealed `true` during 60 starts; `false` never runs and some starts are refused.
   The "one-spawn window" finding is removed. The terminal tab no longer starts anything as Baaz (9f9f9d8c): Baaz
   spawns `mcp-bridge --tty-shell` disclaimed, which takes the pty as its terminal and execs the shell.
4. **Medium: library validation off in ad hoc builds** (408f26db). Went the identity way: an ad hoc copy of the
   check build re-signed with library validation on could not load CEF ("mapping process and mapped file
   (non-platform) have different Team IDs"). With an identity every process keeps library validation on (the
   check build: no exception anywhere); an ad hoc build keeps the exception but `sign-local.sh` removes
   baaz-desktop from it and says to set BAAZ_SIGN_IDENTITY.
5. **Medium: a second instance through HOME** (22e5b2df). Without the probe the support folder and instance lock
   sit under the account's home from `getpwuid_r(getuid())`, not `$HOME`. `BAAZ_CEF_KEYCHAIN` and
   `BAAZ_SECRETS_IN_STATE` are dropped too; a release's `BAAZ_CEF_KEYCHAIN` is read from the Info.plist the running
   code was signed with (CodeDirectory slot 1, checked at launch), so `--env` cannot switch it.

**Live proof, round 3** (the signed check build rebuilt from 408f26db, lane state, 0 real turns, no TCC call).
Evidence: ~/Projects/c91-wt/p99cu/evidence/CU1.3/round3-live. `codesign` shows the app, its helpers and baaz-desktop
team-signed with the hardened runtime and no library-validation exception in any process. Opening the dock started
the tab's `/bin/zsh` as Baaz's direct child, responsible for itself (the bridge exec'd into it), with no
`baaz-shell-<pid>` folder. Opening a local Page started two `Baaz Helper (Renderer)` processes: CEF loads with library
validation on. An ad hoc copy of the same build with library validation on did not load CEF at all
(evidence/CU1.3/lv/baaz.err). Not shown live: the Settings › Desktop page, where the scripted step never drew
past the sidebar's loading state in three tries. The suspended, checked driver start is covered by the unit tests
on real signed binaries.

**Round 3 gate** (`docs/99-build/gate.sh cu post` at cfc08786, after the last code change; workspace tests 4139
passed, 0 failed, 6 ignored). Its first run failed the architecture ratchet on one `unsafe` call with no SAFETY
comment (fixed in cfc08786).

```text
disk free: 33 GB   logs: ~/Projects/c91-wt/p99cu/gates/20261218-014953
PASS  cargo build --workspace                                                     Finished `dev` profile [optimized] target(s) in 1m 03s
PASS  cargo test --workspace                                                  test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
PASS  cargo clippy --workspace --all-targets -- -D warnings                       Finished `dev` profile [optimized] target(s) in 23.35s
PASS  cargo clippy -p baaz --no-default-features -- -D warnings                   Finished `dev` profile [optimized] target(s) in 12.16s
PASS  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps                 Generated ~/Projects/c91-wt/p99cu/harness/target/doc/baaz/index.html and 14 other files
PASS  python3 scripts/check-architecture.py                                   ratchets: 11 counts and 9 big files held
PASS  python3 scripts/flat-gate.py --no-pixels                                  5 pixels           SKIPPED (--no-pixels)
PASS  python3 scripts/uiprobe.py --check-docs                                 uiprobe --check-docs: fixtures/uiprobe-entries.txt: 311 entries, 311 listed, 0 missing, 0 unknown
PASS  python3 scripts/perf-budgets.py --only store --slack 3                  perf-budgets (debug): 0 missed, 0 unmeasured
PASS  cd crates/desktop-driver && cargo test && cargo test --test licence_ra  test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s
PASS  cargo build -p baaz                                                         Finished `dev` profile [optimized] target(s) in 57.40s
GATE PASS (cu post, 11 commands)
```

**Owner note.** The everyday bundle is built by `bundle.sh` through `sign-local.sh`: built ad hoc, it now ships
without baaz-desktop. Set `BAAZ_SIGN_IDENTITY` for the build that should have computer use.

## Final check (2026-12-18)

The final check at 78679259 confirmed every round-3 fix and left one conditional High and one Low. Both are fixed,
each in its own commit with tests:

1. **High: Chromium's helpers ran unchecked** (994f2ee6, 409de22c). CEF starts `Frameworks/Baaz Helper (…).app` itself
   and they answer as Baaz. Three layers:
   - At launch every entry of `Frameworks` (the five helper apps and the CEF framework) must be named in the seal,
     valid, with the sealed cdhash. Otherwise computer use is off for the run.
   - Computer use runs only from an app the person's user neither owns nor can write anywhere in
     (`helper_seal::desktop_ready`, asked before any as-Baaz spawn; the spawn ratchet holds the order). Settings ›
     Desktop then shows one row with the reason and the exact command, `sudo ditto "<app>" /Applications/Baaz.app &&
     sudo chown -R root:wheel /Applications/Baaz.app` (only the chown when it is already there), and Copy command.
     Tests: a swapped and a planted helper, the user's own app (read-only or not), a root-owned system app.
   - App Management, tried on a Developer ID copy launched once (cu-findings): a disclaimed shell overwrote a helper,
     planted a file and renamed the helper and the bundle, all exit 0. So no writable folder is accepted. A probe
     build may set `BAAZ_ALLOW_CHANGEABLE_APP=1` to skip only the writable check.
2. **Low: CUA_* switches reached the driver** (d2c81a59). Every inherited `CUA_*` variable is removed from the
   driver's environment at spawn; the test capture then sets its one switch.

**Live** (the signed check build rebuilt at 409de22c, lane state, 0 real turns; evidence
~/Projects/c91-wt/p99cu/evidence/CU1.3/final-check): run from target/check, Baaz logged "desktop tools off: Computer use
needs Baaz installed where agents can't change it."; with `BAAZ_ALLOW_CHANGEABLE_APP=1` it logged nothing, so the
real CEF helpers and framework pass the seal check; a copy with `Baaz Helper (GPU)` swapped for an ad hoc binary
logged "Computer use is off: part of Baaz's app (Baaz Helper (GPU).app) is not the one Baaz was signed with.
Reinstall Baaz." even with the allowance.

**Tier V** (opened): settings-desktop-off (new: the Computer use row, the command and Copy command);
settings-desktop, settings-desktop-ready and settings-desktop-relaunch unchanged.

**Final check gate** (`docs/99-build/gate.sh cu post` at the records commit, after the last code change; workspace
tests 4143 passed, 0 failed, 6 ignored):

```text
disk free: 32 GB   logs: ~/Projects/c91-wt/p99cu/gates/20261218-022607
PASS  cargo build --workspace                                                     Finished `dev` profile [optimized] target(s) in 59.72s
PASS  cargo test --workspace                                                  test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
PASS  cargo clippy --workspace --all-targets -- -D warnings                       Finished `dev` profile [optimized] target(s) in 23.67s
PASS  cargo clippy -p baaz --no-default-features -- -D warnings                   Finished `dev` profile [optimized] target(s) in 6.27s
PASS  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps                 Generated ~/Projects/c91-wt/p99cu/harness/target/doc/baaz/index.html and 14 other files
PASS  python3 scripts/check-architecture.py                                   ratchets: 11 counts and 9 big files held
PASS  python3 scripts/flat-gate.py --no-pixels                                  5 pixels           SKIPPED (--no-pixels)
PASS  python3 scripts/uiprobe.py --check-docs                                 uiprobe --check-docs: fixtures/uiprobe-entries.txt: 312 entries, 312 listed, 0 missing, 0 unknown
PASS  python3 scripts/perf-budgets.py --only store --slack 3                  perf-budgets (debug): 0 missed, 0 unmeasured
PASS  cd crates/desktop-driver && cargo test && cargo test --test licence_ra  test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.20s
PASS  cargo build -p baaz                                                         Finished `dev` profile [optimized] target(s) in 0.51s
GATE PASS (cu post, 11 commands)
```

**Owner note.** To use computer use, install the signed app root-owned: the command on Settings › Desktop does it.
Left (cu-findings): an admin's agent can still rename a root-owned `/Applications/Baaz.app` aside during a run.

## What the owner does next

Nothing is blocked. The live proof left a macOS alert on screen ("“sh” wants access to control “System
Events”"); press Don't Allow. Optional: a real notarised release (`scripts/release.sh --distribute`) runs only on your word.

Done on the owner's side: CU-O1 (Developer ID), CU-O2b (grant), CU-O3 (screen alert), CU-O5 (Stop live, 2026-12-17:
pressed at about 20:48; the last press landed 20:48:14 and the turn was aborted 20:48:15), CU-O6 (the app: the
agentic-ui gallery), and the review of the CU4.5 walk ("gallery looks right").

DEFERRED: **CU0.6** (gpui AX tree). The gallery walk answered it: a gpui app shows only its window controls to
`desktop_read`, so agents use screenshots and pixel clicks, which work in the background.

## Rows

| Row | Tier | Status | Commit | Evidence |
|---|---|---|---|---|
| CU0.1 | MUST | VERIFIED | 27ac6211 | crates/desktop-driver/tests/fixture_selftest.rs: self_test_writes_the_state_it_reached, the_bundle_names_the_fixture_and_is_a_normal_app (cd crates/desktop-driver && car… |
| CU0.2 | MUST | VERIFIED | 4571b1db | cd crates/desktop-driver && cargo build (ok) + cargo test --test licence_ratchet (3 passed over 505 locked packages: no perception/ort/onnx, no GPL/AGPL/unlicensed). Num… |
| CU0.3 | MUST | VERIFIED | a0ed8688 | evidence/CU0.3/run-pass-1.txt, run-1..3.txt, summary.txt, untrusted-start.txt |
| CU0.4 | MUST | VERIFIED | f70811aa | evidence/CU0.4/summary.txt, run-*.txt (round1/ = first 18/20 round) |
| CU0.5 | MUST | VERIFIED | 65b64dbb | crates/desktop-driver/tests/licence_ratchet.rs: the_lock_has_no_perception_code, no_package_declares_a_copyleft_or_missing_licence, the_ratchet_catches_planted_entries (… |
| CU0.6 | SHOULD | DEFERRED | — | — |
| CU0.7 | MUST | VERIFIED | e2b25057 | docs/99-build/cu-10-spike.md |
| CU1.1 | MUST | VERIFIED | 07313d57 | cargo test -p desktop-core: safety::tests (12: tier_of_names_browsers_terminals_and_the_rest, an_app_that_claims_http_is_a_browser, system_security_surfaces_are_refused,… |
| CU1.2 | MUST | VERIFIED | b254ff42 | cargo test -p desktop-core tree: one_change_in_a_400_node_tree_is_a_short_diff, a_huge_diff_is_capped_and_says_so, added_and_removed_elements_are_marked, a_read_page_fit… |
| CU1.3 | MUST | VERIFIED | 9eba67e8 | crates/desktop-driver/tests/ndjson_server.rs (spawns baaz-desktop serve --scripted, talks desktop_core::wire): every_desktop_tool_answers, refs_go_stale_after_a_new_read… |
| CU1.4 | MUST | VERIFIED | ec8787c8 | cargo test -p mcp-bridge: tests/desktop_tools.rs (the_bridge_lists_the_drivers_eight_tools, reads_say_read_only_and_acts_say_destructive, tool_search_finds_the_desktop_t… |
| CU1.5 | MUST | VERIFIED | 8371e959 | crates/mcp-bridge/tests/desktop_relay.rs (fake Baaz socket, real serve_loop): a_desktop_screenshot_reaches_the_model_as_an_image_and_its_kept_path, a_read_with_a_screens… |
| CU1.6 | MUST | VERIFIED | fb696adc | crates/provider-codex/tests/computer_use_off.rs: every_codex_child_spawns_with_codexs_computer_use_disabled (1 passed; provider-codex all green, clippy clean). Planted: … |
| CU1.7 | MUST | VERIFIED | a2fce74b | desktop_calls_reach_the_desktop_tools_and_nothing_else, desktop_rows_name_the_app, every_tool_baaz_gives_an_agent_has_words; cargo test -p baaz 1722 passed |
| CU1.8 | MUST | VERIFIED | c13905f0 | only_an_installed_plain_run_drives_the_real_desktop (baaz-core), the_desktop_backend_is_chosen_once_and_faked_only_under_the_probe (probe_ratchet) |
| CU1.9 | MUST | VERIFIED | 2d17d782 | live 2026-12-17, check build (signed, granted) with the lane's state: one Codex turn and one Claude Code turn each ran desktop_launch, desktop_apps, desktop_read (after … |
| CU1.10 | SHOULD | VERIFIED | 8e9978b4 | acp_agent_lists_and_calls_the_desktop_tools (mcp-bridge acp_relay), muse_reaches_the_desktop_tools_judged_by_the_tool_they_run (provider-muse) |
| CU2.0 | MUST | VERIFIED | 66ccf0b6 | ~/Projects/c91-wt/p99cu/evidence/CU2.0/settings-desktop-after-rebuild.png: after CU-O2b the check build was rebuilt (7eb94cb4, new Baaz binary, same designated requireme… |
| CU2.1 | MUST | VERIFIED | 7b98cc4e | Tier V desktop-grant-card, -click, -read captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU2.2 | MUST | VERIFIED | 4ad466ef | an_app_is_asked_about_once_per_session_and_for_that_app_only (session lane tests): This session covers the app, another app still asks, Once covers one call, a new runti… |
| CU2.3 | MUST | VERIFIED | 27c0524c | an_apps_tier_limits_what_an_agent_may_do_there (baaz service), a_desktop_call_through_tool_run_reaches_baaz_as_itself (mcp-bridge desktop_relay) |
| CU2.4 | MUST | VERIFIED | 852b8270 | hard_refusals_answer_an_error_and_draw_no_card (baaz service: helper of Baaz, sh.baaz.check, loginwindow, security prompt, secure field, cmd+q, menu Quit); an_app_the_pe… |
| CU2.5 | MUST | VERIFIED | fd705e79 | Tier V desktop-ask-delete captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu); press fixes tested in desktop-core and service tests |
| CU2.6 | MUST | VERIFIED | 8c1a0093 | one_session_uses_an_app_at_a_time_until_it_lets_go (desktop-core), an_app_in_use_is_busy_for_other_sessions_until_the_turn_ends (service), a_turn_end_lets_go_of_the_apps… |
| CU2.7 | MUST | VERIFIED | 8f8cc25c | forgetting_a_session_frees_its_apps_and_answers_its_waiting_calls (service; window enumeration), forgetting_offers_only_the_transcript_in_baazs_home (baaz-core forget_pl… |
| CU2.8 | MUST | VERIFIED | 7b98cc4e | Tier V settings-desktop* (earlier); live CU-O3: ~/Projects/c91-wt/p99cu/evidence/CU-O3/settings-desktop-after-test-capture.png shows Done after desktop-test-capture on t… |
| CU2.9 | MUST | VERIFIED | 7b98cc4e | Tier V desktop-foreground-card captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU2.10 | MUST | VERIFIED | 138232d4 | the_instructions_say_app_text_is_data (mcp-bridge desktop_relay), what_an_app_shows_reaches_the_agent_fenced_as_data + app_text_is_fenced_with_a_marker_the_app_cannot_cl… |
| CU2.11 | MUST | VERIFIED | 3d6dd17c 267b0811 | the_desktop_tools_are_offered_from_macos_15_only; desktop_section_is_registered_from_macos_15_only (894c002e) |
| CU3.1 | MUST | VERIFIED | 7b98cc4e | Tier V right-desktop, -empty, -stopped captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU3.2 | MUST | VERIFIED | fd705e79 | stop_ends_an_act_part_way_and_frees_the_app; live CU-O5 2026-12-17: Stop from the Desktop pane ended the run within a second of the last press (21 of 150 landed, turn ab… |
| CU3.3 | SHOULD | VERIFIED | 7b98cc4e | Tier V sidebar-desktop-using captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU3.4 | SHOULD | VERIFIED | 9be4dc9b | a_held_app_is_guarded_until_it_is_let_go; spike_focus_guard_puts_the_front_app_back (evidence/CU3.4/spike-live.txt); by hand in CU-O5 2026-12-17: the owner switched to F… |
| CU4.1 | MUST | VERIFIED | acdded17 | live 2026-12-17 inside the CU1.9 turns: desktop_launch started BaazFixture in the background both times; a 200 ms frontmost sampler never saw sh.baaz.fixture in front (0… |
| CU4.2 | MUST | VERIFIED | acdded17 | each_act_is_logged_with_paths_and_an_image_beside_the_run; steplog resolve tests |
| CU4.3 | MUST | VERIFIED | 1ce5e10c | live 2026-12-17: spike_run_replays_to_the_same_end_state passed on the granted spike rebuilt from 7eb94cb4 (six steps, fixture relaunched, replay, equal state JSON); ~/P… |
| CU4.4 | MUST | VERIFIED | 65b88e0a | Tier V transcript-desktop-shot captured and opened (~/Projects/c91-wt/p99cu/evidence/tierv-cu) |
| CU4.5 | MUST | VERIFIED | 5d0ae957 | live 2026-12-17, one Codex turn on the check build: launched AuiGallery in the background, read it, then (its AX tree shows only the window controls) used screenshots an… |
| CU4.6 | SHOULD | VERIFIED | 5d0ae957 | desktop-core tests/walk_skill.rs |
| CU4.7 | MUST | VERIFIED | 7b98cc4e | 2026-12-17 on main 3a2499f8 + c3d31e5e: scripts/release.sh --dry-run exits 0 (notices 654 crates, payload path check: baaz-desktop 0 home path strings, dmg verified); in… |
| CU-O1 | MUST | VERIFIED | — | security find-identity -v -p codesigning lists 2 valid identities, Apple Development and Developer ID Application, whose certificates carry the same Team ID (OU compared… |
| CU-O2a | MUST | VERIFIED | dd652162 | evidence/CU0.3/run-pass-1.txt and evidence/CU0.4/summary.txt (reads and background input that need both grants passed) |
| CU-O2b | MUST | VERIFIED | — | owner, 2026-12-17: Settings › Desktop of the signed check build showed Accessibility Allowed and Screen Recording Allowed (no Relaunch needed: Baaz's process already had… |
| CU-O3 | MUST | VERIFIED | — | owner pressed Take a test capture and Allow (2026-12-17); the row stayed 'Not taken yet' (fixed in 7eb94cb4). Live after the fix, check build 2801f640 with temp state an… |
| CU-O5 | MUST | VERIFIED | — | live 2026-12-17, check build, one Codex turn pressing the fixture's Increment every 6 s: the owner pressed Stop in the Desktop pane at about 20:48 ('Pressed stop at 8:48… |
| CU-O6 | MUST | VERIFIED | — | owner, relayed 2026-12-17: "You can use any simple app - use baaz itself if dogfooding is possible." Baaz refuses itself by design and the check build shares the owner's… |

## Last gate

`docs/99-build/gate.sh cu post`, run on the branch rebased on main 170dcfc4 after the last code change (the audit
fixes, folded with their lint and doc fixes):

```text
disk free: 46 GB   logs: ~/Projects/c91-wt/p99cu/gates/20261217-224321
PASS  cargo build --workspace                                                     Finished `dev` profile [optimized] target(s) in 1m 17s
PASS  cargo test --workspace                                                  test result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s
PASS  cargo clippy --workspace --all-targets -- -D warnings                       Finished `dev` profile [optimized] target(s) in 38.88s
PASS  cargo clippy -p baaz --no-default-features -- -D warnings                   Finished `dev` profile [optimized] target(s) in 15.69s
PASS  RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps                 Generated ~/Projects/c91-wt/p99cu/harness/target/doc/baaz/index.html and 14 other files
PASS  python3 scripts/check-architecture.py                                   ratchets: 11 counts and 9 big files held
PASS  python3 scripts/flat-gate.py --no-pixels                                  5 pixels           SKIPPED (--no-pixels)
PASS  python3 scripts/uiprobe.py --check-docs                                 uiprobe --check-docs: fixtures/uiprobe-entries.txt: 309 entries, 309 listed, 0 missing, 0 unknown
PASS  python3 scripts/perf-budgets.py --only store --slack 3                  perf-budgets (debug): 0 missed, 0 unmeasured
PASS  cd crates/desktop-driver && cargo test && cargo test --test licence_ra  test result: ok. 4 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.21s
PASS  cargo build -p baaz                                                         Finished `dev` profile [optimized] target(s) in 1m 15s
GATE PASS (cu post, 11 commands)
```

The workspace tests: 4088 passed, 0 failed, 6 ignored (the `spike_live` tests that need a granted spike). The first
run of this gate failed on clippy (`sort_by_key`, a redundant guard) and on two broken doc links; each fix was folded
into the commit that brought the line, and the gate above ran on the result.

## Tier V

Images opened and judged, on the final code:

- **Audit round (2026-12-17), on the audit fixes' build:** desktop-launch-card (new: "/Applications/Baaz
  Fixture.app --profile 'demo run'", "is not built in this project"), desktop-launch-card-project (new: "is built in
  this project", "--reset"), right-desktop and right-desktop-stopped (the typed step reads `type "Name" (4
  characters)`), desktop-ask-delete (unchanged). Also the live consent alert from the disclaim proof, which names "sh".

- The lane's 13 entries were captured and looked at after the last change to each screen: settings-desktop,
  settings-desktop-ready, settings-desktop-relaunch, desktop-grant-card, desktop-grant-card-click,
  desktop-grant-card-read, desktop-foreground-card, desktop-ask-delete, right-desktop, right-desktop-empty,
  right-desktop-stopped, sidebar-desktop-using, transcript-desktop-shot. That pass found two faults (captures that never
  settled, an almost invisible pointer), both fixed. right-desktop-stopped was looked at again after the text-role
  change. None of these have baselines yet; they are made on main after the merge (rule 3).
- **import-done** against its baseline and diff crop: it differs only because the Settings list now has Devices (the
  mobile lane) and Desktop (this lane), which shifts the rows below. import-sheet and import-progress show the same
  regions. These baselines need regenerating on main.
- Live screens from the granted check build:
  - Settings › Desktop after a rebuild (both permissions Allowed, CU2.0).
  - Settings › Desktop after a test capture (Done, CU-O3).
  - The CU1.9 session window.
  - Three of the seven gallery pictures the CU4.5 agent took (Typography, Command palette, Header identity and
    markers), each matching what the agent reported.

**Full pass on the final build (2026-12-17, idle screen).** Every entry was captured on the gate's final build and
compared with its baseline. Results:
- **Matched:** 60 of the 120 entries (9 + 19 + 32 across the three passes).
- **New Desktop screens, no baseline yet (expected, rule 3):** 13 entries, all opened and judged.
- **Shifted Settings list:** the three import-* entries and 44 settings-* entries differ only in the Settings list column
  (x < 256), because the list now has Devices (the mobile lane) and Desktop (this lane). A pixel diff of the rest of
  each image against its baseline found 0 changed pixels. These baselines need regenerating on main.
- **Opened by hand:** settings-general (shifted list), settings-desktop-ready, right-desktop, sidebar-desktop-using,
  desktop-grant-card, desktop-ask-delete, jump-pill, and the import-sheet crop.

No regressions. One earlier pass reported idle-budget misses, but it was measured while the pointer moved and they did
not repeat in the idle pass.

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

cu-spec §5.1, in the audit's first fix (rule 12): "Nothing else answers as Baaz" and "The driver serves only Baaz".
Before that, none by the lane. The spec's only change after the kit is the owner's signing update (new row CU2.0). Rule 9
answered: methods only, no new `Harness` field, `fields.Harness` stays at 26.

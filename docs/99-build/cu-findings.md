# 99 cu lane — findings (new problems found while building; contract §5.7)

- **2026-12-15 · rpath for cua's Swift bridge.** Linking cua's runtime pulls screencapturekit 8, whose Swift
  bridge loads `@rpath/libswift_Concurrency.dylib`; Cargo drops rpath link args from transitive deps, so a
  binary without its own `-rpath /usr/lib/swift` aborts at load. `crates/desktop-driver/build.rs` adds it (as
  cua's own `cua-driver/build.rs` does). Phase B: `bundle.sh` must build the driver with that build script
  (it does, being the crate's own), and the bundled binary must be checked with `otool -l` for the rpath.
- **2026-12-15 · native `claims_http`.** The tier rule "any app whose CFBundleURLTypes claims http is a browser"
  needs the app's Info.plist; the native backend does not read it yet, so only the bundle-id table classifies
  browsers. Small follow-up in the native backend (read `launch_path/Contents/Info.plist`).
- **2026-12-15 · `desktop_launch` env.** cua's `launch_app` takes no environment. The native backend refuses a
  non-empty `env` with a sentence rather than dropping it silently. Options for Phase B: a LaunchServices launch
  with `NSWorkspaceOpenConfiguration.environment`, or keep it refused.
- **2026-12-15 · `tool_words` red from CU1.4 to CU1.7 (owner-approved).** Adding the eight `desktop_*` rows to
  `TOOL_TABLE` makes `crates/baaz/src/tool_words.rs` `every_tool_baaz_gives_an_agent_has_words` fail until CU1.7
  gives them transcript words (crates/baaz is out of bounds in Phase A). `gate.sh cu pre` does not run it.
- **2026-12-15 · Codex computer use with "use my own MCP servers" on — needs an owner decision.**
  `CodexAdapter::spawn_args_for` (`crates/provider-codex/src/lib.rs`, the `if !use_own` branch) skips every
  disable when the person turns on their own MCP servers, so Codex's bundled `computer-use` and `cua_repl`
  would run beside Baaz's `desktop_*` tools, outside Baaz's per-app grants and hard refusals. CU1.6 tests the
  default path (both disabled, relay or not). Changing the opt-in path is provider code, outside Phase A.
  Proposal for Phase B: keep `computer-use` and `cua_repl` disabled even with the switch on, once desktop
  tools ship (the switch is about the person's own servers; these are Codex's).

## provider-codex pump test flakes under load (pre-existing, not lane code)

`child::tests::the_pump_answers_baaz_tools_by_class_per_mode` failed once in the first `gate.sh cu pre` run
(2026-12-15): `OnRequest session_search` gave `(Null, Null)` after its 5 s answer deadline. A review agent
was building in the same worktree at the time. Run alone it passed 3 of 3. `crates/provider-codex/src` is
unchanged on this branch, so it stays as it is here. The 5 s wall-clock deadline is the suspect; that
belongs to its owner, not this lane.

## Stage review of CU0 + CU1 (2026-12-15): fixed, and what moves on

A rationale-blind review of `git diff 173bfcd9..HEAD` found these. Fixed in the driver and desktop-core:

- **Password fields.** A `type` with no ref, or at a point, reached a password field. A typed step now needs a
  known target: its own ref, or the ref an earlier step of the same act aimed at.
- **cua's real shape for password fields.** cua reports them as `AXTextField` with subrole `AXSecureTextField`.
  The native backend reads the subrole and never shows the field's value as its label.
- **Re-spelled chords.** Refused chords could be re-spelled the way cua reads them (`win` as cmd, `_ - space`
  dropped, last key wins). Chords are now normalised the same way, a chord with two keys is refused, and the
  native backend presses exactly the normalised chord.
- **Launch.** `desktop_launch` now takes only an absolute `.app` path. It reads the bundle id from the plist
  and refuses refused apps.
- **Snapshot names.** Names are unique across a session's windows, and a ref from another window is refused
  by name.
- **Refs after a wait.** A wait's last poll becomes the current snapshot, and the result names it (cua keeps
  one snapshot per window per session).
- **Screenshot.** The screenshot no longer re-reads the tree (it used `include_accessibility_tree:false`), so
  a read with `screenshot:true` keeps its refs.
- **Release.** Release takes a pid as digits and a bundle id in any case.
- **Screenshot bytes.** Screenshots carry `image_base64` (the bridge turns it into an image block).
- **Pixel `x,y`.** These need the window's latest screenshot and are scaled from the JPEG to the capture.
- **Scroll.** Scroll by ref uses cua's `element_token`.
- **Browsers.** An app whose bundle claims `http` is read tier.
- **Baaz's descendants.** Baaz's descendant processes are refused like Baaz.
- **Quit menu items.** A click by ref on a Quit/Log Out… menu item is refused.
- **`desktop_wait`.** `enabled` without a ref is an error.

Not done in Phase A, for the rows that own them:

- **Security prompts (CU2.4, wired 2026-12-17).** Was: the "pid owning a system security prompt" refusal not wired:
  `AppFacts.security_prompt` is never set. cua's `security_prompt` module has to be reached from the driver.
- **Screenshot crop.** `desktop_screenshot.ref` (crop to one element) answers an error ("cannot crop to a ref
  yet") instead of being dropped silently. Cropping needs cua's element frames in capture pixels.
- **Launch outside the project root (CU2.1).** The spec's "asks" for a launch outside the session's project
  root is a Baaz card (Phase B, CU2.1 path); the driver does not know the project root.

## Shared-Mac interference in the CU0.4 runs (2026-12-16)

Two of the first twenty `spike_background_input` runs (02:04:02 and 02:04:26) failed on "the pointer moved":
the pointer ended at (1511.98, 981.98). That is p98's `winhelp park` (`CGWarpMouseCursorPosition(1700, 1000)`,
clamped to this 1512×982 display), which p98's `bin/screen` runs before each Tier V capture batch; p98 batches
started at 02:02:09 and 02:04:06–07. Both lanes wait for the same idle window, so they start together, and a
warp is not HID input, so `owner-gate` stays clear. Not a driver fault: the clicks and typing reached the fixture
in the background in those runs too. The lane's run loop now waits until no p98 `bin/screen`, `bin/visual` or
`relay_visual` process is alive, and marks a run CONTAMINATED (not counted, repeated) when one is alive at the
run's start or end, decided from the process list and never from the run's result. Raw runs, both rounds:
`evidence/CU0.4/`.

The live runs also found three driver faults that the scripted tests could not: launchd counted as Baaz
(1493cde9), cua's `elements` left out unless `tree_format` is `elements`, with labels only in `observations`
(73f26bc5), and `open --stdout` appending to the tests' output files (9685ca20).

## Shared runs folder in the server tests (2026-12-16)

The gate failed once in `every_desktop_tool_answers`: its kept screenshot was gone. The NDJSON tests run on
parallel threads with one pid, and each driver's runs folder was named from the pid and the clock. On macOS the
clock gives microseconds, so two drivers could get the same folder, and the first to drop removed the other's
files. Each folder name now also carries a per-process counter.

## A flaky land test on main (2026-12-17, not fixed here)

`baaz-core` `land::tests::a_land_on_a_dirty_lead_carries_only_the_workers_change` failed once in a full
`cargo test -p baaz-core --lib` and passed three times alone. Its `repo()` names the temp folder from the pid and
the clock only, the same shape as the driver tests' shared runs folder fixed on 16 Dec: two tests starting in the
same microsecond share a repo. A per-process counter in the name would fix it; outside this lane's scope.

## CU1 stage review (2026-12-17)

A rationale-blind review of c73cfead..96cef536 found no high-severity fault. Fixed:
- A hung `baaz-desktop` child held every later desktop call until the bridge timed out. Each call now has a 90 s
  limit; past it the child is ended and the call answers. A child that stops twice in a row rests for a minute
  rather than being started on every call (the spec's "respawns it once").
- A panic in the driver dropped the in-flight reply (the agent read "not available"); it now answers `stopped`
  and the worker carries on with a fresh driver.
- The child is started with the shared `ChildProcess` (own session, pid ledger, ended on drop), and its stderr
  goes to `desktop-runs/driver.log` instead of nowhere.
- Tests for the native lane with a stand-in child: a failed start, a stop then a fresh child, a hang then rest.
- The probe ratchet now flags code that names either desktop driver outside the runtime mapping.

Kept, with reasons:
- One worker answers every session's desktop calls in order, so one session's 30 s `desktop_wait` delays
  another session's read. The child's server is single-threaded; parallel calls need a multiplexed child. Fine
  for v1 (one person, usually one desktop session); revisit if two sessions drive apps at once.
- When a provider lane's id is aliased mid-session, desktop server state (snapshots, held apps, runs folder)
  stays under the old id. Forget covers aliases (CU2.7 ends the driver session for every id it forgets); refs
  from before an alias go stale, which the next read fixes.
- `desktop-core` now holds the request server, which writes screenshots and encodes JPEGs, so it is no longer
  "pure" as spec §5.3 says: it has no window-server or permission code, which is what mattered (tests and
  captures run it with no macOS permission).

## Fencing (CU2.10, 2026-12-17)
Trees, act diffs and wait diffs come between `<app-content NONCE>` markers with a fresh nonce per answer; a page's
6,000 chars and a diff's 2,000 count the fence. Not fenced: window titles in `desktop_windows` and app names in
`desktop_apps` (short single fields, shown as JSON values). Revisit if an app is seen putting instructions in a title.

## Shipping the driver (CU4.7, 2026-12-17)
`bundle.sh` builds `crates/desktop-driver` (its own workspace) into the shared target, copies `baaz-desktop` to
`Contents/MacOS` and cua's MIT text to `Resources/THIRD_PARTY_NOTICES-cua.md`; `release.sh` signs it like the
bridge, and its per-binary check (runtime flag, Developer ID, timestamp) already walks every Mach-O in the app.
Open for the owner: `release-notices.py` reads the app, bridge and helper graphs only, so the driver's other
crates (image, serde and the like, mostly already in the app's graph) are not listed from its own lock. Adding
`--manifest-path crates/desktop-driver/Cargo.toml` there needs `cargo about` to accept the cua git packages;
not done here because the release dry run needs CEF and the owner's identity.

## Run log and Stop (CU4.2, CU3.2, 2026-12-17)
Each `desktop_act` writes `desktop-runs/<session>/run-NNN.jsonl` (one line per step: time, app, step, its AX
path of role+title pairs, delivery) and `run-NNN-MMM.jpg` beside it; the step's ref index is left out because
it does not survive a relaunch, and `steplog::resolve` re-finds a step by its path. The log entry rides the
act's answer to Baaz under `logged` and is taken off before the agent sees it. Stop is a line on the child's
stdin read by its own thread, so it lands between steps (and inside a `wait`, in 20 ms slices) while the act
runs; the turn's end and the pane's Stop both send it, then answer held calls of the session.

## Stage review fixes (CU2–CU4, 2026-12-17)
A rationale-blind review of the CU2–CU4 diff found eleven problems; nine are fixed with red-then-green tests:
- One yes is one press: an act with two controls that always ask is refused before anything runs, and the agent
  sends each as its own act (a single `press` flag on the yes cannot tell two presses apart).
- A click at a pixel point asks about the smallest titled element under it, read from the window's frames
  against the latest screenshot; with no frames, about any enabled button, menu item or link in the window that
  always asks. Return/Enter asks the same way (it presses the default button, which AX does not name), and
  ⌘Delete asks as "Delete". So in a window with a Delete or Send button, every Return asks: safe, but noisy if an
  agent types into a search field there. Revisit if it comes up in the live walk.
- One limit for all of a call's cards, counted from when the call came in, and a call not started in the driver
  by then is answered and not started. The bridge's read timeout went from 660 s to 720 s, so 600 s of cards
  plus a 90 s act still answer before it gives up. A test reads the bridge's timeout from its source.
- The turn's end lets go of the app after an act that was running answers, not before, so the sidebar and the
  pane no longer show "using" after a Stop. It also answers calls said yes to but not yet sent again, and calls
  about to go on a card; held cards are answered even when no driver has started.
- Replay types a no-ref `type` into the element the step before it named.
- The stop line and requests are written under one lock (pipe writes over 512 bytes are not atomic).
- The in-process stop set is cleared when the turn's end reaches the worker, with the native driver too.
Left open:
- Replay's path match takes the first element with that path, with no sibling index, and falls back to any
  element with the same role and title. Two identical rows replay onto the first. Replay is run by hand
  (`baaz-desktop replay`), not by agents, so this is noted rather than fixed.
- A card still shows after Baaz answered its call (no answer in time). A late yes does nothing, but its
  "This session" still allows the app for the session. Withdrawing a card needs a hook into the session
  runtime's card list.

## Live checks (2026-12-17)

- **The test capture looked like it did nothing (CU-O3).** The driver cannot read macOS's record of the capture
  alert's answer, so after the owner pressed Allow the row stayed at "Not taken yet" with its button. Fixed in
  7eb94cb4: a test capture that worked is the proof, noted per app. Checked live.
- **gpui apps show almost no accessibility tree.** In the CU4.5 walk of the agentic-ui gallery, `desktop_read` saw only
  the window controls. The agent switched to screenshots and pixel clicks, all delivered in the background, and the
  walk worked. Apps built with gpui are screenshot-and-point targets until gpui exposes its tree.
- **Claude Code passed a relative path to `desktop_launch`** and got "takes the absolute path of a built .app bundle".
  It recovered on its own. Resolving paths against the session's folder would save that round trip (follow-up).
- **The release path gate was loosened by one pinned literal (owner approved).** cua-driver compiles the macOS system
  folder "/Users/Shared/Applications/" into baaz-desktop. c3d31e5e skips exactly those bytes; every other "/Users/"
  still counts.

- **Codex can script a whole run in one go.** In CU-O5's first run, Codex's code mode sent 60 `desktop_act` calls from
  one script cell in about 30 s, too fast for a person to follow. The cards still applied: the app grant came first,
  and no press needed the press card. Stop still ends the turn. When a person wants to watch, the prompt has to ask for
  pauses. A per-app pace setting is a possible follow-up.
- **Stop ends the run within a second (CU-O5, live).** The owner pressed Stop in the Desktop pane. The last press landed
  20:48:14, Codex's turn was aborted 20:48:15, and nothing ran after. During the same run the owner kept Finder in front
  for 93 s while 13 background presses landed. Nothing took the front.

- **Audit 2026-12-17 (independent review at 03947bcd).** One critical, two high, three medium and one low defect, all
  fixed with tests (see cu-90-report.md "Audit fixes"). Left as they are, by design:
  - Chromium's own helper processes (the in-app browser, started by CEF) still answer to macOS as Baaz. They run
    Baaz's sandboxed browser, not agent commands; the spawn ratchet covers every process Baaz itself starts.
  - The stand-in agent in the live proof never answered `model/list`, so the run-command half of the proof did not
    run live; the helper and ratchet tests cover run commands.
  - A replay now stops at a typed step, because the log no longer keeps the text; the person types it again.

- **Audit round 2 (2026-12-17, recheck at 2a5d67c4).** Ten holes fixed (cu-90-report.md "Audit round 2"). Left as
  they are:
  - The open shim catches plain spellings with no session, and reads a bundle's Info.plist only in a session (where
    the bridge runs). An agent can still call `/usr/bin/open` directly; the override gate and the hardened runtime
    are what keep that copy Baaz's.
  - MUSE_BIN is gated with the BAAZ_* overrides, since it names a program Baaz starts; a person who set it by hand
    gets the muse on their PATH in the probe-free app.
  - Building with the local aui patch rewrites the lockfiles (patch.unused in the driver's); they are restored before
    every commit and never committed with the patch on.

- **Final check (2026-12-18, at 78679259): Chromium's helpers.** CEF starts `Frameworks/Baaz Helper (…).app` itself,
  unsuspended, and they answer to macOS as Baaz (the GPU one unsandboxed), so a helper swapped in a writable bundle
  would run on the person's grants. Fixed in three layers (cu-90-report.md "Final check"): at launch every entry of
  `Frameworks` must be code the seal names, valid, with the sealed cdhash; the desktop tools run only from an app
  the person's user can neither own nor write anywhere in (`helper_seal::unchangeable`); Settings › Desktop says
  why and gives the command (`sudo ditto … /Applications/Baaz.app && sudo chown -R root:wheel …`).
  - **App Management, tried.** A copy of the check build, signed with the Developer ID identity (no secure
    timestamp: codesign got none from this sandbox; not notarised), in a scratch folder, launched once. From a
    disclaimed `/bin/sh` (responsible for itself, as an agent's shell): overwriting `Baaz Helper (GPU)`'s executable,
    adding a file to `Frameworks`, renaming the helper app and renaming the bundle all succeeded (exit 0) and broke
    its seal. So App Management did not block an agent-equivalent process here, and the gate requires an app the user
    cannot change; it accepts no writable folder. Not tried: a notarised app inside /Applications.
  - Left: `/Applications` is writable by admin users, so an admin's agent could rename a root-owned
    `/Applications/Baaz.app` aside (same-folder rename needs only the folder's write bit) and put a writable copy in
    its place while Baaz runs; CEF finds its helpers by the bundle path. The launch check and the `Frameworks`
    check cover a swap before launch; a swap of the whole app during a run is not caught.
  - A developer's probe build may set `BAAZ_ALLOW_CHANGEABLE_APP=1` to run the desktop tools from the app it builds
    in place; the `Frameworks` check still applies. The person's app ignores it.


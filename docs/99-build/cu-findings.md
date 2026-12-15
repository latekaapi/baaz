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

- **Security prompts (CU2.4).** The "pid owning a system security prompt" refusal is not wired:
  `AppFacts.security_prompt` is never set. cua's `security_prompt` module has to be reached from the driver.
- **Screenshot crop.** `desktop_screenshot.ref` (crop to one element) answers an error ("cannot crop to a ref
  yet") instead of being dropped silently. Cropping needs cua's element frames in capture pixels.
- **Launch outside the project root (CU2.1).** The spec's "asks" for a launch outside the session's project
  root is a Baaz card (Phase B, CU2.1 path); the driver does not know the project root.

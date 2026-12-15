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

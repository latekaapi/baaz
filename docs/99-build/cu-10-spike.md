# CU0 spike: numbers and GO/NO-GO

**Verdict: GO.** CU0.3, CU0.4 and CU0.5 are all VERIFIED (2026-12-16). The signed spike (Apple Development
identity, hardened runtime off) started untrusted, was granted by the owner, read the fixture under the 300 ms
median, and delivered 20 background clicks plus typing in 20 of 20 clean runs without moving the pointer or
changing the frontmost app. Phase B may start.

## What is measured so far (Phase A, no permission needed)

| Row | What | Number |
|---|---|---|
| CU0.2 | cua-driver pinned at `c41cbc0c` (v0.76.3), linked into `baaz-desktop` | links; perception excluded |
| CU0.2 | Clean debug build of `crates/desktop-driver`, including the git fetch | 4 min 40 s |
| CU0.2 | Clean release build (permission probe only) | 1 min 59 s |
| CU0.2 | Release rebuild once the native backend links the cua runtime | 58 s (cua crates only) |
| CU0.2 | `baaz-desktop` release, native backend linked | 31.0 MB; 24.2 MB stripped |
| CU0.2 | `baaz-desktop` release, permission probe only (for scale) | 1.15 MB; 0.79 MB stripped |
| CU0.2 | Deployment target (`otool -l`) | minos 11.0, sdk 27.2 |
| CU0.2 | `cargo tree -d -e normal` in the driver workspace | 37 duplicate lines |
| CU0.2 | Root `Cargo.lock` / root `cargo tree -d` | only the `desktop-core` entry added; 73 lines, unchanged |
| CU0.5 | Licence ratchet over the driver's lock | 505 packages; no perception/ort/onnx; no GPL/AGPL/unlicensed |
| CU0.3 | AX tree of the fixture, 9 controls; window capture while occluded; median read of 20 | 9/9 controls, shot has the window's shape; medians 158, 156, 160, 148 ms (four passing runs); first read 360–607 ms |
| CU0.4 | Background click ×20 + type, frontmost app and pointer unchanged, ≥19/20 runs | 20/20 clean runs (count 20, name "abc", front + pointer unchanged); ~15 s a run; ~575 ms per cua click |
| CU0.6 | gpui windows' AX tree | DEFERRED (no gpui app built on disk; answered in Phase B on the CU-O6 app if it is gpui) |

## Results (2026-12-16)

Evidence: `evidence/CU0.3/` and `evidence/CU0.4/` in the lane's folder (outside the repo).

- **Untrusted start.** `spike_starts_untrusted` passed before the grant: Accessibility false, Screen Recording
  false. The `open -g -n -W` launch chain lends no grant; the spike's parent is launchd.
- **CU0.3 reads.** Four passing runs after two driver fixes (below), medians 158, 156, 160 and 148 ms over 20
  reads each. The 200-row table window gives 219 elements plus 4 text-only observations; `get_window_state`
  dominates. Two earlier runs at 520–540 ms medians were taken while the Mac was loaded and are kept as
  `run-0c-slow` / `run-0d-slow-traced`.
- **CU0.4 input.** Round 1 (`evidence/CU0.4/round1/`) was 18/20; both failures were "the pointer moved" to
  (1511.98, 981.98), which is the clamp of another lane's capture-batch pointer park, not the driver (identical
  cua call mixes in passing and failing runs). The clean round skipped any run that overlapped one of that
  lane's capture processes: 20 of 20 clean runs passed; of 9 contaminated runs, 5 failed, all on the pointer
  park (3) or that lane's check build taking the front (2). Details in `cu-findings.md`.
- **Re-check after the review fixes (1ee00a0d).** Re-signed with the owner answering the Keychain prompt.
  `spike_reads_fixture` passed, median 147 ms, labels now in reading order. `spike_background_input` ran once
  with the owner at the Mac: all 21 steps delivered in the background, count 20, name "abc"; its frontmost
  check failed because the owner switched from one app to another during the run. The fixes change tree order
  and when a text-only target is refused, not delivery.
  A later idle run with no Astra capture at its start or end passed in full (count 20, "abc", frontmost app and
  pointer unchanged); the eight runs before it overlapped Astra batches and are not counted.
- **Driver faults found live and fixed:** launchd (pid 1) was counted as Baaz's own process, so every app was
  refused; cua's default markdown tree drops `elements` (now `tree_format: "elements"`) and returns labels as
  text-only observations (now kept under their parent and refused as act targets); `open --stdout` appends, so
  the live tests delete their reply files first. `--timings` now logs each cua call's time and size.

## Git pin or fork

The git pin stays for now. The evidence for a fork: cua's `platform-macos` feature turns on cua-driver-core's
default features, and those cannot be turned off from outside. So the driver's lock carries regorus (Rego),
rquickjs (QuickJS), tokio-tungstenite with native-tls, uniffi 0.31 and screencapturekit 8.0.1, and pins
`zune-core =0.5.1`. That pin would clash with Baaz's 0.5.3, so `crates/desktop-driver` has its own workspace,
and that keeps every one of these out of Baaz's lock. Most of the 24 MB stripped binary is this unused runtime.
A fork that drops the defaults is worth doing only if the size or the build time matters at bundle time.

Two link facts from the build:

- cua's Swift bridge needs `-rpath /usr/lib/swift`, which the driver's `build.rs` adds.
- The cursor overlay is built but switched off in `host_options()`, and Baaz owns the permission prompts.

## How the spike runs once the owner is ready

1. **CU-O1 (owner).** Create the Apple Development certificate. Check that
   `security find-identity -v -p codesigning` lists it.
2. **Build the spike (lane).** Run
   `BAAZ_SIGN_IDENTITY=<from find-identity> scripts/desktop-spike.sh`. It builds `target/cu0/BaazDesktopSpike.app`
   (bundle id `sh.baaz.desktop-spike`, hardened runtime off), the `baaz-desktop` release binary in its own .app.
   It is built once. The tests drive it over files with `open -g -n -W --stdin/--stdout/--stderr`, so changing
   a test needs no rebuild.
3. **Check the launch chain before the grant (lane).** Run
   `DESKTOP_SPIKE_APP=… cargo test --test spike_live -- --ignored spike_starts_untrusted` (in
   `crates/desktop-driver`). It must report Accessibility and Screen Recording both false. If either is true,
   the launch chain is lending the spike a grant: stop.
4. **CU-O2a (owner).** In Accessibility and in Screen Recording, add the spike .app and turn it on. Allow the
   replayd alert once.
5. **CU0.3 (lane).** Run `spike_reads_fixture`. It needs the nine controls in the tree, a capture with the
   window's shape, and a median `desktop_read` of 300 ms or less over 20 reads (`--timings` lines).
6. **CU0.4 (lane).** Run `spike_background_input` 20 times, each after `wait-idle` (HIDIdleTime over 120 s).
   Each run must leave the frontmost bundle id and the pointer unchanged, and get count 20 with name "abc" in at
   least 19 of the 20 runs.
7. **Owner, after CU0.** Remove both grant rows (or keep them while Phase B uses the spike). The numbers and the
   verdict are above.

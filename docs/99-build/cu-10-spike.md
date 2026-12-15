# CU0 spike: numbers and GO/NO-GO

**Verdict: UNPROVEN.** GO needs CU0.3, CU0.4 and CU0.5 all VERIFIED. CU0.5 is VERIFIED. CU0.3 and CU0.4 wait
on the owner: CU-O1 (signing certificates; Apple has not yet approved the enrolment), then CU-O2a (grant the
spike app). Until then the lane stops after Phase A and does not write another driver. When the two rows are
VERIFIED, this page is updated from the run's numbers and the verdict line is changed.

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
| CU0.3 | AX tree of the fixture, 9 controls; window capture while occluded; median read of 20 | waits on CU-O2a |
| CU0.4 | Background click ×20 + type, frontmost app and pointer unchanged, ≥19/20 runs | waits on CU-O2a |
| CU0.6 | gpui windows' AX tree | DEFERRED (no gpui app built on disk; answered in Phase B on the CU-O6 app if it is gpui) |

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
7. **Owner, after CU0.** Remove both grant rows. The lane updates this page with the numbers and the verdict.

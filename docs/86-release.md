# 86 — Patch cadence (docs/82 9.4)

What Baaz carries from upstream, how often it moves, and how a move is made. Written 25 Nov 2026.

## What is pinned

| Upstream | Where it is pinned | Today |
|---|---|---|
| gpui (`gpui-pre` family) | agentic-ui `Cargo.toml` (`gpui = { package = "gpui-pre", version = "=…" }` and its siblings) | 0.3.12 |
| Chromium, through CEF | the `cef` crate in harness `Cargo.lock` **and** `scripts/bundle.sh` (`CEF_VERSION`, `CEF_ARCHIVE`, `CEF_SHA1`) | CEF 158.0.7, Chromium 158.0.8127.108 |
| The provider CLIs (`claude`, `codex`, `muse`) | not bundled: each person's own install; Baaz checks a version floor per provider | floors in each adapter's `caps.rs` |

## Cadence

- **gpui: monthly.** On the first working day of the month, bump agentic-ui to the newest `gpui-pre` release, run the
  library gate (`cargo test`, `scripts/gallery-baseline.py`), then repin harness and run its standard gate. A month with
  no gpui release is a no-op, written as such in the release log below.
- **CEF: within a week of each Chromium stable milestone.** The Baaz owner tracks and ships these updates.
  For each new Chrome stable major, take the first stable CEF build with matching Rust bindings. Update all three
  archive pins together. The check build rejects a mismatch with `Cargo.lock`. Ship security fixes within a
  milestone the same week they reach a stable CEF build.
- **Provider CLIs:** not ours to ship. When a CLI release changes a wire shape Baaz reads, the adapter is fixed and the
  floor raised in the same change, never before a live probe of the new version.

## The app refuses nothing

Baaz never refuses to run over its engine's age. About Baaz names the engine the bundle carries ("Web engine: Chromium
158.0.8127.108 (CEF 158.0.7)", from the `BaazEngine` key `bundle.sh` writes into `Info.plist`), so a person or a bug
report can tell which one it is.

## Release notices

Publish a stable GitHub release with a numeric tag matching the new app version, for example
`v1.2.3` or `1.2.3`. Keep the latest release response below 65,530 bytes. Once a day, Baaz checks
the public feed without a login or a user identifier. A newer release appears in the workspace
and About. View release opens the GitHub page in Browse. Installation is manual.
Settings › General › Updates turns the check off. Offline attempts stay quiet.

## How a CEF bump is made

1. Find the highest stable macOS ARM64 *Minimal* build on the [CEF build server](https://cef-builds.spotifycdn.com/index.html)
   with matching [Rust bindings](https://docs.rs/cef/latest/cef/). Compare milestones since older branches also get new builds.
2. In agentic-ui, pin `aui-cef` to the exact crate version whose suffix is `+<cef version>`. Check both `cef` and `cef-dll-sys`
   in the standalone lockfile. Follow [the two-repo release steps](../CONTRIBUTING.md) for the app and the separate helper.
3. Set `CEF_VERSION`, `CEF_ARCHIVE` and `CEF_SHA1` in `scripts/bundle.sh` from the same build. Check the app and helper
   lockfiles against the library tag.
4. Set `CEF_PATH` to a fresh directory for this version. Run `scripts/baaz-check.sh build` to fetch and verify the archive.
   Keep the old cache intact. Run `python3 scripts/test-release-paths.py` with that `CEF_PATH`.
   On a version change, inspect any root literal in the original archive before signing.
   Remove the old exception if the new framework has no match. A different binary with
   a match requires separate review, including its digest and the negative tests.
5. Run the standard gates and `scripts/clone-leak-check.sh`. In the check build, confirm the versions in About Baaz,
   open five sites, annotate a page, close the tabs and quit. Rehearse the upgrade with an isolated profile.

## Building a disk image

Use a native Apple silicon shell, the Xcode tools and the [release gates](../CONTRIBUTING.md).
The scripts build from locked sources with the pinned CEF and no probe. Set `CEF_PATH` to a fresh
directory when changing versions. The release default is `target/check/cef`.

Install the notice generator with `cargo install --locked cargo-about --version 0.9.3 --features cli`.
Both Cargo graphs are read locally after the build. On a new builder, prefetch the locked sources
with `cargo fetch --locked` and `cargo fetch --locked --manifest-path crates/baaz-cef-helper/Cargo.toml`.
Some packages omit their MIT notices. The generator fetches those listed in `SUPPLEMENTS` from
their published revisions, verifies the checksums and caches them under `target/check/licenses`.
About Baaz opens the bundled text, including the Chromium credits. Review the license inventory when
updating dependencies. Cargo can supply standard terms when a package lacks its own license file.

1. Run `scripts/test-release.sh`. The test damages a signed renderer in staging and requires rejection before DMG creation.
2. Run `scripts/release.sh --dry-run`. This rehearses the build, hardened signing and verification locally.
   The resulting `*-dry-run.dmg` uses the check identifier and an ad hoc signature. Keep it local.
   Ad hoc signatures have no Team ID, so only the local browser host and helpers get a library
   validation exception to load CEF. Distribution checks every signature for its absence.
   Both modes remap source paths and check every signed Mach-O with `strings -a` and a
   full byte scan. CEF 158.0.7 contains one NUL-delimited `/Users/` literal. Only the exact
   framework location, bundle ID, version and SHA-256 fingerprint can qualify. The fingerprint
   excludes the signature and three validated size fields that change on signing. The byte
   scan still covers those bytes. Any other match stops the release.
   A rejected rehearsal in `target/check/rejected.*` is for diagnosis only.
3. For distribution, install one valid Developer ID Application identity with its private key and
   set up `xcrun notarytool store-credentials baaz-notary` privately in the release account.
4. Run `scripts/release.sh --distribute`. It signs each library, framework, helper and executable,
   submits the signed disk image to Apple, waits for acceptance, staples the ticket and checks Gatekeeper.
   Only a successful run prints the final path under `target/check/artifact.*`.
5. Download that exact image through a browser on a clean Mac. Keep quarantine intact and run
   `spctl -a -t open --context context:primary-signature -vv "$DMG"` with `DMG` set to the downloaded path.
   Mount the image, copy Baaz into Applications and test first launch and both supported providers.

## Release log

| Date | What moved | Gate |
|---|---|---|
| 25 Nov 2026 | Cadence written; CEF pinned at 154.0.33 with its checksum (9.1) | — |
| 15 Dec 2026 | CEF 158.0.7, Chromium 158.0.8127.108, Rust bindings 158.1.1 | About checked across an upgrade from 154.0.33. Five live sites, a saved and reopened Page note, clean shutdown and 27 clone checks passed. |

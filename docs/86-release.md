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

## How a CEF bump is made

1. Find the highest stable macOS ARM64 *Minimal* build on the [CEF build server](https://cef-builds.spotifycdn.com/index.html)
   with matching [Rust bindings](https://docs.rs/cef/latest/cef/). Compare milestones since older branches also get new builds.
2. In agentic-ui, pin `aui-cef` to the exact crate version whose suffix is `+<cef version>`. Check both `cef` and `cef-dll-sys`
   in the standalone lockfile. Follow [the two-repo release steps](../CONTRIBUTING.md) for the app and the separate helper.
3. Set `CEF_VERSION`, `CEF_ARCHIVE` and `CEF_SHA1` in `scripts/bundle.sh` from the same build. Check the app and helper
   lockfiles against the library tag.
4. Set `CEF_PATH` to a fresh directory for this version. Run `scripts/baaz-check.sh build` to fetch and verify the archive.
   Keep the old cache intact.
5. Run the standard gates and `scripts/clone-leak-check.sh`. In the check build, confirm the versions in About Baaz,
   open five sites, annotate a page, close the tabs and quit. Rehearse the upgrade with an isolated profile.

## Release log

| Date | What moved | Gate |
|---|---|---|
| 25 Nov 2026 | Cadence written; CEF pinned at 154.0.33 with its checksum (9.1) | — |
| 15 Dec 2026 | CEF 158.0.7, Chromium 158.0.8127.108, Rust bindings 158.1.1 | About checked across an upgrade from 154.0.33. Five live sites, a saved and reopened Page note, clean shutdown and 27 clone checks passed. |

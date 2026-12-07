# Contributing to Baaz

## Build from a clean checkout

Use macOS 14 or later, stable Rust with Clippy, the Xcode command-line tools, and Python 3.11 or later for repository scripts. Cargo fetches the tagged agentic-ui dependency. Provider CLIs are required for live sessions only.

```sh
cargo build -p baaz
cargo check -p baaz --no-default-features
```

The default `probe` feature builds replay, capture and step support. The shipped app omits the probe. [The bundle script](scripts/bundle.sh) enables `cef` when building the Chromium bundle. See the [architecture](docs/architecture.md) for where UI, providers and state live.

## Working on agentic-ui

Use a checkout of agentic-ui beside this checkout. Add all eight crates to the git-ignored `.cargo/config.toml` below, adjusting the paths as needed. Cargo resolves the paths relative to the checkout containing that configuration.

```toml
[patch."https://github.com/latekaapi/agentic-ui"]
aui          = { path = "../agentic-ui/crates/aui" }
aui-protocol = { path = "../agentic-ui/crates/aui-protocol" }
aui-motion   = { path = "../agentic-ui/crates/aui-motion" }
aui-tokens   = { path = "../agentic-ui/crates/aui-tokens" }
aui-icons    = { path = "../agentic-ui/crates/aui-icons" }
aui-terminal = { path = "../agentic-ui/crates/aui-terminal" }
aui-webview  = { path = "../agentic-ui/crates/aui-webview" }
aui-cef      = { path = "../agentic-ui/crates/aui-cef" }
```

Keep local override entries out of committed lockfiles. For a two-repo change, release and tag agentic-ui after its tests and gallery gate, then update all eight Baaz pins together and regenerate the lockfile against the tag. Run the Baaz gates with the local patch disabled before bundling the release. See the [release cadence](docs/86-release.md).

## Build and test gates

During development, test the changed crates and relevant test targets. Run the [CI gates](.github/workflows/ci.yml) before integrating a change.

```sh
cargo build --workspace
cargo test --workspace
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy -p baaz --no-default-features -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo tree -d
python3 scripts/check-architecture.py
python3 scripts/flat-gate.py --no-pixels
python3 scripts/uiprobe.py --check-docs
python3 scripts/perf-budgets.py --only store --slack 3
```

The dependency tree should resolve one version each of `gpui-pre` and `gpui-kit`. Point `AUI_SOURCE_DIR` at the matching agentic-ui checkout for the flat gate. A release check also covers display-dependent [performance budgets](scripts/perf-budgets.py) and the [CEF clone leak check](scripts/clone-leak-check.sh).

### Visual verification

Build with the probe before capturing. Use [Tier V's probe contract](uiprobe.json), [the probe](scripts/uiprobe.py) and its [entry inventory](fixtures/uiprobe-entries.txt) to select affected surfaces. For example, an offline capture can use `python3 scripts/uiprobe.py --entry signed-in --probe-shot /tmp/baaz-signed-in.png`. Run the pixel part of the flat gate when the display is available. In agentic-ui run `python3 scripts/gallery-baseline.py` for the component gallery.

A capture that exits 0 is not evidence. Inspect the actual images and compare them with the checked-in baselines. Regenerate baselines only on `main`, in their own commit, after reviewing intentional differences.

The capture adapter sets up isolated, offline runs. For manual scripted runs, use a scratch `BAAZ_STATE_DIR` and `--no-connect` or `--replay`. Use the [runtime](crates/baaz-core/src/runtime.rs) for named seams such as the state root, clock, provider factory, browser backend, and capture presentation. Avoid adding new environment checks or a generic `deterministic()` switch. [The probe ratchet](crates/baaz/tests/probe_ratchet.rs) keeps the scripting surface out of the shipped app.

## Rules for code changes

- Leave existing formatting intact. Do not run `cargo fmt` across this workspace.
- Tests use fixtures or scripted adapters and never start a real provider CLI. Keep assertions and budgets intact. [The CLI ratchet](crates/provider/tests/no_real_cli.rs) checks the process-launch boundary.
- Use the [shared process helpers](crates/provider-runtime/src/process.rs) and `posix_spawn` where required. Do not use `pre_exec` in Baaz. The [spawn source scan](crates/baaz-core/src/tier.rs) enforces this across the workspace crates.
- Zed outside GPUI and its examples is GPL. Read it to understand behavior and write original Baaz code.
- Show a control only when the current session's provider supports it natively or through emulation. Exercise each advertised action with the [scripted provider tests](crates/baaz-core/src/providers.rs).
- Use neutral shared copy. Name a provider on its own row or badge and source the name from its descriptor. [The copy ratchet](crates/baaz/tests/copy_ratchet.rs) checks shared strings.
- Give every interactive element an accessibility role and a human label in the same change. [The accessibility ratchet](crates/baaz/tests/a11y_ratchet.rs) checks coverage.
- Use token roles for colors, font sizes and row heights. Keep literals in the token crates. [The flat gate](scripts/flat-gate.py) scans colors, and review covers sizes and heights.
- For changes to session-keyed state, list affected holders and enumerators in the commit message. Fix comments made false by a change in the same commit.

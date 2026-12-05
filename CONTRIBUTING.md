# Contributing

## Setup

```sh
export PATH="/opt/homebrew/bin:$HOME/.cargo/bin:$HOME/.local/bin:$PATH"
```

You'll need the `muse` CLI on your `PATH` and Rust 1.85+. The `aui` crates
are a git dependency pinned to a tag, so `cargo` fetches them — there is
nothing to check out beside this repository.

### Working on `aui` at the same time

To build against a local [`agentic-ui`](https://github.com/latekaapi/agentic-ui)
checkout instead — changing a component and seeing it here without tagging a
release — patch the source rather than editing `Cargo.toml`, so the change
never lands in a commit by accident:

```toml
# .cargo/config.toml, which is git-ignored
[patch."https://github.com/latekaapi/agentic-ui"]
aui          = { path = "../agentic-ui/crates/aui" }
aui-protocol = { path = "../agentic-ui/crates/aui-protocol" }
aui-motion   = { path = "../agentic-ui/crates/aui-motion" }
aui-tokens   = { path = "../agentic-ui/crates/aui-tokens" }
aui-icons    = { path = "../agentic-ui/crates/aui-icons" }
```

While that patch is active `cargo` rewrites `Cargo.lock` to point at the
path instead of the tag, so the lock will show as modified. Don't commit it
in that state — the committed lock has to name the tag, or CI builds
something other than what a release does.

A library change ships in two steps: tag and release `agentic-ui`, then bump
the tag in this repository's `Cargo.toml`. Both repositories pin the exact
same `gpui-pre` and `gpui-kit` versions, and `cargo tree -d` is the gate that
says so — two copies of gpui in one binary shows up as a blank window rather
than as an error.

## Building and testing

```sh
cargo build --workspace
cargo test --workspace                          # replay, parity and unit tests; spawns nothing live
cargo clippy --workspace --all-targets -- -D warnings
RUSTDOCFLAGS="-D warnings" cargo doc --workspace --no-deps
cargo tree -d | grep -E '^gpui-(pre|kit) '       # should print nothing — one copy of each
UPDATE_SNAPSHOTS=1 cargo test -p muse-adapter    # regenerate fold snapshots, then read the diff
```

All four of the first checks are the gate for a change to land. `cargo test
--workspace` never spawns a real `muse serve` process or spends a turn: it
folds every checked-in capture under `fixtures/msp/` and compares it to a
snapshot. Two tests that do spawn a real `muse serve` (`live_echo`,
`live_backfill_parity`) are `#[ignore]`d for exactly that reason — each one
spends a real, billed turn — and stay that way; don't run them without
knowing what login they'll bill.

## Read before touching cost

**There is no free provider.** `--provider echo` picks a route, not a bill —
on a signed-in machine it still reaches a real model, and the login's plan
decides what that costs. Free: `--replay <capture>`, `--no-connect`,
`--print-tier`, and most `--steps` verbs (below). Anything that reaches
`turn/start` spends a turn. Check which plan a login is on before any real
session:

```sh
cargo run -p baaz -- --print-tier
```

See `docs/06-billing.md` for the full picture.

## Debug and scripting env vars

| var | effect |
|---|---|
| `BAAZ_STATE_DIR` | Overrides where Baaz's own state lives (sessions metadata, search index, settings, tier cache — everything under `~/Library/Application Support/baaz` normally). **Always set this to a fresh `$(mktemp -d)` for any scripted or automated run** — otherwise it reads and writes your real local state. |
| `BAAZ_MUSE` | The `muse` binary to spawn (defaults to `muse` on `PATH`). |
| `BAAZ_TRACE=1` | Verbose switch/state tracing to stderr. |
| `BAAZ_HOVER_TRACE=1` | Hover-card diagnosis tracing to stderr (`baaz-hover:` lines for the row report, `note_row_hover`, the delay timer, card-builder result changes, and the rows' GPUI hover state at most once per second). Off by default and cheap when off. |
| `BAAZ_FRAME_STATS=1` | Records per-frame render timing (see `--bench` and `docs/02-app.md`). |
| `BAAZ_FRAME_TRACE=1` | Traces the normal window's paint cadence to `$BAAZ_STATE_DIR/frame-trace.log`, so a scripted gesture on `--replay` becomes a measurement (`scripts/frame-trace.py`). |
| `BAAZ_DETERMINISTIC=1` | Freezes anything that would otherwise vary run to run (relative timestamps, etc.), so a `--screenshot` capture is byte-identical across runs. Every `scripts/uiprobe.py` capture sets it. |

## The scripting surface: `--replay`, `--steps`, `--screenshot`

The same flags back the checked-in fixtures, the docs' screenshots, and any
new capture you add.

```sh
BAAZ_STATE_DIR="$(mktemp -d)" cargo run -p baaz -- \
  --replay fixtures/msp/transcript-approve.jsonl \
  --theme dark \
  --steps 'choose:1' \
  --screenshot-delay 4000 \
  --screenshot /tmp/shot.png
```

- `--replay <capture.jsonl>` folds a checked-in wire capture with no server
  at all. Free, deterministic, the basis of most of this project's tests
  and screenshots.
- `--no-connect` draws the chrome (including the login screen, with
  `--login <state>`) without a server. Also free.
- `--steps 'a;b;c'` applies `;`-separated steps to the session, exactly
  once, as soon as the app can execute them: the wire is connected and a
  session is open (on `--replay`/`--no-connect` an open session alone is
  enough). The boot session opens without waiting for `session/list`, and
  the list is never the gate — a hung list used to stall the whole script
  while the capture below mistook the stalled boot for a finished run.
  A step that cannot run never vanishes silently: a session verb with no
  open session is skipped with a stderr line naming it, as is a `new` with
  no project to start in. Most step verbs are free and read-only from the
  wire's point of view — `wait:`, `choose:`, `answer:`, `fork`, `settings`,
  `search:`, `sidebar-wheel:`, and so on. **Two verbs are not**:
  `send:<text>` and `steer:<text>` submit a real prompt, which on a live
  connection reaches `turn/start` and spends a turn on whatever plan the
  signed-in login is on. Never put `send:` or `steer:` in a `--steps` list
  against a live connection without knowing — and intending — what it will
  bill; they are harmless against `--replay` (there is no live server to
  send to).
- `--screenshot <out.png>` / `--screenshot-delay <ms>` render a frame to a
  PNG only once every step — including every `wait:` in the list, not just
  the last one — has actually finished running, and then the delay on top
  of that: the delay never races the steps, and it is applied exactly once,
  after them, never before. `--theme dark|light` picks the theme. Before
  any of that, a scripted capture waits up to 30 s for the app to become
  able to run the list at all, then up to 5 s for the run to start; a
  script that never becomes runnable, or never starts, is a stderr line
  (`baaz: steps never became ready …`, `baaz: steps never started
  …`), never a quiet screenshot of an empty shell passed off as success.
- On a live connection, a `--screenshot` run also waits, bounded (up to two
  minutes, logged to stderr while it waits), for no turn to still be
  running in any session the window has open before it quits. Quitting
  mid-turn kills the `muse` child that turn is running on and orphans it —
  reopening the session later shows "Turn interrupted: the turn was
  orphaned when the session's process was lost." A `send:` as the last step
  with no `wait:` after it long enough for the reply is exactly what this
  guards against, but the wait it does is a backstop, not a budget: size
  your own `wait:` for the reply you are capturing rather than relying on
  it.

See `docs/03-composer.md` and `docs/04-approvals.md` for the full step-verb
tables, and `scripts/uiprobe.py` for the capture set this project's own
docs and tests are built from. Two transcript verbs hold a highlight for a
screenshot without touching the pointer: `select-text:<turn>:<from>-<to>`
(the turn's first paragraph, byte offsets clamped to it) and
`select-span:<turn>` (the whole turn as one cross-block span — paragraph,
list and code block in one highlight). Two sidebar verbs capture the hover
card: `row-detail:<session_id>` pins it open (pair with `click:` on the
same id), and `hover:<session_id>` delivers the row's own hover report —
what its hover event sends — so the card opens past the delay exactly as
for a real pointer (pair with `click:` on the same id and a `wait:` past
the delay; empty means the selected row). A scripted resize drag runs
through the real divider handler as `resize-begin:<x>` / `resize-move:<x>` /
`resize-end`, or frame-paced as `resize-sweep:<to_w,step_px>`; the full verb
tables live in `crates/baaz/src/steps.rs` with the composer verbs in
`docs/03-composer.md` and the approval verbs in `docs/04-approvals.md`.

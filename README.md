<div align="center">

<img src="assets/icon-1024.png" width="120" alt="">

# Baaz

**A native macOS workspace for the coding agents you already use —
Claude Code, Codex and Muse Code.**

Baaz runs each agent's own CLI and draws its sessions as one app: a
transcript with real approval and question cards, the session's changes and
files beside it, a terminal, and a browser the agents can work in.

</div>

<img src="docs/images/readme-hero-dark.png" alt="The Baaz window: a projects sidebar on the left, a streaming transcript in the centre with a tool card and an answered question, and a docked composer below">

## What it does

- **Three providers, one window.** Sessions on Claude Code, Codex and Muse
  Code side by side, each driven through its own CLI (`claude`, `codex
  app-server`, `muse serve`) and signed in the way that CLI signs in. A
  session can be handed off to another provider mid-task.
- **A streaming transcript** with markdown, reasoning and tool calls folded
  into readable cards, per-turn usage, Stop, and steering a running turn
  where the provider supports it. A control appears only on a provider that
  can do it.
- **Approvals and questions as real UI**, in one set of choices — Once,
  This session, Always here, Deny — showing only the ones the session's
  provider can keep; the sidebar row says when a session is waiting on you.
- **The session's workspace on the right:** its changes against git (commit
  what this session touched, push, open a PR), the project's files with a
  preview, and the pages it opened.
- **A terminal** docked under the transcript, which agents can also run
  commands in.
- **Browse mode:** a Chromium browser with spaces, tabs and bookmarks, and
  an assistant that can read and act on pages — asking before it uses one
  of your own tabs on a new site.
- **Projects and sessions:** one window over several folders, grouped by
  project, with per-project defaults; resume, rename, fork, archive;
  full-text search; import of earlier Claude Code and Codex sessions.
- Each provider's own skills in the `/` list, a command palette, light and
  dark themes, and a keyboard-first keymap.

## Using it

1. **Connect a provider.** The first launch lists Claude Code, Codex and
   Muse Code with what each needs: install it, or sign in. One is enough.
2. **Start a session** with ⌘N. With no project yet it runs in
   `~/baaz-sessions`; add a project folder to work in your own code.
3. **Answer approvals** in the card, or with the number keys. A session
   waiting on you says so in the sidebar.
4. **Review on the right**: Changes shows what the session edited, and
   Commit takes only those files.

`/` for commands and skills, `@` to mention a file, `⌘K` for the palette,
`⌘⇧F` to search sessions. Every key is in
[`docs/08-keymap.md`](docs/08-keymap.md).

## Requirements

- **macOS 14 (Sonoma) or later**
- **Rust 1.85+** and the Xcode command line tools (`xcode-select --install`)
- For live sessions, a signed-in `claude`, `codex` or `muse` CLI, or a
  [configured ACP agent](docs/architecture.md#adding-an-acp-agent).
- For Browse mode, a CEF binary distribution under `~/.local/share/cef`;
  without it `scripts/bundle.sh` builds the app with the system web view and
  no Browse mode.
- Nothing else. The [`aui`](https://github.com/latekaapi/agentic-ui)
  component library is a git dependency pinned to a tag, so `cargo` fetches
  it for you.

## Building and running

```sh
git clone https://github.com/latekaapi/baaz
cd baaz
cargo run -p baaz                                # sessions with no project start in ~/baaz-sessions
cargo run -p baaz -- --workspace ~/code/thing    # or in this folder
```

For local development, build the ad hoc `.app` bundle. For a signed, notarized DMG, follow the [release procedure](docs/86-release.md#building-a-disk-image).

```sh
scripts/bundle.sh                    # builds target/bundle/Baaz.app
open target/bundle/Baaz.app
```

## Cost — read this first

**Every real turn spends on the provider's account.** Baaz sends what you
type to the agent you picked, on that agent's own plan or key. A sign-in
that bills each turn as API usage — an API key in Claude Code or Codex, a
pay-as-you-go Muse login — says so on that provider's card in Settings, and
on Muse Baaz checks the plan and asks before sending.

What costs nothing:

```sh
cargo run -p baaz -- --replay fixtures/msp/transcript-approve.jsonl   # a checked-in capture, no agent at all
cargo run -p baaz -- --no-connect                                     # draws the chrome, no agent
cargo test --workspace                                                # never starts an agent CLI
```

The [historical billing design](docs/history/06-billing.md) records the Muse plan
decisions. The [contributor guide](CONTRIBUTING.md#visual-verification) describes
offline captures and how to isolate scripted runs.

## Documentation

The [architecture guide](docs/architecture.md) describes the window, provider
adapters, and state stores. See the [documentation index](docs/README.md) for the
provider guides, keyboard shortcuts, and design history. Build and test
instructions are in the [contributor guide](CONTRIBUTING.md). Release notes are
in the [changelog](CHANGELOG.md).

## Status

Pre-1.0, macOS only. The developer bundle is signed locally and has no updater yet. Each provider's
protocol is versioned by its own CLI; Baaz states the oldest version it
supports and may need updating against newer ones. Expect rough edges.

## License

MIT — see [`LICENSE`](LICENSE).

## Credits

Built on [gpui](https://www.gpui.rs) — the UI framework behind
[Zed](https://zed.dev) — the `gpui-kit` component kit, and the `aui`
component library (which uses [Geist](https://vercel.com/font) fonts).
Talks to Claude Code, Codex and [Muse Code](https://github.com/facebookresearch/muse) through their own CLIs.

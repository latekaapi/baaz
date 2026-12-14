# Baaz architecture

Baaz is a macOS window over local agent processes. The window and each open session own different state. Adapters translate each provider's transport into commands, events, capabilities and transcript deltas shared by the app.

## Event path

1. Claude Code, Codex, Muse and configured ACP agents run as child processes. The [Claude Code](../crates/provider-claude-code), [Codex](../crates/provider-codex), [Muse](../crates/provider-muse) and [ACP](../crates/provider-acp) adapters decode their own wire frames and handle replies, notifications and exits. Muse multiplexes its lanes over one shared child. [`RpcChild`](../crates/provider-runtime/src/rpc.rs) provides shared process and request machinery, including bounded writes and interrupt handling.
2. The provider fold feeds [`TranscriptBuilder`](../crates/transcript-core/src/builder.rs) to open and settle turns and place blocks. The app receives [`ProviderEvent`](../crates/provider/src/event.rs) messages for deltas, approvals, refusals and session facts. In the other direction, the app sends a [`Command`](../crates/provider/src/command.rs) through [`Provider`](../crates/provider/src/traits.rs). The lane's advertised capabilities determine whether a control is available.
3. [`Lane`](../crates/baaz/src/session/lane.rs) connects the runtime to its adapter. The runtime applies provider events into its [`SessionStore`](../crates/session-store/src/lib.rs) and turn state. [`SessionEvent`](../crates/baaz/src/session.rs) carries session changes and intents to subscribers. GPUI notifications let the affected views redraw.
4. [`SessionView`](../crates/baaz/src/session.rs) draws the runtime's transcript and owns the composer and card inputs. [`TranscriptList`](../crates/baaz/src/session/transcript_list.rs) owns the row caches and scroll state. [`QuoteFlow`](../crates/baaz/src/session/quote_flow.rs) owns the quote interaction.

## Ownership

| Owner | Responsibility |
|---|---|
| [`Harness`](../crates/baaz/src/app.rs) | The 26-field window root selects the active session and visible regions, routes events, coordinates overlays and handles quit. [`WindowSync`](../crates/baaz/src/app/window_sync.rs) owns window observations and schedules settling, floats and composer focus. |
| [`SessionRegistry`](../crates/baaz/src/app/registry.rs) | Owns parked runtimes and their retained views, the Browse chat and the session subscriptions. Enumerators take the active view from the root alongside the registry's holdings. The [parked cache](../crates/baaz/src/app/sessions/open.rs) targets eight views and protects drafts. A busy runtime can live after its view is evicted. |
| [`SessionRuntime`](../crates/baaz/src/session/runtime.rs) | Owns the lane and the transcript store. The rest of its state sits in owners grouped by lifetime and reader ([`runtime_parts`](../crates/baaz/src/session/runtime_parts.rs)): the turn stream (`TurnFlow`), what waits on the person (`Asks`), plan mode (`PlanMode`), the folder, its checkpoints and Undo (`FolderState`), workers and goal (`Delegation`), hand-off (`HandoffState`), banners and holds (`Notices`) and words on their way back to the composer (`Recall`); also [`Attachments`](../crates/baaz/src/session/outgoing_attachments.rs), [`Picks`](../crates/baaz/src/session/picks.rs) and [`Backfill`](../crates/baaz/src/session/events.rs). |
| [`SessionList`](../crates/baaz/src/session_list.rs), [`SidebarPane`](../crates/baaz/src/sidebar_view.rs) | The model joins provider records, overrides and index facts into rows. The pane observes the model and owns sidebar interactions, scroll and reveal. |
| [`RightPane`](../crates/baaz/src/right_pane.rs), [`BrowserView`](../crates/baaz/src/browser/view.rs) | The right pane owns scope, refresh, cache and local UI state. The browser owns tabs, occlusion and the [Browse centre drawing](../crates/baaz/src/browser/presentation.rs); the rest of its state sits in owners ([`view_parts`](../crates/baaz/src/browser/view_parts.rs)): the page lifecycle, page reads, the address and find inputs, Peek and Split, downloads, the default-browser offer, the sidebar's drags and the agent bridge. Float windows are the [`Overlays`](../crates/baaz/src/overlays.rs) entity. |
| [`TerminalDock`](../crates/baaz/src/terminal/dock.rs), [`TerminalService`](../crates/baaz/src/terminal/service.rs) | The dock owns the terminal region. The service listens on the tool socket and enforces the calling session's mode. [Terminal boot](../crates/baaz/src/app/terminal_boot.rs) attaches weak window hooks and pumps requests on the UI thread. |
| [`SettingsPage`](../crates/baaz/src/settings.rs), [`SkillsPage`](../crates/baaz/src/skills_page.rs), [`ConnectScreen`](../crates/baaz/src/connect.rs) | Each owns its region state and emits events for decisions that belong to the window. |
| [`HubLink`](../crates/baaz/src/app/hub_link.rs), [`ProviderStatusModel`](../crates/baaz/src/provider_model.rs), [`SearchPalette`](../crates/baaz/src/search_palette.rs) | Own the Muse window link, provider connection and sign-in presentation, and palette search state, respectively. |

Three shared rules sit under several owners:

- **One title rule.** [`titles::shown_title`](../crates/baaz-core/src/titles.rs) decides the title a session shows from its sources — rename, hand-off chain title, generated title, provider title, first prompt, derived — with the precedence written once and tested as a table; `titles::given_title` is the part the person or Baaz chose. The sidebar, the list, search, forgetting and the session tools all call it.
- **One picker.** The library's `aui::picker::Picker` (agentic-ui, `crates/aui/src/picker.rs`) owns the query, ranking, keyboard selection, confirm and dismiss for every pick list: the ⌘K palette, the composer's model, effort, mode and provider chips, and its `/` and `@` menus. A `PickerDelegate` supplies the rows and their look; each list keeps its own component and pixels. The omnibox keeps its own suggestions (Tab completion and the Ask row do not fit the contract).
- **One pane-item contract.** Changes, Files, Page, Tasks, PR and Terminal are one [`RightKind`](../crates/baaz-core/src/layout.rs) each: title and slug from the kind, its glyph from [`screen_glyph`](../crates/baaz/src/right.rs), its strip place, one focus handle per kind, and the header actions and close of the [right pane](../crates/baaz/src/right_pane.rs). A new right-pane surface adds a kind rather than its own wiring.

Overlays return focus to what had it when they close: one rule per kind in [`OverlayStack`](../crates/baaz/src/overlay_stack.rs), Peek included.

## Claude accounts

The default Claude Code account is the owner's own sign-in and is not a row. Each added account is a [`claude_account`](../crates/baaz-core/src/claude_accounts.rs) row and a folder at state root / `claude-accounts/<id>`, prepared like Baaz's own Claude home. A lane on an added account starts its child with `CLAUDE_CONFIG_DIR` and `CLAUDE_SECURESTORAGE_CONFIG_DIR` set to that folder, so its sign-in, transcripts and Keychain item are its own; the default account's child keeps the owner's. A session's account is `session.account_id` (NULL is the default) and is fixed for its life: a fork runs on its source's account, a session on a removed account is refused rather than moved, and changing account is the Continue in… hand-off. A new session takes the composer's pick, else its project's pin (`projects.json`), else the global default. Settings › Providers › Claude Code adds, signs in, renames, makes default and removes accounts; the composer offers one Claude Code row per signed-in account, and the chip, the session header and the account menu's usage rows name the account once one has been added. Usage for an added account comes from its own lanes and is held in memory.

Forgetting a session has two enumerations. The [window](../crates/baaz/src/app/list.rs) clears live holders. The [core](../crates/baaz-core/src/sessions.rs) plans and removes persisted session data and checkpoint refs.

## Files on disk

The locations below describe runtime data. Baaz resolves its state root through the [core runtime](../crates/baaz-core/src/runtime.rs). On macOS it defaults to `~/Library/Application Support/baaz` and can be overridden with `BAAZ_STATE_DIR`.

| Location | Contents and implementation |
|---|---|
| State root / `baaz.db` | One [writer thread](../crates/baaz-core/src/db/mod.rs) owns the SQLite connections. The [complete schema](../crates/baaz-core/src/db/baaz.sql) holds session metadata and provider records, worktrees, goals, tasks and the ACP agent catalog. Fresh stores start at the current schema. The [schema initializer](../crates/baaz-core/src/db/schema.rs) backs up stores at versions 14 through 17 and upgrades them in place to version 18 (ACP agents, branch forks, Claude accounts and usage pricing). The next Usage refresh rebuilds the daily cache from the ledger. [State selection](../crates/baaz-core/src/state.rs) sets aside older generations intact. |
| State root / `transcript.db` | [Cached transcript turns](../crates/baaz-core/src/transcripts.rs) and their search index. This database is separate from session metadata. |
| State root / `layout.json`, `projects.json`, `provider.json` | Window and layout preferences, project configuration and the last provider. The [layout](../crates/baaz-core/src/layout.rs), [project](../crates/baaz-core/src/projects.rs) and [provider](../crates/baaz-core/src/providers.rs) modules use [`JsonStore`](../crates/baaz-core/src/store.rs). |
| State root / `Browser/browser.db`, `Browser/tabs.json` | Browser [history and bookmarks](../crates/baaz-browser-core/src/history.rs) and the [saved tab model](../crates/baaz-browser-core/src/tabs.rs). |
| State root / `mcp-servers.json` and macOS Keychain | [Added server configuration](../crates/baaz-core/src/mcp_servers.rs) names sensitive entries stored in the Keychain. |
| State root / `claude-accounts/<id>` | One Claude Code home per added account (its sign-in, settings and transcripts), made and removed by [Settings](../crates/baaz/src/settings_claude_accounts.rs). |
| State root / `run/terminal-<pid>.sock` | Local [agent tool socket](../crates/baaz/src/terminal/service.rs), removed when the service drops. |
| Workspace Git repository / `refs/baaz/<session>/…` | Before- and after-turn [checkpoint refs](../crates/baaz-core/src/checkpoints.rs) used by Changes and Undo. |

## Adding a provider

1. Implement [`ProviderAdapter`](../crates/provider/src/traits.rs) in a provider crate. Keep framing and provider details there. Reuse the shared process and transcript machinery where it fits.
2. Declare identity, install and connection metadata, capabilities and the factory with [`ProviderDescriptor`](../crates/provider/src/registry.rs) and register it in the [core registry](../crates/baaz-core/src/providers.rs). Report negotiated [`CapabilitySet`](../crates/provider/src/capability.rs) values on the lane so the app can show the actions it supports.
3. Add recorded frame and transcript fixtures, including connection loss and refusal cases. Exercise the shared command/event boundary with scripted processes and add scope-appropriate coverage in [Baaz integration tests](../crates/baaz/tests).

## Adding an ACP agent

Install an agent that supports ACP over stdio. In **Settings › Providers**, choose **Add agent** and enter its name, command with arguments, and optional environment assignments, one per line. Baaz checks the connection and surfaces sign-in instructions if the agent requires them. Choose the configured agent in the session's provider picker.

**Continuing after Stop in Antigravity (Preview).** If you stop a reply, Baaz keeps the partial text in the transcript. The agent may lose that text from its context. To continue, quote the last line in your next message and ask Antigravity to pick up from there.

The [settings flow](../crates/baaz/src/settings_agents.rs) writes an [`Agent`](../crates/baaz-core/src/acp_agents.rs) through the [`Catalog`](../crates/baaz-core/src/acp_agents.rs). The catalog stores ordered configurations and stable IDs in the main database. A session keeps its agent ID, so renaming an agent preserves the binding. Removing an agent leaves its session readable. Reconnecting requires that agent. All configured agents use the same [ACP adapter](../crates/provider-acp).

## Known limits

- Bridge credentials are scoped to sessions, but same-user processes share access that prevents treating this as a security isolation boundary. Treat agents running under one macOS account as sharing a trust boundary.
- Turn checkpoints include untracked, non-ignored files and have no per-file size cap or automatic expiry. Old versions can accumulate in Git even when archived transcripts have been pruned.
- Agent messages and watch notices share an in-memory limit of ten wakes per ordered pair per rolling hour. Relaunch clears the counter, and the hourly limit does not impose a lifetime turn budget.
- MCP credentials use the macOS Keychain. The command-line Keychain access used by Baaz also permits same-user reads, so the store does not isolate those credentials from agents running as that user.
- In Auto and Full access, a project's memory can be changed without an approval card. Claude Code can load those project notes in later sessions outside Baaz.

## Next structural steps

- Give transcript edits one authoritative writer and address turns and blocks by identity. The fold's builder and the app's store currently hold separate copies.
- Track an outgoing message, its attachments and its display state together through start, hold, send, steer and reclaim. Use request IDs to match echoes wherever the provider supplies them.
- Move Muse-specific index, account and list ingestion into the Muse adapter. Feed the sidebar neutral [`ProviderSessionRecord`](../crates/baaz-core/src/provider_sessions.rs) facts.
- Derive visible [`SessionEntry`](../crates/baaz-core/src/sidebar.rs) row facts from the list's inputs once per refresh (the title already comes from the one title rule).
- Persist an added Claude account's last usage reading, as the default account's is, so its row survives a relaunch.

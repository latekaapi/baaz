//! The window root composes the shell and routes intents among its regions.
//!
//! # Thread model
//!
//! Every session rides a provider lane ([`provider::Provider`]): Claude Code
//! and Codex a child each, Muse a lane of the one `muse serve` hub the window
//! connects ([`crate::conn::connect`], its slot in the window's registry,
//! [`Harness::providers`]). The
//! children run their own reader and writer threads, so no pipe touches the
//! UI thread. Two directions cross the boundary:
//!
//! * **Events in.** Each view drains its own lane's events on a foreground
//!   task, in the lane's order, so a frame always renders a consistent
//!   transcript. The hub's connection stream — every Muse session's row
//!   facts, sign-in, usage, the child's exit — is bridged onto one
//!   `futures` receiver that [`hub_link`] drains.
//! * **Commands out.** Every request blocks, so every one of them runs on
//!   `background_spawn` and returns through `update`. The UI thread issues
//!   intents and never waits, and [`crate::wire::WireCall`] is the one shape
//!   every one of those calls has — [`crate::wire::ProviderCall`] for the
//!   ones already speaking [`Command`](provider::Command).
//!
//! # Screens
//!
//! A first launch opens Connect your providers. Returning launches open the
//! shell from cached provider facts while account probes run in the background.
//! The shell's right pane opens on demand (⌘⌥B).
//!
//! # What lives elsewhere
//!
//! [`Harness`] constructs the owners, composes their views and routes their
//! events:
//!
//! * [`hub_link`] — the shared child's lifecycle and connection stream.
//! * [`crate::search_palette`] — the search field, queries and results.
//! * [`crate::login`] — the `account/*` lane, the device and API-key flows
//!   (the `Login` entity the Muse sheet draws), and sign-out.
//! * [`crate::sidebar_view`] — the sidebar column as its own view
//!   (`SidebarPane`: nav block, session rows, the footer, the rail, Browse
//!   mode's rows), over the [`crate::session_list`] model; the root's half
//!   (the facts it pushes, the intents it maps, the hover card it seats) is
//!   `app/sidebar_host.rs`.
//! * [`crate::browser::BrowserView`] — the Browse centre and its shortcuts.
//!   The window supplies session facts and handles intents that reach the shell.
//! * [`crate::dialogs`] — what floats over the window: the modal, the
//!   palette, the toast stack and the header's overflow menu.
//! * [`crate::provider_model`] — the tier probe's lifecycle and the banner it hands
//!   to the open session.
//! * [`crate::resize`] — the sidebar and right-pane dividers' drags.
//! * [`crate::steps`] — `--steps`: the verb tables, the parser and the
//!   runner.
//! * [`crate::wire`] — background call, then update.

use std::collections::HashMap;
#[cfg(feature = "probe")]
use std::path::PathBuf;
use std::rc::Rc;

use aui::data::{button, icon_button};
use aui::feedback::{banner, BannerRun};
use aui::keys::{Cancel, FocusNext, FocusPrev, TogglePalette, ToggleSidebar};
use aui::overlay::DialogKind;
use aui::shell::{RESIZE_HANDLE_W, app_shell, drag_capture_overlay, resize_handle};
use aui_icons::IconName;
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use gpui::{
    StatefulInteractiveElement as _,
    StyleRefinement, Styled as _, actions, div, prelude::*, px, AnyElement, App, Context, Entity, ExternalPaths,
    FocusHandle, Focusable, SharedString, Subscription, Task, Window,
};
#[cfg(feature = "probe")]
use gpui::{point, PlatformInput, ScrollDelta, ScrollEvent};
use gpui_kit::base::input::{InputEvent, InputState, TextareaState};
use aui::interact::ROW_GAP;
use aui::util::{h_flex, v_flex};
use gpui_kit::component::Root;

use crate::conn;
pub(crate) use crate::browser::keys::{
    BookmarkPage, BrowseTab1, BrowseTab2, BrowseTab3, BrowseTab4, BrowseTab5, BrowseTab6, BrowseTab7, BrowseTab8,
    BrowseTabLast, CloseBrowseTab, ClosePeek, CopyLink, DevTools, FindInPage, MoveBrowseTabDown, MoveBrowseTabUp,
    NewBrowserTab, PeekToTab, ReopenBrowseTab, ShowBookmarks, ShowHistory, ToggleBrowseMode, ZoomIn, ZoomOut, ZoomReset,
};
use crate::index::{self, IndexEntry};
use crate::login::{Auth, Login};
use crate::overlays::{Dialog, DialogAction, MenuKind, Overlays, PaletteKind};
use crate::providers::ProviderId;
use crate::region::Region as _;
use crate::right;
use crate::runtime::CaptureToken;
use crate::session::{self, Draft, SessionEvent, SessionHost, SessionRuntime, SessionView};
use crate::sessions::SessionMeta;
use crate::projects::{self, Project, Projects};

use crate::sidebar::{self, SessionEntry};
use crate::sidebar_view::SidebarPane;
use crate::terminal::{self, TerminalHost, TerminalService};
use crate::wire::WireCall;
use crate::{layout, Args};
use crate::layout::LayoutGlobal as _;

actions!(
    baaz,
    [
        /// Send the composer's draft (Enter).
        SendTurn,
        /// Interject into the running turn (⌘↩).
        SteerTurn,
        /// Stop the running turn and retract its prompt (⌃C).
        Interrupt,
        /// Start a new session in this workspace (⌘N).
        NewSession,
        /// Open the Projects palette (⌘⇧O).
        AddProject,
        /// Toggle plan mode (Shift+Tab).
        TogglePlan,
        /// Pin the context meter's breakdown open, or unpin it (⌘⇧U).
        ToggleContextMeter,
        /// Open the model picker (⌘⇧M).
        OpenModelMenu,
        /// Open the reasoning-effort picker (⌃⌘E; ⌘⇧E docks the agent column).
        OpenEffortMenu,
        /// Browse: ⌘J, ask about the page — open or close the agent card,
        /// as ⌘E does.
        ToggleAgentLine,
        /// Browse: open or close the ⌘E agent card.
        ToggleAgentCard,
        /// Browse: dock the card as a column, or undock it (⌘⇧E).
        ToggleAgentColumn,
        /// Open the approval-mode picker (⌘⇧P).
        OpenModeMenu,
        /// Move the open menu's selection up.
        MenuUp,
        /// Move the open menu's selection down.
        MenuDown,
        /// ← in the open menu: the effort slider steps down (D4).
        MenuLeft,
        /// → in the open menu: the effort slider steps up (D4).
        MenuRight,
        /// Activate the open menu's selected row.
        MenuConfirm,
        /// Walk back through this workspace's prompt history (↑).
        HistoryPrev,
        /// Walk forward through it (↓).
        HistoryNext,
        /// ⌘V, which is an image attachment when the clipboard holds one.
        PasteMaybeImage,
        /// Attach a file or photo (⌘U).
        AttachFile,
        /// Send what is in an open approval-feedback or question-clarify field.
        ConfirmField,
        /// Put the keyboard in the sidebar's search field (⌘⇧F).
        FocusSearch,
        /// Commit the sidebar row's inline rename (Enter).
        ConfirmRename,
        /// Toggle the terminal dock (⌃`).
        ToggleTerminal,
        /// Open the next session that needs the person (⌘⇧J).
        JumpNextWaiting,
        /// Toggle the right pane (⌘-backslash, from the library).
        ToggleRightPane,
        /// Commit from the commit message (⌘⏎).
        CommitMessage,
        /// Back in the pane (⌘[): pop its pushed view, or close a file preview.
        RightBack,
        /// Show Changes in the right pane (⌘⇧D).
        ShowRightChanges,
        /// Show Files in the right pane (⌘⌥E).
        ShowRightFiles,
        /// Show the Page in the right pane (⌘⇧B).
        ShowRightBrowser,
        /// Send SIGINT to the active terminal tab (⌃C while the dock is focused).
        TerminalSigint,
        /// Copy the transcript's held text selection (⌘C).
        CopySelection,
        /// Close the window (⌘W), after the tier-probe cleanup.
        CloseWindow,
        /// Quit the app (⌘Q), after the tier-probe cleanup.
        QuitApp,
        /// Minimize the window (⌘M).
        MinimizeWindow,
        /// Toggle the window's zoom.
        ZoomWindow,
        /// Flip the theme between light and dark.
        ToggleTheme,
        /// Open the Settings dialog (⌘,).
        OpenSettings,
        /// Show the About dialog.
        ShowAbout,
        /// Reveal the docs folder in Finder.
        ShowDocs,
        /// Help → Show Logs: Baaz's log folder in Finder.
        ShowLogs,
        /// Undo (Edit menu, for OS recognition; the focused field owns the keys).
        EditUndo,
        /// Redo (Edit menu, for OS recognition; the focused field owns the keys).
        EditRedo,
        /// Cut (Edit menu, for OS recognition; the focused field owns the keys).
        EditCut,
        /// Copy (Edit menu, for OS recognition; the focused field owns the keys).
        EditCopy,
        /// Paste (Edit menu, for OS recognition; the focused field owns the keys).
        EditPaste,
        /// Select all (Edit menu, for OS recognition; the focused field owns the keys).
        EditSelectAll,
        /// Move the Skills page selection up (↑).
        SkillsUp,
        /// Move the Skills page selection down (↓).
        SkillsDown,
        /// Flip the selected skill on or off (Space).
        SkillsToggle,
        /// Focus the Skills page detail pane (Enter).
        SkillsEnter,
        /// Focus the Skills page search field (⌘F).
        SkillsFind,
        /// Leave the Skills page (Escape).
        SkillsClose,
        /// Focus the Settings Shortcuts search field (⌘F on the page).
        SettingsFind,
        /// Open the find bar over the open transcript (⌘F in Sessions).
        FindInTranscript,
        /// The transcript find's next match (⌘G).
        FindNextInTranscript,
        /// The transcript find's previous match (⇧⌘G).
        FindPrevInTranscript,
    ]
);

/// The key context the Settings page wears, so ⌘F reaches the Shortcuts
/// search field instead of the composer's (B11).
pub(crate) const SETTINGS_CONTEXT: &str = "HarnessSettings";

/// The key context the sidebar's inline rename field wears, so Enter commits
/// the name instead of reaching the composer's send.
pub(crate) const RENAME_CONTEXT: &str = "BaazRename";

/// The launch-failure screen's stderr block: its widest measure.
const LAUNCH_STDERR_MAX_W: f32 = 640.0;

/// What the host hands the shell's chrome row (see `Harness::render_bar_chrome`).
pub(crate) struct BarChrome {
    pub(crate) lead: AnyElement,
    pub(crate) switch: Option<AnyElement>,
    pub(crate) title: Option<AnyElement>,
    pub(crate) right: Option<AnyElement>,
    /// A-013: held at the window's right edge over both headers
    /// ([`aui::shell::AppShell::header_end`]).
    pub(crate) end: Option<AnyElement>,
}

/// The context the composer holder wears, so Enter reaches [`SendTurn`] instead
/// of the textarea. Shift+Enter matches no binding and falls through to the
/// editor as a newline, which is exactly the behaviour §3.9 asks for.
///
/// Three more identifiers join it as the frame's state changes, and they are
/// what lets one key mean two things without either meaning being guessed at:
/// `menu` while a popover is open (↑/↓/↩ drive the list), and `histup` /
/// `histdown` while the caret is on the draft's first or last line (↑/↓ walk
/// the prompt history). With none of them set, the arrow keys belong to the
/// editor, where they always did.
pub(crate) const COMPOSER_CONTEXT: &str = "BaazComposer";

/// The predicate the palette's arrow keys bind in: a menu scrim above a text
/// field. The palette scrim wears [`aui::keys::MENU_CONTEXT`] and the query
/// editor wears the input layer's `Input` context, whose own `up`/`down`
/// bindings (caret moves) match deeper than anything on an ancestor — which
/// is why the scrim's `SelectPrev`/`SelectNext` never fired while a query
/// field was focused. A descendant predicate matches at the full depth of
/// the focused field, tying the textarea's own binding; the tie breaks by
/// registration order, and Baaz binds after the libraries (`aui::init`
/// before [`bind_keys`] in `main.rs`), so the palette's binding wins. Only
/// the two arrows are rebound, and only under a menu scrim, so typing —
/// `j`, `k`, every other key — still reaches the field untouched.
pub(crate) const PALETTE_QUERY_CONTEXT: &str = "AuiMenu > Input";

/// The context the terminal dock wears (`docs/14-terminal.md:192`). The grid
/// runs under it: every key reaches the pty except ⌃`, ⌘K, ⌘B, ⌘W, ⌘Q, ⌘N
/// (bound above the grid, at the root) and ⌘C with a selection (which the
/// grid copies itself). The `NoAction` bindings in [`bind_keys`] keep the
/// composer's Enter, paste and history keys — and the turn's ⌃C — from
/// firing while the dock holds the keyboard: `BaazTerminal` hangs deeper in
/// the tree than they do, so it wins, and `NoAction` consumes the keystroke
/// without an action, which hands it to the grid's own key handler.
pub(crate) const TERMINAL_CONTEXT: &str = "BaazTerminal";

/// The context the window wears while in Browse mode (B2a-H3): the tab
/// shortcuts (⌘W to close a tab, ⌘⇧T to reopen, ⌘1–⌘9 to select, ⌥⌘↑/↓
/// to move) bind here, so Sessions mode keeps ⌘T unbound and ⌘W closing
/// the window. Worn on a wrapper around the window body while
/// [`layout::Mode::Browse`] is current (see `render`), never in Sessions.
pub(crate) const BROWSE_CONTEXT: &str = "BaazBrowse";
/// The transcript find's keys (⌘F, ⌘G, ⇧⌘G): the root node
/// outside Browse, whose root wears [`BROWSE_CONTEXT`] too — so Browse keeps
/// its own ⌘F — while Settings' and Skills' ⌘F bind on deeper nodes and win
/// wherever they hold focus.
pub(crate) const SESSIONS_ROOT_CONTEXT: &str = "AuiRoot && !BaazBrowse";
/// The root node's contexts in Browse: `AuiRoot` and [`BROWSE_CONTEXT`] on one
/// node (pinned against `aui::keys::ROOT_CONTEXT` by a test).
pub(crate) const BROWSE_ROOT_CONTEXT: &str = "AuiRoot BaazBrowse";

/// How long an Undo toast (an archive, a "Clear empty", an import) stays honest.
const UNDO_WINDOW: std::time::Duration = std::time::Duration::from_secs(8);
/// How far above dead centre a hero column sits, in points.
///
/// A column centred exactly in the pane reads low: the eye puts the optical
/// centre above the geometric one, and the sidebar and composer give the
/// window weight at the bottom already. Applied as bottom padding, so the
/// column still centres — just in a slightly shorter box.
pub(crate) const HERO_LIFT: f32 = 48.0;
/// How many rows the palette lists. The sidebar's search is the way through a
/// longer list; this is the way back to something recent.
pub(crate) const PALETTE_ROWS: usize = 12;
/// How many sessions one refresh will spend a `session/read` on. A workspace
/// with two hundred untitled sessions should not open two hundred reads on the
/// first frame; the rest are picked up by the next refresh.
const MAX_TITLE_READS: usize = 12;

/// Binds Baaz's own keys on top of the library's.
///
/// `aui::init` has already bound ⌘B, ⌘K, ⌘\\, Escape, Tab and the approval
/// triad; these are the ones only this app knows about. The window keys live
/// here too, so the native menu bar ([`set_menus`]) can show their shortcuts:
/// macOS reads each item's shortcut from the keymap.
///
/// The bindings themselves live in one table, [`crate::keymap::KEYMAP`];
/// this installs what [`crate::keymap::load`] returns: the table first, the
/// person's `keymap.json` second, so a binding written in the file wins by
/// gpui's existing depth-then-order rule.
///
/// The load is one best-effort file read: at startup before any window
/// opens, after a Settings › Shortcuts edit, and when the window regains
/// focus with the file changed since this last ran (a hand edit through
/// "Open keymap") — one small file, read once per change. A refused user entry is
/// logged and returned so the window can show it.
pub fn bind_keys(cx: &mut App) -> Vec<String> {
    let loaded = crate::keymap::load();
    crate::keymap::note_installed();
    for warning in &loaded.warnings {
        crate::baaz_log!("{warning}");
    }
    // The Chromium key router reads this snapshot, not gpui state — refresh
    // it on every (re)install so a rebinding moves the claimed keys too.
    crate::keymap::refresh_claimed_keys(&loaded.bindings);
    cx.bind_keys(loaded.bindings);
    loaded.warnings
}

fn window_harnesses(cx: &mut App) -> Vec<Entity<Harness>> {
    cx.windows().into_iter().filter_map(|window| {
        window.downcast::<Root>()?.update(cx, |root, _, _| {
            root.view().clone().downcast::<Harness>().ok()
        }).ok().flatten()
    }).collect()
}

/// Land the queued provider records and debounced pane state.
fn flush_stores() {
    crate::provider_sessions::flush();
    crate::sessions::flush();
}

/// Close and red-dot hide share the same persistence and probe cleanup.
pub(crate) fn hide_window(cx: &mut App) {
    crate::tier::cleanup_probes_for_close();
    flush_stores();
    cx.hide();
}

/// Preserve active work before ending lanes. The application quit hook
/// owns this ordering for menu, Dock, signal and confirmed quits.
pub(crate) fn quit_sequence(cx: &mut App) {
    let harnesses = window_harnesses(cx);
    for harness in &harnesses {
        harness.update(cx, |this, cx| {
            this.save_goals_at_quit(cx);
            this.keep_drafts_at_quit(cx);
        });
    }
    for harness in &harnesses {
        harness.update(cx, |this, cx| {
            this.shutdown_provider_views(cx);
            this.browser.update(cx, |browser, cx| {
                // The Peek owns a page outside the tab model. Close it
                // while Chromium still runs.
                browser.close_peek(cx);
                browser.flush_at_quit(cx);
            });
        });
    }
    flush_stores();
    crate::layout::Layout::save(cx);
    baaz_core::store::flush_all();
    crate::terminal::host::finish_closing();
    for harness in harnesses {
        harness.read(cx).terminal_service.shut_down();
    }
    baaz_core::db::mark_clean_exit();
}

/// The native menu bar.
///
/// Called once, after [`bind_keys`]: macOS reads each item's shortcut from
/// the keymap, so an action without a binding shows no shortcut. File, View
/// and Window reuse the actions (and bindings) the app already handles; the
/// Edit items carry [`gpui::OsAction`] for OS recognition but no bindings —
/// rebinding ⌘X/⌘C/⌘V/⌘A/⌘Z globally would steal them from the focused field,
/// which owns editing (docs/08-keymap.md).
pub fn set_menus(cx: &mut App) {
    cx.on_action(|_: &CloseWindow, cx: &mut App| {
        crate::baaz_log!("CloseWindow");
        cx.defer(hide_window);
    });
    cx.on_action(|_: &QuitApp, cx: &mut App| {
        crate::baaz_log!("QuitApp (global)");
        // Menu dispatch may still hold the window. Ask once it's free so
        // the running-command confirm can still cancel the quit.
        cx.defer(|cx| {
            if !window_harnesses(cx).into_iter().any(|harness| harness.update(cx, Harness::maybe_confirm_quit)) {
                cx.quit();
            }
        });
    });
    cx.set_menus([
        gpui::Menu::new("Baaz").items([
            gpui::MenuItem::action("About Baaz", ShowAbout),
            gpui::MenuItem::separator(),
            gpui::MenuItem::os_submenu("Services", gpui::SystemMenuType::Services),
            gpui::MenuItem::separator(),
            gpui::MenuItem::action("Quit Baaz", QuitApp),
        ]),
        gpui::Menu::new("File").items([
            gpui::MenuItem::action("Add Project…", AddProject),
            gpui::MenuItem::action("New Session", NewSession),
            gpui::MenuItem::action("Settings…", OpenSettings),
            gpui::MenuItem::action("Close Window", CloseWindow),
        ]),
        gpui::Menu::new("Edit").items([
            gpui::MenuItem::os_action("Undo", EditUndo, gpui::OsAction::Undo),
            gpui::MenuItem::os_action("Redo", EditRedo, gpui::OsAction::Redo),
            gpui::MenuItem::separator(),
            gpui::MenuItem::os_action("Cut", EditCut, gpui::OsAction::Cut),
            gpui::MenuItem::os_action("Copy", EditCopy, gpui::OsAction::Copy),
            gpui::MenuItem::os_action("Paste", EditPaste, gpui::OsAction::Paste),
            gpui::MenuItem::os_action("Select All", EditSelectAll, gpui::OsAction::SelectAll),
        ]),
        gpui::Menu::new("View").items([
            gpui::MenuItem::action("Toggle Sidebar", ToggleSidebar),
            // One item toggles both ways (native menus are static, so it
            // cannot rename itself to "Sessions" in Browse); the ⌥⌘B
            // shortcut reads off the keymap.
            gpui::MenuItem::action("Browse", ToggleBrowseMode),
            gpui::MenuItem::action("Command Palette\u{2026}", TogglePalette),
            gpui::MenuItem::action("Find in Sessions", FocusSearch),
            gpui::MenuItem::separator(),
            gpui::MenuItem::action("Toggle Theme", ToggleTheme),
        ]),
        gpui::Menu::new("Window").items([
            gpui::MenuItem::action("Minimize", MinimizeWindow),
            gpui::MenuItem::action("Zoom", ZoomWindow),
        ]),
        gpui::Menu::new("Help").items([
            gpui::MenuItem::action("Baaz Documentation", ShowDocs),
            gpui::MenuItem::action("Show Logs", ShowLogs),
        ]),
    ]);
}

pub(crate) mod agent_window;
mod browser_chat;
mod registry;
#[cfg(test)]
pub(crate) use registry::SessionRegistry;
pub(crate) mod browser_handoff;
#[cfg(feature = "probe")]
mod capture_boot;
mod find;
mod hub_link;
pub(crate) mod sessions;
mod list;
pub(crate) use list::Leave;
mod mode_context;
mod region_wiring;
mod row_menu;
mod sidebar_host;
mod titles;
mod terminal_boot;
mod window_sync;

/// What one toast's Undo restores: one "Clear empty" is a batch of
/// everything it hid, and one archive (its confirm, or `/archive`) is a
/// batch of one archived session. An import run is a batch of
/// the records it added, named by its journal run id. An undone turn or a
/// reverted file is its session's action, by number.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum UndoBatch {
    Hidden(Vec<String>),
    Archived(Vec<String>),
    Imported(String),
    /// An undone turn or a reverted file: the session and
    /// the action's number.
    Files { session_id: String, n: u64 },
}

pub(crate) use baaz_core::lifecycle::{LaunchFailure, ProviderOpenRetry};

/// A provider open that failed on the background turn, with what the
/// child said on stderr before it went: the adapter is gone by the time the
/// failure lands, so its tail travels with the error.
pub(crate) struct OpenFailed {
    /// The open's refusal.
    pub error: provider::ProviderError,
    /// The child's last stderr lines.
    pub stderr: Vec<String>,
}

impl From<provider::ProviderError> for OpenFailed {
    fn from(error: provider::ProviderError) -> Self {
        Self { error, stderr: Vec::new() }
    }
}

impl std::fmt::Display for OpenFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(f)
    }
}

/// The lease notice: another window holds this session, so this one is
/// read-only until it lets go.
pub(crate) const LEASE_NOTICE: &str =
    "This session is open in another window. Close it there, or start a new session.";

/// The whole application.
pub struct Harness {
    pub(crate) args: Args,
    /// The window's provider registry: every adapter's factory, the slot
    /// of the child a shared-child provider's lanes ride, and how this run
    /// opens lanes (the production factories spawn the real CLI; a scripted
    /// run and tests register stand-ins). Opens never run on the UI thread
    /// — the open path runs them on the background executor, where
    /// connecting and `OpenSession` may block.
    pub(crate) providers: crate::providers::Registry,
    pub(crate) hub: Entity<hub_link::HubLink>,
    pub(crate) auth: Auth,
    pub(crate) login: Entity<Login>,
    /// The window's provider facts: the statuses, the quiet
    /// sign-out banners, the cards waiting on a press and the Codex sign-in
    /// flow, owned once and read (or observed) by every surface that shows
    /// them ([`crate::provider_model`]).
    pub(crate) provider_model: Entity<crate::provider_model::ProviderStatusModel>,
    /// The first-run Connect your providers screen (Y5): a region entity
    /// that owns whether it stands and its footer menu (`connect.rs`).
    pub(crate) connect_screen: Entity<crate::connect::ConnectScreen>,
    /// The setup sheet (D5 B2): an entity that owns the open sheet, its
    /// terminals and their focus (`setup.rs`).
    pub(crate) setup: Entity<crate::setup::SetupHost>,
    /// The session list: the joined rows, the stores they are
    /// joined from (index, overrides, provider records, projects,
    /// branches), the list filters, the title bookkeeping and the caches
    /// derived from them, as one model entity. A change notifies the list,
    /// never the root; the sidebar pane observes it
    /// ([`crate::session_list::SessionList`]).
    pub(crate) session_list: Entity<crate::session_list::SessionList>,
    pub(crate) active: Option<Entity<SessionView>>,
    /// Opening, switching to and replacing sessions, and the drafts
    /// with no row yet: the state machine [`sessions`] drives.
    pub(crate) open_state: sessions::OpenState,
    /// The handoff runs, the destination open in flight and the
    /// confirm dialog (H2).
    pub(crate) handoff_state: sessions::HandoffState,
    /// The sidebar column as its own view: it owns its scroll,
    /// hover, reveal, wheel and fade, subscribes to the session list and
    /// observes the layout global, and is embedded with gpui's
    /// `.cached(size_full)`, so a clean pane reuses its retained subtree on
    /// a transcript notify. The root pushes only what it alone knows
    /// (`Harness::compose_sidebar`) and maps the pane's
    /// [`crate::sidebar_view::SidebarEvent`]s (`Harness::on_sidebar_event`).
    pub(crate) sidebar_pane: Entity<SidebarPane>,
    /// Every live view besides `active`: the parked MRU (switching away
    /// parks a view with its fold, scroll position and draft; reopening
    /// shows it at once), the browser chat the line and the card show, and one event subscription per live view. Every
    /// enumeration of views goes through it.
    pub(crate) registry: registry::SessionRegistry,
    /// Everything that floats: the overlay stack (dialog, palette, menus,
    /// popovers, sheets, renames — [`crate::overlay_stack`]) and the toasts.
    /// One entity, shared with the views that draw an entry (the session
    /// view's composer menus, the right pane's, the Browse view's).
    pub(crate) overlays: Entity<Overlays>,
    /// The right pane: its cache, refresh, watch, divider,
    /// focus, menus and drafts live on the entity; the root composes its
    /// view, seats its tab row in Browse, and maps its events
    /// ([`crate::right_pane::RightPaneEvent`]).
    pub(crate) right_pane: Entity<crate::right_pane::RightPane>,
    /// Browse mode and the browser pane, one region entity: the
    /// tab model and one live `WebviewState` per tab (each observed: the
    /// page reconcile runs on its changes), the Field (omnibox) and find
    /// inputs, the Browse sidebar's menus and drags, the overlay windows
    /// over the native page, the agent window, `browser.db` behind its
    /// service and the one owner of what covers the native page
    /// ([`crate::browser::BrowserView`]). It asks the root through
    /// [`crate::browser::BrowserEvent`]s (`Harness::on_browser_event`).
    pub(crate) browser: Entity<crate::browser::BrowserView>,
    /// The capture hooks a `--screenshot` wait reads out of this window and
    /// the `--steps` runner sets (see [`crate::runtime::CaptureToken`]),
    /// the `sidebar-peek` hold among them. Handed to every session view this
    /// window opens and to `capture_and_quit`, so a second window would wait
    /// on its own. Empty without the `probe` feature.
    pub(crate) capture: CaptureToken,
    /// P7 import: the cached scan plan, the open sheet, the run in
    /// flight and the journal Undo reads ([`crate::import_ui`]).
    pub(crate) import: crate::import_ui::ImportUi,
    /// The current project: the open session's project, else the last used.
    pub(crate) current_project: Option<String>,
    /// The window's lifecycle off the frame: its handle, the
    /// queued settle and floats passes, the composer's one-shot focus and
    /// the observations that drive them ([`window_sync::WindowSync`]).
    pub(crate) window_sync: window_sync::WindowSync,
    /// The terminal dock under the composer: its tabs (keyed by project
    /// root, D43), focus, resize drag and bridge providers
    /// ([`terminal::TerminalDock`]).
    pub(crate) terminal_dock: Entity<terminal::TerminalDock>,
    /// The agent's tools over the unix socket (D46): sessions the
    /// app registers may list, open, run, read, screen, send and close
    /// these tabs. Dropped (and its socket removed) on quit.
    pub(crate) terminal_service: TerminalService,
    /// The Settings page (`Route::Settings`, B11): a region entity that
    /// owns its route, search, focus, Shortcuts rows and recording, and its
    /// pages' menus and folds (`settings.rs`).
    pub(crate) settings_page: Entity<crate::settings::SettingsPage>,
    /// The Skills page (docs/15-skills.md §4): a region entity that owns its
    /// open flag, catalog, filter, search, selection, dialogs and CLI calls
    /// (`skills_page.rs`).
    pub(crate) skills_page: Entity<crate::skills_page::SkillsPage>,
    pub(crate) tasks: Vec<Task<()>>,
}

impl WireCall for Harness {
    fn wire_tasks(&mut self) -> &mut Vec<Task<()>> {
        &mut self.tasks
    }
}

impl Harness {
    /// Boot: read `auth.json`, then connect and finish the probe.
    pub fn new(args: Args, capture: CaptureToken, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::log::boot_mark("harness-new-start");
        // The window's thread: from here on, SQLite on it outside a worker
        // job fails the `check_off_ui` assert (tests, debug builds).
        crate::db::mark_ui_thread();
        // A click on a notification opens its session, and the
        // first attention look (the Dock badge) runs once construction is
        // over — whichever of the boot paths below returns, scripted
        // fixture and replay windows included, which raise no event.
        Self::on_notification_click(cx);
        let first_look = cx.entity().downgrade();
        cx.defer(move |cx| {
            if let Some(harness) = first_look.upgrade() {
                harness.update(cx, |harness, cx| harness.check_attention(cx));
            }
        });
        // The session list, and the sidebar column over it: the pane holds
        // the list and the rename field, never this entity.
        // The divider's last settled x, or the default for a fresh store.
        // Window preferences live in one gpui global (`layout.json`), read
        // once here when `main` has not already: a test window boots it.
        layout::Layout::init(cx);
        let restored = layout::sidebar_width(layout::Layout::get(cx));
        let session_list = cx.new(|_| crate::session_list::SessionList::new());
        let sidebar_pane = cx.new(|cx| SidebarPane::for_window(session_list.clone(), restored, window, cx));
        // The API-key field: masked, with the capture-safe placeholder. Enter
        // inside it submits (single-line inputs always emit `PressEnter`).
        let api_key = cx.new(|cx| InputState::new(window, cx).masked(true).placeholder("Paste your key"));
        // The right divider's last settled width, or the default: the pane
        // starts there, sharing the window's floating layer for its toasts.
        let search = cx.new(|cx| crate::search_palette::SearchPalette::new(window, cx));
        let overlays = cx.new(|_| Overlays::with_search(search.clone()));
        let right_restored = layout::right_width(layout::Layout::get(cx));
        // The terminal's tabs: the dock draws them, the service serves the
        // agent's tools over them, and the pane's Tasks screen lists what the
        // agent started there.
        let terminal_host = cx.new(|_| TerminalHost::new());
        // The dock draws the same tabs the service serves, and shares the
        // window's floating layer for its toasts. The pane is given it too:
        // its Terminal view is the dock's own body.
        let terminal_dock = cx.new(|cx| terminal::TerminalDock::new(terminal_host.clone(), overlays.clone(), cx));
        let right_pane = cx.new(|cx| crate::right_pane::RightPane::new(right_restored, overlays.clone(), terminal_host.clone(), terminal_dock.clone(), cx));
        // The Skills page, closed: it lists for the launch workspace until
        // the root pushes the current project.
        // It also holds where new sessions start: `--provider`, else the
        // stored pick while it can start one, else the first that can run
        // in the one provider order — following the statuses until the person picks.
        let explicit = args.provider_explicit.then(|| args.provider.clone());
        let provider_model = cx.new(|cx| {
            let model = crate::provider_model::ProviderStatusModel::new(overlays.clone(), explicit);
            crate::skills_page::note_statuses(&model.statuses, cx);
            model
        });
        let connect_screen = cx.new(|cx| crate::connect::ConnectScreen::new(provider_model.clone(), overlays.clone(), cx));
        let setup = cx.new(|cx| crate::setup::SetupHost::new(provider_model.clone(), overlays.clone(), cx));
        let settings_page = cx.new(|cx| crate::settings::SettingsPage::new(provider_model.clone(), overlays.clone(), window, cx));
        let skills_page = {
            let program = args.program.clone();
            let root = args.workspace.to_string_lossy().into_owned();
            let overlays = overlays.clone();
            cx.new(|cx| crate::skills_page::SkillsPage::new(program, root, overlays, window, cx))
        };
        // The backend new sessions start on: an explicit `--provider` or
        // `BAAZ_PROVIDER` names this run; otherwise the last pick the
        // person made, kept in the store across relaunches; otherwise the
        // command-line default.
        // The terminal service binds before the first frame: its socket is
        // how the agent's routes reach the tabs, and a relay started
        // beside the app must find it already listening.
        // Tests isolate the socket per Harness (a unique short dir plus a
        // unique fake pid): no two Harnesses in one test process share a
        // name, so none races for ownership.
        let terminal_service = match args.terminal_socket_dir.clone() {
            Some(dir) => TerminalService::start_at(
                terminal_host.clone(),
                &dir,
                crate::terminal::service::next_isolated_pid(),
            ),
            None => TerminalService::start(terminal_host.clone(), &crate::store::support_dir()),
        };
        // Where this window's agent tools listen: the relay T2 spawns is
        // pointed at exactly this path, so a second window keeping another
        // window's name shows up here rather than as a silent misroute.
        crate::baaz_log!("terminal service socket: {}", terminal_service.socket_path().display());
        let harness = cx.weak_entity();
        let browser = cx.new(|cx| {
            crate::browser::BrowserView::new(overlays.clone(), std::rc::Rc::new(move |intent, window, cx| {
                let _ = harness.update(cx, |this, cx| this.on_browse_intent(intent, window, cx));
            }), cx)
        });
        // The runtime's provider source, made concrete for this window.
        let providers = crate::providers::Registry::for_window(
            crate::runtime::lanes_for(crate::runtime::Lanes::scripted_if(args.offline || args.replay.is_some())),
            terminal_service.socket_path().to_path_buf(),
        );
        let hub = cx.new(|_| hub_link::HubLink::new(providers.clone(), terminal_service.socket_path().to_path_buf()));
        let focus_root = cx.focus_handle();
        let mut this = Self {
            args,
            providers,
            hub,
            auth: Auth::Probing,
            login: cx.new(|_| Login::new(api_key.clone())),
            provider_model,
            connect_screen,
            setup,
            session_list,
            active: None,
            open_state: sessions::OpenState::default(),
            handoff_state: sessions::HandoffState::default(),
            sidebar_pane,
            registry: registry::SessionRegistry::default(),
            overlays,
            right_pane,
            browser,
            capture,
            import: crate::import_ui::ImportUi::boot(),
            current_project: None,
            terminal_dock,
            terminal_service,
            settings_page,
            skills_page,
            tasks: Vec::new(),
            window_sync: window_sync::WindowSync::new(focus_root),
        };
        // Every window preference lives in the layout global: a
        // change from anywhere — a Settings switch, a menu, a step, the
        // terminal hook — redraws the window, with no notify at the write.
        cx.observe_global::<layout::LayoutStore>(|_, cx| cx.notify()).detach();
        // Settings › Appearance › System follows macOS: an appearance
        // change repaints while the stored choice is System (a Light or
        // Dark choice ignores it). Detached: it lives as long as the window.
        cx.observe_window_appearance(window, |this, window, cx| {
            if crate::layout::Layout::get(cx).theme == layout::ThemePref::System {
                this.apply_theme_pref(Some(window), cx);
            }
        })
        .detach();
        // A float waits while Baaz is in the background (sync_overlay): the
        // window coming back to the front brings it up to date.
        cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                this.sync_floats(window, cx);
            }
        })
        .detach();
        // Booting into Browse stands its right pane closed, like a switch.
        let browse = layout::Layout::get(cx).mode == layout::Mode::Browse;
        if browse {
            layout::Layout::stage(cx, layout::Layout::enter_browse);
        }
        // The CEF claim check's live-mode flag starts where the window
        // starts; every switch after this rides `set_mode`.
        crate::keymap::set_claim_live_browse(browse);
        this.tasks.push(this.terminal_service.attach(cx));
        this.listen_for_window_news(cx);
        this.subscribe_to_hub(cx);
        this.subscribe_to_regions(&search, &api_key, window, cx);
        // A damaged store was set aside while booting, or a background write
        // fails later: one toast each. The wake channel
        // is closed in tests, like the status wake: those call
        // `raise_store_problems` themselves.
        if !cfg!(all(test, feature = "probe")) {
            this.raise_store_problems(cx);
        }
        let store_wake = if cfg!(all(test, feature = "probe")) {
            futures::channel::mpsc::unbounded().1
        } else {
            crate::store::problem_wake()
        };
        this.tasks.push(window_sync::listen(store_wake, window_sync::Delivery::Coalesce, Self::raise_store_problems, cx));
        // A restart mid-flight still hides every side session: the persisted
        // `side_session` flags rejoin the in-memory record at boot.
        this.session_list.update(cx, |list, _| {
            list.side_sessions =
                list.overrides.iter().filter(|(_, meta)| meta.side_session).map(|(id, _)| id.clone()).collect();
        });
        // Before anything reads it: "New session" with no project starts
        // here, and on a first launch that click comes before the person has
        // adopted anything at all.
        projects::ensure_default_workspace();
        this.boot_projects(cx);
        // `--tier` is a scripted answer to a probe that has not been run, and
        // it applies to every mode — including `--replay`, which is how the
        // banner is captured for nothing.
        this.provider_model.update(cx, |model, _| model.tier = this.args.tier.clone());
        // The window's lifecycle runs from its causes, never from a frame
        // : the settle, the floats, the title, focus, activation.
        this.install_window_sync(window, cx);
        // this run's start, which tells a goal an earlier run
        // left from one this run sets.
        crate::goals::note_boot();
        // tasks left mid-flight by the last run are carried on
        // once the window has its sessions (a short wait for the boot's own
        // opens; never in a capture or a test that drives it itself).
        if !cfg!(all(test, feature = "probe")) {
            // branches and workers nest under their sources
            // again, at once: later, the rows would move under the pointer.
            this.load_branches(cx);
            this.tasks.push(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(std::time::Duration::from_secs(3)).await;
                let _ = this.update(cx, |this, cx| {
                    this.reconcile_tasks_on_open(cx);
                    // goals the last run left running.
                    this.resume_goals_on_open(cx);
                });
            }));
            this.start_window_tick(cx);
        }
        #[cfg(feature = "probe")]
        if this.capture_boot(window, cx) {
            return this;
        }
        // The launch decision from stored facts only: a first run shows the
        // Connect your providers screen; every other launch renders the
        // shell at once from the cached statuses. Muse's `account/read`
        // still reports (and refreshes Muse's row), but never gates the
        // window.
        let first_run = crate::connect::decide_launch(crate::provider_status::first_run_at_boot())
            == crate::connect::LaunchDecision::Connect;
        if first_run {
            this.connect_screen.update(cx, |screen, _| screen.show_first_run());
        }
        // The first-run connect screen offers the import once a
        // provider is Connected; its counts come from a background scan.
        this.import.first_run = first_run;
        if first_run {
            this.refresh_import_scan(cx);
        }
        // Muse is one provider among three (docs/50 P1): it starts only when
        // the person has it on and it was not found missing. Otherwise the
        // shell settles on the local and provider records at once.
        if crate::provider_status::muse_wanted() {
            this.connect(cx);
        } else {
            this.muse_unavailable(crate::connect::shared_off(), cx);
        }
        this.load_index(cx);
        // Every live worktree's branch and variables, read once off the UI
        // thread, so the rows and the header name a worktree session's
        // branch without a database read on a frame.
        if !crate::runtime::state_isolated() {
            let state_dir = crate::store::support_dir();
            this.wire_call_in(cx, move || baaz_core::worktrees::remember_all(&state_dir), |this, known, _, cx| {
                if known > 0 {
                    this.invalidate_list(cx);
                }
            });
        }
        // Only when a project is current. With none — a first launch, or no
        // adopted project available — `workspace()` falls back to the
        // Unfiled workspace, which holds nothing worth priming a picker with. Adopting
        // a project, or starting a session in a folder, loads them then.
        if this.current_project.is_some() {
            this.load_menu_sources(std::path::PathBuf::from(this.workspace(cx)), cx);
        }
        let harness = cx.entity();
        cx.defer(move |cx| {
            harness.update(cx, |harness, cx| {
                // Baaz quit unexpectedly last time: say so once (9.5).
                harness.check_last_crash(cx);
                // An update set the earlier state aside: say so once and
                // offer it back (A-069).
                harness.check_kept_state(cx);
            });
        });
        crate::log::boot_mark("harness-new-done");
        this
    }

    /// The workspace path as the wire and the header want it: the current
    /// project's root, else where an Unfiled session starts — never the
    /// launch directory unasked (A-004).
    pub(crate) fn workspace(&self, cx: &gpui::App) -> String {
        self.current_project(cx)
            .map(|p| p.root.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.unfiled_workspace())
    }

    /// Where a session that belongs to no project starts, on every
    /// provider: the folder `--workspace` named, else the default
    /// workspace (`~/baaz-sessions`) — never the launch directory, which is
    /// `/` from Finder.
    pub(crate) fn unfiled_workspace(&self) -> String {
        if self.args.workspace_explicit {
            return self.args.workspace.to_string_lossy().into_owned();
        }
        projects::default_workspace().to_string_lossy().into_owned()
    }

    /// The current project's id, when one is current.
    pub(crate) fn current_project_id(&self) -> Option<String> {
        self.current_project.clone()
    }

    /// The current project: the open session's project, else the last used —
    /// else the most recently opened adoption whose root is on disk. A
    /// missing root is never current, but stays adopted.
    pub(crate) fn current_project<'a>(&self, cx: &'a gpui::App) -> Option<&'a Project> {
        self.current_project
            .as_deref()
            .and_then(|id| self.session_list.read(cx).projects.find_available(id))
            .or_else(|| self.session_list.read(cx).projects.most_recent_available())
    }

    /// The header and window title for a chain head: the collapsed view
    /// row's label — the same one the sidebar's one row wears — so header
    /// and row can never disagree (Y2a3). Falls back to the stored row's
    /// title ladder when the head is filtered out of the view.
    pub(crate) fn collapsed_head_label(&self, head: &str, cx: &gpui::App) -> Option<String> {
        // One row-line, cut where the row would truncate it anyway: a pasted
        // brief as the derived title can never fill the whole header, and
        // the row and the header read the same words.
        if let Some(entry) = self.visible_sessions(cx).iter().find(|e| e.id == head) {
            let pending = entry.title_pending || self.session_list.read(cx).titles_pending.contains(&entry.id);
            return Some(crate::sidebar::one_line(crate::sidebar::display_label(
                &entry.label,
                pending,
            )));
        }
        self.session_list.read(cx).sessions.iter().find(|e| e.id == head).map(|e| {
            let pending = e.title_pending || self.session_list.read(cx).titles_pending.contains(&e.id);
            let text = if !e.named {
                sidebar::handoff_title_of(head, &self.session_list.read(cx).overrides)
                    .map(|t| sidebar::one_line(&t))
                    .unwrap_or_else(|| e.label.clone())
            } else {
                e.label.clone()
            };
            crate::sidebar::one_line(crate::sidebar::display_label(&text, pending))
        })
    }

    /// What the window's own title bar says: the open session against its
    /// project, the project alone, or the app name with no project at all.
    fn window_title(&self, cx: &gpui::App) -> String {
        let session = self.active.as_ref().map(|a| a.read(cx).rt(cx).session_id.clone());
        // One identity per chain: the raw view id resolves to its head,
        // and the collapsed view row — the same label the sidebar's one
        // row wears — names the window (Y2a, Y2a3).
        let label = session.and_then(|id| self.collapsed_head_label(&self.chain_head(&id, cx), cx));
        match self.current_project(cx) {
            Some(project) => match label {
                Some(label) => format!("{label} \u{2014} {}", project.name),
                None => project.name.clone(),
            },
            None => "Baaz".to_owned(),
        }
    }

    /// The current project's name, which is what the header and the empty
    /// state show — or the app name when no project is current.
    fn workspace_name(&self, cx: &gpui::App) -> String {
        self.current_project(cx).map(|p| p.name.clone()).unwrap_or_else(|| "Baaz".to_owned())
    }

    /// Read the projects store and settle the current project (decision D39):
    /// an explicit `--workspace` wins and is adopted if new; a scripted run's
    /// launch directory keeps today's semantics by the same rule; else the
    /// stored current project if it still exists; else the most recently
    /// opened adoption; else no project, and the hero and the first-run
    /// sheet own the empty state. The launch directory is never adopted
    /// unasked (A-004). The file is written when anything above changed it.
    pub(super) fn boot_projects(&mut self, cx: &mut gpui::App) {
        // `--no-project` boots the hero: nothing adopted, nothing current.
        if self.args.no_project {
            self.session_list.update(cx, |list, _| list.projects = Projects::default());
            self.current_project = None;
            return;
        }
        self.session_list.update(cx, |list, _| list.projects = projects::read());
        let scripted = crate::runtime::adopt_launch_project(self.args.scripted_project_boot());
        let mut dirty = false;
        // A scripted run adopts where it was launched, so a capture works in
        // the checkout it was started from. It is still subject to D39: a
        // bundle opened from Finder starts at `/`, and adopting that would
        // both contradict the rule below and write a junk project. An
        // explicit `--workspace` is explicit intent and wins either way.
        let launch_adoptable = projects::is_workspace_root(&self.args.workspace);
        if self.args.workspace_explicit || (scripted && launch_adoptable) {
            let workspace = self.args.workspace.clone();
            let id = self.session_list.update(cx, |list, _| list.projects.add(&workspace).id.clone());
            self.session_list.update(cx, |list, _| list.projects.touch(&id));
            if self.session_list.read(cx).projects.current.as_deref() != Some(id.as_str()) {
                self.session_list.update(cx, |list, _| list.projects.current = Some(id));
            }
            dirty = true;
        } else if self.session_list.read(cx).projects.current.as_deref().is_some_and(|id| self.session_list.read(cx).projects.find_available(id).is_some()) {
            // The stored current project still exists on disk: keep it, untouched.
            // A missing root is not current (it stays adopted, and comes back
            // when the path does).
        } else if let Some(recent) = self.session_list.read(cx).projects.most_recent_available().map(|p| p.id.clone()) {
            self.session_list.update(cx, |list, _| list.projects.current = Some(recent));
            dirty = true;
        } else if self.session_list.read(cx).projects.current.is_some() {
            // Nothing adopted is available. The folder Baaz was launched
            // from is never adopted unasked (A-004: a launch from a shell in
            // a checkout added it beside the folder the person chose on
            // "Where will you work?"); the first-run sheet asks instead.
            self.session_list.update(cx, |list, _| list.projects.current = None);
            dirty = true;
        }
        self.current_project = self.session_list.read(cx).projects.current.clone();
        if dirty {
            projects::write(&self.session_list.read(cx).projects);
        }
    }

    // ------------------------------------------------------------ connection

    /// Whether the shell is on screen: not behind the connect screen. What
    /// links from other apps wait for. (The capture-only whole-window login
    /// screen is gone, no launch ever showed it.)
    pub(crate) fn shell_up(&self, cx: &App) -> bool {
        !self.connect_open(cx)
    }

    // ---------------------------------------------------------------- render

    /// The sidebar's collapse toggle (⌘B): the rail is the column at zero
    /// width. One state for both modes.
    pub(crate) fn toggle_sidebar(&mut self, cx: &mut Context<Self>) {
        layout::Layout::update(cx, |layout| layout.sidebar_open = !layout.sidebar_open);
        // A Browse menu hangs off a sidebar row or the page controls: with
        // the sidebar gone it pointed at nothing (seen, the
        // page menu stayed where the sidebar had been).
        self.close_browse_menu(cx);
    }

    /// Trust `session_id` for the terminal service (D53): the app opened
    /// this session, so its agent routes may drive the project's tabs.
    /// Called wherever a session becomes current; the provider lanes join
    /// in T2, which owns their open paths — and their closes, which is
    /// where the matching unregister will live. No session-close path runs
    /// in T1b's scope (hide/archive/undo all close views outside it), so an
    /// unregister here would be dead code; until T2 the registry lives as
    /// long as the window, and the socket's removal on quit ends it.
    pub(crate) fn register_terminal_session(
        &mut self,
        session_id: &str,
        project_root: std::path::PathBuf,
        provider: &str,
        cx: &mut Context<Self>,
    ) {
        // A worktree session's terminal starts with the worktree's
        // variables: learn them off the UI thread now, for the first tab.
        if crate::app::Harness::in_worktree(&project_root.to_string_lossy()) {
            let (state_dir, folder) = (crate::store::support_dir(), project_root.clone());
            cx.background_spawn(async move {
                baaz_core::worktrees::env_for_folder(&state_dir, &folder);
            })
            .detach();
        }
        self.terminal_service.register_session(session_id, project_root);
        self.terminal_dock.update(cx, |dock, _| dock.note_provider(session_id, provider));
    }

    /// One pass of the tool socket's queue ([`TerminalService::drain`]),
    /// each call judged by its session's mode as the session's runtime has
    /// it now.
    pub(crate) fn drain_agent_tools(&self, cx: &mut Context<Self>) {
        let (registry, active) = (&self.registry, self.active.as_ref());
        self.terminal_service.drain(cx, &|cx, session| registry.find_runtime(active, session, cx).map(|runtime| runtime.read(cx).mode()));
    }

    /// The right-pane toggle (⌘⌥B, and the header's PanelRight button):
    /// flips the open state, persists it, notifies, and re-reads the pane's
    /// data off the render path when it ends up open. While the Settings
    /// page stands open this is ignored with no state change (B11b): the
    /// page hides the pane without writing its state, and a toggle would
    /// otherwise flip it — and its per-session record — invisibly.
    pub(crate) fn toggle_right(&mut self, cx: &mut Context<Self>) {
        if self.settings_open(cx) {
            return;
        }
        // A user toggle always animates, even when a restore armed the
        // snap and no frame has consumed it yet.
        self.right_pane.update(cx, |pane, _| pane.snap = false);
        self.overlays.update(cx, |o, cx| { o.close(crate::overlay_stack::LayerKind::PageMenu, cx); });
        crate::layout::Layout::stage(cx, |layout| {
            layout.right_open = !layout.right_open;
            // A pane that opens on the terminal takes it from the dock.
            layout.claim_terminal();
        });
        crate::baaz_log!("toggle right pane: open={}", crate::layout::Layout::get(cx).right_open);
        self.arm_browser_url_focus(cx);
        crate::layout::Layout::save(cx);
        // The webview is prepared here, on the toggle — never as a
        // render side effect — so the opening animation's first frame
        // does not pay the construction cost.
        self.prewarm_browser_if_needed(cx);
        // B7fix2: the real webview rides a deferred task with the window
        // (no-op in tests/captures, or when the click path already built
        // it synchronously below).
        self.defer_browser_prewarm(cx);
        self.save_right_for_active(cx);
        self.refresh_right_now(cx);
    }

    /// Open the right pane on `kind`: records the kind, forces the pane
    /// open, persists, notifies. Task T3 calls this from the ⌘K palette, so
    /// it works with no session open and never touches [`Self::active`].
    /// Calling it with the kind already showing while the pane is open
    /// closes the pane again, the way pressing a menu's own button closes it.
    /// Either way the pane's data is re-read off the render path when it ends
    /// up open. While the Settings page stands open this is ignored with no
    /// state change (B11b), like [`Self::toggle_right`]. Prefer
    /// [`Self::select_right`]: this stays only for the menu-toggle behaviour
    /// its test pins, so it compiles into test builds only.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn show_right(&mut self, kind: layout::RightKind, cx: &mut Context<Self>) {
        if self.settings_open(cx) {
            return;
        }
        // A user pick always animates (see `toggle_right`).
        self.right_pane.update(cx, |pane, _| pane.snap = false);
        if crate::layout::Layout::get(cx).right_open && crate::layout::Layout::get(cx).right_kind == Some(kind) {
            crate::layout::Layout::stage(cx, |layout| layout.right_open = false);
        } else {
            crate::layout::Layout::stage(cx, |layout| layout.open_top(kind));
        }
        crate::baaz_log!("show right pane: {kind:?} open={}", crate::layout::Layout::get(cx).right_open);
        self.arm_browser_url_focus(cx);
        crate::layout::Layout::save(cx);
        // Prepare the webview on the pick, before the pane animates.
        self.prewarm_browser_if_needed(cx);
        // B7fix2: the real webview rides a deferred task with the window.
        self.defer_browser_prewarm(cx);
        self.save_right_for_active(cx);
        self.refresh_right_now(cx);
    }

    /// Open the right pane on `kind` without ever closing it (B8): records
    /// the kind, forces the pane open, persists, notifies, and re-reads the
    /// pane's data off the render path. Asking for the kind already showing
    /// keeps the pane open on that kind — what makes this safe for header
    /// tab clicks, where toggling would punish the active tab. A legacy
    /// `diff`/`git` kind is stored as-is and reads back as the merged
    /// Changes view through [`layout::right_kind`]. Works with no session
    /// open and never touches [`Self::active`]. A view pushed over that
    /// screen (a picture, an outside text copy) is popped (A-029): the pick
    /// is for the screen, and a link reveal lands on it.
    pub(crate) fn select_right(&mut self, kind: layout::RightKind, cx: &mut Context<Self>) {
        // A user pick always animates (see `toggle_right`), and leaves a
        // worker open beside the session.
        self.right_pane.update(cx, |pane, _| {
            pane.snap = false;
            pane.worker = None;
        });
        let screen = right::screen_index(kind);
        self.with_right_pane(cx, |pane, cx| pane.pop_right_view(screen, cx));
        self.overlays.update(cx, |o, cx| { o.close(crate::overlay_stack::LayerKind::PageMenu, cx); });
        self.open_right_on(kind, cx);
        self.arm_browser_url_focus(cx);
    }

    /// The non-toggling open behind [`Self::select_right`] and the agent's
    /// `browser_navigate`: set the kind, force the pane open,
    /// persist, prewarm, save, refresh, notify. Never arms URL focus — the
    /// callers that owe it (a person's own open) arm it themselves, so an
    /// agent navigation never steals the keyboard.
    pub(crate) fn open_right_on(&mut self, kind: layout::RightKind, cx: &mut Context<Self>) {
        // The lower pane closes when the top takes its kind; the terminal
        // moves into the pane when that is what it shows.
        crate::layout::Layout::stage(cx, |layout| layout.open_top(kind));
        crate::baaz_log!("open right pane: {kind:?} open={}", crate::layout::Layout::get(cx).right_open);
        crate::layout::Layout::save(cx);
        // Prepare the webview on the pick, before the pane animates.
        self.prewarm_browser_if_needed(cx);
        // B7fix2: the real webview rides a deferred task with the window.
        self.defer_browser_prewarm(cx);
        self.save_right_for_active(cx);
        self.refresh_right_now(cx);
    }

    /// Arm the URL-field focus the next Browser frame owes (Z7a2): only a
    /// person's own open — a click, the palette, a shortcut — earns it, and
    /// only landing open on Browser. Restores never arm it, so a restored
    /// Browser pane leaves the keyboard where activation put it.
    fn arm_browser_url_focus(&mut self, cx: &mut App) {
        let layout = layout::Layout::get(cx);
        if layout.right_open && layout::right_kind(layout) == layout::RightKind::Browser {
            self.browser.update(cx, |browser, _| browser.browser_url_focus_armed = true);
        }
    }

    /// Persist one session's right-pane state without the session-list
    /// settle (B7): the in-memory override is edited at once, and the
    /// session row's write follows debounced off the UI thread. No
    /// `rejoin`, no `rebuild_search_index` — pane state is not searchable —
    /// and no synchronous store write on the gesture. Callers notify
    /// themselves; this only arms the write.
    pub(crate) fn store_right_state_cheap(
        &mut self,
        session_id: &str,
        state: crate::sessions::RightState,
        cx: &mut Context<Self>,
    ) {
        self.session_list.update(cx, |list, _| list.overrides.entry(session_id.to_owned()).or_default().right = Some(state));
        self.schedule_overrides_write(cx);
    }

    /// The cheap right-pane persists' write: a snapshot queued for the
    /// session rows after a short delay, so a burst of toggles and tree
    /// expansions coalesces into one write and a toggle never blocks
    /// its own animation frame on the disk. Newest wins: a rename, pin or
    /// archive saved inside the window replaces this snapshot
    /// ([`crate::sessions::save_soon`]).
    pub(crate) fn schedule_overrides_write(&mut self, cx: &mut Context<Self>) {
        crate::sessions::save_soon(&self.session_list.read(cx).overrides);
    }

    /// A session switch's ordering point: the outgoing session's debounced
    /// pane state is handed to the database writer now, without waiting
    /// for it. The writer runs its jobs in order, so the incoming session's
    /// reads (and every later one) see it; the UI thread never waits on a
    /// list snapshot or a checkpoint queued ahead of it.
    pub(crate) fn queue_stores(&mut self) {
        crate::sessions::take_soon();
    }

    /// Build the Browser webview outside `render` after an open action
    /// (B7fix2): the action itself — `toggle_right`, `show_right`, the
    /// palette's window command, the agent open — holds no window, so the
    /// construction rides a deferred task that runs at the end of the
    /// effect cycle, before the next frame paints, with the window in
    /// hand. Everything is re-checked at run time: the pane must still be
    /// open on Browser, the webview must still be missing (one per
    /// session, and a synchronously prewarmed click path cancels this
    /// into a no-op). Tests and captures never defer — the scripted page
    /// is already built synchronously by the windowless prewarm.
    pub(crate) fn defer_browser_prewarm(&mut self, cx: &mut Context<Self>) {
        // B2a-H2b: no pane page in Browse, so no deferred prewarm for
        // one either.
        if crate::layout::Layout::get(cx).mode == layout::Mode::Browse {
            return;
        }
        if !crate::layout::Layout::get(cx).right_open || layout::right_kind(crate::layout::Layout::get(cx)) != layout::RightKind::Browser {
            return;
        }
        if crate::runtime::fake_browser() {
            return;
        }
        if self.existing_browser(cx).is_some() {
            return;
        }
        let harness = cx.entity();
        cx.defer(move |cx| {
            for window in cx.windows() {
                let warmed = window
                    .downcast::<Root>()
                    .and_then(|handle| {
                        handle
                            .update(cx, |root, window, cx| {
                                if let Ok(view) = root.view().clone().downcast::<Harness>() {
                                    if view == harness {
                                        view.update(cx, |this, cx| this.prewarm_browser_in(window, cx));
                                        return true;
                                    }
                                }
                                false
                            })
                            .ok()
                    })
                    .unwrap_or(false);
                if warmed {
                    break;
                }
            }
        });
    }

    /// Save the live pane state onto the active session (Z2): open, kind,
    /// and the Files preview/selection/expansion for the current project.
    /// Called on every user change while a session is active — toggle,
    /// show, close, preview, select, expand/collapse, the matching `--steps`
    /// verbs. With no session active (home/empty state) this is a no-op and
    /// today's global `layout.json` behaviour stands. `right_width` stays
    /// global and is never saved here.
    ///
    /// The persist is the cheap debounced write above — no `rejoin`,
    /// no search rebuild, no synchronous store write.
    ///
    /// While a provider switch is pending the pane is neutral — it
    /// describes neither session — so no gesture persists onto either
    /// record. The destination's pane restores when it lands, the previous
    /// session's on cancel. Every pane gesture funnels through here.
    pub(crate) fn save_right_for_active(&mut self, cx: &mut Context<Self>) {
        if self.pending_switch_dest(cx).is_some() {
            return;
        }
        let Some(session_id) =
            self.active.clone().map(|view| view.read(cx).rt(cx).session_id.clone())
        else {
            return;
        };
        let (files_preview, files_selected, files_expanded) = match self.right_project(cx) {
            Some((root, _)) => self.right_pane.read(cx).files_state(&root),
            None => (None, None, Vec::new()),
        };
        let live = crate::layout::Layout::get(cx);
        let state = crate::sessions::RightState {
            open: live.right_open,
            kind: live.right_kind.unwrap_or(layout::RightKind::Files),
            files_preview,
            files_selected,
            files_expanded,
            lower: live.right_lower,
            split: live.right_split,
        };
        self.store_right_state_cheap(&session_id, state, cx);
    }

    /// Restore the live pane state from `session_id`'s stored [`RightState`]
    /// (Z2): what a session view's activation calls, so every switch — click,
    /// resume, reopen, provider reopen, handoff landing, launch restore —
    /// shows the pane exactly as that session left it. A session with no
    /// stored state shows the pane closed, as does a brand-new session. The
    /// Files preview/selection/expansion restore onto the current project
    /// root (the tree listing/diff/git caches stay per root), and the pane's
    /// data refreshes. Flipping open/closed arms the pane's snap
    /// ([`crate::right_pane::RightPane::snap`]) so the next frame lands with
    /// no animation; user toggles never arm it. A maximised pane is
    /// restored: picking a session (or any activation) shows its chat.
    pub(crate) fn restore_right_for_session(&mut self, session_id: &str, cx: &mut Context<Self>) {
        // B7fix: the outgoing session's debounced pane state is queued for
        // the writer before the incoming session's loads, which the writer
        // answers after it — a switch is the ordering point the toggle
        // gesture itself must not pay for, and it waits on nothing.
        self.queue_stores();
        // Owner 2026-11-28: the session someone picks is shown with its
        // chat, never behind a maximised pane. The fill comes and goes in
        // one frame, so this needs no snap.
        if crate::layout::Layout::get(cx).right_maximised {
            crate::layout::Layout::stage(cx, |layout| layout.right_maximised = false);
        }
        let stored = self.session_list.read(cx).overrides.get(session_id).and_then(|meta| meta.right.clone());
        // After a relaunch, a pane that stood open on a pushed view
        // has lost it. With no page of its own either it would come back
        // empty, so it comes back closed.
        let first = self.right_pane.update(cx, |pane, _| pane.restored.insert(session_id.to_owned()));
        let open = stored.as_ref().is_some_and(|state| state.open && !(first && self.restores_empty(session_id, state, cx)));
        if crate::layout::Layout::get(cx).right_open != open {
            crate::layout::Layout::stage(cx, |layout| layout.right_open = open);
            self.right_pane.update(cx, |pane, _| pane.snap = true);
        }
        // The lower pane and its divider are the session's too: a session that stored none shows none. A pane that comes
        // back showing the terminal takes it from the dock.
        let (kind, lower, split) = match &stored {
            Some(state) => (Some(state.kind), state.lower, state.split),
            None => (None, None, None),
        };
        crate::layout::Layout::stage(cx, |layout| {
            if kind.is_some() {
                layout.right_kind = kind;
            }
            layout.right_lower = lower;
            layout.right_split = split.map(crate::layout::clamp_split);
            layout.claim_terminal();
        });
        if let Some((root, _)) = self.right_project(cx) {
            self.with_right_pane(cx, |pane, cx| pane.restore_files(&root, stored.as_ref(), cx));
        }
        // B7fix2: a switch that lands open on Browser builds the webview on
        // a deferred task with the window — never as a render side effect.
        self.defer_browser_prewarm(cx);
        self.refresh_right_now(cx);
        // what the agent asked to show while this session
        // was in the background shows now.
        self.show_pending_pane(session_id, cx);
    }

    /// Whether `state` would put back an open Page pane with no page in it.
    fn restores_empty(&mut self, session_id: &str, state: &crate::sessions::RightState, cx: &mut Context<Self>) -> bool {
        if state.kind != crate::layout::RightKind::Browser || state.lower.is_some() {
            return false;
        }
        self.ensure_tabs_loaded(cx);
        !self.session_page_counts(cx).iter().any(|(id, _)| id == session_id)
    }

    /// The folder the right pane reads for: root plus display name. It is
    /// the open session's own folder — where its agent runs, so its files,
    /// changes, checkpoints and the repository Push would reach — never
    /// simply the current project: an Unfiled session leaves the current
    /// project where it was, and its pane drew (and offered Push for) that
    /// other repository. A folder that is an adopted project reads under
    /// the project's root and name; one of Baaz's worktrees under the
    /// current project's name; any other folder under its own name. With
    /// no session open, the current project. The projects are the
    /// in-memory store, never re-read per frame; the folder's match goes
    /// through `Projects::resolve`'s canonical-path memo, which reads the
    /// disk once per folder for the run (and again every five minutes for
    /// one that does not resolve).
    pub(crate) fn right_project(&self, cx: &gpui::App) -> Option<(std::path::PathBuf, String)> {
        let current = self.current_project(cx).map(|project| (project.root.clone(), project.name.clone()));
        let Some(folder) = self.active.as_ref().map(|view| view.read(cx).rt(cx).workspace_path().to_owned()).filter(|folder| !folder.is_empty()) else {
            return current;
        };
        let folder_name = || std::path::Path::new(&folder).file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| folder.clone());
        if Self::in_worktree(&folder) {
            let name = current.map(|(_, name)| name).unwrap_or_else(folder_name);
            return Some((std::path::PathBuf::from(&folder), name));
        }
        if let Some(project) = self.session_list.read(cx).projects.resolve(Some(&folder), None) {
            return Some((project.root.clone(), project.name.clone()));
        }
        Some((std::path::PathBuf::from(&folder), folder_name()))
    }

    /// A new terminal tab on the current project, showing the terminal
    /// where it sits for it ([`Self::show_terminal`],
    /// [`terminal::TerminalDock::new_terminal`]): the palette's "New
    /// terminal" and the composer's `/new-terminal`. Ignored while the
    /// Settings page stands open (B11b), like the dock toggle: opening the
    /// terminal would flip hidden state invisibly.
    pub(crate) fn new_terminal(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.settings_open(cx) {
            return;
        }
        self.show_terminal(cx);
        self.with_terminal_dock(cx, |dock, cx| dock.new_terminal(window, cx));
    }

    /// D51 "Open terminal" on a terminal tool card
    /// ([`terminal::TerminalDock::open_tab`]); ignored while the Settings
    /// page stands open (B11b), like the dock toggle.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn open_terminal_tab(
        &mut self,
        tab: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.settings_open(cx) {
            return;
        }
        self.show_terminal(cx);
        self.with_terminal_dock(cx, |dock, cx| dock.open_tab(tab, window, cx));
    }

    #[cfg(feature = "probe")]
    /// The `--steps` verb's route: show the terminal where it sits over a
    /// FakePty-backed tab and drain its script at once, so the capture
    /// replays the same bytes on every run. The payload names the tab;
    /// empty is "terminal". Fails the step while the Settings page stands
    /// open.
    pub(crate) fn step_terminal_dock(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let title = rest.trim();
        let title = if title.is_empty() { "terminal".to_owned() } else { title.to_owned() };
        let root = self
            .current_project(cx)
            .map(|project| project.root.clone())
            .unwrap_or_else(|| PathBuf::from(self.workspace(cx)));
        // The scripted dock stays shut while the Settings page stands open
        // (B11b): a capture aid must not flip hidden state either.
        if self.settings_open(cx) {
            return Err("the Settings page is open".into());
        }
        self.show_terminal(cx);
        self.with_terminal_dock(cx, |dock, cx| dock.open_scripted(&root, title, window, cx));
        Ok(())
    }

    /// The terminal tab host the dock draws, shared with the session views
    /// that run commands in it and the quit check.
    pub(crate) fn terminal_host(&self, cx: &App) -> Entity<TerminalHost> {
        self.terminal_dock.read(cx).host().clone()
    }

    /// What the dock needs from the root now (see [`terminal::DockFacts`]):
    /// the folder whose tabs it shows, the active session, and the durable
    /// provider records for the origins of those tabs.
    ///
    /// The folder is the open session's folder, read by the one resolver
    /// the right pane's Files and Changes read ([`Self::right_project`]):
    /// its worktree for a session in one of Baaz's worktrees (where its
    /// agent's tabs open), its project's root for an adopted project's
    /// session, and an Unfiled session's own folder; the current project
    /// only with no session open. Keyed by the current project, an Unfiled
    /// session's terminal drew nothing or opened where Baaz was launched
    /// (A-015), and a worktree session's drew "No terminal yet" beside
    /// "Ran in terminal".
    pub(crate) fn dock_facts(&self, cx: &App) -> terminal::DockFacts {
        let origin = self.active.as_ref().map(|view| view.read(cx).rt(cx).session_id.clone());
        let project = self.right_project(cx).map(|(root, _)| root);
        let mut records = HashMap::new();
        if let Some(root) = &project {
            for tab in self.terminal_dock.read(cx).host().read(cx).tabs_for(root) {
                let record = tab.origin_session.as_ref().and_then(|session| Some((session, self.session_list.read(cx).provider_sessions.get(session)?)));
                if let Some((session, record)) = record {
                    records.insert(session.clone(), record.provider.clone());
                }
            }
        }
        terminal::DockFacts { project, origin, records }
    }

    /// Run `f` on the dock with fresh facts: every root call into the dock
    /// goes through here, so the dock never acts on a stale project or
    /// session.
    pub(crate) fn with_terminal_dock<R>(
        &mut self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut terminal::TerminalDock, &mut Context<terminal::TerminalDock>) -> R,
    ) -> R {
        let facts = self.dock_facts(cx);
        self.terminal_dock.update(cx, |dock, cx| {
            dock.facts = facts;
            f(dock, cx)
        })
    }

    /// The agent mark for a terminal tab whose origin is `origin`: the
    /// root's durable record first, then the dock's bridge map
    /// ([`terminal::TerminalDock::tab_provider`]).
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn terminal_tab_provider(&self, origin: Option<&str>, cx: &App) -> Option<aui_icons::Provider> {
        let record = origin.and_then(|session| self.session_list.read(cx).provider_sessions.get(session)).map(|record| record.provider.as_str());
        self.terminal_dock.read(cx).tab_provider(origin, record)
    }

    /// The dock for this frame: push the facts, then compose its view. The
    /// view draws nothing once the dock has settled shut. Composed
    /// uncached: the facts are pushed during the root's render.
    fn compose_terminal_dock(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let facts = self.dock_facts(cx);
        self.terminal_dock.update(cx, |dock, _| dock.facts = facts);
        self.terminal_dock.clone().into_any_element()
    }

    /// One event from the dock, mapped to the root's own method.
    fn on_terminal_dock_event(
        &mut self,
        _dock: &Entity<terminal::TerminalDock>,
        event: &terminal::TerminalDockEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            terminal::TerminalDockEvent::OpenUrl(url) => self.open_url_in_browser(url.clone(), cx),
            terminal::TerminalDockEvent::ConfirmClose { tab, running } => {
                if let Some(dialog) = Self::close_tab_dialog(tab, Some(running)) {
                    self.set_dialog(cx, dialog);
                }
            }
            terminal::TerminalDockEvent::Move(place) => self.move_terminal(*place, window, cx),
            // `set_draft` only: the draft is never sent from here. An
            // occupied composer is appended to, never clobbered. The visible
            // composer takes it; with none on screen (Browse, Settings),
            // "Add to which session?".
            terminal::TerminalDockEvent::Ask { command, output } => {
                let ask = crate::browser::Parcel::TerminalOutput { command: command.clone(), output: output.clone() };
                self.send_parcel(ask, window, cx);
            }
        }
    }

    /// The transcript row's pane toggles (D6, docs/43 §2.2): Changes ·
    /// Files · Page, 28 px ghost buttons; the one the pane shows is lit and
    /// announces itself pressed; none is lit while the pane is closed. A
    /// click opens the pane on that screen (at once, when it was open on
    /// another), and the lit toggle closes it. With no tab row in Sessions
    ///  these are how a screen is picked.
    fn pane_toggles(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = crate::layout::Layout::get(cx).right_open && !self.settings_open(cx) && !self.right_shows_worker(cx);
        let shown = layout::right_kind(crate::layout::Layout::get(cx));
        let mut row = h_flex().flex_none().items_center().gap(px(ROW_GAP));
        for (kind, id) in [
            (layout::RightKind::Changes, "hd-centre-pane-changes"),
            (layout::RightKind::Files, "hd-centre-pane-files"),
            (layout::RightKind::Browser, "hd-centre-pane-page"),
        ] {
            let (glyph, label) = (right::screen_glyph(kind), kind.label());
            let lit = open && shown == kind && !self.right_shows_pushed(cx);
            let click = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                this.pane_toggle_click(kind, cx);
                if kind == layout::RightKind::Browser && crate::layout::Layout::get(cx).right_open {
                    // B7fix2: the click builds the real webview itself, with
                    // the window, ahead of the strip's first frame.
                    this.prewarm_browser_in(window, cx);
                }
            });
            row = row.child(aui::workbench::pane_toggle(id, glyph, label, lit).on_click(click));
        }
        row.into_any_element()
    }

    /// Whether a worker stands in the side pane, over the screen it opened
    /// on: no toggle is lit then, and a click on any goes to its screen.
    fn right_shows_worker(&self, cx: &App) -> bool {
        self.right_pane.read(cx).worker.is_some()
    }

    /// Whether a pushed view (a picture, a full output, an outside text
    /// copy) stands over the screen the pane shows (A-029): no toggle is
    /// lit then, since none of them names what is drawn, and a click on any
    /// pops it and shows its screen.
    fn right_shows_pushed(&self, cx: &App) -> bool {
        let screen = right::screen_index(layout::right_kind(crate::layout::Layout::get(cx)));
        self.right_pane.read(cx).cache.pushed.contains(screen)
    }

    /// Whether `kind`'s toggle is lit: the pane is open on that screen and
    /// draws it — no worker and no pushed view stands over it.
    pub(crate) fn pane_toggle_lit(&self, kind: layout::RightKind, cx: &App) -> bool {
        crate::layout::Layout::get(cx).right_open
            && layout::right_kind(crate::layout::Layout::get(cx)) == kind
            && !self.right_shows_worker(cx)
            && !self.right_shows_pushed(cx)
    }

    /// A pane toggle's click: the lit one closes the pane; any other opens
    /// the pane on its screen (popping a view pushed over it).
    pub(crate) fn pane_toggle_click(&mut self, kind: layout::RightKind, cx: &mut Context<Self>) {
        let lit = self.pane_toggle_lit(kind, cx);
        if lit {
            self.toggle_right(cx);
        } else {
            self.select_right(kind, cx);
        }
    }




    /// The bar's title slot in Sessions: the active session's label (or the
    /// rename field for the session or the project), semibold 13 — and, for
    /// a session in a worktree, its branch beside it, muted. The project is chosen from the sidebar and the Projects
    /// palette, never here.
    fn render_session_title(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let label = self.session_header_label(cx);
        // The session title leads the row: first child of the header cell,
        // so its left edge sits where the project crumb's did. The title
        // flexes inside the header cell and clips to one line, so a whole
        // first prompt as the derived title can never push the overflow
        // button out. There is no width token in aui-tokens, so the flex
        // leftover — not a fixed max — is the constraint, which also holds
        // on narrow windows.
        let mut title = h_flex()
            .flex_1()
            .min_w_0()
            .overflow_hidden()
            .items_center()
            .gap(px(scale::SP_3))
            .text_color(p.ink)
            .ui(TextRole::Body, cx)
            .semibold();
        // A project rename (from the project menu) swaps the lead for the
        // same dense field the sidebar row uses; the commit path is the
        // same `ConfirmRename`, Escape the same `cancel`.
        let renaming_project_here =
            self.current_project.as_deref().is_some_and(|id| self.renaming_project(cx).as_deref() == Some(id));
        if renaming_project_here {
            title = title.child(
                div().flex_1().min_w_0().overflow_hidden().child(self.rename_field(window, cx)),
            );
        } else if let Some(label) = label {
            // Renaming the open session swaps the session label for the same
            // dense field the sidebar row uses (Task A); the commit path is
            // the same `ConfirmRename`, Escape the same `cancel`.
            let renaming_here = self
                .active
                .as_ref()
                .map(|view| view.read(cx).rt(cx).session_id.clone())
                .is_some_and(|id| self.renaming(cx).as_deref() == Some(id.as_str()));
            if renaming_here {
                // The field's own root is `w_full`, so the flex item clips:
                // the overflow button keeps its slot instead of being pushed
                // out.
                title = title.child(
                    div().flex_1().min_w_0().overflow_hidden().child(self.rename_field(window, cx)),
                );
            } else if let Some(branch) = self.active_worktree_branch(cx) {
                // A worktree session names its branch beside its title, muted
                // and regular; the title gives way
                // first, and the two sit together at the left.
                title = title
                    .child(div().min_w_0().truncate().child(label))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(p.fg_muted)
                            .font_weight(gpui::FontWeight::NORMAL)
                            .child(branch),
                    )
                    .child(div().flex_1());
            } else {
                title = title.child(div().flex_1().min_w_0().truncate().child(label));
            }
        }
        title.into_any_element()
    }

    /// The open session's branch when it runs in one of Baaz's worktrees
    /// (from the process cache: no database on a frame).
    fn active_worktree_branch(&self, cx: &gpui::App) -> Option<String> {
        let view = self.active.as_ref()?;
        baaz_core::worktrees::cached_branch_for_folder(std::path::Path::new(view.read(cx).rt(cx).workspace_path()))
    }

    /// The session header's title: the open session's chain head label, or
    /// "Skills" while the Skills page is open.
    pub(crate) fn session_header_label(&self, cx: &mut Context<Self>) -> Option<String> {
        // The click's target, from the list entry — never the view, so the
        // header answers on the click's own frame, before any page arrives.
        let target =
            self.open_state.pending_id.clone().or_else(|| self.active.as_ref().map(|view| view.read(cx).rt(cx).session_id.clone()));
        // One identity per chain: header, window and selection all resolve
        // the raw id to its head, and the collapsed view row names it —
        // the same label the sidebar's one row wears (Y2a, Y2a3).
        let target = target.map(|id| self.chain_head(&id, cx));
        // The Skills page names itself plainly while open: "Skills".
        if self.skills_open(cx) {
            Some(self.skills_page.read(cx).title(cx).to_string())
        } else {
            // A draft with no row yet (a Muse draft opened while Muse
            // starts, before any list) still names itself, as its row will.
            target.as_deref().and_then(|id| {
                self.collapsed_head_label(id, cx)
                    .or_else(|| self.open_state.names_draft(id).then(|| sidebar::UNNAMED.to_owned()))
            })
        }
    }

    /// The session header's own actions — per-token billing and the
    /// session's pages — drawn in the centre column's header, before the
    /// header end ([`Self::session_header_end`]).
    fn session_header_actions(&self, cx: &mut Context<Self>) -> AnyElement {
        // the pages the open session owns, before the views —
        // its Page, or Browse on its task folder when it owns several.
        let pages = self.active_page_count(cx);
        let pages_button = (pages > 0).then(|| {
            let noun = if pages == 1 { "page" } else { "pages" };
            let open = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                if let Some(id) = this.active_id(cx) {
                    this.open_session_pages(id, window, cx);
                }
            });
            aui::data::button("hd-centre-pages", format!("{pages} {noun}"))
                .ghost()
                .muted()
                .xs()
                .accessibility_label(format!("Open this session's {pages} {noun}"))
                .on_click(open)
        });
        // per-token billing always shows in the header, on
        // every provider; pressing it re-reads the mode.
        let billing_chip = self
            .active
            .as_ref()
            .map(|view| view.read(cx).rt(cx).provider_kind())
            .filter(|id| baaz_core::billing::mode(*id) == baaz_core::billing::BillingMode::PerToken)
            .map(|id| {
                let recheck = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                    if id.has(provider::ProviderTrait::BillingTier) {
                        this.probe_tier(true, cx);
                    } else {
                        crate::provider_status::reprobe_provider(id);
                    }
                });
                aui::data::button("hd-centre-billing", "Per-token billing")
                    .ghost()
                    .muted()
                    .xs()
                    .accessibility_label("This login bills per token: check again")
                    .on_click(recheck)
            });
        h_flex()
            .flex_none()
            .items_center()
            .gap(px(ROW_GAP))
            .children(billing_chip)
            .children(pages_button)
            .into_any_element()
    }

    /// A-013: the header end — the right pane's views, the terminal, a
    /// hairline, the session menu — held at the window's right edge over
    /// both headers, so none of them moves when the pane opens or closes
    /// (they jumped by the pane's width, and a second click landed on the
    /// pane's title bar).
    fn session_header_end(&self, cx: &mut Context<Self>) -> AnyElement {
        let overflow =
            cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.open_menu(MenuKind::Overflow, cx));
        let overflow_open = self.overlays.read(cx).is_open(MenuKind::Overflow);
        let has_session = self.active_id(cx).is_some();
        // The terminal toggle: ⌃`'s button, lit while the terminal shows,
        // at the bottom or in the pane.
        let term_toggle = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| {
            this.toggle_terminal(window, cx);
        });
        // Lit like the pane's other views (the terminal is one
        // of them now), wherever it shows.
        let term_lit = crate::layout::Layout::get(cx).terminal_shown();
        let term_button = aui::workbench::pane_toggle("hd-centre-terminal", right::screen_glyph(layout::RightKind::Terminal), "Terminal", term_lit)
            .on_click(term_toggle);
        // Changes · Files · Page choose the pane's screen
        // (lit = the screen it shows); then Terminal, a hairline, the menu.
        let toggles = self.pane_toggles(cx);
        // The wrapper reports the overflow button's own rect (its only
        // child), which is what the overflow menu seats at.
        let overflow_report = cx.entity().downgrade();
        h_flex()
            .flex_none()
            .items_center()
            .gap(px(ROW_GAP))
            .child(toggles)
            .child(term_button)
            // The session menu only while a session is open: with
            // none, it had nothing to act on.
            .when(has_session, |row| row.child(div().flex_none().mx(px(scale::SP_2)).w_px().h(px(scale::ICON_DEFAULT)).bg(cx.aui().colors.line)))
            .when(has_session, |row| row.child(
                div()
                    .flex_none()
                    .on_children_prepainted(move |bounds, _, cx| {
                        if let Some(first) = bounds.first() {
                            let bounds = *first;
                            let _ = overflow_report.update(cx, |this, cx| {
                                this.overlays.update(cx, |overlays, cx| overlays.note_anchor(crate::overlays::Anchor::Overflow, bounds, cx));
                            });
                        }
                    })
                    .child(
                        icon_button("hd-centre-overflow", IconName::Dots)
                            .ghost()
                            .muted()
                            .accessibility_label("Open session menu")
                            .menu_open(overflow_open)
                            .on_click(overflow),
                    ),
            ))
            .into_any_element()
    }

    /// The reconnect banner, above everything in the centre column.
    fn render_hub_banner(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        // Muse's connection is Muse's business: a Claude Code or Codex
        // session (or no session) never wears its banner (docs/50 P1).
        let muse_session = self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).provider_kind().has(provider::ProviderTrait::SharedChild));
        if !muse_session {
            return None;
        }
        let (kind, text) = self.hub.read(cx).compose_hub_status()?;
        Some(
            div()
                .w_full()
                .px(px(scale::SP_7))
                .pt(px(scale::SP_4))
                .child(banner("wire", kind, vec![BannerRun::Text(text.into())]))
                .into_any_element(),
        )
    }

    /// While a switch to another session is pending (Q4): the centre is the
    /// destination's loading state — never the previous session's transcript
    /// or composer draft. Muse opens already swap synchronously with
    /// `mark_history_loading`, so this only ever names a provider reopen
    /// whose child is still resuming; a marked replace (in-place provider
    /// switch) and the inline failure keep their own views.
    pub(crate) fn pending_switch_dest(&self, cx: &gpui::App) -> Option<String> {
        if !self.open_state.switch_pending {
            return None;
        }
        if self.open_state.is_replacing() {
            return None;
        }
        if self.open_state.provider_open_error.is_some() {
            return None;
        }
        let dest = self.open_state.pending_id.clone()?;
        if self.active.as_ref().is_some_and(|view| view.read(cx).rt(cx).session_id == dest) {
            return None;
        }
        Some(dest)
    }

    /// Whether the right pane must stay neutral this frame (Q4c): while a
    /// provider switch is pending the centre is the destination's loading
    /// state, so the pane keeps its width — the centre never resizes —
    /// but shows nothing session-specific and no webview. Closing the pane
    /// instead would grow the centre for the switch's duration and snap it
    /// back on landing; the neutral body avoids that flicker. The render
    /// and the browser sync both gate on this.
    pub(crate) fn pending_right_neutral(&self, cx: &gpui::App) -> bool {
        self.pending_switch_dest(cx).is_some()
    }

    /// The centre while a provider switch is pending: the same neutral
    /// history-loading shape a Muse reopen shows (`loading_row` + the
    /// "Loading history…" status) — an empty pane that keeps its height,
    /// with no transcript and no composer, so no previous-session content
    /// can paint. No interactive controls, so no control roles are needed.
    fn render_pending_switch(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        v_flex()
            .size_full()
            .child(div().w_full().flex_1().min_h_0())
            .child(
                div()
                    .w_full()
                    .px(px(scale::SP_4))
                    .pb(px(scale::SP_4))
                    .child(
                        div()
                            .w_full()
                            .ui(TextRole::Caption, cx)
                            .text_color(p.fg_muted)
                            .child("Loading history…"),
                    ),
            )
            .into_any_element()
    }

    fn render_centre(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let banner = self.render_hub_banner(cx);
        let mut provider_banner = self.render_provider_banner(cx);
        // The transcript column has its own cached entity boundary (owner
        // round 6, part 4): a sidebar-only frame reuses the retained
        // transcript instead of rebuilding it. The composer band and the
        // drop overlay compose live beside it — the band's textarea would
        // pin any cached ancestor dirty on every paint, and a hidden
        // overlay would keep asking for the next frame while its exit runs.
        // `render_no_session` stays inline — there is no view to cache on,
        // and the screen is static.
        // Route::Skills: the page replaces the transcript area while open.
        // While a switch to another session is pending, the centre is
        // the destination's loading state — never the previous transcript.
        let pending_dest = self.pending_switch_dest(cx);
        let body = if self.skills_open(cx) {
            self.compose_skills_page(cx)
        } else if pending_dest.is_some() {
            self.render_pending_switch(cx)
        } else if crate::layout::Layout::get(cx).mode == layout::Mode::Browse {
            self.compose_browse_centre(window, cx)
        } else {
            match self.active.clone() {
            Some(view) => {
                // No `.cached(...)` while assistive tech is on: gpui-pre's reuse replays
                // hitboxes and mouse listeners but not a11y node bounds, and an AXPress is
                // a synthetic click at those bounds — so every press in a clean cached pane
                // did nothing. gpui refreshes the window when a screen reader (de)activates.
                let transcript = if window.is_a11y_active() {
                    view.clone().into_any_element()
                } else {
                    view.clone().cached(StyleRefinement::default().size_full()).into_any_element()
                };
                let band = view.update(cx, |view, cx| view.render_composer_band(window, cx));
                let jump = view.update(cx, |view, cx| view.render_jump_pill(cx));
                // a lead's Workers block rides the band, at the
                // transcript's foot, above the composer.
                let workers = view.update(cx, |view, cx| view.render_workers_block(window, cx));
                // the goal pill (or the offer chip), right above
                // the composer.
                let goal = view.update(cx, |view, cx| view.render_goal(cx));
                // The composer floats over the transcript ("it's not floating on top of the transcript"): the band is
                // absolute at the column's bottom and the list runs under it.
                // Flat (§9): the band's ground is the
                // column's own, solid from the box's top edge down, so text
                // scrolled under the quiet row is hidden — no fade, no
                // lead-in. The band's painted height goes to the session
                // view, whose list ends that far up. The corner stack rides
                // the band: its bottom 8 above the composer. The band is never
                // taller than the column. The Workers block scrolls to fit.
                let ground = cx.aui().colors.surface_1;
                let inset_to = view.downgrade();
                let band = v_flex()
                    .debug_selector(|| "composer-band".into())
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .max_h(gpui::relative(1.0))
                    .bg(ground)
                    // Measured on the composer itself (and the signed-out
                    // banner riding it), so the list's end, the status stack
                    // and the caret menus clear it.
                    .child(
                        v_flex()
                            .w_full()
                            .min_h_0()
                            .on_children_prepainted(move |bounds, _, cx| {
                                let height = bounds.first().map(|b| f32::from(b.size.height)).unwrap_or(0.0);
                                let _ = inset_to.update(cx, |view, cx| view.set_bottom_inset(height, cx));
                            })
                            // The signed-out banner rides the composer (D5
                            // B5), inside the measured child so the list
                            // ends above both.
                            .child(
                                v_flex()
                                    .w_full()
                                    .min_h_0()
                                    .relative()
                                    .children(workers)
                                    .children(goal)
                                    .children(provider_banner.take())
                                    .child(band)
                                    // Off this column's top, so it clears the
                                    // signed-out banner as well as the stack.
                                    .children(jump),
                            ),
                    )
                    .children(self.render_corner_stack(false, cx).map(Self::corner_above_band))
                    .into_any_element();
                let overlay = view.update(cx, |view, cx| view.render_drop_overlay(window, cx));
                // ⌘F's bar above the transcript, composed live
                // like the band so typing never rebuilds the transcript; the
                // list gives up its height while it stands.
                let find = view.update(cx, |view, cx| view.render_find_bar(window, cx));
                // The four regions named once, on the first run's first
                // composer, above everything in the column.
                let regions = self.render_regions_strip(cx);
                v_flex()
                    .size_full()
                    .relative()
                    .children(regions)
                    .children(find)
                    .child(div().w_full().flex_1().min_h(px(0.0)).child(transcript))
                    .child(band)
                    .children(overlay)
                    // gpui reports an external drag only while it moves, so
                    // that is what raises the overlay; a drop here takes it
                    // down again, and any other end of the drag (it left the
                    // window, was cancelled, dropped elsewhere) through the
                    // root's `end_file_drag`.
                    .on_drag_move(cx.listener(
                        |this: &mut Self, _: &gpui::DragMoveEvent<ExternalPaths>, _, cx| {
                            // An external drag covers the browser pane —
                            // the native view hides while it lasts.
                            this.browser.update(cx, |browser, _| browser.drop_cover = true);
                            this.with_session(cx, |view, cx| view.note_drag_over(cx));
                        },
                    ))
                    .on_drop(cx.listener(|this: &mut Self, paths: &ExternalPaths, _, cx| {
                        this.browser.update(cx, |browser, _| browser.drop_cover = false);
                        this.with_session(cx, |view, cx| view.drop_external(paths, cx));
                    }))
                    .into_any_element()
            }
            None => match self.open_state.provider_open_error.clone() {
                // The failed session's own place — never another
                // session's transcript behind a dialog.
                Some(failure) => self.render_provider_open_error(window, cx, &failure),
                None => self.render_no_session(window, cx),
            },
            }
        };
        // A centre with no composer (no session, Skills, a pending switch)
        // holds the corner stack 12 above the column's bottom; Browse's is
        // in the corner window.
        let in_band = !self.skills_open(cx) && pending_dest.is_none() && crate::layout::Layout::get(cx).mode != layout::Mode::Browse && self.active.is_some();
        let body = match (in_band || self.corner_in_overlay(cx)).then_some(()).map_or_else(|| self.render_corner_stack(false, cx), |_| None) {
            // A flex column, never a block: the Skills page's root is
            // `flex_1`, and in a block parent it took no height — a corner
            // stack put the page in this wrapper and Skills drew a blank
            // body.
            Some(stack) => v_flex().relative().flex_1().min_h_0().w_full().child(body).child(Self::corner_at_sheet_bottom(stack)).into_any_element(),
            None => body,
        };
        let dock = self.compose_terminal_dock(cx);
        v_flex()
            .size_full()
            .key_context(gpui::KeyContext::parse(&self.composer_context(cx)).unwrap_or_default())
            .on_action(cx.listener(|this, _: &SendTurn, window, cx| {
                this.with_session(cx, |view, cx| view.send(window, cx));
            }))
            .on_action(cx.listener(|this, _: &SteerTurn, window, cx| {
                // This context wraps the whole centre, Browse's page and its
                // Peek included, so ⌘↩ typed in a Peek met Steer first and
                // stopped there (A-060). Off the composer, with a Peek open,
                // it travels on to the Browse context's Open Peek as a tab.
                let in_composer = this.active.as_ref().is_some_and(|view| view.read(cx).composer_focused(window, cx));
                if !in_composer && this.browser.read(cx).peek.is_some() {
                    cx.propagate();
                    return;
                }
                this.with_session(cx, |view, cx| view.steer(window, cx));
            }))
            .on_action(cx.listener(|this, _: &MenuConfirm, window, cx| {
                this.with_session(cx, |view, cx| view.confirm_menu(window, cx));
            }))
            .on_action(cx.listener(|this, _: &MenuUp, _, cx| this.move_menu(-1, cx)))
            .on_action(cx.listener(|this, _: &MenuDown, _, cx| this.move_menu(1, cx)))
            .on_action(cx.listener(|this, _: &MenuLeft, _, cx| this.menu_sideways(-1, cx)))
            .on_action(cx.listener(|this, _: &MenuRight, _, cx| this.menu_sideways(1, cx)))
            .on_action(cx.listener(|this, _: &HistoryPrev, window, cx| {
                this.with_session(cx, |view, cx| view.history_prev(window, cx));
            }))
            .on_action(cx.listener(|this, _: &HistoryNext, window, cx| {
                this.with_session(cx, |view, cx| view.history_next(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ToggleContextMeter, _, cx| {
                this.with_session(cx, |view, cx| {
                    view.toggle_meter(cx);
                });
            }))
            .on_action(cx.listener(|this, _: &TogglePlan, _, cx| {
                this.with_session(cx, |view, cx| {
                    let on = !view.rt(cx).plan_mode();
                    view.runtime().clone().update(cx, |rt, cx| rt.set_plan(on, cx));
                });
            }))
            .on_action(cx.listener(|this, _: &PasteMaybeImage, window, cx| this.paste(window, cx)))
            .on_action(cx.listener(|this, _: &AttachFile, window, cx| {
                this.with_session(cx, |view, cx| view.prompt_for_image(window, cx));
            }))
            .on_action(cx.listener(|this, _: &ConfirmField, window, cx| {
                // ⏎ in the composer is always the composer's, even with a
                // card field open somewhere above: words typed there are a
                // message, never the field's send.
                this.with_session(cx, |view, cx| {
                    if view.composer_focused(window, cx) || !view.confirm_field(window, cx) {
                        view.send(window, cx);
                    }
                });
            }))
            // 1–9 on a pending approval: the n-th server-minted choice, in the
            // order the server sent them; on a pending question, its n-th
            // option (A-040).
            .on_action(cx.listener(|this, _: &aui::keys::Cancel, window, cx| {
                // ⎋ denies a pending approval while the composer is empty;
                // otherwise the key belongs to whoever is above us — an open
                // menu closing, the palette, settings. Swallowing it here
                // broke Esc on every caret menu.
                let menu_open = this.overlays.read(cx).menu().is_some();
                let denied = !menu_open
                    && this.active.clone().is_some_and(|view| view.update(cx, |view, cx| view.card_has_keys(cx) && view.deny_pending(window, cx)));
                if !denied {
                    cx.propagate();
                }
            }))
            .on_action(cx.listener(|this, nth: &aui::keys::ChooseNth, window, cx| {
                let index = nth.index;
                this.with_session(cx, |view, cx| view.choose_nth(index, window, cx));
            }))
            .children(banner)
            .child(body)
            .child(dock)
            .into_any_element()
    }

    /// The composer holder's key context for this frame.
    ///
    /// `menu`, `histup` and `histdown` are what let ↑, ↓ and ↩ mean the menu,
    /// the history or the editor without any of the three being guessed at.
    fn composer_context(&self, cx: &gpui::App) -> String {
        let mut context = String::from(COMPOSER_CONTEXT);
        if self.overlays.read(cx).menu().is_some() {
            context.push_str(" menu");
        }
        if let Some(view) = &self.active {
            if view.read(cx).card_field_open() || view.read(cx).open_clarify(cx).is_some() {
                context.push_str(" field");
            }
            // The library binds 1–9 in its own approval context; naming that
            // context here is what hands the digits to the pending card, and
            // only while the composer is empty.
            if view.read(cx).card_has_keys(cx) {
                context.push(' ');
                context.push_str(aui::keys::APPROVAL_CONTEXT);
            }
        }
        if let Some(view) = &self.active {
            let (first, last) = view.read(cx).caret_edges(cx);
            if first {
                context.push_str(" histup");
            }
            if last {
                context.push_str(" histdown");
            }
        }
        context
    }

    /// Run `f` on the open session — unless a provider switch is pending
    /// (Q4b): the centre shows the destination's loading state while
    /// `active` is still the old view, so every harness action routed here
    /// (send, steer, stop-adjacent history/picker/approval keys) targets
    /// nothing instead of acting on the hidden session. Session verbs
    /// already wait out the switch through `steps_ready`; Muse sessions
    /// swap synchronously and never trip this.
    /// Whether ⌘F / ⌘G belong to the transcript's find: the
    /// Sessions view with a session open and neither Settings nor Skills
    /// over it, and no switch pending.
    pub(crate) fn transcript_find_available(&self, cx: &gpui::App) -> bool {
        crate::layout::Layout::get(cx).mode == layout::Mode::Sessions
            && self.active.is_some()
            && !self.settings_open(cx)
            && !self.skills_open(cx)
            && self.pending_switch_dest(cx).is_none()
    }

    /// An external file drag ended without landing on the session column:
    /// the drop cover the drag raised comes off every pane page, and the
    /// column's overlay comes down. Idempotent.
    pub(crate) fn end_file_drag(&mut self, cx: &mut Context<Self>) {
        // No notify: gpui redraws the window after the exit or the drop,
        // and the root composes the overlay and the occlusion every frame.
        self.browser.update(cx, |browser, _| browser.drop_cover = false);
        self.with_session(cx, |view, cx| view.end_drag_over(cx));
    }

    pub(crate) fn with_session(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut SessionView, &mut Context<SessionView>)) {
        if self.pending_switch_dest(cx).is_some() {
            return;
        }
        if let Some(view) = self.active.clone() {
            view.update(cx, |view, cx| f(view, cx));
        }
    }

    /// ⌘V. An image on the clipboard becomes an attachment, a long text a
    /// "Pasted text · N lines" file chip; anything else is the
    /// textarea's own paste, which is re-dispatched rather than reimplemented.
    /// Reached with the field focused through the keymap's field-depth twin
    /// (`keymap::field_twin`).
    fn paste(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // Like `with_session` — no paste into the hidden session
        // while its replacement loads, and no re-dispatch either: no
        // composer is mounted to take it.
        if self.pending_switch_dest(cx).is_some() {
            return;
        }
        let handled = self
            .active
            .clone()
            .map(|view| view.update(cx, |view, cx| view.paste_files(cx) || view.paste_image(cx) || view.paste_long_text(cx)))
            .unwrap_or(false);
        if !handled {
            window.dispatch_action(Box::new(gpui_kit::base::input::Paste), cx);
        }
    }

    /// No session open: with no project at all the hero owns the state —
    /// Muse works inside a folder, and the two ways in both open the
    /// Projects palette. Otherwise the one thing to do is start one.
    /// The hero column also takes a drop: every dropped directory is
    /// adopted, the first becoming current.
    /// The pick for new sessions, changed only by the composer's provider
    /// chip — never by a live session, which keeps the lane it was created
    /// on. Remembered in the store, so the next launch starts where the
    /// person last chose.
    /// Start `id`'s shared child when its sessions ride one
    /// ([`provider::ProviderTrait::SharedChild`]); a no-op for a provider that
    /// spawns a child per session. Every open and reopen calls it before
    /// asking the factory for a lane, which waits while the child starts.
    pub(crate) fn ensure_provider_started(&mut self, id: ProviderId, cx: &mut Context<Self>) {
        if id.has(provider::ProviderTrait::SharedChild) {
            self.ensure_muse_started(cx);
        }
    }

    /// The provider the next start opens on (a draft switch's aim, else
    /// the default). `None` only for a value no registered provider answers
    /// to — which boot refuses (`--provider`) and nothing else writes — so a
    /// caller refuses rather than guessing.
    pub(crate) fn new_provider_id(&self, cx: &App) -> Option<ProviderId> {
        self.provider_model.read(cx).new_provider_id()
    }

    /// The person's default provider ("New sessions start in").
    pub(crate) fn default_provider_id(&self, cx: &App) -> Option<ProviderId> {
        self.provider_model.read(cx).default_provider_id()
    }

    /// The next start's provider as its key (see [`Self::new_provider_id`]).
    pub(crate) fn new_provider<'a>(&self, cx: &'a App) -> &'a str {
        self.provider_model.read(cx).new_provider()
    }

    /// A draft's provider switch: its replacement opens on `id`, and only
    /// it — the person's default ("New sessions start in") is not touched,
    /// so ⌘N still opens on it.
    pub(crate) fn select_new_provider(&mut self, id: ProviderId, cx: &mut Context<Self>) {
        // A disabled provider never opens a session: fall back to the
        // first enabled one (the one order's first when none is).
        let id = if crate::settings_providers::live_visible_provider_ids().contains(&id) {
            id
        } else {
            crate::settings_providers::live_default_new_provider()
        };
        self.provider_model.update(cx, |model, _| model.aim_next_start(id));
        self.ensure_provider_started(id, cx);
        cx.notify();
    }

    /// One toast per store problem ([`crate::store::take_problems`]); a
    /// problem whose toast is already up is not shown twice, so a store that
    /// keeps failing to write raises one note, not one per edit.
    pub(crate) fn raise_store_problems(&mut self, cx: &mut Context<Self>) {
        use crate::store::StoreProblem;
        let problems = crate::store::take_problems();
        if problems.is_empty() {
            return;
        }
        self.overlays.update(cx, |overlays, cx| {
            for problem in problems {
                let aside_name = |aside: &std::path::Path| {
                    aside.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default()
                };
                let (title, body) = match problem {
                    StoreProblem::SetAside { name, aside, restored: true } => (
                        format!("Restored {name} from its backup"),
                        format!("The file could not be read. It was kept as {}.", aside_name(&aside)),
                    ),
                    StoreProblem::SetAside { name, aside, restored: false } => (
                        format!("{name} could not be read"),
                        format!("Baaz started without it. The file was kept as {}.", aside_name(&aside)),
                    ),
                    StoreProblem::DatabaseRestored { from } => (
                        "Restored Baaz's database from its backup".to_owned(),
                        format!("Baaz did not quit cleanly and the database was damaged, so {from} was used. The damaged file was kept beside it."),
                    ),
                    StoreProblem::DatabaseUnavailable { error } => (
                        "Couldn't open Baaz's database".to_owned(),
                        format!("{error}. Changes made now will not be saved."),
                    ),
                    StoreProblem::WriteFailed { name, error } => (
                        format!("Couldn't save {name}"),
                        format!("{error}. Recent changes are not on disk yet."),
                    ),
                };
                if overlays.toasts.iter().any(|toast| toast.title.as_ref() == title) {
                    continue;
                }
                overlays.toast(title, body, cx);
            }
        });
    }

    /// Hang up every provider lane's child this window holds — the open
    /// session's, every parked one's (with a view or without) and the
    /// browser chat's: quit shuts runtimes down, not views, then the shared `muse serve` child, which no lane owns
    /// What app quit calls so no `claude`, `codex` or
    /// `muse` child outlives the app; dropping the runtimes would do the same through
    /// [`Drop`](crate::session::SessionRuntime), but quit should not rely on
    /// teardown order. Quitting with a switch pending cancels it too, so an
    /// open that lands after teardown is discarded instead of activating.
    ///
    /// A provider draft still opening has no child in any view yet: its
    /// open (`provider_open_work`) is told to hang the child up as soon as
    /// it answers, on the background thread, so no window is needed.
    ///
    /// Last, every command an agent started in Baaz's terminal that still
    /// runs has its process group ended: the closing ptys hang
    /// their shells up, but a server that ignores the hang-up would outlive
    /// the app.
    pub(crate) fn shutdown_provider_views(&mut self, cx: &mut Context<Self>) {
        self.open_state.provider_opens_cancelled.store(true, std::sync::atomic::Ordering::SeqCst);
        self.cancel_pending_switch(cx);
        // Every running turn ends in its view with
        // what streamed and an "Interrupted — Baaz quit" row, and is kept
        // in Baaz's transcript store once its child is gone (so the
        // fingerprint is the file's last word): a reopen shows it.
        let kept = self.settle_running_turns_for_quit(cx);
        self.registry.shutdown_all(self.active.as_ref(), cx);
        let state = crate::store::support_dir();
        for (provider, session_id, muse_stamp, turns) in kept {
            crate::transcripts::record_settled(&state, &provider, &session_id, muse_stamp, 0, &turns);
        }
        self.hub.read(cx).shutdown();
        self.terminal_dock.read(cx).host().read(cx).end_all_tasks(cx);
    }

    /// Settle every runtime with a turn in flight for the quit
    /// (enumerated by `registry.iter_running`, the same list
    /// `maybe_confirm_quit` asks about and `shutdown_all` hangs up): each
    /// one's provider, id, Muse index stamp and turn list, to keep.
    pub(crate) fn settle_running_turns_for_quit(&mut self, cx: &mut Context<Self>) -> Vec<(String, String, Option<i64>, Vec<aui_protocol::Turn>)> {
        let running = self.registry.iter_running(self.active.as_ref(), cx);
        let mut kept = Vec::new();
        for runtime in running {
            let (provider, session_id) = {
                let rt = runtime.read(cx);
                (rt.provider_kind().as_str().to_owned(), rt.session_id.clone())
            };
            if let Some(turns) = runtime.update(cx, |rt, cx| rt.settle_for_quit(cx)) {
                crate::baaz_log!("quit: kept the running turn of {session_id} ({} turns)", turns.len());
                let muse_stamp = self.session_list.read(cx).index.get(&session_id).and_then(|entry| entry.updated_at_us);
                kept.push((provider, session_id, muse_stamp, turns));
            }
        }
        kept
    }

    /// The inline state for a provider that could not start (Z4, typed in
    /// docs/71 §3) of a session that never opened: the title, one sentence
    /// from the failure's kind, the failure's own words only when they add
    /// to it ([`crate::provider_status::failure_detail`]), the child's last
    /// stderr lines in a mono well, then
    /// a retry or sign-in check, an applicable setup action, and
    /// Providers…, over a disabled composer
    /// naming the provider. This is deliberately not a session view, so no
    /// transcript — and no billing hold — from anywhere else can render
    /// here.
    fn render_provider_open_error(
        &self,
        _window: &mut Window,
        cx: &mut Context<Self>,
        failure: &LaunchFailure,
    ) -> AnyElement {
        let p = cx.aui().colors;
        let id = failure.provider;
        let own_sign_in = id == ProviderId::Acp && failure.kind == crate::provider_status::FailureKind::SignedOut;
        let label = if id == ProviderId::Acp { "the agent" } else { id.label() };
        // The click handlers re-run the failed open, run the kind's own
        // D5 flow, or open Settings on the Providers section. Each wrapper
        // carries the role and the human label: `button` has no aria
        // builder of its own, so the header toggle wraps it the same way.
        let retry = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| {
            this.retry_provider_open(window, cx);
        });
        let providers = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            this.open_providers(cx);
        });
        let (title, retry_label) = if failure.session_id.is_some() {
            (format!("Couldn't reopen {label}"), format!("Retry reopening {label}"))
        } else {
            (format!("Couldn't start {label}"), format!("Retry starting {label}"))
        };
        let (retry_word, retry_label, sentence) = if own_sign_in {
            ("Check again", "Check the agent's sign-in again".into(), "The agent needs you to sign in.".into())
        } else {
            ("Retry", retry_label, failure.kind.sentence(label))
        };
        // The raw failure only when it adds to the sentence and the well
        // (never the same fact twice).
        let detail = failure.kind.detail(&failure.message, &sentence, &failure.stderr_excerpt);
        let mut actions = h_flex().gap(px(scale::SP_2)).mt(px(scale::SP_2)).child(
            div()
                .id("reopen-failed-retry")
                .role(gpui::Role::Button)
                .aria_label(retry_label)
                .child(button("reopen-retry", retry_word).primary().on_click(retry)),
        );
        if let Some(action) = failure.kind.action().filter(|_| id != ProviderId::Acp) {
            let run = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                this.run_failure_action(id, action, window, cx);
            });
            actions = actions.child(
                div()
                    .id("launch-failed-action")
                    .role(gpui::Role::Button)
                    .aria_label(format!("{} {label}", action.label()))
                    .child(button("launch-failed-kind", action.label()).on_click(run)),
            );
        }
        actions = actions.child(
            div()
                .id("reopen-failed-providers")
                .role(gpui::Role::Button)
                .aria_label("Open Providers settings")
                .child(button("reopen-providers", "Providers…").on_click(providers)),
        );
        let mut body = v_flex()
            .flex_1()
            .items_center()
            .justify_center()
            .gap(px(scale::SP_3))
            .pb(px(HERO_LIFT))
            .px(px(scale::SP_7))
            // The empty-state type: title Subtitle, the
            // sentence Body `fg-muted`, any detail Caption.
            .child(div().text_role(aui_tokens::TextRole::Subtitle, cx).text_color(p.ink).child(title))
            .child(div().text_role(aui_tokens::TextRole::Body, cx).text_color(p.fg_muted).child(sentence))
            .children(detail.map(|detail| div().text_role(aui_tokens::TextRole::Caption, cx).text_color(p.fg_muted).child(detail)));
        if !failure.stderr_excerpt.is_empty() {
            // The child's own last words, verbatim and at most twelve
            // lines: what a person (or a bug report) needs to tell a
            // missing login from a crash.
            body = body.child(
                div()
                    .id("launch-failed-stderr")
                    .role(gpui::Role::Log)
                    .aria_label(format!("{label}'s last output"))
                    .w_full()
                    .max_w(px(LAUNCH_STDERR_MAX_W))
                    .mt(px(scale::SP_2))
                    .px(px(scale::SP_3))
                    .py(px(scale::SP_2))
                    // A nested block: one fill step up, no edge, as the dialog's detail block (2.8).
                    .rounded(px(scale::R_SM))
                    .bg(p.surface_3)
                    .mono(TextRole::Caption, cx)
                    .text_color(p.fg_muted)
                    .child(failure.stderr_excerpt.join("\n")),
            );
        }
        // No composer stand-in under the view: "<Provider> is not available"
        // was wrong for a missing history or a dead first start, and the
        // view above already says what happened and what to do.
        v_flex().size_full().child(body.child(actions)).into_any_element()
    }

    /// The failure view's typed action (docs/71 §3), each the D5 flow of
    /// the same name: Install and Update open the setup sheet with the
    /// command typed, Sign in runs the provider's own sign-in.
    pub(crate) fn run_failure_action(
        &mut self,
        id: ProviderId,
        action: crate::provider_status::FailureAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use crate::provider_status::FailureAction;
        match action {
            FailureAction::SignIn => self.banner_sign_in(id, window, cx),
            FailureAction::Install => {
                self.connect_provider_action(id, aui::screens::ProviderAction::Install, window, cx)
            }
            FailureAction::Update => {
                self.connect_provider_action(id, aui::screens::ProviderAction::Update, window, cx)
            }
        }
    }

    fn render_no_session(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        if self.current_project(cx).is_none() {
            let start = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                this.new_session(window, cx)
            });
            let choose = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.choose_project_folder(window, cx));
            let drop = cx.listener(|this: &mut Self, paths: &ExternalPaths, window, cx| {
                this.adopt_dropped(paths.paths().to_vec(), window, cx);
            });
            // Nothing adopted is not a dead end any more: the default
            // workspace means a first launch can ask something straight
            // away, and adopting a folder is the other thing it can do
            // rather than the only one.
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(scale::SP_3))
                .pb(px(HERO_LIFT))
                .on_drop(drop)
                .child(crate::mascot::boot_mascot(window, cx))
                .child(div().text_role(aui_tokens::TextRole::Title, cx).text_color(p.ink).child("Ready when you are"))
                .child(
                    div()
                        .text_role(aui_tokens::TextRole::Body, cx)
                        .text_color(p.fg_muted)
                        .child("Start a session now, or add a project folder to work in."),
                )
                .child(
                    h_flex()
                        .gap(px(scale::SP_2))
                        .mt(px(scale::SP_2))
                        .child(button("hero-new", "New session").primary().icon(IconName::Plus).on_click(start))
                        .child(button("hero-choose", "Add project").icon(IconName::Folder).on_click(choose)),
                )
                .into_any_element();
        }
        // An empty state: the mascot at 72, the title in
        // Subtitle, one Body line in `fg-muted`, one button.
        let new = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.new_session(window, cx));
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .gap(px(scale::SP_3))
            .pb(px(HERO_LIFT))
            .child(crate::mascot::empty_mascot(window, cx))
            .child(div().text_role(aui_tokens::TextRole::Subtitle, cx).text_color(p.ink).child(self.workspace_name(cx)))
            .child(
                div()
                    .text_role(aui_tokens::TextRole::Body, cx)
                    .text_color(p.fg_muted)
                    // A list still loading is not an empty one.
                    .child(if self.visible_sessions(cx).is_empty() && !self.session_list.read(cx).loading() {
                        "\u{2318}N starts your first session here."
                    } else {
                        "Pick a session on the left, or \u{2318}N to start one."
                    }),
            )
            .child(
                div()
                    .mt(px(scale::SP_2))
                    .child(button("new-session", "New session").primary().icon(IconName::Plus).on_click(new)),
            )
            .into_any_element()
    }

    /// Reveal a created file from the search palette in Finder.
    ///
    /// `rest` is `<session_id>:<workspace-relative path>`. The join is
    /// against the hit's own workspace — the session's, not this window's —
    /// so a file created in project A reveals under A while B is current. A
    /// path that no longer exists is a toast, not a reveal of whatever
    /// happens to sit at the workspace root.
    pub(crate) fn reveal_created(&mut self, rest: &str, cx: &mut Context<Self>) {
        let Some((session_id, path)) = rest.split_once(':') else { return };
        let workspace =
            self.session_list.read(cx).sessions.iter().find(|e| e.id == session_id).and_then(|e| e.workspace.clone());
        let full = match workspace {
            Some(root) => std::path::PathBuf::from(root).join(path),
            None => self.args.workspace.join(path),
        };
        if !full.is_file() {
            self.overlays.update(cx, |overlays, cx| {
                overlays.toast("File not found", format!("{path} is no longer in this workspace."), cx);
            });
            return;
        }
        cx.reveal_path(&full);
    }


}

impl Render for Harness {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The whole-frame instrument's start; the trailing marker below
        // closes it after paint (see `session::draw_end_marker`).
        session::note_draw_start();
        crate::log::crumb("render");
        crate::sidebar_view::note_baaz_render();
        crate::log::note_root_render();
        self.trace_root_frame(cx);
        // The drop cover lasts only while a drag does. However the
        // drag ended — even where no element heard the exit — a cover with
        // no drag behind it comes off before this frame composes the
        // column's overlay and decides which pages show.
        if self.browser.read(cx).drop_cover && !cx.has_active_drag() {
            self.end_file_drag(cx);
        }
        // The connect screen owns the whole window on a first run; the shell
        // is not built behind it. Any other launch renders the shell at once:
        // a slow or signed-out Muse never gates the window.
        let body: AnyElement = if self.connect_open(cx) {
            aui::shell::place_native_lights(window, cx);
            self.compose_connect(cx)
        } else {
            // The column is its own cached view: clean,
            // gpui reuses its retained subtree and only the centre rebuilds.
            // `size_full` is what the column wears itself (the pane's render
            // fills its cell), so the cached layout resolves to the same
            // bounds the shell offers and any resize re-renders through the
            // bounds key.
            // No `.cached(...)` while assistive tech is on — see `render_centre`.
            // While Settings is open the left column shows the
            // section list instead of the session sidebar, and the
            // centre+right merge into the settings surface (right pane
            // and terminal hidden, not closed — their state is untouched
            // and restored on exit).
            let settings_open = self.settings_open(cx);
            let right_open = crate::layout::Layout::get(cx).right_open && !settings_open;
            // The Settings page fills three slots: its section
            // list, its surface, and the bar's crumbs and close.
            let (settings_nav, settings_surface, settings_chrome) = match settings_open.then(|| self.compose_settings(window, cx)) {
                Some((nav, surface, chrome)) => (Some(nav), Some(surface), Some(chrome)),
                None => (None, None, None),
            };
            // The column's facts go in before it is composed: only what the
            // root alone knows, and a notify of the pane only when it moved
            // (`compose_sidebar`). A root render that changed none of them
            // leaves the cached column alone.
            if settings_nav.is_none() {
                self.compose_sidebar(window, cx);
            }
            let sidebar: AnyElement = if let Some(nav) = settings_nav {
                nav
            } else if window.is_a11y_active() {
                self.sidebar_pane.clone().into_any_element()
            } else {
                self.sidebar_pane.clone().cached(StyleRefinement::default().size_full()).into_any_element()
            };
            let centre = if let Some(content) = settings_surface {
                match self.render_corner_stack(false, cx) {
                    Some(stack) => div().relative().size_full().child(content).child(Self::corner_at_sheet_bottom(stack)).into_any_element(),
                    None => content,
                }
            } else {
                self.render_centre(window, cx)
            };
            // The right pane is its own entity: this frame's facts
            // go in (the project, the active session, the pending switch, the
            // session's page — built here, where the window is at hand, while
            // the pane stands open on it), and the view comes back. It draws
            // from its own read cache — no subprocess or filesystem I/O of its
            // own — and is deliberately not `.cached(...)` like the sidebar
            // and transcript columns: the facts arrive during this render, so
            // a retained subtree would draw last frame's. In Browse its tab
            // row goes in the column's 44 px header; in Sessions
            // there is none and the shown screen's row is the title bar.
            let right = self.compose_right_pane(window, cx);
            let header_right_el = self.right_pane.update(cx, |pane, cx| pane.actions(window, cx));
            // One shell for every page (flat): the sidebar column
            // full height with the chrome row at its top; the centre and the
            // right pane plain columns, each with its 44 px header and line;
            // closed, nothing stays (not even the lights) and the top or
            // left edge peeks the sidebar. Settings puts its section list in the column,
            // its breadcrumb and close button in the centre header. Sessions animates (ease-out, the centre's content laid out
            // once at the resting width); Browse is instant — the native page
            // cannot follow a per-frame resize without jank — and cuts a hole
            // for the peek so it shows over the page.
            let browse = crate::layout::Layout::get(cx).mode == layout::Mode::Browse && !settings_open;
            let chrome = if let Some(chrome) = settings_chrome {
                self.browser.update(cx, |browser, cx| browser.cut_holes(Vec::new(), None, cx));
                chrome
            } else {
                self.render_bar_chrome(window, cx)
            };
            let holes = cx.entity().downgrade();
            let (right_width, right_resizing) = (self.right_width(cx), self.right_pane.read(cx).resize.active);
            // Maximised: the pane fills the window right
            // of the sidebar and the centre, header and all, hides.
            let right_fills = self.right_fills(cx);
            let (sidebar_width, sidebar_resizing) = (self.sidebar_width(cx), self.sidebar_resizing(cx));
            let right_snap = self.right_pane.update(cx, |pane, _| pane.take_snap());
            // Painted lights off: the window owns real, glossy ones, and
            // the painted set only ever stacked underneath them.
            let mut shell = app_shell("shell")
                .native_lights(true)
                .animate(!browse)
                .page_sheet(browse)
                .sidebar_width(px(sidebar_width))
                .right_width(px(right_width))
                .resizing(sidebar_resizing || right_resizing || right_snap)
                .sidebar_open(crate::layout::Layout::get(cx).sidebar_open)
                .right_open(right_open)
                .right_fill(right_fills)
                .sidebar(sidebar)
                .chrome_lead(chrome.lead)
                .peek_open(self.capture.peek_pinned())
                .on_hover_zones({
                    let zones_to = self.browser.downgrade();
                    move |zones, _, cx| {
                        let _ = zones_to.update(cx, |this, cx| this.set_browse_hover_zones(zones, cx));
                    }
                })
                .on_overlay_bounds(move |rects, window, cx| {
                    let _ = holes.update(cx, |this, cx| {
                        this.window_sync.sync_traffic_lights(rects.is_empty(), window, cx);
                        // A pane filling the window has its page under the
                        // peek (sidebar closed): the peek cuts through it.
                        let pane_page = (this.right_fills(cx) && crate::layout::right_kind(crate::layout::Layout::get(cx)) == layout::RightKind::Browser)
                            .then(|| this.existing_browser(cx))
                            .flatten();
                        this.browser.update(cx, |browser, cx| browser.cut_holes(rects, pane_page, cx));
                    });
                })
                .right(right)
                .centre(centre);
            if let Some(header_right) = header_right_el {
                shell = shell.header_right(header_right);
            }
            if let Some(switch) = chrome.switch {
                shell = shell.chrome_switch(switch);
            }
            if let Some(title) = chrome.title {
                shell = shell.chrome_title(title);
            }
            if let Some(right) = chrome.right {
                shell = shell.chrome_right(right);
            }
            // A-013: the pane toggles, the terminal and the session menu
            // stand at the window's right edge whether the pane is open or
            // not; the pane's row leaves them the room the shell reports.
            match chrome.end {
                Some(end) => {
                    let pane = self.right_pane.downgrade();
                    shell = shell.header_end(end).on_header_end_room(move |room, _, cx| {
                        let _ = pane.update(cx, |pane, cx| {
                            if (pane.header_end_room - f32::from(room)).abs() > 0.5 {
                                pane.header_end_room = f32::from(room);
                                cx.notify();
                            }
                        });
                    });
                }
                None => {
                    if self.right_pane.read(cx).header_end_room != 0.0 {
                        self.right_pane.update(cx, |pane, cx| {
                            pane.header_end_room = 0.0;
                            cx.notify();
                        });
                    }
                }
            }
            if !settings_open {
                shell = shell.peek(self.sidebar_pane.clone().into_any_element());
            }
            let shell = shell.into_any_element();
            // The strip sits over the divider, centred on the settled edge:
            // the handle reports the drag, this only positions it. Hidden
            // with the sidebar: there is no divider to grab on the rail.
            let mut stack = div().relative().size_full().child(shell);
            if crate::layout::Layout::get(cx).sidebar_open {
                let press = cx.entity().downgrade();
                let travel = cx.entity().downgrade();
                let release = cx.entity().downgrade();
                stack = stack.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .left(px(self.sidebar_width(cx) - RESIZE_HANDLE_W / 2.0))
                        .child(
                            resize_handle("sidebar-resize")
                                .on_drag_start(move |x, _, cx| {
                                    press.update(cx, |this, cx| this.begin_resize(x, cx)).ok();
                                })
                                .on_drag(move |x, _, cx| {
                                    travel.update(cx, |this, cx| this.drag_resize(x, cx)).ok();
                                })
                                .on_drag_end(move |_, cx| {
                                    release.update(cx, |this, cx| this.end_resize(cx)).ok();
                                }),
                        ),
                );
            }
            // The right strip sits over the right divider, centred on the
            // settled edge from the RIGHT: the pane fills the window's right
            // edge, so the divider stands `width` left of it. Hidden with
            // the pane: there is no divider to grab while it stands closed
            // (or while Settings hides the pane without closing it), nor
            // while it is maximised (its left edge is the sidebar's).
            if right_open && !right_fills {
                let press = cx.entity().downgrade();
                let travel = cx.entity().downgrade();
                let release = cx.entity().downgrade();
                stack = stack.child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        // Flat: the pane is a column flush with
                        // the window's right edge; the handle straddles its
                        // left divider (a handle 9 px inside
                        // the pane was where nobody aims).
                        .right(px(right_width - RESIZE_HANDLE_W / 2.0))
                        .id("right-resize-area")
                        .role(gpui::Role::Splitter)
                        .aria_label("Resize right pane")
                        .child(
                            resize_handle("right-resize")
                                .on_drag_start(move |x, _, cx| {
                                    press.update(cx, |this, cx| this.begin_right_resize(x, cx)).ok();
                                })
                                .on_drag(move |x, _, cx| {
                                    travel.update(cx, |this, cx| this.drag_right_resize(x, cx)).ok();
                                })
                                .on_drag_end(move |_, cx| {
                                    release.update(cx, |this, cx| this.end_right_resize(cx)).ok();
                                }),
                        ),
                );
            }
            stack.into_any_element()
        };
        // In Browse the overlay window hosts the modals over the live page
        // (`OverlayKind::Modal`): the main window draws neither.
        let modal_hosted = self.modal_overlay_wanted(cx);
        let dialog = if modal_hosted { None } else { self.compose_dialog(cx) };
        // The connect screen draws its own setup and import sheets
        // (`compose_connect`); drawing them here as well stacked a second
        // scrim under the first (the window behind went to 25 %).
        let connect_owns_sheets = self.connect_open(cx);
        let muse_sheet = self
            .render_muse_sheet(cx)
            .or_else(|| if connect_owns_sheets { None } else { self.compose_setup_sheet(cx) })
            .or_else(|| if connect_owns_sheets { None } else { self.render_import_sheet(cx) })
            .or_else(|| self.compose_chrome_import(cx));
        let palette = if modal_hosted { None } else { self.compose_palette(cx).or_else(|| self.compose_attach_picker(cx)) };
        // Mid-drag the overlay covers the window, so the drag survives the
        // pointer outrunning the 6 px strip; moves alone would go silent.
        // One overlay, not two: the two drags never run together, so it
        // routes every move to whichever one is in flight.
        let capture: Option<AnyElement> =
            (self.sidebar_resizing(cx) || self.right_pane.read(cx).resize.active).then(|| {
                let travel = cx.entity().downgrade();
                let release = cx.entity().downgrade();
                drag_capture_overlay("resize-capture")
                    .on_drag(move |x, _, cx| {
                        travel
                            .update(cx, |this, cx| {
                                if this.sidebar_resizing(cx) {
                                    this.drag_resize(x, cx);
                                } else {
                                    this.drag_right_resize(x, cx);
                                }
                            })
                            .ok();
                    })
                    .on_drag_end(move |_, cx| {
                        release
                            .update(cx, |this, cx| {
                                if this.sidebar_resizing(cx) {
                                    this.end_resize(cx);
                                } else {
                                    this.end_right_resize(cx);
                                }
                            })
                            .ok();
                    })
                    .into_any_element()
            });
        let overflow = self.render_overflow_menu(cx);
        let right_views = self.render_right_views_menu(cx);
        let row_detail = self.render_row_detail(cx);
        let project_menu = self.render_project_menu(cx);
        let files_menu = self.right_pane.update(cx, |pane, cx| pane.render_files_menu(cx));
        // Z7a, the native-overlay rule: hide every native webview this frame
        // covers (the page is composited above gpui, so gpui cannot draw
        // over it — the host takes the view out instead), through the one
        // occlusion owner. The pages' own reconcile (navigations, history,
        // screenshots, the tabs write) runs from their changes, not here.
        self.occlude_pages(window, cx);
        // A cover waits for the covered page's picture: until it stands in,
        // the live page is still above gpui, so the cover would show only
        // where it misses the page (the scrim dimmed the sidebar first).
        // Held covers stay mounted — the palette keeps the keyboard — and
        // paint transparent; the frames keep coming until the page settles.
        let hold_covers = self.browser.read(cx).browser_cover_settling(cx);
        if hold_covers {
            aui_motion::request_frame(window);
        }
        let held = |cover: Option<AnyElement>| {
            cover.map(|cover| {
                if hold_covers {
                    div().absolute().inset_0().opacity(0.0).child(cover).into_any_element()
                } else {
                    cover
                }
            })
        };
        let (palette, dialog, muse_sheet) = (held(palette), held(dialog), held(muse_sheet));
        let (overflow, project_menu, right_views) = (held(overflow), held(project_menu), held(right_views));
        // The keyboard moves off the frame: the palette takes it
        // as it opens and a closed overlay gives it back from the settle
        // (`Harness::settle`), or at the end of the frame that unmounted the
        // focused element (`on_focus_lost`). The frame only notes what holds
        // it — a read.
        // What the next overlay to open gives the keyboard back to.
        let focused = window.focused(cx);
        self.overlays.update(cx, |overlays, _| overlays.stack.note_focus(focused));
        let root =
            div()
                .size_full()
                .relative()
                // Browse adds its context on the SAME node as `AuiRoot`, so
                // both sit at one depth and the later table row wins (⌘W =
                // close tab after ⌘W = close window). An ancestor wrapper
                // lost to the deeper `AuiRoot` binding; a child wrapper was
                // never on the focused path.
                .key_context(if crate::layout::Layout::get(cx).mode == layout::Mode::Browse {
                    BROWSE_ROOT_CONTEXT
                } else {
                    aui::keys::ROOT_CONTEXT
                })
                .track_focus(&self.window_sync.focus_root)
                // A mouse-down outside the browser page's rect hands the
                // keyboard back when the page holds it. Capture phase, next
                // to `track_pointer`, and never consuming: the click still
                // reaches its target.
                .capture_any_mouse_down(cx.listener(
                    |this, event: &gpui::MouseDownEvent, window, cx| {
                        this.release_browser_keyboard_on_mouse_down(event, window, cx);
                    },
                ))
                // A file drag that leaves the window, or drops where
                // the session column's own drop does not catch it (the right
                // pane, the sidebar), ends the drop cover and the column's
                // overlay. Only the column's drop used to, so a cancelled
                // drag kept every session's Page hidden.
                .on_file_drop_exit(cx.listener(|this, _: &gpui::FileDropEvent, _, cx| this.end_file_drag(cx)))
                .on_drop(cx.listener(|this, _: &ExternalPaths, _, cx| this.end_file_drag(cx)))
                .on_action(cx.listener(|this, _: &OpenModelMenu, _, cx| this.open_picker(MenuKind::Model, cx)))
                // The window's own shortcuts sit here, on the root, so they
                // reach a handler wherever the keyboard rests (A-036, A-047,
                // A-054): on the chat column they were skipped whenever focus
                // sat on the root itself — after a click in the transcript,
                // the right pane or an empty frame — and ⌘⇧D, ⌃`, ⌘F did
                // nothing. The pane shortcuts do nothing while Settings stands
                // open (it hides the pane without writing its state, B11b), as
                // `toggle_terminal` already does.
                .on_action(cx.listener(|this, _: &FindInTranscript, window, cx| {
                    // Sessions with a session open; Settings and
                    // Skills keep their own ⌘F (their contexts sit deeper), and
                    // Browse never reaches here (the binding excludes it).
                    if this.transcript_find_available(cx) {
                        this.with_session(cx, |view, cx| view.open_find(window, cx));
                    } else {
                        cx.propagate();
                    }
                }))
                .on_action(cx.listener(|this, _: &FindNextInTranscript, _, cx| {
                    let stepped = this.transcript_find_available(cx)
                        && this.active.clone().is_some_and(|view| view.update(cx, |view, cx| view.find_step(true, cx)));
                    if !stepped {
                        cx.propagate();
                    }
                }))
                .on_action(cx.listener(|this, _: &FindPrevInTranscript, _, cx| {
                    let stepped = this.transcript_find_available(cx)
                        && this.active.clone().is_some_and(|view| view.update(cx, |view, cx| view.find_step(false, cx)));
                    if !stepped {
                        cx.propagate();
                    }
                }))
                .on_action(cx.listener(|this, _: &JumpNextWaiting, window, cx| {
                    this.jump_to_next_waiting(window, cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleTerminal, window, cx| {
                    this.toggle_terminal(window, cx);
                }))
                .on_action(cx.listener(|this, _: &ToggleRightPane, window, cx| {
                    if this.settings_open(cx) {
                        return;
                    }
                    this.toggle_right(cx);
                    // B7fix2: the key builds the real webview itself, with the
                    // window — render never constructs first.
                    this.prewarm_browser_in(window, cx);
                }))
                .on_action(cx.listener(|this, _: &ShowRightChanges, _, cx| {
                    if this.settings_open(cx) {
                        return;
                    }
                    this.select_right(layout::RightKind::Changes, cx);
                }))
                .on_action(cx.listener(|this, _: &ShowRightFiles, _, cx| {
                    if this.settings_open(cx) {
                        return;
                    }
                    this.select_right(layout::RightKind::Files, cx);
                }))
                .on_action(cx.listener(|this, _: &ShowRightBrowser, window, cx| {
                    if this.settings_open(cx) {
                        return;
                    }
                    this.select_right(layout::RightKind::Browser, cx);
                    // B7fix2: the key builds the real webview itself, with the
                    // window — render never constructs first.
                    this.prewarm_browser_in(window, cx);
                }))
                // ⌘C over a transcript selection: the press leaves the keyboard
                // with this root, so the handler sits here, on the focused
                // path (on the composer column it was never reached).
                .on_action(cx.listener(|this, _: &CopySelection, window, cx| {
                    let copied = this.pending_switch_dest(cx).is_none()
                        && this.active.clone().is_some_and(|view| view.update(cx, |view, cx| view.copy_selected(window, cx)));
                    if !copied {
                        cx.propagate();
                    }
                }))
                .on_action(cx.listener(|this, _: &OpenEffortMenu, _, cx| this.open_picker(MenuKind::Effort, cx)))
                .on_action(cx.listener(|this, _: &ToggleAgentLine, window, cx| this.toggle_agent_card(window, cx)))
                .on_action(cx.listener(|this, _: &ToggleAgentCard, window, cx| this.toggle_agent_card(window, cx)))
                .on_action(cx.listener(|this, _: &ToggleAgentColumn, _, cx| this.toggle_agent_column(cx)))
                .on_action(cx.listener(|this, _: &OpenModeMenu, _, cx| this.open_picker(MenuKind::Mode, cx)))
                .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| this.toggle_sidebar(cx)))
                .on_action(cx.listener(|this, _: &NewSession, window, cx| {
                    // ⌘T lands on the new-tab page with the field focused
                    // (B2a-H4): in Browse it opens a blank person tab,
                    // never a chat session.
                    if crate::layout::Layout::get(cx).mode == layout::Mode::Browse {
                        this.new_browse_sidebar_tab(window, cx);
                        return;
                    }
                    // ⌘N leaves Settings only when the new session actually
                    // lands: `activate` exits for the navigation, so a ⌘N
                    // that starts nothing keeps the page.
                    this.new_session(window, cx)
                }))
                .on_action(cx.listener(|this, _: &AddProject, window, cx| this.add_project_key(window, cx)))
                .on_action(cx.listener(|this, _: &Interrupt, _, cx| this.interrupt(cx)))
                .on_action(cx.listener(|this, _: &Cancel, window, cx| this.cancel(window, cx)))
                .on_action(cx.listener(|this, _: &FocusSearch, window, cx| this.open_search(window, cx)))
                .on_action(|_: &MinimizeWindow, window, _| window.minimize_window())
                .on_action(|_: &ZoomWindow, window, _| window.zoom_window())
                .on_action(cx.listener(|this, _: &ToggleTheme, window, cx| {
                    // The opposite of what the window paints, stored as the
                    // Appearance choice so Settings shows what is painted.
                    let next = if cx.aui().kind.is_dark() {
                        crate::layout::ThemePref::Light
                    } else {
                        crate::layout::ThemePref::Dark
                    };
                    this.set_theme_pref(next, Some(window), cx)
                }))
                .on_action(cx.listener(|this, _: &ShowAbout, _, cx| this.show_about(cx)))
                // ⌘, (and File → Settings…): the last-visited section this
                // run, General on first open — an empty target spells that
                // (`normalize_settings_target`). Never a toggle.
                .on_action(cx.listener(|this, _: &OpenSettings, _, cx| this.open_settings_page("", cx)))
                .on_action(cx.listener(|this, _: &ShowDocs, _, _| this.show_docs()))
                .on_action(cx.listener(|_, _: &ShowLogs, _, _| {
                    // The current log, selected in its folder; nothing is sent.
                    if !crate::runtime::captures() {
                        crate::open_in::reveal_folder(crate::store::support_dir().join("logs").join(crate::log::LOG_FILE));
                    }
                }))
                .on_action(cx.listener(|this, _: &aui::keys::TogglePalette, _, cx| {
                    this.open_palette(PaletteKind::Commands, cx)
                }))
                // `aui::keys` binds ⌘\ to *its own* `ToggleRightPane`, a
                // different action type from baaz's same-named one (bound
                // to ⌘⌥B and handled on the centre below) — two crates,
                // one name. Nothing listened for the library's, so ⌘\
                // dispatched into the void. Handle it here, on the root,
                // next to the library's other actions.
                .on_action(cx.listener(|this, _: &aui::keys::ToggleRightPane, window, cx| {
                    this.toggle_right(cx);
                    // B7fix2: the key builds the real webview itself, with
                    // the window — render never constructs first.
                    this.prewarm_browser_in(window, cx);
                }));
        let root = crate::browser::BrowserView::window_actions(&self.browser, root, cx);
        let root = aui::keys::track_pointer(
            root
                .on_action(|_: &FocusNext, window, cx| {
                    aui::keys::set_keyboard_nav(true, cx);
                    window.focus_next(cx);
                })
                .on_action(|_: &FocusPrev, window, cx| {
                    aui::keys::set_keyboard_nav(true, cx);
                    window.focus_prev(cx);
                })
                .child(body)
                .children(capture)
                .children(palette)
                .children(dialog)
                .children(muse_sheet)
                .children(row_detail)
                .children(overflow)
                .children(right_views)
                .children(project_menu)
                .children(files_menu)
                // Painted last: the whole-frame instrument's end. Zero-size,
                // paints nothing, takes no space — captures are unaffected.
                .child(session::draw_end_marker()),
        );
        // B2a-H3b: while in Browse the window wears `BaazBrowse` on an
        // ancestor of the focus-root div below (which owns `track_focus`
        // and `AuiRoot`), never in Sessions. Focus resting on the root —
        // the first frame, after overlays close, after a routed page key —
        // still carries both contexts, so ⌘W closes a tab in Browse and
        // the window in Sessions; a child wrapper would sit below the
        // focused node and never apply.
        root.into_any_element()
    }
}

/// Where Help → Baaz Documentation looks for the docs folder: beside the
/// working directory first, then three ancestors above the executable
/// (`target/debug/baaz` is three levels below the repo root: the exe
/// itself, `debug/`, `target/`). Pure so tests can drive it.
/// `find_docs_dir`, resolved once and cached: neither the working directory
/// nor the executable path change while the app runs, so probing the
/// filesystem for it on every `show_docs` keypress
/// gains nothing over doing it the first time.
fn docs_dir() -> Option<&'static std::path::Path> {
    static DOCS_DIR: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    DOCS_DIR
        .get_or_init(|| {
            let cwd = std::env::current_dir().ok();
            let exe = std::env::current_exe().ok();
            find_docs_dir(cwd.as_deref(), exe.as_deref())
        })
        .as_deref()
}

fn find_docs_dir(
    cwd: Option<&std::path::Path>,
    exe: Option<&std::path::Path>,
) -> Option<std::path::PathBuf> {
    let from_cwd = cwd.map(|cwd| cwd.join("docs")).filter(|dir| dir.is_dir());
    if from_cwd.is_some() {
        return from_cwd;
    }
    exe.and_then(|exe| exe.ancestors().nth(3))
        .map(|root| root.join("docs"))
        .filter(|dir| dir.is_dir())
}

impl Harness {

    /// Help → Baaz Documentation: the docs folder in Finder.
    ///
    /// The docs live beside the repo, so this looks for them next to the
    /// working directory first (`cargo run` from the repo root) and then
    /// three ancestors above the executable (`target/debug/baaz` is
    /// three levels below the root). A bundled app moved away from the
    /// repo has no docs beside it, and that is an `eprintln`, not a dialog.
    fn show_docs(&mut self) {
        match docs_dir() {
            Some(dir) => {
                if crate::system_open::open_detached([dir]).is_err() {
                    crate::baaz_log!("could not reveal {}", dir.display());
                }
            }
            None => crate::baaz_log!("no docs folder beside the app"),
        }
    }

    /// ⌘⇧M / ⌃⌘E / ⌘⇧P: the same toggle the chip's own click does.
    fn open_picker(&mut self, kind: MenuKind, cx: &mut Context<Self>) {
        self.with_session(cx, |view, cx| view.toggle_picker(kind, cx));
    }

    /// Escape's first act (plan 4.6): close the newest overlay on the stack,
    /// tell the view that draws it, and run its own close. The stack queues
    /// the keyboard's way back for the root's settle. `false` when nothing was
    /// open.
    pub(crate) fn pop_overlay(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.pop_overlay_entry(cx)
    }

    /// Open `entry`, drawn by `view`, on the overlay stack: the view's own
    /// [`gpui::DismissEvent`] is how it closes (its Escape, its ✕, a click
    /// away, a finished flow), and the stack honours it newest-first
    /// ([`Self::dismiss_overlay_view`]).
    pub(crate) fn push_overlay_view<V: gpui::ManagedView>(
        &mut self,
        entry: crate::overlay_stack::Entry,
        view: &Entity<V>,
        cx: &mut Context<Self>,
    ) {
        let dismissed = cx.subscribe(view, |this: &mut Self, view, _: &gpui::DismissEvent, cx| {
            this.dismiss_overlay_view(view.entity_id(), cx);
        });
        let entry = entry.view(view.clone().into()).keep(dismissed);
        self.overlays.update(cx, |overlays, cx| overlays.push(entry, cx));
    }

    /// A view on the stack asked to be dismissed: the stack pops newest
    /// first, so an entry standing over the view (a menu opened over a
    /// sheet) closes before the view does — Escape and a click away close
    /// the newest overlay wherever the keyboard or the pointer is. A view no
    /// entry holds any more (closed already) changes nothing.
    pub(crate) fn dismiss_overlay_view(&mut self, view: gpui::EntityId, cx: &mut Context<Self>) {
        if self.overlays.read(cx).stack.holds_view(view) {
            self.pop_overlay_entry(cx);
        }
    }

    /// Close the top entry: notify the view that draws it, run its own
    /// close hook. `false` when nothing was open.
    pub(crate) fn pop_overlay_entry(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(entry) = self.overlays.update(cx, |overlays, cx| overlays.pop(cx)) else {
            return false;
        };
        let crate::overlay_stack::Entry { layer, owner, on_close, .. } = entry;
        if let Some(owner) = owner {
            let app: &mut gpui::App = cx;
            app.notify(owner);
        }
        // The stack's own notify (it popped) redraws the root, and with it
        // whatever the close hook changed here.
        if let Some(on_close) = on_close {
            on_close(layer, self, cx);
        }
        true
    }

    /// ⌃C, and Escape on an empty composer: stop and retract.
    /// A no-op while a provider switch is pending — the running turn,
    /// if any, belongs to the hidden session, and ⌃C must not reach it.
    fn interrupt(&mut self, cx: &mut Context<Self>) {
        if self.pending_switch_dest(cx).is_some() {
            return;
        }
        if let Some(view) = self.active.clone() {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.person_interrupt(cx)));
        }
    }

    /// Escape: close the newest overlay (plan 4.6: every dialog, palette,
    /// menu, popover, sheet and inline rename is an entry on the overlay
    /// stack, so this function names none of them), and otherwise go back
    /// one step on what stands: the Settings and Skills pages, the right
    /// pane's view stack, the transcript's selection and a card's field —
    /// and last, stop the running turn if the composer is empty (spec §3.9).
    /// The ratchet in `tests/overlay_stack.rs` pins what it may call.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pop_overlay(window, cx) {
            return;
        }
        // The Settings page is the first thing Escape takes back:
        // recording → search → sub-page up → close+restore.
        if self.settings_open(cx) {
            self.settings_escape(cx);
            return;
        }
        // The Skills page is the next thing Escape takes back, from any
        // focus the window's own Cancel reaches (V1): the page's own
        // `SkillsClose` only fires with focus inside the page, so from the
        // dock or the sidebar nothing left it. One layer per press, through
        // the same `close_skills` the page's key takes — a dialog, then the
        // menu, then the page. A text field that consumes Escape never
        // reaches here, so field editing is untouched.
        if self.skills_open(cx) {
            self.close_skills(cx);
            return;
        }
        // An open file preview is the next thing Escape takes back: back
        // to the tree, keeping the selected marker and the scroll offset.
        if let Some((root, _)) = self.right_project(cx) {
            if self.with_right_pane(cx, |pane, cx| pane.close_file_preview_for(&root, cx)) {
                let focus = self.right_pane.read(cx).focus_handle(cx);
                window.focus(&focus, cx);
                return;
            }
        }
        // Then a pushed full output or image on the screen the pane shows
        // (docs/43 §2.9–2.10: ←, Esc and ⌘[ go back).
        if crate::layout::Layout::get(cx).right_open {
            let screen = crate::right::screen_index(crate::layout::right_kind(crate::layout::Layout::get(cx)));
            if self.right_pane.update(cx, |pane, cx| pane.pop_right_view(screen, cx)) {
                return;
            }
        }
        // A transcript text selection is the next thing Escape takes back.
        if let Some(view) = self.active.clone() {
            if view.update(cx, |view, cx| view.clear_selection(cx)) {
                return;
            }
        }
        // A card's open field is the next thing Escape takes back, before it
        // reaches for the running turn. It is no overlay: the field is part
        // of the card in the transcript, and closing it is the card's own
        // state, like the selection above.
        let field = self
            .active
            .clone()
            .map(|view| view.update(cx, |view, cx| view.close_card_field(cx)))
            .unwrap_or(false);
        if field {
            // The view redrew itself; the composer's focus rides the settle.
            self.arm_composer_focus(cx);
            return;
        }
        // The first run's regions strip is the last thing
        // Escape takes back before the running turn: it is no overlay, but
        // it stands over the column until it is dismissed.
        if self.active.is_some() && self.dismiss_regions_strip(cx) {
            return;
        }
        let empty = self.active.as_ref().is_some_and(|a| a.read(cx).draft_is_empty(cx));
        if empty {
            self.interrupt(cx);
        }
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;

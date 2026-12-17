//! The Settings page (⌘,, File → Settings…, the account menu's
//! "Settings…" / "Providers…" rows, `--steps settings[:<section>]`,
//! palette, `settings:<section>` deep links).
//!
//! Each page draws from its own module (`settings/<page>.rs`: general,
//! appearance, git, sidebar, notifications, browser, data, providers,
//! shortcuts, usage, memory, archived); what the window does for a row is
//! in `settings/actions.rs`. This file keeps the page entity, its route and
//! the row models the pages share.
//!
//! B11: Settings is a full page (`Route::Settings`), not a modal. While it
//! is open the left column shows the section list (with a "← Back" row at
//! its top) instead of the session sidebar; the centre+right columns merge
//! into one settings surface (content at most 720 px, centred, own scroll). The right pane and terminal dock are hidden, not closed —
//! their state is untouched and restored on exit.
//!
//! The switches and the Appearance theme stay in `layout.json` — there is
//! no second store, and no copy of it: the layout is one gpui global
//! ([`crate::layout::LayoutStore`]). The page's rows read it every frame,
//! and a switch intent flips the matching layout field through
//! [`crate::layout::Layout::update`] (the root's
//! [`Harness::flip_setting`](crate::app::Harness::flip_setting), which also
//! applies what a switch changes elsewhere), which writes the file and
//! re-renders every view that observes the global.
//!
//! The page is a [`Region`] entity (task 4.4): [`SettingsPage`] owns its
//! route ([`SettingsPageState`]), its Shortcuts search field and focus, the
//! Shortcuts rows and recording, and every menu and fold on its pages, and
//! renders itself — the surface as its view, the section list
//! ([`SettingsPage::render_nav`]) and the crumbs
//! ([`SettingsPage::render_crumbs`]) for the root to seat in the sidebar
//! column and the bar, the close button as its [`Region::actions`]. What
//! only the root knows (the archived sessions, the default browser, history,
//! the move plan, the import offer, the provider new sessions start in)
//! reaches it as [`SettingsFacts`], pushed every frame and before every root
//! call into it (`Harness::with_settings_page`); the provider cards read the
//! shared [`ProviderStatusModel`](crate::provider_model::ProviderStatusModel)
//! (the Codex sign-in, what a card waits on), which the page observes. What
//! reaches past it goes out as a [`SettingsEvent`]. Others ask the entity
//! whether it stands open (`Harness::settings_open`), never a copy.
//!
//! B11b decisions, kept here so every caller agrees:
//!
//! * While the page stands open, pane/terminal toggles and pane-kind
//!   commands are IGNORED with no state change (never "close Settings,
//!   then act"): [`Harness::toggle_right`](crate::app::Harness::toggle_right),
//!   `show_right`,
//!   [`toggle_terminal`](crate::app::Harness::toggle_terminal),
//!   [`new_terminal`](crate::app::Harness::new_terminal),
//!   `open_terminal_tab`, the
//!   matching palette actions and the `right:*` / `terminal-dock` /
//!   `files-select` step verbs all return early. The page hides the pane
//!   and dock without writing their state, so an ignored toggle keeps the
//!   restore exact.
//! * The page exits only when a navigation actually happens: every session
//!   switch lands through `activate`, which exits; a palette ACTION
//!   executed exits (except the ignored pane/terminal ones above).
//!   Merely opening the palette — or cancelling it — never exits.
//! * Opening arms the surface's focus (keyboard nav and ⌘F work at once);
//!   closing parks the composer next frame.
//!
//! Extensibility: a later section is one more id in
//! [`normalize_settings_target`] + [`SETTINGS_SECTIONS`], one more id in
//! [`apply_setting`]/[`setting_home`], and one more page arm in
//! [`SettingsPage::render_content`].
//!
//! The Shortcuts section is the exception to that shape: its rows come from
//! [`crate::keymap::effective_bindings`], cached on the page
//! ([`SettingsPage::shortcuts`], re-read on open, after every edit, and when
//! the window regains focus with the keymap file changed —
//! [`SettingsPage::reinstall_keymap`]), its edits go through
//! [`SettingsPage::handle_shortcut`], and "Open keymap"
//! ([`SettingsPage::open_keymap`]) hands the file to the person's editor.

mod git;
mod devices;
mod general;
mod appearance;
mod browser;
mod desktop;
mod data;
mod sidebar;
mod notifications;
mod providers;
mod shortcuts;
mod usage;
mod memory;
mod archived;
mod actions;
use shortcuts::{SHORTCUT_SEARCH_W, format_keystroke, is_bare_modifier, parse_shortcut_row_id, shortcut_is_editable};
pub(crate) use shortcuts::keystroke_glyphs;
#[cfg(test)]
pub(crate) use shortcuts::shortcut_row_id;
use memory::{memory_groups_cached, forget_memory_groups};


use aui::data::{button, icon_button, section, segmented, settings_row, switch, ButtonSize, SwitchIntent, SETTINGS_ROW_PAD_Y};
use aui::interact::{interactive, list_row, LIST_INSET, ROW_GAP};
use aui::overlay::ShortcutEdit;
#[cfg(feature = "probe")]
#[cfg(test)]
use aui::overlay::{SettingsRow, SettingsSection};
use aui::util::{h_flex, v_flex};
use aui_icons::IconName;
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use std::collections::{HashMap, HashSet};

use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, EventEmitter, FocusHandle, Focusable, SharedString, Task, Window};
use gpui_kit::base::input::{InputEvent, TextareaState};

use crate::app::{Harness, SettingsFind, SETTINGS_CONTEXT};
use crate::region::Region;
use crate::browser::toolbar::SearchEngine;
use crate::layout::{browser_download_dir, tilde_path, Layout};
use crate::providers::ProviderId;
use crate::layout::DensityToken as _;
use crate::layout::ThemeToken as _;
use crate::layout::LayoutGlobal as _;
use crate::layout::TextSizeToken as _;
use crate::providers::ProviderMark as _;

/// Flip one Settings switch in `layout` by row id. `false` is an unknown id,
/// ignored by every caller. Pure, so tests drive it without a window;
/// [`Harness::flip_setting`] and the `auto-*` step verbs run it inside
/// [`crate::layout::Layout::update`], which persists and redraws.
pub(crate) fn apply_setting(layout: &mut Layout, id: &str, on: bool) -> bool {
    match id {
        "summary_line" => layout.summary_line = on,
        "group_branch" => layout.group_branch = on,
        "check_updates" => {
            layout.check_updates = on;
            if !on {
                layout.available_update = None;
            }
        }
        "auto_title" => layout.auto_title = on,
        "auto_summary" => layout.auto_summary = on,
        "handoff_model_summary" => layout.handoff_model_summary = on,
        "fold_finished_turns" => layout.fold_finished_turns = on,
        "archive_on_merge" => layout.archive_on_merge = on,
        "notify_needs_you" => layout.set_notify(|n| n.needs_you = on),
        "notify_done" => layout.set_notify(|n| n.done = on),
        "notify_failed" => layout.set_notify(|n| n.failed = on),
        "notify_sound" => layout.set_notify(|n| n.sound = on),
        "notify_badge" => layout.set_notify(|n| n.badge = on),
        "adblock_enabled" => {
            layout.adblock.enabled = on;
            crate::browser::adblock::apply(&layout.adblock);
        }
        _ => return false,
    }
    true
}

/// What the Settings → Browser page's Chromium row opens: Chromium's own
/// settings surface, shown in a Browse person tab.
pub(crate) const CHROMIUM_SETTINGS_URL: &str = "chrome://settings";

/// Store the branch prefix as typed (normalised; blank or unusable is the
/// default, stored as nothing). Used by the Git & worktrees page's field.
pub(crate) fn set_worktree_branch_prefix(typed: &str, cx: &mut App) {
    let prefix = crate::layout::normalize_branch_prefix(typed)
        .filter(|prefix| prefix != baaz_core::worktrees::DEFAULT_BRANCH_PREFIX);
    if crate::layout::Layout::get(cx).worktree_branch_prefix != prefix {
        crate::layout::Layout::update(cx, |layout| layout.worktree_branch_prefix = prefix);
    }
}

/// The Settings content's widest measure ("content column max
/// 720"); the column adds its side padding, so its rows span at most this.
pub(crate) const SETTINGS_CONTENT_MAX: f32 = 720.0;
/// The Settings column's widest measure, centred in the surface: the
/// content plus its side padding. The Skills page takes the same column
/// (full width "looks too wide").
pub(crate) const SETTINGS_COLUMN_MAX: f32 = SETTINGS_CONTENT_MAX + 2.0 * SETTINGS_COLUMN_PAD_X;
/// The Settings column's side padding.
pub(crate) const SETTINGS_COLUMN_PAD_X: f32 = scale::SP_5;

/// Where the Settings nav's Back row starts inside the sidebar column, under
/// the chrome row's line: the list inset, as the sidebar's own
/// rows start. The flat shell lays no fade over the column's top.
pub(crate) const SETTINGS_NAV_TOP: f32 = LIST_INSET;
/// Where the Settings column's heading starts under the centre header's
/// line (the column's content begins under the header); the Skills page's
/// header takes the same inset.
pub(crate) const SETTINGS_COLUMN_TOP: f32 = scale::SP_6;
/// The space between a page's description and its first section, and
/// between sections: a section reads as a block of its own, not as rows
/// that run on from the heading.
pub(crate) const SETTINGS_SECTION_GAP: f32 = scale::SP_7;

/// The page's sections, in list order (a rule before Archived).
pub(crate) const SETTINGS_SECTIONS: &[(&str, &str)] = &[
    ("general", "General"),
    ("appearance", "Appearance"),
    ("sidebar", "Sidebar"),
    ("notifications", "Notifications"),
    ("devices", "Devices"),
    ("git", "Git & worktrees"),
    ("browser", "Browser"),
    ("desktop", "Desktop"),
    ("providers", "Providers"),
    ("usage", "Usage"),
    ("mcp", "MCP"),
    ("shortcuts", "Shortcuts"),
    ("memory", "Memory"),
    ("data", "Data"),
    ("archived", "Archived"),
];

/// Whether section `id` is listed on this Mac: Desktop only from the
/// macOS its tools run on.
pub(crate) fn section_shown(id: &str) -> bool {
    static MACOS: std::sync::OnceLock<Option<u32>> = std::sync::OnceLock::new();
    section_shown_on(id, *MACOS.get_or_init(mcp_bridge::desktop::macos_major))
}

/// [`section_shown`] on macOS `macos` (its major version).
pub(crate) fn section_shown_on(id: &str, macos: Option<u32>) -> bool {
    id != "desktop" || mcp_bridge::desktop::supported_on(macos)
}

/// One-line descriptions per page: the H1's muted line.
pub(crate) fn settings_blurb(section: &str) -> &'static str {
    match section {
        "general" => "Model housekeeping, the transcript and files. Changes apply live.",
        "appearance" => "How Baaz looks. Changes apply live.",
        "sidebar" => "What the session list shows. Changes apply live.",
        "notifications" => "When Baaz tells you a session needs you. Changes apply live.",
        "devices" => "Pair a phone to read and answer this Mac's sessions while you are away.",
        "git" => "Worktrees and pull requests. Changes apply live.",
        "browser" => "How Baaz browses: the assistant, tabs, search, downloads.",
        "desktop" => "What macOS must allow before agents can read and drive your other apps.",
        "providers" => "Turn providers on or off and manage their accounts.",
        "usage" => aui::screens::USAGE_BLURB,
        "mcp" => "The MCP servers your sessions can reach: the ones you add here, then what each provider's own files name.",
        "shortcuts" => "Click a keycap to rebind it, or edit the keymap file. Changes apply live.",
        "memory" => "What your agents remember, per project. Every provider reads the same notes.",
        "data" => "Where Baaz keeps your data, a copy of it, and the histories you can clear.",
        "archived" => "Sessions you archived, grouped by project.",
        _ if is_provider_subpage(section) => "Account and sign-in for this provider.",
        _ if site_subpage_origin(section).is_some() => "What this site may do, kept from your answers. Changes apply to its next ask.",
        _ => "Settings.",
    }
}

/// `true` for `providers/<wire>` sub-pages (Codex, Claude Code, Muse).
pub(crate) fn is_provider_subpage(section: &str) -> bool {
    provider_subpage_id(section).is_some()
}

/// The provider a sub-page names, or `None`. Pure, so tests drive it
/// without a window.
pub(crate) fn provider_subpage_id(section: &str) -> Option<ProviderId> {
    let wire = section.strip_prefix("providers/")?;
    ProviderId::parse_known(wire).filter(|provider| *provider != ProviderId::Acp)
}

/// Normalize a `settings:<target>` payload to a page id. Handles `""`
/// (last-visited, else General), bare section ids,
/// `providers/<wire>` sub-pages (`settings:providers/codex`), and row ids
/// (`settings:provider-enabled:codex` opens the row's home page, via
/// [`setting_home`]). Unknown ids open the first section. Pure, so steps
/// and tests share it.
pub(crate) fn normalize_settings_target(raw: &str, last_visited: &str) -> String {
    let target = raw.trim().trim_matches('/');
    if target.is_empty() {
        if !last_visited.is_empty() {
            return last_visited.to_owned();
        }
        return "general".to_owned();
    }
    let lower = target.to_lowercase();
    if lower == "providers/acp" {
        return "providers".into();
    }
    if SETTINGS_SECTIONS.iter().any(|(id, _)| *id == lower && section_shown(id)) {
        return lower;
    }
    if provider_subpage_id(&lower).is_some() || site_subpage_origin(&lower).is_some() {
        return lower;
    }
    if let Some(home) = setting_home(&lower) {
        // Sub-page rows name their section with a `/*` suffix.
        return home.strip_suffix("/*").unwrap_or(home).to_owned();
    }
    // Legacy dialog ids: the old modal's first section was Sidebar.
    if lower == "sidebar" {
        return "sidebar".to_owned();
    }
    "general".to_owned()
}

#[cfg(feature = "probe")]
/// Whether `settings:<raw>` names something the page can open: empty (the
/// last-visited section), a section id, a provider sub-page, a row id with
/// a home page, or the legacy `sidebar`. Everything
/// [`normalize_settings_target`] would quietly turn into General is
/// unknown, so a scripted step can refuse it.
pub(crate) fn settings_target_known(raw: &str) -> bool {
    let target = raw.trim().trim_matches('/');
    if target.is_empty() {
        return true;
    }
    let lower = target.to_lowercase();
    SETTINGS_SECTIONS.iter().any(|(id, _)| *id == lower && section_shown(id))
        || provider_subpage_id(&lower).is_some()
        || site_subpage_origin(&lower).is_some()
        || setting_home(&lower).is_some()
        || lower == "sidebar"
}

/// The section-list selection for a page id: a provider sub-page selects
/// Providers (its sub-pages nest under Providers, indented, only while
/// Providers is selected).
pub(crate) fn settings_parent(section: &str) -> &str {
    if is_provider_subpage(section) {
        "providers"
    } else if site_subpage_origin(section).is_some() {
        "browser"
    } else {
        section
    }
}

/// The header breadcrumb: `Settings / Providers / Codex`.
pub(crate) fn settings_breadcrumb(section: &str) -> Vec<String> {
    let mut crumbs = vec!["Settings".to_owned()];
    if is_provider_subpage(section) {
        crumbs.push("Providers".to_owned());
        if let Some(id) = provider_subpage_id(section) {
            crumbs.push(id.label().to_owned());
        }
        return crumbs;
    }
    if let Some(origin) = site_subpage_origin(section) {
        crumbs.push("Browser".to_owned());
        crumbs.push(crate::browser::history::host_of(origin));
        return crumbs;
    }
    match section {
        "general" => crumbs.push("General".to_owned()),
        "appearance" => crumbs.push("Appearance".to_owned()),
        "sidebar" => crumbs.push("Sidebar".to_owned()),
        "notifications" => crumbs.push("Notifications".to_owned()),
        "devices" => crumbs.push("Devices".to_owned()),
        "git" => crumbs.push("Git & worktrees".to_owned()),
        "browser" => crumbs.push("Browser".to_owned()),
        "desktop" => crumbs.push("Desktop".to_owned()),
        "providers" => crumbs.push("Providers".to_owned()),
        "usage" => crumbs.push("Usage".to_owned()),
        "mcp" => crumbs.push("MCP".to_owned()),
        "shortcuts" => crumbs.push("Shortcuts".to_owned()),
        "memory" => crumbs.push("Memory".to_owned()),
        "data" => crumbs.push("Data".to_owned()),
        "archived" => crumbs.push("Archived".to_owned()),
        _ => crumbs.push("General".to_owned()),
    }
    crumbs
}

/// The page crumb `index` of [`settings_breadcrumb`] opens, or `None` for
/// the last crumb (the page already shown): `Settings` opens General and,
/// on a provider sub-page, `Providers` opens the overview.
pub(crate) fn settings_crumb_target(section: &str, index: usize) -> Option<&'static str> {
    let count = settings_breadcrumb(section).len();
    if index + 1 >= count {
        return None;
    }
    match index {
        0 => Some("general"),
        1 if is_provider_subpage(section) => Some("providers"),
        1 if site_subpage_origin(section).is_some() => Some("browser"),
        _ => None,
    }
}

/// Every former setting's exactly-one home page: the row id → page id.
/// Table-driven so the coverage test enumerates it. Both spellings count:
/// the `shortcut:<action>` deep-link id and the rendered row id the page
/// actually carries ([`shortcuts::shortcut_row_id`]); both live on Shortcuts.
pub(crate) fn setting_home(id: &str) -> Option<&'static str> {
    match id {
        "check_updates" | "auto_title" | "auto_summary" | "handoff_model_summary" | "fold_finished_turns" | "open_in" => Some("general"),
        "archive_on_merge" | "branch_prefix" => Some("git"),
        "theme" | "summary_line" => Some("appearance"),
        "group_branch" => Some("sidebar"),
        "notify_needs_you" | "notify_done" | "notify_failed" | "notify_sound" | "notify_badge" => Some("notifications"),
        "search-engine" | "download-dir" => Some("browser"),
        "data-folder" | "export-data" | "clear-browsing-history" | "clear-prompt-history" => Some("data"),
        _ if crate::settings_providers::parse_enabled_row(id).is_some() => Some("providers"),
        _ if id.starts_with("use-own-mcp:") => Some("mcp"),
        _ if id.starts_with("provider-card:") => Some("providers/*"),
        _ if id.starts_with("shortcut:") || parse_shortcut_row_id(id).is_some() => Some("shortcuts"),
        _ if id.starts_with("archived:") => Some("archived"),
        _ => None,
    }
}

/// The General page's switch rows, from the layout they read: the row
/// model the coverage test enumerates (the page draws its own rows; this
/// table outlived the old modal and only the tests read it now).
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn general_settings_rows(layout: &Layout) -> Vec<SettingsRow> {
    vec![
        SettingsRow::Switch {
            id: SharedString::from("check_updates"),
            label: SharedString::from(general::UPDATE_LABEL),
            detail: Some(general::UPDATE_DETAIL.into()),
            on: layout.check_updates,
        },
        SettingsRow::Switch {
            id: SharedString::from("auto_title"),
            label: SharedString::from("Name sessions automatically"),
            detail: Some(general::naming_detail().into()),
            on: layout.auto_title,
        },
        SettingsRow::Switch {
            id: SharedString::from("auto_summary"),
            label: SharedString::from("Summarise sessions in the sidebar"),
            detail: Some(SharedString::from(
                "Show the last request beside the last reply; rewrite poor ones",
            )),
            on: layout.auto_summary,
        },
        SettingsRow::Switch {
            id: SharedString::from("handoff_model_summary"),
            label: SharedString::from("Summarise when a session continues in another provider"),
            detail: Some(SharedString::from(
                "A cheap model writes the summary the next provider reads (one short turn). Off: the first lines of the earliest replies.",
            )),
            on: layout.handoff_model_summary,
        },
        SettingsRow::Switch {
            id: SharedString::from("fold_finished_turns"),
            label: SharedString::from("Fold finished turns"),
            detail: Some(SharedString::from(
                "Settled turns fold their work behind one row; the final answer stays out. Off: every run stays expanded.",
            )),
            on: layout.fold_finished_turns,
        },
    ]
}

/// The Git & worktrees page's switch rows, from the layout they read: the
/// row model the coverage test enumerates (test-only, like the General
/// table). The branch prefix is a field, not a switch; its id
/// (`branch_prefix`) homes through [`setting_home`].
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn git_settings_rows(layout: &Layout) -> Vec<SettingsRow> {
    vec![SettingsRow::Switch {
        id: SharedString::from("archive_on_merge"),
        label: SharedString::from(ARCHIVE_ON_MERGE_LABEL),
        detail: Some(SharedString::from(ARCHIVE_ON_MERGE_DETAIL)),
        on: layout.archive_on_merge,
    }]
}

/// Settings › Git & worktrees' pull-request switch (moved
/// from General in 8.8), shared by the row model and the page.
const ARCHIVE_ON_MERGE_LABEL: &str = "Archive a session when its pull request merges";
const ARCHIVE_ON_MERGE_DETAIL: &str = "Once the pull request of a session's branch reads merged, the session is archived; a session in its own worktree keeps its work. Never while a turn runs.";

/// Settings › Appearance's summary-line switch (moved from
/// Sidebar in task 2.9), shared by the row model and the page so the two
/// cannot drift.
const SUMMARY_LINE_LABEL: &str = "Show a summary line";
const SUMMARY_LINE_DETAIL: &str = "Add a second line under each session: what it is waiting on, or what it last said.";

/// The Appearance page's switch rows, from the layout they read: the row
/// model the coverage test enumerates. The theme is a segmented choice,
/// not a switch; its id (`theme`) homes through [`setting_home`].
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn appearance_settings_rows(layout: &Layout) -> Vec<SettingsRow> {
    vec![SettingsRow::Switch {
        id: SharedString::from("summary_line"),
        label: SharedString::from(SUMMARY_LINE_LABEL),
        detail: Some(SharedString::from(SUMMARY_LINE_DETAIL)),
        on: layout.summary_line,
    }]
}

/// The Sidebar page's switch rows, from the layout they read: the row
/// model the coverage test enumerates (test-only, like the General table).
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn sidebar_settings_rows(layout: &Layout) -> Vec<SettingsRow> {
    vec![
        SettingsRow::Switch {
            id: SharedString::from("group_branch"),
            label: SharedString::from("Branch name"),
            detail: Some(SharedString::from("Show each project's git branch on its row")),
            on: layout.group_branch,
        },
    ]
}

/// The theme a window opens in: the `--theme` flag when the run names one,
/// else the stored Settings › Appearance choice, System resolved against the
/// system's appearance at launch. A deterministic capture reads no store,
/// so it opens dark unless its entry passes `--theme`.
pub(crate) fn boot_theme(flag: Option<aui_tokens::ThemeKind>, cx: &gpui::App) -> aui_tokens::ThemeKind {
    flag.unwrap_or_else(|| {
        crate::layout::Layout::get(cx).theme.resolve(crate::layout::appearance_is_dark(cx.window_appearance()))
    })
}

/// The stored density and text size, applied once at launch right after
/// `aui::init` (which starts Comfortable / Default). A deterministic capture
/// reads no store, so it stays on the design's values unless a step sets
/// them (`settings-set:density=compact`).
pub(crate) fn boot_type(cx: &mut gpui::App) {
    let (density, text_size) = {
        let layout = crate::layout::Layout::get(cx);
        (layout.density, layout.text_size)
    };
    if density != crate::layout::DensityPref::default() {
        aui_tokens::AuiTheme::set_density(density.density(), None, cx);
    }
    if text_size != crate::layout::TextSizePref::default() {
        aui_tokens::AuiTheme::set_text_size(text_size.text_size(), None, cx);
    }
}

/// The page state. `open` is the route: while open the left column shows
/// the section list and the centre+right merge into the settings surface.
/// Right-pane and terminal state are never written while open — hidden,
/// not closed — so close restores them by doing nothing to them.
#[derive(Clone, Debug, Default)]
pub(crate) struct SettingsPageState {
    /// Whether the page stands open (`Route::Settings`).
    pub open: bool,
    /// The page id: `general` | `appearance` | `sidebar` | `browser` | `providers` |
    /// `providers/<wire>` | `shortcuts` | `archived`.
    pub section: String,
    /// Last-visited section this run (⌘, reopens it; General on first open).
    pub last_visited: String,
    /// The Shortcuts page search field (⌘F focuses it).
    pub shortcut_search: String,
    /// The active session id as it was on open, restored on close.
    pub saved_active: Option<String>,
    /// Usage: the table's range and split, as indexes into
    /// `aui::screens::USAGE_RANGES` and `USAGE_SPLITS` (30 days by model
    /// on first open).
    pub usage_range: Option<usize>,
    pub usage_split: Option<usize>,
}

impl SettingsPageState {
    /// Open the page at `target` (`settings:<target>` spelling), saving
    /// the active session for restore. Idempotent: open stays open, it
    /// never toggles.
    pub fn open(&mut self, target: &str, active: Option<String>) {
        let section = normalize_settings_target(target, &self.last_visited.clone());
        if !self.open {
            self.saved_active = active;
        }
        self.open = true;
        self.section = section.clone();
        if !is_provider_subpage(&section) {
            self.last_visited = section;
        } else {
            self.last_visited = "providers".to_owned();
        }
    }

    /// Close and restore: returns the saved active session. Scroll, draft,
    /// focus, right pane and terminal are restored by never having been
    /// touched — the page hides them without writing their state.
    pub fn close(&mut self) -> Option<String> {
        self.open = false;
        self.section.clear();
        self.shortcut_search.clear();
        self.saved_active.take()
    }

    /// Leave for navigation (⌘N, palette jump, session click): the
    /// destination owns the next route, so no restore is needed.
    pub fn exit_for_navigation(&mut self) {
        self.open = false;
        self.section.clear();
        self.shortcut_search.clear();
        self.saved_active = None;
    }
}

/// One Escape press on the page, in priority order (§1.3): recording →
/// search → sub-page up → close+restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum SettingsEscape {
    /// Close Settings › MCP's Add / Edit sheet (docs/90 4.6), before
    /// anything else on the page.
    CloseSheet,
    /// Cancel the in-flight shortcut recording.
    CancelRecording,
    /// Clear the Shortcuts search field.
    ClearSearch,
    /// A provider sub-page goes up to Providers.
    UpToProviders,
    /// Close the page and restore the session.
    Close,
}

/// Pure Escape order, so tests drive it without a window.
pub(crate) fn settings_escape(
    recording: bool,
    search_nonempty: bool,
    section: &str,
) -> SettingsEscape {
    if recording {
        return SettingsEscape::CancelRecording;
    }
    if search_nonempty {
        return SettingsEscape::ClearSearch;
    }
    if is_provider_subpage(section) {
        return SettingsEscape::UpToProviders;
    }
    SettingsEscape::Close
}

/// One archived session as the Archived page lists it.
#[derive(Clone, Debug)]
pub(crate) struct ArchivedRow {
    /// The session id Unarchive names.
    pub id: String,
    /// The row's label.
    pub label: String,
    /// The project it is filed under ("Unfiled" without one).
    pub project: String,
    /// When it last moved.
    pub updated: chrono::DateTime<chrono::Local>,
}

/// What the page needs from the root: pushed every frame and before every
/// root call into the page (`Harness::with_settings_page`). Only the open
/// section's data is gathered — a closed page gets the defaults. Never
/// persists.
#[derive(Clone, Default)]
pub(crate) struct SettingsFacts {
    /// The provider new sessions start in (the "New sessions" picker).
    pub new_provider: Option<ProviderId>,
    /// Archived: the archived sessions, newest first.
    pub archived: Vec<ArchivedRow>,
    /// Browser: the cached `https` handler (never a live lookup).
    pub default_browser: Option<String>,
    /// Browser: Make default was pressed and macOS has not confirmed.
    pub default_browser_pending: bool,
    /// Data › History: how many pages browsing history holds.
    pub history_pages: u64,
    /// Data: what the Baaz folder holds on disk, once measured.
    pub storage: Option<baaz_core::store::StorageSize>,
    /// Data: the newest crash report kept, when there is one.
    pub last_crash: Option<std::path::PathBuf>,
    /// Data: the earlier state an update set aside, when it has sessions or
    /// projects and was not brought back (A-069).
    pub kept: Option<baaz_core::restore::Kept>,
    /// Browser › Your data: the sites history never records.
    pub excluded_sites: Vec<String>,
    /// Browser › Site permissions and a site's page: every site's kept
    /// answers and zoom.
    pub sites: baaz_browser_core::sites::SiteSettings,
    /// A provider sub-page: the import offer under its card.
    pub import_line: Option<crate::import_ui::CardLine>,
    /// Memory: each project's notes, then the personal ones.
    pub memory: Vec<MemoryGroup>,
    /// Usage: each provider's limits and the ledger table.
    pub usage: Option<aui::screens::UsagePageModel>,
    /// Desktop: the last permission check and test capture.
    pub desktop: crate::terminal::service::SetupView,
}

/// Notes for a project, an unfiled folder or the person on the Memory page.
#[derive(Clone, Debug, Default)]
pub(crate) struct MemoryGroup {
    /// The section heading, including the folder name for unfiled notes.
    pub name: String,
    /// Where an unfiled session ran. Two folders may have the same name.
    pub unfiled_folder: Option<std::path::PathBuf>,
    /// The folder the notes live in.
    pub dir: std::path::PathBuf,
    /// The notes, in the index's order.
    pub notes: Vec<MemoryNoteRow>,
}

/// One note row: its title, type and day.
#[derive(Clone, Debug)]
pub(crate) struct MemoryNoteRow {
    pub title: String,
    pub file: String,
    pub kind: String,
    pub date: String,
}

/// What the page asks of the root: everything that reaches past the
/// page's own state and the layout global.
#[derive(Clone, Debug)]
pub(crate) enum SettingsEvent {
    /// A nav row or crumb: open the page at this target (the root's
    /// `open_settings_page`, which also closes what Settings replaces).
    Navigate(String),
    /// Usage's range or split changed: the root gathers the
    /// table again.
    UsageView,
    /// Back, ✕: close and restore.
    Close,
    /// A switch row (or the summary line): flip it and apply it.
    Flip { id: String, on: bool },
    /// Appearance › Theme.
    Theme(crate::layout::ThemePref),
    /// Appearance › Text size.
    TextSize(crate::layout::TextSizePref),
    /// Appearance › Density.
    Density(crate::layout::DensityPref),
    /// A provider's Enable switch.
    FlipProvider { id: ProviderId, on: bool },
    /// A provider card's button (its Details toggle stays on the page).
    ProviderIntent(aui::screens::ProviderIntent),
    /// The "New sessions" picker's pick.
    SetDefaultProvider(ProviderId),
    /// "Set up providers…": the connect screen.
    OpenConnect,
    /// The import line's button.
    OpenImportSheet,
    /// Archived: Unarchive this session.
    Unarchive(String),
    /// Data › History › Browsing history: Clear… (the Browse confirm).
    ClearHistory,
    /// Data › History › Prompt history: Clear… (its own confirm).
    ClearPromptHistory,
    /// Data › Earlier Baaz data: Bring it back… (the kept-state confirm).
    RestoreKept,
    /// Memory: show a note in the right pane.
    OpenNote(std::path::PathBuf),
    /// Memory: delete a note (its file and its index line).
    DeleteNote { dir: std::path::PathBuf, title: String },
    /// Browser › Your data: Import from Chrome.
    ImportChrome,
    /// Browser › Your data: record this site again.
    IncludeSite(String),
    /// A site's page: keep (`Some`) or drop (`None`) the answer for one
    /// permission kind, by its stored key.
    SetSitePermission { origin: String, key: String, answer: Option<baaz_browser_core::sites::Answer> },
    /// A site's page: back to 100 %.
    ResetSiteZoom(String),
    /// Site permissions › Remove, or a site's page › Forget: everything
    /// kept for the site goes.
    ClearSite(String),
    /// Browser › Default browser: Make default.
    MakeDefaultBrowser,
    /// Desktop: Take a test capture (the one place macOS's capture alert
    /// may come up).
    DesktopTestCapture,
    /// Desktop: Relaunch Baaz, so a Screen Recording grant takes effect.
    RelaunchForDesktop,
    /// Browser › Chromium: open `chrome://settings` in Browse.
    OpenChromiumSettings,
    /// Browser › Agents: clear the sessions' sign-ins; a confirm asks first.
    ClearSessionSignIns,
    /// Providers › Claude Code › an added account: the sign-in terminal
    /// with this line typed (docs/93 4.3).
    SignInClaudeAccount(String),
}

/// The Settings page (task 4.4): a region entity that owns its route
/// state, its search field and focus, the Shortcuts section's rows and
/// recording, and every menu and fold on its pages; it renders its nav,
/// its crumbs and its surface itself. See the module doc.
pub(crate) struct SettingsPage {
    /// The route: open flag, section, last-visited and restore record.
    pub(crate) state: SettingsPageState,
    /// The Shortcuts search field (⌘F on the page).
    pub(crate) search: Entity<TextareaState>,
    /// Git & worktrees › Worktrees: the branch prefix field. Each edit is stored
    /// (normalised) in the layout as it is typed.
    pub(crate) branch_prefix: Entity<TextareaState>,
    /// The prefix field's edits, stored as they land.
    _branch_prefix_changed: gpui::Subscription,
    /// The surface's focus, tracked on the surface element.
    pub(crate) focus: FocusHandle,
    /// Set when the next render should move the keyboard onto the
    /// surface: armed by every open, so keyboard nav and ⌘F work without a
    /// click first.
    focus_armed: bool,
    /// The Shortcuts section's live rows, re-read on open and after every
    /// edit: a file read per frame is not state.
    pub(crate) shortcuts: Vec<crate::keymap::EffectiveBinding>,
    /// Which Shortcuts row captures the next keystroke, by row id;
    /// exactly one arms at a time.
    pub(crate) recording: Option<String>,
    /// The last refused write per Shortcuts row, by row id: shown as the
    /// row's detail until the next edit on that row.
    pub(crate) shortcut_errors: HashMap<String, String>,
    /// Settings › MCP: each provider's configured servers, read from its
    /// files when the page opens ([`crate::settings_providers::read_mcp_listings`]),
    /// never per frame.
    pub(crate) mcp: Vec<(ProviderId, Option<provider::McpListing>)>,
    /// Settings › MCP's servers added in Baaz, their Add / Edit sheet and
    /// an armed Remove (docs/90 4.6; read on open and after each change).
    pub(crate) mcp_added: crate::settings_mcp::McpAdded,
    /// Providers › Claude Code's added accounts (docs/93).
    pub(crate) claude_accounts: crate::settings_claude_accounts::ClaudeAccountsUi,
    pub(crate) agents: crate::settings_agents::AgentsSettings,
    /// The provider cards whose Details are open (closed by default).
    pub(crate) details_open: HashSet<ProviderId>,
    /// The window's overlay stack: the page's two menus (Browser ›
    /// Assistant's model menu, the "New sessions start in" menu) are
    /// entries on it.
    pub(crate) overlays: Entity<crate::overlays::Overlays>,
    /// What the root told the page (see [`SettingsFacts`]).
    pub(crate) facts: SettingsFacts,
    /// The window's provider facts: a provider card reads the Codex
    /// sign-in and what it waits on here, and redraws as they move.
    model: Entity<crate::provider_model::ProviderStatusModel>,
    /// The downloads folder panel: dies with the page.
    tasks: Vec<Task<()>>,
    /// The model observation that redraws an open page.
    _observe: gpui::Subscription,
}

impl EventEmitter<SettingsEvent> for SettingsPage {}

impl SettingsPage {
    /// The page at boot, closed.
    pub(crate) fn new(
        model: Entity<crate::provider_model::ProviderStatusModel>,
        overlays: Entity<crate::overlays::Overlays>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let observe = cx.observe(&model, |this, _, cx| {
            if this.state.open {
                cx.notify();
            }
        });
        let prefix = crate::layout::Layout::get(cx).worktree_branch_prefix();
        let branch_prefix = cx.new(|cx| {
            let mut field = aui::composer::composer_state_rows(baaz_core::worktrees::DEFAULT_BRANCH_PREFIX, 1, 1, window, cx);
            field.set_value(prefix, window, cx);
            field
        });
        let branch_prefix_changed = cx.subscribe(&branch_prefix, |_: &mut Self, field, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                let typed = field.read(cx).value().to_string();
                set_worktree_branch_prefix(&typed, cx);
            }
        });
        SettingsPage {
            state: SettingsPageState::default(),
            search: cx.new(|cx| aui::composer::composer_state_rows("Search shortcuts", 1, 1, window, cx)),
            branch_prefix,
            _branch_prefix_changed: branch_prefix_changed,
            focus: cx.focus_handle(),
            focus_armed: false,
            shortcuts: crate::keymap::effective_bindings(),
            recording: None,
            shortcut_errors: HashMap::new(),
            details_open: HashSet::new(),
            mcp: Vec::new(),
            mcp_added: Default::default(),
            claude_accounts: Default::default(),
            agents: Default::default(),
            overlays,
            facts: SettingsFacts::default(),
            model,
            tasks: Vec::new(),
            _observe: observe,
        }
    }

    /// Whether the page stands open (`Route::Settings`).
    pub(crate) fn is_open(&self) -> bool {
        self.state.open
    }

    /// Open at `target` (`settings:<target>` spelling), saving `active`
    /// for close-restore: the Shortcuts rows re-read, a recording
    /// disarmed, the "New sessions" menu shut, the surface's focus armed.
    /// Idempotent: open, never toggle. Only the root calls it, and the
    /// root redraws (the page's view is composed in the root's frame).
    pub(crate) fn open(&mut self, target: &str, active: Option<String>, cx: &mut Context<Self>) {
        self.refresh_shortcuts();
        self.recording = None;
        self.state.open(target, active);
        self.agents.dismiss();
        if provider_subpage_id(&self.state.section) == Some(ProviderId::ClaudeCode) {
            self.reload_claude_accounts(cx);
        }
        if self.state.section == "mcp" {
            self.mcp = crate::settings_providers::read_mcp_listings();
            self.mcp_added.reload();
        } else {
            self.mcp_added.sheet = None;
        }
        self.focus_armed = true;
        self.set_default_menu(false, cx);
        cx.notify();
    }

    /// Whether the "New sessions start in" menu stands open (an entry on the
    /// overlay stack).
    pub(crate) fn default_menu_open(&self, cx: &gpui::App) -> bool {
        self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::DefaultProviderMenu)
    }

    /// Open or close the "New sessions start in" menu.
    fn set_default_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        self.set_menu(crate::overlay_stack::Layer::DefaultProviderMenu, open, cx);
    }

    /// Whether Browser › Assistant's model menu stands open (an entry on the
    /// overlay stack).
    fn assistant_menu_open(&self, cx: &gpui::App) -> bool {
        self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::AssistantMenu)
    }

    /// Open or close one of the page's menus on the overlay stack; Escape
    /// pops it and redraws the page.
    fn set_menu(&mut self, layer: crate::overlay_stack::Layer, open: bool, cx: &mut Context<Self>) {
        let owner = cx.entity_id();
        self.overlays.update(cx, |o, cx| {
            if open {
                o.push(crate::overlay_stack::Entry::new(layer).owner(owner), cx);
            } else {
                o.close(layer.kind(), cx);
            }
        });
    }

    /// Close: the route shuts and a recording disarms. The root restores
    /// the rest and redraws (`Harness::close_settings`).
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) {
        self.state.close();
        self.shut(cx);
    }

    /// Leave for navigation: nothing to restore. `false` when the page
    /// was not open; it redraws (and with it the root) when it was.
    pub(crate) fn exit_for_navigation(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.state.open {
            return false;
        }
        self.state.exit_for_navigation();
        self.shut(cx);
        true
    }

    /// What every way of leaving the page drops: a recording, and Settings
    /// › MCP's sheet unsaved (docs/90 4.6); then the page redraws.
    fn shut(&mut self, cx: &mut Context<Self>) {
        self.recording = None;
        self.agents.dismiss();
        self.mcp_added.sheet = None;
        cx.notify();
    }

    /// One Escape press on the open page (§1.3 order): what it did. Every
    /// layer but [`SettingsEscape::Close`] is the page's own; closing is
    /// the root's ([`Harness::settings_escape`]).
    pub(crate) fn escape(&mut self, cx: &mut Context<Self>) -> SettingsEscape {
        let step = if self.mcp_sheet_open() || self.agents.sheet.is_some() {
            SettingsEscape::CloseSheet
        } else {
            settings_escape(
            self.recording.is_some(),
            !self.state.shortcut_search.trim().is_empty(),
            &self.state.section,
            )
        };
        match step {
            SettingsEscape::CloseSheet => {
                self.mcp_added.sheet = None;
                self.agents.dismiss();
            }
            SettingsEscape::CancelRecording => self.recording = None,
            SettingsEscape::ClearSearch => self.state.shortcut_search.clear(),
            SettingsEscape::UpToProviders => {
                self.state.section = "providers".to_owned();
                self.state.last_visited = "providers".to_owned();
            }
            SettingsEscape::Close => return step,
        }
        cx.notify();
        step
    }

    /// macOS's answer about Baaz's notifications changed: whichever read brought it — the launch's request, the page
    /// opening, Baaz becoming active — Settings › Notifications draws it
    /// when it stands open. The page's one writer of that answer's redraw.
    pub(crate) fn macos_answered(&mut self, cx: &mut Context<Self>) {
        if self.state.open && self.state.section == "notifications" {
            cx.notify();
        }
    }

    #[cfg(feature = "probe")]
    /// Open a provider card's Details (the `details:` step verb).
    pub(crate) fn open_details(&mut self, id: ProviderId, cx: &mut Context<Self>) {
        self.set_details(id, true, cx);
    }

    /// The one writer of which provider cards show their details: fold
    /// `id`'s open or shut, redrawing the page.
    fn set_details(&mut self, id: ProviderId, open: bool, cx: &mut Context<Self>) {
        if open {
            self.details_open.insert(id);
        } else {
            self.details_open.remove(&id);
        }
        cx.notify();
    }

    #[cfg(feature = "probe")]
    /// Open the "New sessions start in" menu (the `connect-menu` step verb
    /// while Settings stands open). `false` when the page is shut.
    pub(crate) fn open_default_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.state.open {
            return false;
        }
        self.set_default_menu(true, cx);
        true
    }
}

impl SettingsPage {
    /// The "New sessions" picker's intents: its menu is the page's own;
    /// a pick goes to the root, which remembers it in `provider.json`.
    /// Other intents are not the picker's and do nothing here.
    pub(crate) fn default_provider_intent(&mut self, intent: aui::screens::ConnectIntent, cx: &mut Context<Self>) {
        use aui::screens::ConnectIntent;
        match intent {
            ConnectIntent::ToggleDefaultMenu => {
                let open = !self.default_menu_open(cx);
                self.set_default_menu(open, cx);
            }
            ConnectIntent::CloseDefaultMenu => self.set_default_menu(false, cx),
            ConnectIntent::SetDefault(provider) => {
                self.set_default_menu(false, cx);
                if let Some(id) = crate::providers::provider_from_icon(provider) {
                    cx.emit(SettingsEvent::SetDefaultProvider(id));
                }
            }
            _ => {}
        }
    }

    /// One provider card intent: Details folds on the page; everything else
    /// (switch, re-check, sign in/out, install, docs, path) is the root's.
    fn provider_intent(&mut self, intent: aui::screens::ProviderIntent, cx: &mut Context<Self>) {
        if intent.action == aui::screens::ProviderAction::ToggleDetails {
            let Some(id) = ProviderId::parse_known(intent.id.as_ref()) else { return };
            let open = !self.details_open.contains(&id);
            self.set_details(id, open, cx);
            return;
        }
        cx.emit(SettingsEvent::ProviderIntent(intent));
    }
}

impl Focusable for SettingsPage {
    /// The surface: where opening puts the keyboard.
    fn focus_handle(&self, _cx: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Region for SettingsPage {
    /// The open page's title ("General", "Codex").
    fn title(&self, _cx: &App) -> SharedString {
        page_title(&self.state.section).into()
    }

    /// The centre header's right end: one ghost close button labelled
    /// "Close settings".
    fn actions(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let close = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::Close));
        Some(
            icon_button("settings-close", IconName::X)
                .ghost()
                .size(ButtonSize::Sm)
                .accessibility_label("Close settings")
                .on_click(close)
                .into_any_element(),
        )
    }

    /// While open: the page replaces the centre and right columns, so
    /// Browse's page hides under it.
    fn covers_page(&self, _cx: &App) -> bool {
        self.state.open
    }
}

impl Render for SettingsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // The page takes the keyboard the frame after it opens. Skipped in
        // deterministic captures, like the composer's own focus.
        if std::mem::take(&mut self.focus_armed) && self.state.open && !crate::runtime::captures() {
            window.focus(&self.focus, cx);
        }
        self.render_content(window, cx)
    }
}

/// Set the engine an address commit searches with. The Settings →
/// Browser page's rows own it (and `settings-set:search-engine=`); the
/// toolbar reads it on every commit.
pub(crate) fn set_search_engine(engine: SearchEngine, cx: &mut App) {
    crate::layout::Layout::update(cx, |layout| layout.search_engine = engine);
}

/// Point downloads at `dir`: persisted, and passed to the CEF backend at
/// once, like at startup. The Settings → Browser page's Change row and
/// nothing else writes this.
pub(crate) fn set_download_dir(dir: std::path::PathBuf, cx: &mut App) {
    #[cfg(feature = "cef")]
    aui_cef::CefBackend::set_download_dir(dir.clone());
    crate::layout::Layout::update(cx, |layout| layout.download_dir = Some(dir));
}

/// The page title for `section`: a provider sub-page's provider, else the
/// section's label (General for anything unknown).
pub(crate) fn page_title(section: &str) -> &'static str {
    if let Some(id) = provider_subpage_id(section) {
        id.label()
    } else if site_subpage_origin(section).is_some() {
        "Site settings"
    } else {
        SETTINGS_SECTIONS.iter().find(|(id, _)| *id == section).map(|(_, label)| *label).unwrap_or("General")
    }
}

impl SettingsPage {
    /// Re-read the Shortcuts cache, so the section shows the file as it is
    /// now — after a write, or after a hand edit while the page stood open.
    fn refresh_shortcuts(&mut self) {
        self.shortcuts = crate::keymap::effective_bindings();
    }

    /// The keymap file changed — Restore defaults removed it, or it was
    /// edited outside Baaz (a regained window focus,
    /// `Harness::on_window_activation`): install it, show the rows as the
    /// file is now, and stop a recording on a row the change may have
    /// moved.
    pub(crate) fn reinstall_keymap(&mut self, cx: &mut Context<Self>) {
        let warnings = crate::app::bind_keys(cx);
        self.overlays.update(cx, |overlays, cx| overlays.keymap_warnings(warnings, cx));
        self.refresh_shortcuts();
        self.recording = None;
        cx.notify();
    }

    /// Shortcuts › Open keymap: the keymap file, created from
    /// [`crate::keymap::TEMPLATE`] first when it does not exist, opened in
    /// the editor Settings › General › "Open files in" names (macOS's
    /// default app for `.json` when none is chosen). Edits install when the
    /// window next regains focus ([`Self::reinstall_keymap`]). A test or a
    /// capture (state isolated: the file is ignored there) launches
    /// nothing.
    pub(crate) fn open_keymap(&mut self, cx: &mut Context<Self>) {
        if cfg!(all(test, feature = "probe")) || crate::runtime::captures() || crate::runtime::state_isolated() {
            crate::baaz_log!("open keymap: refused in a test or capture");
            return;
        }
        match crate::keymap::ensure_file_at(&crate::keymap::path()) {
            Ok(path) => crate::open_in::open_path(&path, None, cx),
            Err(error) => crate::baaz_log!("open keymap: could not create the file ({error})"),
        }
    }

    /// A Shortcuts row edit, reported through the dialog's `on_shortcut`
    /// intent. `Record` arms the row — exactly one arms at a time; `Set`
    /// rebinds through [`crate::keymap::set_binding`] and reloads the live
    /// bindings, so the new key fires without a restart; `Clear` restores
    /// the default through [`crate::keymap::clear_binding`] and reloads;
    /// `Cancel` disarms. A refused write keeps the old binding and hangs
    /// the error text on the row's detail.
    pub(crate) fn handle_shortcut(&mut self, id: &SharedString, edit: &ShortcutEdit, cx: &mut Context<Self>) {
        match edit {
            ShortcutEdit::Record => {
                if shortcut_is_editable(id) {
                    self.recording = Some(id.to_string());
                    self.shortcut_errors.remove(id.as_ref());
                }
            }
            ShortcutEdit::Set(keystroke) => {
                let accepted = parse_shortcut_row_id(id)
                    .map(|(action, context)| match crate::keymap::set_binding(&action, keystroke, context.as_deref())
                    {
                        Ok(warning) => {
                            if let Some(warning) = warning {
                                self.overlays.update(cx, |o, cx| o.keymap_warnings(vec![warning], cx));
                            }
                            self.shortcut_errors.remove(id.as_ref());
                            true
                        }
                        Err(error) => {
                            self.shortcut_errors.insert(id.to_string(), error.to_string());
                            false
                        }
                    })
                    .unwrap_or(false);
                self.recording = None;
                if accepted {
                    self.reinstall_keymap(cx);
                }
            }
            ShortcutEdit::Clear => {
                let accepted = parse_shortcut_row_id(id)
                    .map(|(action, context)| match crate::keymap::clear_binding(&action, context.as_deref()) {
                        Ok(()) => {
                            self.shortcut_errors.remove(id.as_ref());
                            true
                        }
                        Err(error) => {
                            self.shortcut_errors.insert(id.to_string(), error.to_string());
                            false
                        }
                    })
                    .unwrap_or(false);
                self.recording = None;
                if accepted {
                    self.reinstall_keymap(cx);
                }
            }
            ShortcutEdit::Cancel => {
                if self.recording.as_deref() == Some(id.as_ref()) {
                    self.recording = None;
                }
            }
        }
        cx.notify();
    }

    /// The Settings → Browser page's Change row: the native folder
    /// panel, directories only — the same panel Add project uses. Cancel
    /// does nothing.
    pub(crate) fn choose_downloads_folder(&mut self, cx: &mut Context<Self>) {
        let paths = crate::file_panel::pick_paths(false, true, false, Some("Choose"), cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let Some(dir) = paths.await.and_then(|paths| paths.into_iter().next()) else { return };
            let _ = this.update(cx, |_, cx| set_download_dir(dir, cx));
        }));
    }

    /// Data › Reveal in Finder: Baaz's folder, selected in Finder. A test
    /// or a capture opens nothing.
    pub(crate) fn reveal_data_folder(&mut self, _cx: &mut Context<Self>) {
        if cfg!(all(test, feature = "probe")) || crate::runtime::captures() {
            crate::baaz_log!("reveal data folder: refused in a test or capture");
            return;
        }
        crate::open_in::reveal_folder(crate::store::support_dir());
    }

    /// Data › Export…: the native folder panel (directories only, the one
    /// Add project and Downloads use), then [`baaz_core::data_export::export_into`]
    /// off the UI thread into a new `Baaz export <date time>` folder there,
    /// and a toast naming where it went (or what failed). Cancel does
    /// nothing. A test or a capture opens no panel and writes nothing.
    pub(crate) fn export_data(&mut self, cx: &mut Context<Self>) {
        if cfg!(all(test, feature = "probe")) || crate::runtime::captures() {
            crate::baaz_log!("export data: refused in a test or capture");
            return;
        }
        let paths = crate::file_panel::pick_paths(false, true, false, Some("Export here"), cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let Some(paths) = paths.await else { return };
            let Some(parent) = paths.into_iter().next() else { return };
            let support = crate::store::support_dir();
            let stamp = chrono::Local::now().format("%Y-%m-%d %H%M").to_string();
            let done = cx.background_executor().spawn(async move { baaz_core::data_export::export_into(&support, &parent, &stamp) }).await;
            let _ = this.update(cx, |this, cx| {
                let (title, body) = match done {
                    Ok(done) => (
                        "Data exported".to_owned(),
                        format!("{} files in {}", done.files.len(), crate::layout::tilde_path(&done.folder)),
                    ),
                    Err(error) => {
                        crate::baaz_log!("export data: {error}");
                        ("Export failed".to_owned(), error)
                    }
                };
                this.overlays.update(cx, |overlays, cx| {
                    overlays.toast(title, body, cx);
                });
            });
        }));
    }

    /// The Settings nav in the sidebar column: Back, a rule, then one flat
    /// list row per page (provider sub-pages nested under Providers while
    /// it is selected), a rule before Archived.
    pub(crate) fn render_nav(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let selected = settings_parent(&self.state.section);
        let back = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            // A keyboard/VoiceOver press; a pointer press already closed on
            // mouse-down (see below), so this is a no-op then.
            if this.state.open {
                cx.emit(SettingsEvent::Close);
            }
        });
        // Close on mouse-down: closing on click (mouse-up) let the same
        // click land on whatever the closed page uncovered — the
        // Sessions | Browse switch sits exactly under Back, so leaving
        // Settings from Browse flipped to Sessions (found live, B2a).
        let back_down = cx.listener(|this: &mut Self, _: &gpui::MouseDownEvent, _, cx| {
            if this.state.open {
                cx.emit(SettingsEvent::Close);
            }
            cx.stop_propagation();
        });
        let rule = || div().h_px().w_full().flex_none().bg(p.line);
        let list = v_flex()
            .id("settings-nav")
            .size_full()
            .bg(p.sidebar)
            .child(
                div()
                    .debug_selector(|| "settings-back".into())
                    .flex_none()
                    .mx(px(LIST_INSET))
                    // The shell starts this column under its chrome row
                    // and that row's line; Back sits the list inset below
                    // it, as the sidebar's first row does.
                    .mt(px(SETTINGS_NAV_TOP))
                    .mb(px(scale::SP_2))
                    .child(
                        list_row("settings-back", "Back")
                            .leading(aui_icons::icon(IconName::ArrowLeft).size(px(scale::ICON_DEFAULT)))
                            .on_press(back_down)
                            .on_click(back),
                    ),
            )
            .child(rule());
        let mut section_list = v_flex()
            .id("settings-sections")
            .w_full()
            .px(px(LIST_INSET))
            .pt(px(scale::SP_2))
            .gap(px(ROW_GAP))
            .role(gpui::Role::TabList)
            .aria_label("Settings sections");
        for (id, label) in SETTINGS_SECTIONS.iter().filter(|(id, _)| section_shown(id)) {
            // A rule before Archived.
            if *id == "archived" {
                section_list = section_list.child(rule().my(px(scale::SP_2)));
            }
            let target = id.to_string();
            let open = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SettingsEvent::Navigate(target.clone()));
            });
            section_list = section_list
                .child(list_row(SharedString::from(format!("settings-nav-{id}")), label.to_string()).selected(selected == *id).on_click(open));
            // Provider sub-pages nest under Providers, indented, only
            // while Providers is selected.
            if *id == "providers" && selected == "providers" {
                for provider in ProviderId::all().into_iter().filter(|provider| *provider != ProviderId::Acp) {
                    let sub = format!("providers/{}", provider.as_str());
                    let sub_active = self.state.section == sub;
                    let open_sub = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::Navigate(sub.clone()));
                    });
                    section_list = section_list.child(
                        list_row(SharedString::from(format!("settings-nav-{}", provider.as_str())), provider.label().to_string())
                            .depth(1)
                            .selected(sub_active)
                            .on_click(open_sub),
                    );
                }
            }
        }
        list.child(section_list).into_any_element()
    }

    /// The bar's title while Settings is open: the breadcrumb (`Settings /
    /// Providers / Codex`) as a navigation landmark. The close button is
    /// the page's [`Region::actions`]; the bar has no mode switch.
    pub(crate) fn render_crumbs(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let crumbs = settings_breadcrumb(&self.state.section);
        let mut trail = h_flex().id("settings-breadcrumb").flex_none().items_center().gap(px(scale::SP_2)).role(gpui::Role::Navigation).aria_label(format!(
            "Breadcrumb, {}",
            crumbs.join(" / ")
        ));
        for (index, crumb) in crumbs.iter().enumerate() {
            if index > 0 {
                trail = trail.child(div().flex_none().text_role(TextRole::Body, cx).text_color(p.ink_4).child("/"));
            }
            let last = index + 1 == crumbs.len();
            let crumb_el = div().flex_none().text_role(TextRole::Body, cx).text_color(if last { p.ink } else { p.fg_muted }).child(crumb.clone());
            // Every crumb but the page itself is a link to its page (owner,
            // 2026-10-29: the crumbs looked clickable and were not).
            let crumb_el = match settings_crumb_target(&self.state.section, index) {
                Some(target) => {
                    let open = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::Navigate(target.to_owned()));
                    });
                    interactive(SharedString::from(format!("settings-crumb-{index}")), crumb_el.px(px(scale::SP_1)))
                        .role("link")
                        .label(format!("Open {crumb}"))
                        .on_click(open)
                        .into_any_element()
                }
                None => crumb_el.into_any_element(),
            };
            trail = trail.child(crumb_el);
        }
        trail.into_any_element()
    }

    /// The settings surface: centre+right merged into one column (content
    /// at most [`SETTINGS_CONTENT_MAX`], centred), scrolling on its own,
    /// starting [`SETTINGS_COLUMN_TOP`] under the header's line. The
    /// surface is always the full column, so moving between sections never
    /// resizes anything. Each page: the title (`t-title`) over one Body
    /// `fg-muted` line, then sections [`SETTINGS_SECTION_GAP`] apart (a
    /// `t-subtitle` title over line-split rows, no box around them).
    fn render_content(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Keep the filter source in one place: the search entity owns the
        // text while the page stands open.
        self.state.shortcut_search =
            self.search.read(cx).value().trim().to_owned();
        let section = self.state.section.clone();
        let p = cx.aui().colors;
        // A site's page is titled by its host.
        let title: String = match site_subpage_origin(&section) {
            Some(origin) => crate::browser::history::host_of(origin),
            None => page_title(&section).to_owned(),
        };
        let blurb = settings_blurb(&section);
        let body: AnyElement = match section.as_str() {
            "general" => self.settings_general_page(cx),
            "appearance" => self.settings_appearance_page(cx),
            "sidebar" => self.settings_sidebar_page(cx),
            "notifications" => self.settings_notifications_page(cx),
            "devices" => self.settings_devices_page(window, cx),
            "git" => self.settings_git_page(window, cx),
            "browser" => self.settings_browser_page(cx),
            "desktop" => self.settings_desktop_page(cx),
            "providers" => self.settings_providers_overview(window, cx),
            "mcp" => self.settings_mcp_page(cx),
            "shortcuts" => self.settings_shortcuts_page(window, cx),
            "memory" => self.settings_memory_page(cx),
            "usage" => self.settings_usage_page(cx),
            "data" => self.settings_data_page(cx),
            "archived" => self.settings_archived_page(cx),
            _ if is_provider_subpage(&section) => self.settings_provider_subpage(window, cx),
            _ if site_subpage_origin(&section).is_some() => self.settings_site_page(cx),
            _ => self.settings_general_page(cx),
        };
        // While a shortcut records, the next keystroke binds it (the old
        // dialog's capture, moved onto the page): a bare modifier stays
        // armed, anything else sets the row. Escape never reaches here —
        // it matches Cancel first, which disarms through `settings_escape`.
        let capture = self.recording.clone();
        let page = cx.entity().downgrade();
        let sheet = self.render_mcp_sheet(window, cx).or_else(|| self.render_agent_sheet(window, cx));
        h_flex()
            .id("settings-surface")
            .relative()
            .size_full()
            .justify_center()
            .track_focus(&self.focus)
            .key_context(SETTINGS_CONTEXT)
            .on_action(cx.listener(|this, _: &SettingsFind, window, cx| {
                window.focus(&this.search.focus_handle(cx), cx);
            }))
            .on_key_down(move |event, _window, cx| {
                let Some(row_id) = &capture else {
                    return;
                };
                if is_bare_modifier(&event.keystroke) {
                    cx.stop_propagation();
                    return;
                }
                let edit = ShortcutEdit::Set(format_keystroke(&event.keystroke));
                let id = SharedString::from(row_id.clone());
                let _ = page.update(cx, |this, cx| this.handle_shortcut(&id, &edit, cx));
                cx.stop_propagation();
            })
            .child(
                v_flex()
                    .id("settings-column")
                    .flex_1()
                    .min_w_0()
                    .max_w(px(SETTINGS_COLUMN_MAX))
                    .h_full()
                    .overflow_y_scroll()
                    // The centre's content starts under its header's line;
                    // the heading sits this far below it.
                    .pt(px(SETTINGS_COLUMN_TOP))
                    .px(px(SETTINGS_COLUMN_PAD_X))
                    .pb(px(SETTINGS_SECTION_GAP))
                    .gap(px(SETTINGS_SECTION_GAP))
                    .child(
                        v_flex()
                            .flex_none()
                            .gap(px(scale::SP_1))
                            .child(
                                div()
                                    .id("settings-h1")
                                    .flex_none()
                                    .text_role(TextRole::Title, cx)
                                    .text_color(p.ink)
                                    .role(gpui::Role::Heading)
                                    .aria_label(format!("Settings page, {title}"))
                                    .child(title.to_string()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_role(TextRole::Body, cx)
                                    .text_color(p.fg_muted)
                                    .child(blurb.to_string()),
                            ),
                    )
                    .child(body),
            )
            .children(sheet)
            .into_any_element()
    }

    /// One switch row: the library's settings row, its switch named by the
    /// row's title and any usage or network disclosure.
    fn settings_switch_row(
        &self,
        row_id: &str,
        label: &str,
        detail: &str,
        on: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let id = row_id.to_owned();
        // The switch asks to flip; the row knows what it showed.
        let flip = cx.listener(move |_: &mut Self, _: &SwitchIntent, _, cx| {
            cx.emit(SettingsEvent::Flip { id: id.clone(), on: !on });
        });
        let name = if matches!(row_id, "auto_title" | "check_updates") { format!("{label}. {detail}") } else { label.to_string() };
        settings_row(label.to_string())
            .description(detail.to_string())
            .control(
                switch(SharedString::from(format!("settings-switch-{row_id}")), on, false)
                    .accessibility_label(name)
                    .on_intent(move |intent, window, cx| flip(&intent, window, cx)),
            )
            .into_any_element()
    }

    /// One page section: its title, then rows split by 1 px `line` — no
    /// card around it.
    fn settings_group(&self, label: &str, rows: Vec<AnyElement>, _cx: &mut Context<Self>) -> AnyElement {
        section(label.to_string()).rows(rows).into_any_element()
    }
}

// ── the root's side ─────────────────────────────────────────────────────


/// Data › Baaz folder's line: the folder this run keeps its data in, with
/// the home shortened to `~`. A capture runs on a throwaway folder whose
/// name changes every run, so it shows the folder a real run uses.
pub(crate) fn data_folder_label() -> String {
    if crate::runtime::captures() {
        tilde_path(&crate::store::default_support_dir())
    } else {
        tilde_path(&crate::store::support_dir())
    }
}

/// A page's sections, [`SETTINGS_SECTION_GAP`] apart.
fn settings_sections_stack() -> gpui::Div {
    v_flex().w_full().gap(px(SETTINGS_SECTION_GAP))
}

/// One per-site rule or exception under its group's row: the host as the
/// row's title, the rule's word under it, its action at the right.
fn site_row(host: &str, word: Option<&str>, action: impl IntoElement, _cx: &App) -> AnyElement {
    let row = settings_row(host.to_owned()).control(action);
    match word {
        Some(word) => row.description(word.to_owned()),
        None => row,
    }
    .into_any_element()
}

/// The Settings section that edits one site's settings:
/// `browser/site:<origin>`.
pub(crate) fn site_subpage(origin: &str) -> String {
    format!("browser/site:{origin}")
}

/// The origin a site sub-page edits, or `None` for any other section.
pub(crate) fn site_subpage_origin(section: &str) -> Option<&str> {
    section.strip_prefix("browser/site:").filter(|origin| baaz_browser_core::sites::origin_of(origin).as_deref() == Some(*origin))
}

/// The permission kinds a site's page lists, as (stored key, label): every
/// ask the strip can show, in its order.
pub(crate) const SITE_PERMISSION_ROWS: [(&str, &str); 6] = [
    ("camera", "Camera"),
    ("microphone", "Microphone"),
    ("geolocation", "Location"),
    ("notifications", "Notifications"),
    ("clipboard", "Clipboard"),
    ("midi", "MIDI devices"),
];

/// A site's row under Browser › Site permissions: what is kept, in a
/// line (`Camera allowed · Microphone blocked · Zoom 125 %`).
pub(crate) fn site_summary(sites: &baaz_browser_core::sites::SiteSettings, origin: &str) -> String {
    use baaz_browser_core::sites::Answer;
    let mut parts: Vec<String> = sites
        .answers(origin)
        .into_iter()
        .map(|(key, answer)| {
            let label = SITE_PERMISSION_ROWS.iter().find(|(k, _)| *k == key).map(|(_, label)| (*label).to_owned()).unwrap_or_else(|| "Another device".to_owned());
            format!("{label} {}", if answer == Answer::Allow { "allowed" } else { "blocked" })
        })
        .collect();
    if let Some(zoom) = sites.zoom(origin) {
        parts.push(format!("Zoom {zoom}%"));
    }
    parts.join(" · ")
}

/// Which section `id` names in a row-model list: its index, or the first
/// section when `id` is empty or unknown. Test-only, like the row tables.
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn settings_section_index(sections: &[SettingsSection], id: &str) -> usize {
    if id.is_empty() {
        return 0;
    }
    sections.iter().position(|s| s.id.as_ref() == id).unwrap_or(0)
}

/// Settings › Notifications' line while macOS has Baaz's notifications off
/// (docs/90 9.6).
pub(crate) const NOTIFICATIONS_OFF: &str = "macOS notifications are off for Baaz";

/// System Settings › Notifications, at Baaz's own entry when the bundle has
/// an identifier.
fn notification_settings_url() -> String {
    match baaz_core::crash::own_bundle_id() {
        Some(id) => format!("x-apple.systempreferences:com.apple.Notifications-Settings.extension?id={id}"),
        None => "x-apple.systempreferences:com.apple.Notifications-Settings.extension".to_owned(),
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;

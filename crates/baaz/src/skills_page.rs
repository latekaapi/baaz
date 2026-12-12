//! The Skills page (docs/15-skills.md §4, brief S2): the centre column's
//! `Route::Skills`, replacing the transcript area while it is open.
//!
//! The page draws from `skills_page/`: the list (`list.rs`), the menus and
//! dialogs (`dialogs.rs`), the detail pane (`detail.rs`); what the window
//! does for it is `actions.rs`. This file keeps the page entity, its state
//! and the row models.
//!
//! Its main list is skills × providers (docs/90 4.5): every skill in the
//! person's and the project's skill folders, plus Codex's built-ins, with
//! a cell for every provider ([`crate::skill_folders`]). Below it, the
//! managed provider's own list reads one
//! [`SkillsCatalog`](crate::skills::SkillsCatalog): that
//! list is the only truth (D55), every mutation runs `muse skills …` on a
//! background thread and then re-lists, and nothing moves before the re-list
//! lands. A failed CLI call sets the banner with the CLI's message and a
//! Try again row. Re-list triggers: page open, project switch, window focus,
//! and after any mutation.
//!
//! Entry points: the sidebar's "Skills" nav row (with the on-count), ⌘K
//! "Skills" ([`Command::Skills`](crate::overlays::Command)), and `/skills`
//! typed as a whole draft in the composer — intercepted, never sent. Esc or
//! selecting a session returns. All three show while any provider is set up
//! ([`skills_offered`]). The managed provider's list, and the Add
//! rows that run its CLI, are left out where that provider is not
//! ([`managed_missing`]).
//!
//! The list, sections, meter, rows and detail pane are the K1 library
//! components (`aui::skills`): this file owns state and intents only.
//!
//! The page is a [`Region`] entity (task 4.4): [`SkillsPage`] owns its open
//! flag, catalog, filter, selection, dialogs, its three fields, the A5 arm
//! and its background CLI calls, and renders itself; `Harness::render`
//! composes its view in the centre while it stands open. What only the root
//! knows (the root it lists for, the project's name) reaches it as
//! [`SkillsFacts`], pushed every frame and before every
//! root call into it (`Harness::with_skills_page`). What it cannot do
//! itself goes out as a [`SkillsPageEvent`]: the project menu, a new Muse
//! session for "Ask Muse to write one". Its keys (↑ ↓ Space ↩ ⌘F Esc) are
//! the page's own actions on its own element. Others read its catalog
//! through the entity: the sidebar's Skills on-count, and the `/` menu's
//! cache, which the page pushes into [`Overlays`] after each list.

use aui::data::button;
use aui::feedback::{banner, BannerActionStyle, BannerKind, BannerRun};
use aui::overlay::popover_layer;
use aui::skills::{
    added_tokens, cost_meter, format_tokens, import_preview, menu_row_two_line,
    scope_section_header, segmented, selected_rows, skill_detail, skill_row, switch, CostSegment,
    ImportPreviewIntent, ImportRow, ImportStatus as LibraryImportStatus, InkLevel, SkillChip,
    SkillDetailIntent, SkillMode, SkillRowModel, SkillState, SwitchIntent, ChipTone, DetailAction,
};
use aui_icons::IconName;
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use aui::transcript::{markdown, ProseStyle};
use aui::composer::composer_state_rows;
use gpui::{div, prelude::*, px, AnyElement, App, Context, Entity, EventEmitter, Focusable, SharedString, Task, Window};
use gpui_kit::base::input::TextareaState;
use aui::interact::{dismiss_layer, dropdown_separator, menu_panel};
use aui::util::{h_flex, v_flex};
use gpui_kit::component::input::Textarea;

use crate::app::{
    Harness, SkillsClose, SkillsDown, SkillsEnter, SkillsFind, SkillsToggle, SkillsUp,
};
use crate::dialogs::{form_body, SKILLS_FORM};
use crate::overlays::Overlays;
use crate::region::Region;
use crate::skills::{self, scope_word, Activation, ScopeSection, Skill, SkillsCatalog};
use crate::wire::WireCall;

mod actions;
mod detail;
mod dialogs;
mod list;

/// The key context the page wears, so ↑/↓/Space/↩/⌘F/Escape reach the
/// page's own actions instead of the composer's (docs/16-keymap.md).
pub(crate) const SKILLS_CONTEXT: &str = "HarnessSkills";

/// Where the page's own header starts under the centre header's line: the
/// inset the Settings column's heading takes ([`crate::settings::SETTINGS_COLUMN_TOP`]).
/// The centre's content begins under that header, so nothing draws under the bar.
pub(crate) const SKILLS_HEADER_TOP: f32 = crate::settings::SETTINGS_COLUMN_TOP;

/// The Skills page's rows inset their text 12 px from the column (the
/// header, the filter row, every list row).
const SKILLS_ROW_INSET: f32 = 12.0;
/// The detail pane beside the list.
const SKILLS_DETAIL_W: f32 = 460.0;
/// The header's search field width.
const SKILLS_SEARCH_W: f32 = 220.0;
/// The Add skill menu's width.
const ADD_MENU_W: f32 = 380.0;
/// The empty list's breathing room above and below its two lines.
const EMPTY_PAD_Y: f32 = 48.0;

/// The Skills page's centred column: the Settings column's measure (plus
/// the detail pane while one is open), its padding less the rows' own
/// inset, so the page's text lands where a Settings page's does. Pure, so
/// the placement test reads it without a window.
pub(crate) fn skills_column(detail_open: bool) -> (f32, f32) {
    let max = crate::settings::SETTINGS_COLUMN_MAX + if detail_open { SKILLS_DETAIL_W } else { 0.0 };
    let pad = (crate::settings::SETTINGS_COLUMN_PAD_X - SKILLS_ROW_INSET).max(0.0);
    (max, pad)
}

/// The header row's own height (the search field and the Add button), so
/// the Add menu opens just under it.
const SKILLS_HEADER_ROW_H: f32 = aui_tokens::scale::ROW_SECTION_HEAD;

/// One way the list can show ([`SkillsPage::set_list_option`]).
pub(crate) enum ListOption {
    /// The filter segment.
    Filter(SkillsFilter),
    /// Hide the skills that are off.
    HideOff(bool),
    /// List every built-in, not just the first two.
    ShowAllBuiltin(bool),
}

/// The page's filter: All plus one segment per scope section (D56).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SkillsFilter {
    /// Every section.
    #[default]
    All,
    /// This project.
    Project,
    /// Personal.
    Personal,
    /// Plugins.
    Plugins,
    /// Built-in.
    Builtin,
}

impl SkillsFilter {
    /// Every filter, in segment order.
    pub const ALL: [SkillsFilter; 5] =
        [SkillsFilter::All, SkillsFilter::Project, SkillsFilter::Personal, SkillsFilter::Plugins, SkillsFilter::Builtin];

    /// The section this filter keeps, if any.
    pub fn section(&self) -> Option<ScopeSection> {
        match self {
            SkillsFilter::All => None,
            SkillsFilter::Project => Some(ScopeSection::Project),
            SkillsFilter::Personal => Some(ScopeSection::Personal),
            SkillsFilter::Plugins => Some(ScopeSection::Plugins),
            SkillsFilter::Builtin => Some(ScopeSection::Builtin),
        }
    }

    /// The segment label, with its count.
    pub fn label(&self, count: usize) -> String {
        let name = match self {
            SkillsFilter::All => "All",
            SkillsFilter::Project => "This project",
            SkillsFilter::Personal => "Personal",
            SkillsFilter::Plugins => "Plugins",
            SkillsFilter::Builtin => "Built-in",
        };
        format!("{name} · {count}")
    }
}

/// One drawn row: either a live skill or a dimmed overridden one (D58).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum VisibleRow {
    /// A live skill: its index into [`SkillsCatalog::rows`].
    Live(usize),
    /// A shadowed skill: its index into [`SkillsCatalog::overridden`].
    Overridden(usize),
}

/// Where a New skill or an install preview lands (D61).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TargetScope {
    /// `<root>/.agents/skills/<name>/`.
    #[default]
    Project,
    /// A scratch folder installed with `install --scope user`.
    Personal,
}

impl TargetScope {
    /// Both scopes, in segmented order.
    pub const ALL: [TargetScope; 2] = [TargetScope::Project, TargetScope::Personal];

    /// The segmented label.
    pub fn label(&self) -> &'static str {
        match self {
            TargetScope::Project => "This project",
            TargetScope::Personal => "Personal",
        }
    }
}

/// The "Add skill ▾" menu's import trails, counted when the menu opens and
/// cached for the menu's life (A1): per source, how many candidates are
/// new and how many are already here (docs/90 4.5).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImportCounts {
    /// Claude Code candidates: (new, already here).
    pub claude: (usize, usize),
    /// Codex candidates: (new, already here).
    pub codex: (usize, usize),
}

/// An import row's trail: "N new · M already here",
/// either half left out at zero, "none found" with neither — so four
/// skills Muse already has never read as "none".
pub fn import_trail((new, here): (usize, usize)) -> String {
    match (new, here) {
        (0, 0) => "none found".to_owned(),
        (new, 0) => format!("{new} new"),
        (0, here) => format!("{here} already here"),
        (new, here) => format!("{new} new · {here} already here"),
    }
}

/// One import-preview row: a dry-run candidate classified against the landed
/// catalog (D61).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportDialogRow {
    /// The skill name, from the source SKILL.md's frontmatter.
    pub name: String,
    /// The frontmatter description.
    pub description: String,
    /// Startup tokens, estimated from the SKILL.md bytes.
    pub tokens: u32,
    /// The candidate's SKILL.md on disk, for the per-skill `install`.
    pub source_path: String,
    /// The first lines of what it tells an agent ([`skills::first_lines`]).
    pub first_lines: String,
    /// New / Replaces yours / Already installed.
    pub status: skills::ImportStatus,
    /// Picked for import. Installed rows are never picked.
    pub checked: bool,
}

impl ImportDialogRow {
    /// Whether the preview's checkbox is live.
    pub fn selectable(&self) -> bool {
        !matches!(self.status, skills::ImportStatus::Installed)
    }

    /// The library preview row: installed rows draw unchecked and dead.
    pub fn library_row(&self) -> ImportRow {
        let status = match self.status {
            skills::ImportStatus::New => LibraryImportStatus::New,
            skills::ImportStatus::Replaces => LibraryImportStatus::Replaces,
            skills::ImportStatus::Installed => LibraryImportStatus::Installed,
        };
        let description = if self.description.trim().is_empty() {
            "No description.".to_owned()
        } else {
            self.description.clone()
        };
        let row = ImportRow::new(
            self.name.clone(),
            self.name.clone(),
            description,
            status,
            format_tokens(self.tokens),
            self.tokens,
        )
        .excerpt(self.first_lines.clone());
        if self.checked { row } else { row.unchecked() }
    }
}

/// The page's modal layer: one dialog at a time, above the list (A2–A6).
/// Plain data on [`SkillsPage`]; every mutation still runs `muse skills …`
/// on a background thread and re-lists (D55).
#[derive(Clone, Debug, Default)]
pub enum SkillsDialog {
    /// No dialog.
    #[default]
    Closed,
    /// New skill…: the name and description live in the page's fields
    /// ([`SkillsPage::new_name`], [`SkillsPage::new_desc`]);
    /// the scope and the inline error live here.
    New {
        /// This project or Personal.
        scope: TargetScope,
        /// The inline error under the fields, if the last Create failed.
        error: Option<String>,
    },
    /// Install from folder…: the validated preview (D61).
    InstallPreview {
        /// The picked folder.
        dir: String,
        /// The frontmatter name, else the folder name.
        name: String,
        /// The frontmatter description.
        description: String,
        /// Estimated startup tokens.
        tokens: u32,
        /// Files under the folder, relative to it.
        files: Vec<String>,
        /// The `validate` verdict, in full.
        diagnostics: String,
        /// Where Install lands.
        scope: TargetScope,
        /// The first Install press on an occupied name arms Replace; the
        /// second runs it with `--force` (D61).
        armed_replace: bool,
    },
    /// Import from Claude Code / Codex: the library preview over the
    /// dry-run (D61).
    Import {
        /// Which source the dry-run read.
        source: skills::ImportSource,
        /// Classified candidates; invalid ones never reach the rows (their
        /// count rides the subtitle instead).
        rows: Vec<ImportDialogRow>,
        /// Candidates the dry-run reported that carry no SKILL.md.
        skipped: usize,
        /// The dry-run is still in flight.
        loading: bool,
        /// The dry-run failed: the dialog shows this instead of rows.
        error: Option<String>,
    },
    /// Add skills from a link (docs/90 4.4, [`crate::skills_link`]).
    Link(crate::skills_link::LinkSheet),
    /// Remove…: the confirm naming what goes (D62).
    Remove {
        /// The row's selection key.
        key: String,
        /// The skill name.
        name: String,
        /// The confirm's heading.
        headline: String,
        /// The confirm's body: the path for project rows.
        detail: String,
        /// Personal removes through `uninstall`; project rows move to the
        /// Trash. Bundled and plugin rows never open this dialog.
        personal: bool,
        /// A skill for every agent: the folder that moves to the Trash.
        folder: Option<std::path::PathBuf>,
    },
}

/// The draft "Ask Muse to write one" prepares (A5): a new **muse** session
/// with this in the composer, focused, never sent.
pub fn create_skill_draft() -> &'static str {
    "/create-skill "
}

/// The import preview's summary note: what the picked rows add (D59, D61).
pub fn import_summary_text(rows: &[ImportRow]) -> String {
    let tokens = added_tokens(rows);
    let selected = selected_rows(rows).len();
    let noun = if selected == 1 { "skill" } else { "skills" };
    format!("Adds {} tokens · {selected} {noun}", format_tokens(tokens))
}

#[cfg(feature = "probe")]
/// The deterministic import rows the scripted capture draws (S3): no CLI.
pub fn fixture_import_rows() -> Vec<ImportDialogRow> {
    vec![
        ImportDialogRow {
            name: "decoction".to_owned(),
            description: "Spec-anchored orchestration for long-running coding projects.".to_owned(),
            tokens: 640,
            source_path: "/tmp/k3-fixture/decoction/SKILL.md".to_owned(),
            first_lines: "# Decoction\nGrill the person until the spec has no open question, then freeze it.\nPlan the tasks from the spec.".to_owned(),
            status: skills::ImportStatus::New,
            checked: true,
        },
        ImportDialogRow {
            name: "relay".to_owned(),
            description: "Plan work, hand the implementation to an implementor, verify it.".to_owned(),
            tokens: 1120,
            source_path: "/tmp/k3-fixture/relay/SKILL.md".to_owned(),
            first_lines: "Plan, hand over, verify, report.".to_owned(),
            status: skills::ImportStatus::Replaces,
            checked: true,
        },
        ImportDialogRow {
            name: "taste".to_owned(),
            description: "Mandatory preflight for web frontend visual design.".to_owned(),
            tokens: 470,
            source_path: "/tmp/k3-fixture/taste/SKILL.md".to_owned(),
            first_lines: "".to_owned(),
            status: skills::ImportStatus::Installed,
            checked: false,
        },
    ]
}

/// Names taken in a New skill's target scope, for the inline collision
/// check (D61).
pub fn taken_names(catalog: &SkillsCatalog, scope: TargetScope) -> Vec<String> {
    let section = match scope {
        TargetScope::Project => ScopeSection::Project,
        TargetScope::Personal => ScopeSection::Personal,
    };
    catalog.section_rows(section).iter().map(|row| row.name.clone()).collect()
}

/// What the page needs from the root: pushed every frame and before every
/// root call into the page (see the module doc). Never persists.
#[derive(Clone)]
pub(crate) struct SkillsFacts {
    /// The workspace root the page lists for: the current project, else
    /// the launch workspace.
    pub root: String,
    /// The header crumb's project name ("Unfiled" with no project).
    pub project_name: String,
}

/// What the page asks of the root (see the module doc).
#[derive(Clone, Debug)]
pub(crate) enum SkillsPageEvent {
    /// The header crumb: the project menu, anchored for the page.
    OpenProjectMenu,
    /// "Ask Muse to write one" (A5): a new Muse session in the current
    /// project; the page already armed its `/create-skill ` draft.
    AskMuseToWrite,
}

/// Whether the Skills page works here (docs/07 §1a, Skill): any
/// provider is installed and switched on, since a skill folder reaches every
/// agent. Not yet probed: no Skills row, no ⌘K "Skills", no `/skills`.
pub(crate) fn skills_set_up(statuses: &[crate::provider_status::ProviderStatus]) -> bool {
    statuses.iter().any(|status| status.enabled && matches!(status.installed, crate::provider_status::Installed::Yes { .. }))
}

/// Whether the provider that manages skills
/// ([`provider::ProviderTrait::ManagedSkills`]) is known not to be here: not
/// installed, or switched off. False before its probe lands, so its part of
/// the page never blinks.
fn managed_is_missing(statuses: &[crate::provider_status::ProviderStatus]) -> bool {
    statuses.iter().any(|status| {
        status.provider.has(provider::ProviderTrait::ManagedSkills)
            && (!status.enabled || matches!(status.installed, crate::provider_status::Installed::No))
    })
}

/// [`skills_set_up`] and [`managed_is_missing`] over the window's statuses,
/// published by their one owner
/// ([`crate::provider_model::ProviderStatusModel`]) each time they change, so
/// a session's `/` menu reads it without the root.
#[derive(Clone, Copy, PartialEq, Default)]
pub(crate) struct SkillsOffered {
    pub(crate) offered: bool,
    pub(crate) managed_missing: bool,
}

impl gpui::Global for SkillsOffered {}

/// Publish what of the Skills page is offered, from `statuses`.
pub(crate) fn note_statuses(statuses: &[crate::provider_status::ProviderStatus], cx: &mut gpui::App) {
    let now = SkillsOffered { offered: skills_set_up(statuses), managed_missing: managed_is_missing(statuses) };
    if cx.try_global::<SkillsOffered>() != Some(&now) {
        cx.set_global(now);
    }
}

/// Whether the Skills page is offered now ([`note_statuses`]); false until
/// the statuses are first published.
pub(crate) fn skills_offered(cx: &gpui::App) -> bool {
    cx.try_global::<SkillsOffered>().is_some_and(|now| now.offered)
}

/// Whether the page leaves the managed provider's part out.
pub(crate) fn managed_missing(cx: &gpui::App) -> bool {
    cx.try_global::<SkillsOffered>().is_some_and(|now| now.managed_missing)
}

/// The Skills page: its state, its fields and its background CLI calls. The
/// library components are stateless and read it each frame.
pub(crate) struct SkillsPage {
    /// Whether the centre column shows the page instead of the transcript.
    pub(crate) open: bool,
    /// The last landed list. A failed re-list keeps the previous one.
    pub(crate) catalog: SkillsCatalog,
    /// A list or mutation round-trip is in flight.
    pub(crate) loading: bool,
    /// The banner's message, if the last CLI call failed.
    pub(crate) error: Option<String>,
    /// The active filter segment.
    pub(crate) filter: SkillsFilter,
    /// Whether `Off` rows are hidden.
    pub(crate) hide_off: bool,
    /// The selected row's skill id (live) or `overridden:<name>` (dimmed).
    pub(crate) selected: Option<String>,
    /// Whether the keyboard is in the detail pane rather than the list.
    pub(crate) detail_focused: bool,
    /// Whether Built-in shows every row rather than the first two.
    pub(crate) show_all_builtin: bool,
    /// Whether the window was focused on the last frame: the edge the
    /// focus re-list triggers on.
    pub(crate) window_focused: bool,
    /// The skill folders' skills and each provider's switches, as the last
    /// re-list read them off the UI thread ([`Self::reload_folders`]): what
    /// the folder list draws, so a frame reads no disk.
    folders: (Vec<baaz_core::skill_catalog::CatalogSkill>, provider::skill_switches::SkillSwitches),
    /// The newest folder read asked for; an older one landing late is dropped.
    folders_asked: u64,
    folders_root: Option<String>,
    /// A capture supplied the managed catalog and preview.
    fixture_open: bool,
    project_hint: Option<SharedString>,
    codex_keys: std::collections::HashMap<std::path::PathBuf, String>,
    /// The detail's SKILL.md body: the selected skill id and its stripped
    /// body. Loaded off the UI thread for virtual skills (`inspect` runs
    /// the CLI); disk reads land synchronously on selection.
    pub(crate) detail_body: Option<(String, String)>,
    /// A virtual skill's body is being inspected.
    pub(crate) detail_loading: bool,
    /// The menu's import trails, counted on open and cached while it lives.
    pub(crate) import_counts: Option<ImportCounts>,
    /// The menu's counts are still being dry-run.
    pub(crate) import_loading: bool,
    /// The modal layer: New, Install preview, Import preview, Remove (A2–A6).
    pub(crate) dialog: SkillsDialog,
    /// The search field (⌘F on the page; name and description).
    pub(crate) query: Entity<TextareaState>,
    /// The New-skill dialog's name field.
    pub(crate) new_name: Entity<TextareaState>,
    /// The New-skill dialog's description field.
    pub(crate) new_desc: Entity<TextareaState>,
    /// The link sheet's field (docs/90 4.4).
    pub(crate) link: Entity<TextareaState>,
    /// An agent's `skills_add` waiting on the sheet; it goes with the sheet.
    pub(crate) link_ask: Option<crate::skills_link::LinkAsk>,
    /// "Ask Muse to write one" (A5) arms this: the next activated session
    /// that writes skills by prompt opens with the `/create-skill ` draft,
    /// never sent ([`Self::take_create_draft`]).
    pending_create: bool,
    /// The `muse` program every `muse skills …` call runs.
    program: String,
    /// The window's floating layer, shared with the root: the page's toasts
    /// and the `/` menu's skills cache.
    pub(crate) overlays: Entity<Overlays>,
    /// What the root told the page (see [`SkillsFacts`]).
    pub(crate) facts: SkillsFacts,
    /// The page's background CLI calls and the folder picker: they die with
    /// the page.
    tasks: Vec<Task<()>>,
}

impl EventEmitter<SkillsPageEvent> for SkillsPage {}

impl WireCall for SkillsPage {
    fn wire_tasks(&mut self) -> &mut Vec<Task<()>> {
        &mut self.tasks
    }
}

/// Whether `id`'s own list, the one this page draws, holds its skills.
fn lists_its_own(id: crate::providers::ProviderId) -> bool {
    id.descriptor().has(provider::ProviderTrait::ManagedSkills)
}

/// Where a skill of the CLI's own list lies: its paths are under `$HOME`,
/// or a project's from the project's folder.
fn listed_path(path: &str, home: &str, root: &str) -> std::path::PathBuf {
    match path.strip_prefix("$HOME/") {
        Some(rest) => std::path::Path::new(home).join(rest),
        None => std::path::Path::new(root).join(path),
    }
}

impl SkillsPage {
    /// The page at boot, closed, with nothing listed: `program` runs the
    /// CLI; `root` is the launch workspace until the root pushes facts.
    pub(crate) fn new(program: String, root: String, overlays: Entity<Overlays>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let page = SkillsPage {
            open: false,
            catalog: SkillsCatalog::default(),
            loading: false,
            error: None,
            filter: SkillsFilter::All,
            hide_off: false,
            selected: None,
            detail_focused: false,
            show_all_builtin: false,
            window_focused: false,
            folders: Default::default(),
            folders_asked: 0,
            folders_root: None,
            fixture_open: false,
            project_hint: None,
            codex_keys: Default::default(),
            detail_body: None,
            detail_loading: false,
            import_counts: None,
            import_loading: false,
            dialog: SkillsDialog::Closed,
            query: cx.new(|cx| composer_state_rows("Search skills", 1, 1, window, cx)),
            new_name: cx.new(|cx| composer_state_rows("Skill name", 1, 1, window, cx)),
            new_desc: cx.new(|cx| composer_state_rows("What it does and when to use it", 3, 6, window, cx)),
            link: cx.new(|cx| composer_state_rows("https://github.com/owner/repo", 1, 1, window, cx)),
            link_ask: None,
            pending_create: false,
            program,
            overlays,
            facts: SkillsFacts { root, project_name: "Unfiled".to_owned() },
            tasks: Vec::new(),
        };
        // Enter in a sheet's field is the sheet's own button.
        for field in [&page.link, &page.new_name, &page.new_desc] {
            cx.subscribe_in(field, window, |this, field, event: &gpui_kit::base::input::InputEvent, window, cx| {
                if !matches!(event, gpui_kit::base::input::InputEvent::PressEnter { shift: false, .. }) {
                    return;
                }
                if *field == this.link { this.read_typed_link(cx) } else { this.create_new_skill(window, cx) }
            })
            .detach();
        }
        page
    }

    /// Consume the "Ask Muse to write one" arm, for a session that writes
    /// skills by prompt.
    pub(crate) fn take_create_draft(&mut self) -> bool {
        std::mem::take(&mut self.pending_create)
    }

    /// How the list shows (the filter segment, Hide off, the built-ins'
    /// Show all), redrawn when it moved.
    pub(crate) fn set_list_option(&mut self, option: ListOption, cx: &mut Context<Self>) {
        let moved = match option {
            ListOption::Filter(filter) => std::mem::replace(&mut self.filter, filter) != filter,
            ListOption::HideOff(hide) => std::mem::replace(&mut self.hide_off, hide) != hide,
            ListOption::ShowAllBuiltin(all) => std::mem::replace(&mut self.show_all_builtin, all) != all,
        };
        if moved {
            cx.notify();
        }
    }

    /// Leave the page outright (selecting or starting a session, opening
    /// Settings): no layer-by-layer peel.
    pub(crate) fn leave(&mut self, cx: &mut Context<Self>) {
        self.link_ask = None;
        self.fixture_open = false;
        if self.open || self.detail_focused {
            self.open = false;
            self.detail_focused = false;
            cx.notify();
        }
    }
}

/// The loser's scope section: what "their own section" (D58) means for a
/// diagnostic scope string.
fn loser_section(loser: &crate::skills::Overridden) -> ScopeSection {
    match loser.scope.as_str() {
        "project" => ScopeSection::Project,
        "user" => ScopeSection::Personal,
        "plugin" => ScopeSection::Plugins,
        _ => ScopeSection::Builtin,
    }
}

/// The discovery folders named in the project header, read with its catalog.
fn project_hint(root: &str) -> Option<SharedString> {
    let mut present = Vec::new();
    for dir in [".agents/skills", ".claude/skills", ".codex/skills"] {
        #[cfg(test)]
        crate::skill_folders::note_disk_read();
        if std::path::Path::new(root).join(dir).is_dir() {
            present.push(dir);
        }
    }
    (!present.is_empty()).then(|| present.join(" · ").into())
}

/// The row's startup-tokens cell: mono tokens, or "—" at zero.
fn tokens_cell(skill: &Skill) -> String {
    let tokens = skill.startup_tokens();
    if tokens == 0 {
        "—".to_owned()
    } else {
        format_tokens(tokens as u32)
    }
}

/// How many rows each filter holds: All plus one count per section.
pub fn filter_counts(catalog: &SkillsCatalog) -> [usize; 5] {
    [
        catalog.rows.len(),
        catalog.section_rows(ScopeSection::Project).len(),
        catalog.section_rows(ScopeSection::Personal).len(),
        catalog.section_rows(ScopeSection::Plugins).len(),
        catalog.section_rows(ScopeSection::Builtin).len(),
    ]
}

/// The rows the list draws, in page order: sections in D56 order, CLI order
/// within each, each section's overridden rows dimmed at its end.
pub fn visible_rows(catalog: &SkillsCatalog, filter: SkillsFilter, hide_off: bool, query: &str) -> Vec<VisibleRow> {
    let mut out = Vec::new();
    for section in ScopeSection::ALL {
        if filter.section().is_some_and(|kept| kept != section) {
            continue;
        }
        for (index, row) in catalog.rows.iter().enumerate() {
            if row.section() != section {
                continue;
            }
            if hide_off && matches!(row.activation, Activation::Off) {
                continue;
            }
            if !SkillsCatalog::matches_query(row, query) {
                continue;
            }
            out.push(VisibleRow::Live(index));
        }
        // The losers sit dimmed at the end of their own section (D58).
        for (index, loser) in catalog.overridden.iter().enumerate() {
            let loser_section = match loser.scope.as_str() {
                "project" => ScopeSection::Project,
                "user" => ScopeSection::Personal,
                "plugin" => ScopeSection::Plugins,
                _ => ScopeSection::Builtin,
            };
            if loser_section != section {
                continue;
            }
            if hide_off {
                continue;
            }
            let needle = query.trim().to_lowercase();
            if !needle.is_empty()
                && !loser.name.to_lowercase().contains(&needle)
            {
                continue;
            }
            out.push(VisibleRow::Overridden(index));
        }
    }
    out
}

/// The meter's big number and caption (D59): the sum of
/// `startup_estimated_tokens` over `on` rows, and "a of b on".
pub fn meter_text(catalog: &SkillsCatalog) -> (String, String) {
    let total = format_tokens(catalog.meter_tokens() as u32);
    let caption = format!("tokens of context · {} of {} on", catalog.on_count(), catalog.rows.len());
    (total, caption)
}

/// The name of the provider whose skills the page manages
/// ([`provider::ProviderTrait::ManagedSkills`]), from its descriptor.
fn managed_skills_label() -> &'static str {
    crate::providers::ProviderId::with(provider::ProviderTrait::ManagedSkills).map_or("The agent", crate::providers::ProviderId::label)
}

#[cfg(feature = "probe")]
/// Fixture catalogs for the scripted captures (S3): no CLI, deterministic.
/// `which` is `page` (every scope, one shadowed pair, one diagnostic) or
/// `empty` (no project skills: the empty-project state).
pub fn fixture_catalog(which: &str) -> SkillsCatalog {
    let text = match which {
        "empty" => include_str!("../tests/fixtures/skills/empty.json"),
        _ => include_str!("../tests/fixtures/skills/page.json"),
    };
    let payload: serde_json::Value = serde_json::from_str(text).unwrap_or(serde_json::Value::Null);
    skills::build_catalog("/tmp/k2-fixture", payload)
}

// ---------------------------------------------------------------------------
// The window side: open, re-list, mutate, keyboard, render.
// ---------------------------------------------------------------------------

impl SkillsPage {
    /// The workspace root the page lists for (see [`SkillsFacts::root`]).
    fn root(&self) -> String {
        self.facts.root.clone()
    }

    /// Open the page: re-list on open (D55), keep the previous list behind.
    /// A list for another root is dropped first, so a project switch never
    /// shows stale rows while the new list lands.
    pub(crate) fn open_skills(&mut self, cx: &mut Context<Self>) {
        self.open = true;
        self.fixture_open = false;
        self.detail_focused = false;
        let root = self.root();
        if self.catalog.project_root != root {
            self.catalog = SkillsCatalog::empty(&root);
            self.selected = None;
            self.detail_body = None;
        }
        self.relist_skills(cx);
        cx.notify();
    }

    /// Whether the header's Add menu stands open (an entry on the overlay
    /// stack, so Escape and a click away close it newest-first).
    pub(crate) fn add_menu_open(&self, cx: &gpui::App) -> bool {
        self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::SkillsAddMenu)
    }

    /// Open or close the Add menu.
    pub(crate) fn set_add_menu(&mut self, open: bool, cx: &mut Context<Self>) {
        self.set_layer(crate::overlay_stack::Layer::SkillsAddMenu, open, cx);
    }

    /// Whether the detail's ⋯ menu stands open (an entry on the stack).
    pub(crate) fn overflow_open(&self, cx: &gpui::App) -> bool {
        self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::SkillsOverflow)
    }

    /// Open or close the detail's ⋯ menu.
    fn set_overflow(&mut self, open: bool, cx: &mut Context<Self>) {
        self.set_layer(crate::overlay_stack::Layer::SkillsOverflow, open, cx);
    }

    /// Open (this page drawing it, notified when Escape pops it) or close
    /// one of the page's menus.
    fn set_layer(&mut self, layer: crate::overlay_stack::Layer, open: bool, cx: &mut Context<Self>) {
        let owner = cx.entity_id();
        self.overlays.update(cx, |o, cx| {
            if open {
                if !o.stack.is_open(layer.kind()) {
                    o.push(crate::overlay_stack::Entry::new(layer).owner(owner), cx);
                }
            } else {
                o.close(layer.kind(), cx);
            }
        });
    }

    /// Esc peels one layer at a time: a dialog, then the menu, then the
    /// page itself (D54). Selecting a session returns outright.
    pub(crate) fn close_skills(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.dialog, SkillsDialog::Closed) {
            self.set_dialog(SkillsDialog::Closed, cx);
            return;
        }
        if self.add_menu_open(cx) {
            self.set_add_menu(false, cx);
            return;
        }
        self.leave(cx);
    }

    /// A re-list landed: the page leaves its loading state and takes a
    /// clean catalog (the `/` menu follows), or keeps its rows under the
    /// banner — the CLI's own error (`Err`) or the list's first. One redraw
    /// for every CLI landing that re-lists.
    fn land_catalog(&mut self, landed: Result<SkillsCatalog, String>, cx: &mut Context<Self>) {
        self.loading = false;
        match landed {
            Err(message) => self.error = Some(message),
            Ok(catalog) if catalog.errors.is_empty() => {
                self.catalog = catalog;
                self.error = None;
                self.sync_menu_skills(cx);
            }
            Ok(catalog) => self.error = catalog.errors.first().cloned(),
        }
        cx.notify();
    }

    /// A CLI mutation failed: the page leaves its loading state and a toast
    /// says why. The toast's redraw draws the page too: it is composed
    /// uncached inside the root's frame (`compose_skills_page`).
    pub(crate) fn land_failure(&mut self, title: &'static str, message: String, cx: &mut Context<Self>) {
        self.loading = false;
        self.overlays.update(cx, |overlays, cx| {
            overlays.toast(title, message, cx);
        });
    }

    /// Open or close the page's dialog. An agent waiting on the link sheet
    /// hears "declined" when another takes its place.
    pub(crate) fn set_dialog(&mut self, dialog: SkillsDialog, cx: &mut Context<Self>) {
        if !matches!(dialog, SkillsDialog::Link(_)) {
            self.link_ask = None;
        }
        self.dialog = dialog;
        cx.notify();
    }

    /// The New dialog's inline error (a name taken, a write that failed).
    fn set_new_error(&mut self, error: String, cx: &mut Context<Self>) {
        if let SkillsDialog::New { error: slot, .. } = &mut self.dialog {
            *slot = Some(error);
            cx.notify();
        }
    }

    /// Re-list on the background executor; the previous catalog stays until
    /// the new one lands. A failed run keeps the rows and sets the banner.
    pub(crate) fn relist_skills(&mut self, cx: &mut Context<Self>) {
        if self.fixture_open {
            return;
        }
        crate::skill_folders::forget();
        self.reload_folders(cx);
        if managed_missing(cx) {
            // No CLI to ask: the page is the folders' list.
            self.catalog = SkillsCatalog::empty(&self.root());
            self.error = None;
            return;
        }
        if self.loading {
            return;
        }
        self.loading = true;
        let program = self.program.clone();
        let root = self.root();
        let asked_root = root.clone();
        self.wire_call(cx, move || skills::list_catalog(&program, &root), move |this, catalog, cx| {
            if this.fixture_open {
                return;
            }
            if this.facts.root != asked_root {
                this.loading = false;
                this.relist_skills(cx);
                return;
            }
            // A clean list replaces the page and clears the banner; the
            // selection follows by id, dropping off the page when gone.
            let clean = catalog.errors.is_empty();
            this.land_catalog(Ok(catalog), cx);
            if clean && this.selected.as_ref().is_some_and(|id| this.skills_lookup(id).is_none()) {
                this.selected = None;
                this.detail_body = None;
            }
        });
    }

    /// Read the skill folders and the switch file on the background
    /// executor; the folder list keeps what it shows until they land.
    fn reload_folders(&mut self, cx: &mut Context<Self>) {
        self.folders_asked += 1;
        let asked = self.folders_asked;
        let root = self.root();
        if self.folders_root.as_ref() != Some(&root) {
            self.folders = Default::default();
            self.codex_keys.clear();
            self.project_hint = None;
            self.folders_root = Some(root.clone());
        }
        let read = cx.background_spawn(async move {
            let skills = crate::skill_folders::catalog(&root);
            let keys = skills.iter().map(|skill| (skill.path.clone(), crate::skill_folders::switch_key("codex", skill))).collect();
            ((skills, crate::skill_folders::switches()), keys, project_hint(&root))
        });
        cx.spawn(async move |this, cx| {
            let (folders, keys, hint) = read.await;
            let _ = this.update(cx, |page, cx| {
                if page.folders_asked == asked {
                    page.folders = folders;
                    page.codex_keys = keys;
                    page.project_hint = hint;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// Look a selected key up: a live row, or a dimmed overridden one.
    fn skills_lookup(&self, key: &str) -> Option<VisibleRow> {
        if let Some(name) = key.strip_prefix("overridden:") {
            return self.catalog.overridden.iter().position(|o| o.name == name).map(VisibleRow::Overridden);
        }
        self.catalog.rows.iter().position(|s| s.id == key || s.name == key).map(VisibleRow::Live)
    }

    /// Select a row: the detail follows, and its SKILL.md starts loading.
    /// Disk reads land synchronously; virtual skills inspect off the UI
    /// thread and the pane reads "Loading…" meanwhile.
    pub(crate) fn select_skill(&mut self, key: String, cx: &mut Context<Self>) {
        self.selected = Some(key);
        self.detail_body = None;
        self.set_overflow(false, cx);
        self.load_selected_body(cx);
        cx.notify();
    }

    /// Flip one skill on or off through the CLI, then re-list: the UI moves
    /// only on the re-list, never optimistically (D55).
    pub(crate) fn toggle_skill(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(VisibleRow::Live(index)) = self.skills_lookup(key) else { return };
        let row = &self.catalog.rows[index];
        let next = if row.activation.is_on() { Activation::Off } else { Activation::On };
        self.apply_skill_state(row.id.clone(), row.scope().to_owned(), next, cx);
    }

    /// Set one skill's mode through the CLI, then re-list (D55, D57).
    pub(crate) fn set_skill_mode(&mut self, key: &str, mode: SkillMode, cx: &mut Context<Self>) {
        let Some(VisibleRow::Live(index)) = self.skills_lookup(key) else { return };
        let row = &self.catalog.rows[index];
        let next = match mode {
            SkillMode::Auto => Activation::On,
            SkillMode::Only => Activation::UserInvocableOnly,
        };
        self.apply_skill_state(row.id.clone(), row.scope().to_owned(), next, cx);
    }

    /// Set one skill's full state from the detail pane (D57), then re-list.
    pub(crate) fn set_skill_state(&mut self, key: &str, state: SkillState, cx: &mut Context<Self>) {
        let Some(VisibleRow::Live(index)) = self.skills_lookup(key) else { return };
        let row = &self.catalog.rows[index];
        let next = match state {
            SkillState::Automatic => Activation::On,
            SkillState::OnlyMention => Activation::UserInvocableOnly,
            SkillState::Off => Activation::Off,
        };
        self.apply_skill_state(row.id.clone(), row.scope().to_owned(), next, cx);
    }

    /// One mutation round-trip: `enable|user-only|disable` through the CLI,
    /// then a re-list in the same background closure, so the page never
    /// shows a state the list did not confirm.
    fn apply_skill_state(&mut self, id: String, scope: String, activation: Activation, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let program = self.program.clone();
        let root = self.root();
        self.wire_call(
            cx,
            move || {
                let result = skills::set_activation(&program, &root, &id, &scope, activation);
                let catalog = skills::list_catalog(&program, &root);
                (result, catalog)
            },
            |this, (result, catalog), cx| this.land_catalog(result.map(|()| catalog), cx),
        );
        cx.notify();
    }

    /// Move the list selection by `delta`, wrapping. A move from the
    /// keyboard leaves the detail pane.
    pub(crate) fn skills_move(&mut self, delta: isize, cx: &mut Context<Self>) {
        let query = self.query.read(cx).value().trim().to_owned();
        let rows = visible_rows(&self.catalog, self.filter, self.hide_off, &query);
        if rows.is_empty() {
            return;
        }
        let current = self.selected.as_deref().and_then(|key| {
            rows.iter().position(|row| self.visible_key(row) == key)
        });
        let next = match current {
            Some(at) => (((at as isize + delta) % rows.len() as isize + rows.len() as isize) % rows.len() as isize) as usize,
            None => 0,
        };
        self.detail_focused = false;
        let key = self.visible_key(&rows[next]);
        self.select_skill(key, cx);
    }

    /// The visible rows' selection key: the skill id, or `overridden:<name>`.
    fn visible_key(&self, row: &VisibleRow) -> String {
        match row {
            VisibleRow::Live(index) => self.catalog.rows.get(*index).map(|s| s.id.clone()).unwrap_or_default(),
            VisibleRow::Overridden(index) => {
                self.catalog.overridden.get(*index).map(|o| format!("overridden:{}", o.name)).unwrap_or_default()
            }
        }
    }

    /// The list's plain keys are its own only while no sheet is up: in a
    /// sheet they are typing, and go on to its field.
    fn keys_are_the_lists(&self, cx: &mut Context<Self>) -> bool {
        let free = matches!(self.dialog, SkillsDialog::Closed);
        if !free {
            cx.propagate();
        }
        free
    }

    /// Space on a list row: on/off (D57). Dimmed rows have no switch.
    pub(crate) fn skills_toggle_selected(&mut self, cx: &mut Context<Self>) {
        if self.detail_focused {
            return;
        }
        if let Some(key) = self.selected.clone() {
            self.toggle_skill(&key, cx);
        }
    }

    /// Enter on a list row: focus the detail pane.
    pub(crate) fn skills_focus_detail(&mut self, cx: &mut Context<Self>) {
        if self.selected.is_some() {
            self.detail_focused = true;
            cx.notify();
        }
    }

    /// ⌘F on the page: the search field takes the keyboard.
    pub(crate) fn skills_focus_search(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.focus(&self.query.focus_handle(cx), cx);
    }

    /// Push the landed catalog into the `/` menu's cache for this root, so
    /// the menu follows the page after any mutation (D64).
    fn sync_menu_skills(&mut self, cx: &mut Context<Self>) {
        let root = self.root();
        let rows = self.catalog.rows.clone();
        self.overlays.update(cx, |overlays, cx| overlays.set_skills(root, rows, cx));
    }

    /// Toggle the "Add skill ▾" menu (A1). Opening dry-runs both sources
    /// for the import trails; the counts cache for the menu's life.
    pub(crate) fn toggle_add_menu(&mut self, cx: &mut Context<Self>) {
        if self.add_menu_open(cx) {
            self.set_add_menu(false, cx);
            return;
        }
        self.set_add_menu(true, cx);
        self.dialog = SkillsDialog::Closed;
        self.import_counts = None;
        self.import_loading = true;
        let program = self.program.clone();
        let catalog = self.catalog.clone();
        self.wire_call(
            cx,
            move || {
                let count = |source: skills::ImportSource| {
                    let candidates = skills::import_dry_run(&program, source).unwrap_or_default();
                    let found: Vec<_> = candidates.iter().filter(|candidate| !candidate.source_path.is_empty()).collect();
                    let new = found
                        .iter()
                        .filter(|candidate| {
                            matches!(skills::import_status(&candidate.name, &candidate.source_path, &catalog), skills::ImportStatus::New)
                        })
                        .count();
                    (new, found.len() - new)
                };
                ImportCounts { claude: count(skills::ImportSource::ClaudeCode), codex: count(skills::ImportSource::Codex) }
            },
            |this, counts, cx| {
                this.import_loading = false;
                this.import_counts = Some(counts);
                cx.notify();
            },
        );
    }

    /// The menu's import trailing ([`import_trail`]), or "…" while counting.
    fn add_menu_trail(&self, source: skills::ImportSource) -> String {
        if self.import_loading {
            return "…".to_owned();
        }
        let count = self
            .import_counts
            .map(|counts| match source {
                skills::ImportSource::ClaudeCode => counts.claude,
                skills::ImportSource::Codex => counts.codex,
            })
            .unwrap_or_default();
        import_trail(count)
    }

    /// Open New skill… (A2): fresh fields, This project, no error.
    pub(crate) fn open_new_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_add_menu(false, cx);
        self.new_name.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.new_desc.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.set_dialog(SkillsDialog::New { scope: TargetScope::Project, error: None }, cx);
        window.focus(&self.new_name.focus_handle(cx), cx);
    }

    /// Move New skill… / the install preview between scopes.
    pub(crate) fn set_target_scope(&mut self, scope: TargetScope, cx: &mut Context<Self>) {
        match &mut self.dialog {
            SkillsDialog::New { scope: current, .. } => *current = scope,
            SkillsDialog::InstallPreview { scope: current, armed_replace, .. } => {
                *current = scope;
                *armed_replace = false;
            }
            _ => return,
        }
        cx.notify();
    }

    /// Close the dialog, if one stands open. The page goes with it when an
    /// agent's ask is what opened it: back to the chat that asked.
    pub(crate) fn close_skills_dialog(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.dialog, SkillsDialog::Closed) {
            let opened_page = self.link_ask.as_ref().is_some_and(|ask| ask.opened_page);
            self.set_dialog(SkillsDialog::Closed, cx);
            if opened_page {
                self.leave(cx);
            }
        }
    }

    /// Create the New skill (A2): validate inline, write or install, then
    /// `validate`, re-list, select the new row and open it in the editor.
    pub(crate) fn create_new_skill(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (scope, name, description) = match &self.dialog {
            SkillsDialog::New { scope, .. } => {
                (*scope, self.new_name.read(cx).value().trim().to_owned(), self.new_desc.read(cx).value().trim().to_owned())
            }
            _ => return,
        };
        let taken = taken_names(&self.catalog, scope);
        let error = skills::validate_skill_name(&name, &taken)
            .err()
            .or_else(|| skills::validate_skill_description(&description).err());
        if let Some(error) = error {
            self.set_new_error(error, cx);
            return;
        }
        let root = self.root();
        let program = self.program.clone();
        let select = name.clone();
        match scope {
            TargetScope::Project => {
                let file = match skills::create_project_skill(&root, &name, &description) {
                    Ok(file) => file,
                    Err(error) => {
                        self.set_new_error(error, cx);
                        return;
                    }
                };
                self.set_dialog(SkillsDialog::Closed, cx);
                let dir = file.parent().map(|d| d.to_path_buf()).unwrap_or_else(|| file.clone());
                self.wire_call(
                    cx,
                    move || {
                        let verdict = skills::validate_skill(&program, &dir);
                        let catalog = skills::list_catalog(&program, &root);
                        (verdict, catalog, file)
                    },
                    move |this, (verdict, catalog, file), cx| {
                        this.land_catalog(Ok(catalog), cx);
                        this.selected = Some(select.clone());
                        this.load_selected_body(cx);
                        let (title, detail) = match verdict {
                            Ok(verdict) => ("Skill created", verdict),
                            Err(message) => ("Skill created, validate failed", message),
                        };
                        this.overlays.update(cx, |overlays, cx| overlays.toast(title, detail, cx));
                        if crate::system_open::open_detached([&file]).is_err() {
                            crate::baaz_log!("could not open {}", file.display());
                        }
                    },
                );
                self.loading = true;
            }
            TargetScope::Personal => {
                let tmp = std::env::temp_dir().join(format!("baaz-new-skill-{name}"));
                let _ = std::fs::remove_dir_all(&tmp);
                if let Err(error) = std::fs::create_dir_all(&tmp)
                    .map_err(|e| format!("Could not create {}: {e}", tmp.display()))
                    .and_then(|_| {
                        std::fs::write(tmp.join("SKILL.md"), skills::scaffold_skill_md(&name, &description))
                            .map_err(|e| format!("Could not write the scaffold: {e}"))
                    })
                {
                    self.set_new_error(error, cx);
                    return;
                }
                self.set_dialog(SkillsDialog::Closed, cx);
                self.wire_call(
                    cx,
                    move || {
                        let installed = skills::install_skill_dir(&program, &tmp, false)
                            .and_then(|_| skills::validate_skill(&program, &tmp).map(|_| ()));
                        let catalog = skills::list_catalog(&program, &root);
                        (installed, catalog)
                    },
                    move |this, (installed, catalog), cx| {
                        match installed {
                            Ok(()) => {
                                this.land_catalog(Ok(catalog), cx);
                                this.selected = Some(select.clone());
                                this.load_selected_body(cx);
                                // The installed copy is the row's file now;
                                // open it, falling back to the scaffold.
                                let root = this.root();
                                let path = this
                                    .catalog
                                    .find(&select)
                                    .and_then(|row| row.disk_path(&root))
                                    .filter(|path| path.is_file());
                                if let Some(path) = path {
                                    if crate::system_open::open_detached([&path]).is_err() {
                                        crate::baaz_log!("could not open {}", path.display());
                                    }
                                }
                                this.overlays.update(cx, |overlays, cx| {
                                    overlays.toast("Skill created", format!("Personal skill `{select}` installed."), cx);
                                });
                            }
                            Err(message) => {
                                this.land_catalog(Err(message.clone()), cx);
                                this.overlays.update(cx, |overlays, cx| {
                                    overlays.toast("Create failed", message, cx);
                                });
                            }
                        }
                    },
                );
                self.loading = true;
            }
        }
        // The New dialog's fields clear only on open, so a failed Create
        // keeps what was typed.
        let _ = window;
    }

    /// Load the selected row's SKILL.md (a selection, a re-list): disk
    /// reads land synchronously, virtual skills inspect off the UI thread.
    fn load_selected_body(&mut self, cx: &mut Context<Self>) {
        let key = match self.selected.clone() {
            Some(key) => key,
            None => return,
        };
        let root = self.root();
        let Some(VisibleRow::Live(index)) = self.skills_lookup(&key) else { return };
        let skill = self.catalog.rows[index].clone();
        if skill.is_virtual() {
            self.detail_body = None;
            self.detail_loading = true;
            let program = self.program.clone();
            self.wire_call(
                cx,
                move || skills::skill_body(&program, &skill, &root),
                move |this, body, cx| {
                    this.detail_loading = false;
                    if this.selected.as_deref() == Some(key.as_str()) {
                        this.detail_body = body.map(|text| (key.clone(), text));
                    }
                    cx.notify();
                },
            );
        } else if let Some(body) = skills::skill_body(&self.program, &skill, &root) {
            self.detail_body = Some((skill.id.clone(), body));
        }
    }

    /// Install from folder… (A3): the native picker, then `validate` and
    /// the preview modal.
    pub(crate) fn choose_install_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_add_menu(false, cx);
        let paths = crate::file_panel::pick_paths(false, true, false, Some("Choose"), cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let picked = paths.await.and_then(|paths| paths.into_iter().next());
            let Some(dir) = picked else { return };
            let _ = this.update(cx, |this, cx| this.preview_install_folder(dir, cx));
        }));
        let _ = window;
    }

    /// Validate a picked folder and open the install preview over it.
    fn preview_install_folder(&mut self, dir: std::path::PathBuf, cx: &mut Context<Self>) {
        let program = self.program.clone();
        self.wire_call(
            cx,
            move || {
                let verdict = skills::validate_skill(&program, &dir);
                let file = dir.join("SKILL.md");
                let (name, description) = if file.is_file() {
                    skills::candidate_meta(&file.to_string_lossy())
                } else {
                    (
                        dir.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default(),
                        String::new(),
                    )
                };
                let tokens = std::fs::metadata(&file).map(|m| skills::estimate_tokens(m.len())).unwrap_or(0);
                let files = walk_skill_dir(&dir);
                (dir, name, description, tokens, files, verdict)
            },
            |this, (dir, name, description, tokens, files, verdict), cx| {
                let diagnostics = match verdict {
                    Ok(verdict) => verdict,
                    Err(message) => message,
                };
                this.dialog = SkillsDialog::InstallPreview {
                    dir: dir.to_string_lossy().into_owned(),
                    name,
                    description,
                    tokens,
                    files,
                    diagnostics,
                    scope: TargetScope::Personal,
                    armed_replace: false,
                };
                cx.notify();
            },
        );
    }

    /// Install the previewed folder (A3): Personal installs through the
    /// CLI (`--force` only after the explicit Replace arm); This project
    /// copies into `.agents/skills`. Then re-list.
    pub(crate) fn confirm_install_preview(&mut self, cx: &mut Context<Self>) {
        let (dir, name, scope, armed) = match &self.dialog {
            SkillsDialog::InstallPreview { dir, name, scope, armed_replace, .. } => {
                (dir.clone(), name.clone(), *scope, *armed_replace)
            }
            _ => return,
        };
        let taken = taken_names(&self.catalog, scope);
        if taken.iter().any(|other| other == &name) && !armed {
            if let SkillsDialog::InstallPreview { armed_replace, .. } = &mut self.dialog {
                *armed_replace = true;
            }
            cx.notify();
            return;
        }
        let root = self.root();
        let program = self.program.clone();
        let dir_path = std::path::PathBuf::from(&dir);
        let select = name.clone();
        self.set_dialog(SkillsDialog::Closed, cx);
        self.wire_call(
            cx,
            move || {
                let outcome = match scope {
                    TargetScope::Personal => skills::install_skill_dir(&program, &dir_path, armed),
                    TargetScope::Project => {
                        let dest = skills::project_skill_dir(&root, &name);
                        if dest.exists() && !armed {
                            Err(format!("A skill named `{name}` already exists here."))
                        } else {
                            skills::copy_skill_dir(&dir_path, &dest)
                        }
                    }
                };
                let catalog = skills::list_catalog(&program, &root);
                (outcome, catalog)
            },
            move |this, (outcome, catalog), cx| {
                match outcome {
                    Ok(()) => {
                        this.land_catalog(Ok(catalog), cx);
                        this.selected = Some(select.clone());
                        this.load_selected_body(cx);
                        this.overlays.update(cx, |overlays, cx| {
                            overlays.toast("Skill installed", format!("`{}` is ready.", select.as_str()), cx);
                        });
                    }
                    Err(message) => this.land_failure("Install failed", message, cx),
                }
            },
        );
        self.loading = true;
    }

    /// Open the import preview for a source (A4): the dry-run, classified
    /// against the landed catalog.
    pub(crate) fn open_import(&mut self, source: skills::ImportSource, cx: &mut Context<Self>) {
        self.set_add_menu(false, cx);
        self.set_dialog(SkillsDialog::Import { source, rows: Vec::new(), skipped: 0, loading: true, error: None }, cx);
        let program = self.program.clone();
        let catalog = self.catalog.clone();
        self.wire_call(
            cx,
            move || skills::import_dry_run(&program, source),
            move |this, outcome, cx| {
                match outcome {
                    Ok(candidates) => {
                        let mut rows = Vec::new();
                        let mut skipped = 0;
                        for candidate in candidates {
                            if candidate.source_path.is_empty() || !std::path::Path::new(&candidate.source_path).is_file() {
                                skipped += 1;
                                continue;
                            }
                            let status = skills::import_status(&candidate.name, &candidate.source_path, &catalog);
                            rows.push(ImportDialogRow {
                                name: candidate.name,
                                description: candidate.description,
                                tokens: candidate.tokens,
                                first_lines: std::fs::read_to_string(&candidate.source_path).map(|text| skills::first_lines(&text)).unwrap_or_default(),
                                source_path: candidate.source_path,
                                status,
                                checked: !matches!(status, skills::ImportStatus::Installed),
                            });
                        }
                        this.dialog =
                            SkillsDialog::Import { source, rows, skipped, loading: false, error: None };
                    }
                    Err(message) => {
                        this.dialog =
                            SkillsDialog::Import { source, rows: Vec::new(), skipped: 0, loading: false, error: Some(message) };
                    }
                }
                cx.notify();
            },
        );
    }

    /// Flip one import row's checkbox. Installed rows are dead (A4).
    pub(crate) fn toggle_import_row(&mut self, name: &str, cx: &mut Context<Self>) {
        if let SkillsDialog::Import { rows, .. } = &mut self.dialog {
            if let Some(row) = rows.iter_mut().find(|row| row.name == name).filter(|row| row.selectable()) {
                row.checked = !row.checked;
            }
        }
        cx.notify();
    }

    /// Run the import (A4): all selected and nothing replaced imports the
    /// source whole; otherwise each chosen skill installs on its own
    /// (`--force` only for checked "Replaces yours" rows). Then re-list
    /// and toast "Imported k skills".
    pub(crate) fn run_import(&mut self, cx: &mut Context<Self>) {
        let (source, picked) = match &self.dialog {
            SkillsDialog::Import { source, rows, loading: false, error: None, .. } => {
                let picked: Vec<ImportDialogRow> =
                    rows.iter().filter(|row| row.checked && row.selectable()).cloned().collect();
                (*source, picked)
            }
            _ => return,
        };
        if picked.is_empty() {
            return;
        }
        let whole = {
            let selectable = match &self.dialog {
                SkillsDialog::Import { rows, .. } => rows.iter().filter(|row| row.selectable()).count(),
                _ => 0,
            };
            picked.len() == selectable && picked.iter().all(|row| row.status == skills::ImportStatus::New)
        };
        let count = picked.len();
        let root = self.root();
        let program = self.program.clone();
        self.set_dialog(SkillsDialog::Closed, cx);
        self.wire_call(
            cx,
            move || {
                let outcome = if whole {
                    skills::import_source(&program, source)
                } else {
                    let mut first_error = None;
                    for row in &picked {
                        let force = row.status == skills::ImportStatus::Replaces;
                        if let Err(error) =
                            skills::install_skill_dir(&program, std::path::Path::new(&row.source_path), force)
                        {
                            first_error = Some(error);
                            break;
                        }
                    }
                    first_error.map_or(Ok(()), Err)
                };
                let catalog = skills::list_catalog(&program, &root);
                (outcome, catalog)
            },
            move |this, (outcome, catalog), cx| {
                match outcome {
                    Ok(()) => {
                        this.land_catalog(Ok(catalog), cx);
                        let noun = if count == 1 { "skill" } else { "skills" };
                        this.overlays.update(cx, |overlays, cx| {
                            overlays.toast("Import done", format!("Imported {count} {noun}."), cx);
                        });
                    }
                    Err(message) => this.land_failure("Import failed", message, cx),
                }
            },
        );
        self.loading = true;
    }

    /// "Ask Muse to write one" (A5; shown only while Muse is connected): a
    /// new session in the current project —
    /// always on the **muse** lane, whatever the remembered provider — with
    /// the `/create-skill ` draft in the composer, focused, never sent.
    pub(crate) fn ask_muse_to_write(&mut self, cx: &mut Context<Self>) {
        self.set_add_menu(false, cx);
        self.dialog = SkillsDialog::Closed;
        self.pending_create = true;
        cx.emit(SkillsPageEvent::AskMuseToWrite);
        cx.notify();
    }

    /// Open Remove… for a row (A6). Bundled and plugin rows have no Remove
    /// — only Off — so they never reach this dialog.
    pub(crate) fn open_remove_dialog(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(VisibleRow::Live(index)) = self.skills_lookup(key) else { return };
        let row = self.catalog.rows[index].clone();
        let personal = row.section() == ScopeSection::Personal;
        if !personal && row.section() != ScopeSection::Project {
            return;
        }
        let (headline, detail) = if personal {
            (format!("Remove {} from your personal skills?", row.name), format!("`{}` leaves every project.", row.id))
        } else {
            let root = self.root();
            let path = row
                .disk_path(&root)
                .and_then(|file| file.parent().map(|dir| dir.to_path_buf()))
                .map(|dir| dir.to_string_lossy().into_owned())
                .unwrap_or_else(|| skills::project_skill_dir(&root, &row.name).to_string_lossy().into_owned());
            (format!("Remove {} from this project?", row.name), format!("Moves {path} to the Trash."))
        };
        self.set_dialog(SkillsDialog::Remove {
            key: key.to_owned(),
            name: row.name,
            headline,
            detail,
            personal,
            folder: None,
        }, cx);
    }

    /// Remove… on a skill for every agent: its folder goes to the
    /// Trash, for every agent at once.
    fn open_remove_folder(&mut self, skill: &baaz_core::skill_catalog::CatalogSkill, folder: std::path::PathBuf, cx: &mut Context<Self>) {
        let headline = format!("Remove {} for every agent?", skill.name);
        let detail = format!("Moves {} to the Trash.", folder.display());
        self.set_dialog(SkillsDialog::Remove { key: skill.name.clone(), name: skill.name.clone(), headline, detail, personal: false, folder: Some(folder) }, cx);
    }

    /// Run the confirmed Remove (A6): Personal uninstalls through the CLI;
    /// project rows move the folder to the Trash, never `rm`. Then re-list.
    pub(crate) fn confirm_remove(&mut self, cx: &mut Context<Self>) {
        let (key, name, personal, folder) = match &self.dialog {
            SkillsDialog::Remove { key, name, personal, folder, .. } => (key.clone(), name.clone(), *personal, folder.clone()),
            _ => return,
        };
        self.dialog = SkillsDialog::Closed;
        let root = self.root();
        let program = self.program.clone();
        if personal {
            let id = self.catalog.rows.iter().find(|row| row.name == name).map(|row| row.id.clone()).unwrap_or(name.clone());
            self.wire_call(
                cx,
                move || {
                    let outcome = skills::uninstall_skill(&program, &id);
                    let catalog = skills::list_catalog(&program, &root);
                    (outcome, catalog)
                },
                move |this, (outcome, catalog), cx| {
                    match outcome {
                        Ok(()) => {
                            this.land_catalog(Ok(catalog), cx);
                            this.overlays.update(cx, |overlays, cx| {
                                overlays.toast("Skill removed", format!("{name} is gone."), cx);
                            });
                        }
                        Err(message) => this.land_failure("Remove failed", message, cx),
                    }
                    let _ = key;
                },
            );
            self.loading = true;
        } else {
            let dir = folder
                .or_else(|| self.catalog.find(&name)?.disk_path(&root)?.parent().map(|dir| dir.to_path_buf()))
                .unwrap_or_else(|| skills::project_skill_dir(&root, &name));
            match skills::move_to_trash_dir(&dir, &skills::trash_dir()) {
                Ok(_) => {
                    self.overlays.update(cx, |overlays, cx| {
                        overlays.toast("Skill removed", format!("{name} moved to the Trash."), cx);
                    });
                    self.relist_skills(cx);
                }
                Err(message) => self.overlays.update(cx, |overlays, cx| {
                    overlays.toast("Remove failed", message, cx);
                }),
            }
        }
        cx.notify();
    }

    #[cfg(feature = "probe")]
    /// `skills[:page|empty|add-menu|import-preview|new|skill-md]`: open the page on
    /// a fixture catalog — no CLI, deterministic, offline (S3). The K3
    /// fixtures open the Add menu, the import preview and the New dialog
    /// over the page fixture, idempotently: they set the state rather than
    /// toggling it, so both settle shots agree. An unknown payload is an
    /// `Err` instead of capturing a window where nothing happened.
    pub(crate) fn step_skills(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let which = rest.trim();
        if !which.is_empty()
            && which != "page"
            && which != "empty"
            && which != "add-menu"
            && which != "import-preview"
            && which != "link"
            && which != "new"
            && which != "skill-md"
        {
            crate::baaz_log!("unknown skills fixture `{rest}`; the page fixtures open the Skills page");
            return Err(format!("unknown skills fixture `{which}`"));
        }
        let which = if which.is_empty() { "page" } else { which };
        self.open = true;
        self.fixture_open = true;
        self.folders_asked += 1;
        self.folders_root = None;
        self.folders = Default::default();
        self.codex_keys.clear();
        self.project_hint = None;
        if crate::skill_folders::fixture_enabled() {
            self.reload_folders(cx);
        }
        self.selected = None;
        self.detail_body = None;
        self.detail_loading = false;
        self.detail_focused = false;
        self.loading = false;
        self.error = None;
        self.set_add_menu(false, cx);
        self.dialog = SkillsDialog::Closed;
        self.import_counts = None;
        self.import_loading = false;
        self.catalog = fixture_catalog(if which == "empty" { "empty" } else { "page" });
        // The K3 captures layer their dialog over the page fixture: the
        // menu with its cached trails, the import preview over
        // deterministic rows, the New dialog with empty fields.
        match rest.trim() {
            "add-menu" => {
                self.set_add_menu(true, cx);
                self.import_counts = Some(ImportCounts { claude: (1, 3), codex: (0, 0) });
            }
            "link" => self.dialog = SkillsDialog::Link(crate::skills_link::fixture_sheet()),
            "import-preview" => {
                self.dialog = SkillsDialog::Import {
                    source: skills::ImportSource::ClaudeCode,
                    rows: fixture_import_rows(),
                    skipped: 1,
                    loading: false,
                    error: None,
                };
            }
            "new" => {
                self.new_name.update(cx, |state, cx| state.set_value(String::new(), window, cx));
                self.new_desc.update(cx, |state, cx| state.set_value(String::new(), window, cx));
                self.dialog = SkillsDialog::New { scope: TargetScope::Project, error: None };
            }
            _ => {}
        }
        // The capture shows the detail with the list: select the first live
        // row, with its disk body when it has one. A virtual first row
        // (the page fixture opens on a bundled skill) reads the inspect
        // fixture through the live parse, so the read-only preview draws
        // instead of "No preview available" — there is no CLI offline.
        let root = self.root();
        if let Some(first) = self.catalog.rows.first().cloned() {
            self.selected = Some(first.id.clone());
            if !first.is_virtual() {
                if let Some(body) = skills::skill_body(&self.program, &first, &root) {
                    self.detail_body = Some((first.id.clone(), body));
                }
            } else {
                let text = include_str!("../tests/fixtures/skills/inspect-browser-app-delivery.json");
                if let Some(body) = skills::parse_inspect_preview(text.as_bytes()) {
                    self.detail_body = Some((first.id.clone(), body));
                }
            }
        }
        // `skill-md`: a disk skill's SKILL.md rendered as Markdown under its
        // frontmatter header (docs/95 3.7); the body is a fixture, as no
        // project here carries the skill's folder.
        if rest.trim() == "skill-md" {
            let Some(demo) = self.catalog.rows.iter().find(|s| s.id == "demo-skill").cloned() else {
                return Err("the page fixture has no demo-skill row".to_owned());
            };
            self.selected = Some(demo.id.clone());
            self.detail_body = Some((demo.id.clone(), include_str!("../tests/fixtures/skills/demo-skill.md").to_owned()));
        }
        cx.notify();
        Ok(())
    }
}

impl Focusable for SkillsPage {
    /// The search field: where ⌘F puts the keyboard, the page's one field
    /// that is always mounted.
    fn focus_handle(&self, cx: &App) -> gpui::FocusHandle {
        self.query.focus_handle(cx)
    }
}

impl Region for SkillsPage {
    /// "Skills": the centre header's title while the page stands open.
    fn title(&self, _cx: &App) -> SharedString {
        "Skills".into()
    }

    /// Nothing: the page's header row (crumb, search, Add skill) is part of
    /// its own column, under the centre header.
    fn actions(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// While open: the page replaces the centre, so Browse's page hides
    /// under it exactly like under the palette, menus, dialogs and Settings.
    fn covers_page(&self, _cx: &App) -> bool {
        self.open
    }
}

impl Render for SkillsPage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_page(window, cx)
    }
}

// ── the root's side ─────────────────────────────────────────────────────


/// Files under an arbitrary folder, relative to it, capped: the install
/// preview's file list (A3). Missing folders answer empty.
fn walk_skill_dir(dir: &std::path::Path) -> Vec<String> {
    const CAP: usize = 200;
    let mut files = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(top) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&top) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if let Ok(relative) = path.strip_prefix(dir) {
                files.push(relative.to_string_lossy().into_owned());
                if files.len() >= CAP {
                    files.sort();
                    return files;
                }
            }
        }
    }
    files.sort();
    files
}

/// The plugin name out of a `plugin://<name>/…` virtual path.
fn plugin_name(path: &str) -> Option<&str> {
    path.strip_prefix("plugin://")?.split('/').next().filter(|name| !name.is_empty())
}

/// The scope chip the detail wears.
fn skill_scope_chip(skill: &Skill) -> String {
    match skill.section() {
        ScopeSection::Project => "This project".to_owned(),
        ScopeSection::Personal => "Personal".to_owned(),
        ScopeSection::Builtin => "Built-in".to_owned(),
        ScopeSection::Plugins => match skill.path.as_deref().and_then(plugin_name) {
            Some(name) => format!("Plugin · {name}"),
            None => "Plugin".to_owned(),
        },
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;

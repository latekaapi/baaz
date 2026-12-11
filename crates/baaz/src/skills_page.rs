//! The Skills page (docs/15-skills.md §4, brief S2): the centre column's
//! `Route::Skills`, replacing the transcript area while it is open.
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
const SKILLS_HEADER_ROW_H: f32 = 36.0;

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

    /// The page: header, provider line, banner, meter, filter, list and
    /// detail. Every interactive element carries an accessibility role and
    /// a human label.
    fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        // Window focus re-lists while the page stands open (D55): edge
        // triggered, so a focused frame does no work of its own.
        let focused = window.is_window_active();
        if !self.fixture_open {
            if self.folders_root.as_ref() != Some(&self.facts.root) {
                self.open_skills(cx);
            } else if focused && !self.window_focused {
                self.relist_skills(cx);
            }
        }
        self.window_focused = focused;

        let p = cx.aui().colors;
        let query = self.query.read(cx).value().trim().to_owned();
        let rows = visible_rows(&self.catalog, self.filter, self.hide_off, &query);
        let counts = filter_counts(&self.catalog);
        let project_name = self.facts.project_name.clone();

        // The header: "Skills · [project crumb ▾]", search (⌘F), "Add skill ▾".
        let open_menu = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| {
            cx.emit(SkillsPageEvent::OpenProjectMenu);
        });
        let add_skill = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            this.toggle_add_menu(cx);
        });
        let header = h_flex()
            .debug_selector(|| "skills-header".into())
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(scale::SP_3))
            .px(px(SKILLS_ROW_INSET))
            .pt(px(SKILLS_HEADER_TOP))
            .child(div().flex_none().text_role(TextRole::Title, cx).text_color(p.ink).child("Skills"))
            .child(div().flex_none().text_role(TextRole::Title, cx).text_color(p.ink_4).child("·"))
            .child(
                button("skills-crumb", project_name.clone())
                    .ghost()
                    .trailing(aui_icons::icon(IconName::ChevronDown).size(px(scale::ICON_SM)))
                    .accessibility_label(format!("Skills project, {project_name}. Switch project."))
                    .on_click(open_menu),
            )
            .child(div().flex_1())
            .child(div().flex_none().text_role(TextRole::Caption, cx).text_color(p.fg_muted).child("Search"))
            .child(
                aui::data::field_frame("skills-search-field", &self.query, window, cx)
                    .flex_none()
                    .w(px(SKILLS_SEARCH_W))
                    .child(
                        Textarea::new(&self.query)
                            .appearance(false)
                            .bordered(false)
                            .role_size(TextRole::Body, cx)
                            .h_auto()
                            .whitespace_nowrap()
                            .into_any_element(),
                    ),
            )
            .child(
                button("skills-add", "Add skill ▾")
                    .accessibility_label("Add skill")
                    .on_click(add_skill),
            );

        // The "Add skill ▾" menu never joins this column: it floats in the
        // popover layer above the page (see `render_add_menu`), so opening
        // it cannot move the meter, the filter row or the list.
        let mut column = v_flex().size_full().child(header);

        // docs/90 4.5: the main list is skills × providers — every skill in
        // the person's and the project's skill folders, every provider on
        // every row. It leads the scrolling column; the managed provider's
        // own list (its meter, filter and rows) follows under its name.
        let mut scrolled = v_flex().w_full().child(self.render_folder_skills(cx));
        let managed = crate::providers::ProviderId::with(provider::ProviderTrait::ManagedSkills).filter(|_| !managed_missing(cx));
        if let Some(managed) = managed {
            scrolled = scrolled.child(
                v_flex()
                    .w_full()
                    .px(px(SKILLS_ROW_INSET))
                    .pt(px(scale::SP_6))
                    .gap(px(scale::SP_1))
                    .child(div().text_role(TextRole::Body, cx).text_color(p.ink).child(managed.label()))
                    .child(div().text_role(TextRole::Caption, cx).text_color(p.fg_muted).child("Its own list: when each skill loads in its sessions, and what it costs at startup.")),
            );
        }

        // The error banner, with the CLI's message and Try again (S1).
        if let Some(error) = self.error.clone() {
            let retry = cx.listener(|this: &mut Self, _, _window: &mut Window, cx| {
                this.error = None;
                this.relist_skills(cx);
            });
            scrolled = scrolled.child(
                div().flex_none().w_full().px(px(SKILLS_ROW_INSET)).pt(px(scale::SP_3)).child(
                    banner("skills-error", BannerKind::Error, vec![BannerRun::Text(error.into())])
                        .action("Try again", BannerActionStyle::Secondary)
                        .on_action(move |window, cx| retry(&(), window, cx)),
                ),
            );
        }

        // The cost meter (D59).
        let (total, caption) = meter_text(&self.catalog);
        let levels = [InkLevel::Ink, InkLevel::Ink2, InkLevel::Ink3, InkLevel::Ink4];
        let segments: Vec<CostSegment> = self
            .catalog
            .meter_by_section()
            .iter()
            .zip(levels)
            .map(|((section, tokens), level)| {
                CostSegment::new(format!("{} {}", section.label(), format_tokens(*tokens as u32)), *tokens as f32, level)
            })
            .collect();
        if managed.is_some() {
            scrolled = scrolled.child(div().flex_none().w_full().pt(px(scale::SP_3)).child(cost_meter(total, caption, segments)));
        }

        // The filter row: segments with counts, the Hide off switch.
        let labels: Vec<SharedString> =
            crate::skills_page::SkillsFilter::ALL.iter().zip(counts).map(|(f, n)| SharedString::from(f.label(n))).collect();
        let active = crate::skills_page::SkillsFilter::ALL.iter().position(|f| *f == self.filter).unwrap_or(0);
        let pick_filter = cx.listener(|this: &mut Self, index: &usize, _, cx| {
            if let Some(filter) = crate::skills_page::SkillsFilter::ALL.get(*index).copied() {
                this.set_list_option(ListOption::Filter(filter), cx);
            }
        });
        let flip_hide = cx.listener(|this: &mut Self, _: &SwitchIntent, _, cx| {
            this.set_list_option(ListOption::HideOff(!this.hide_off), cx);
        });
        let filter_row = h_flex()
            .flex_none()
            .w_full()
            .items_center()
            .gap(px(scale::SP_3))
            .px(px(SKILLS_ROW_INSET))
            .pb(px(scale::SP_3))
            .child(
                segmented("skills-filter", labels, active)
                    .accessibility_label("Filter skills by scope")
                    .on_select(move |index, window, cx| pick_filter(&index, window, cx)),
            )
            .child(div().flex_1())
            .child(div().flex_none().text_role(TextRole::Body, cx).text_color(p.fg_muted).child("Hide off"))
            .child(
                switch("skills-hide-off", self.hide_off, false)
                    .accessibility_label("Hide off")
                    .on_intent(move |intent, window, cx| flip_hide(&intent, window, cx)),
            );
        if managed.is_some() {
            scrolled = scrolled.child(filter_row);
        }

        // The body: the list beside the 460 px detail pane.
        let mut list = v_flex().w_full().pb(px(scale::SP_6));
        if managed.is_none() {
            // The folders' list is the whole page.
        } else if rows.is_empty() {
            list = list.child(self.render_skills_empty(window, cx));
        } else {
            for section in ScopeSection::ALL {
                if self.filter.section().is_some_and(|kept| kept != section) {
                    continue;
                }
                let live: Vec<usize> = rows
                    .iter()
                    .filter_map(|row| match row {
                        VisibleRow::Live(index) if self.catalog.rows[*index].section() == section => Some(*index),
                        _ => None,
                    })
                    .collect();
                let losers: Vec<usize> = rows
                    .iter()
                    .filter_map(|row| match row {
                        VisibleRow::Overridden(index) => Some(*index),
                        _ => None,
                    })
                    .filter(|index| loser_section(&self.catalog.overridden[*index]) == section)
                    .collect();
                if live.is_empty() && losers.is_empty() {
                    continue;
                }
                let hint = match section {
                    ScopeSection::Project => self.project_hint.clone(),
                    ScopeSection::Personal => Some("all projects".into()),
                    ScopeSection::Plugins | ScopeSection::Builtin => None,
                };
                let count = format!("{}", live.len() + losers.len());
                list = list.child(scope_section_header(section.label(), hint, count));
                // Built-in folds past the first two rows (D56).
                let shown: Vec<usize> = if section == ScopeSection::Builtin
                    && !self.show_all_builtin
                    && live.len() > 2
                {
                    live[..2].to_vec()
                } else {
                    live.clone()
                };
                // Rows on the Settings pattern: a 1 px `line` between
                // them, none above the first.
                let mut first = true;
                for index in shown {
                    if !std::mem::take(&mut first) {
                        list = list.child(skills_row_rule(cx));
                    }
                    list = list.child(self.render_skill_row(index, cx));
                }
                if section == ScopeSection::Builtin && live.len() > 2 {
                    let more = live.len() - 2;
                    if self.show_all_builtin {
                        let less = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                            this.set_list_option(ListOption::ShowAllBuiltin(false), cx);
                        });
                        list = list.child(
                            div().w_full().px(px(SKILLS_ROW_INSET)).py(px(scale::SP_2)).child(
                                button("skills-builtin-less", "Show less")
                                    .accessibility_label("Show fewer built-in skills")
                                    .on_click(less),
                            ),
                        );
                    } else {
                        let show = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                            this.set_list_option(ListOption::ShowAllBuiltin(true), cx);
                        });
                        list = list.child(
                            div().w_full().px(px(SKILLS_ROW_INSET)).py(px(scale::SP_2)).child(
                                button("skills-builtin-more", format!("Show {more} more"))
                                    .accessibility_label(format!("Show {more} more built-in skills"))
                                    .on_click(show),
                            ),
                        );
                    }
                }
                for index in losers {
                    if !std::mem::take(&mut first) {
                        list = list.child(skills_row_rule(cx));
                    }
                    list = list.child(self.render_overridden_row(index, cx));
                }
            }
        }

        // `h_flex` centres on the cross axis: without `items_stretch` the
        // scroll box keeps its content height and centres in the body, so
        // its top starts inside the header whenever content and body
        // differ (Y3a) — cross sizes never flex-shrink. Stretch pins it to
        // the body's full height; the 460 px detail pane is unaffected.
        let mut body = h_flex()
            .flex_1()
            .min_h_0()
            .w_full()
            .items_stretch()
            .child(
                div()
                    .id("skills-list-scroll")
                    .flex_1()
                    .min_h_0()
                    .min_w_0()
                    .overflow_y_scroll()
                    .child(scrolled.child(list)),
            );
        let detail = self.render_skill_detail(window, cx);
        let (column_max, column_pad) = skills_column(detail.is_some());
        if let Some(detail) = detail {
            // At a narrow window the pane gives way before the list does:
            // it shrinks to half the column, never past it.
            body = body.child(
                div()
                    .flex_shrink(1.0)
                    .w(px(SKILLS_DETAIL_W))
                    .max_w(gpui::relative(0.5))
                    .h_full()
                    .border_l_1()
                    .border_color(p.line)
                    .child(detail),
            );
        }

        column = column.child(body);
        // The page's column: Settings' measure, centred, so at a wide
        // window the names and the toggles stay within one reach instead
        // of the window's two edges. The header, the
        // meter, the filter row and the list all ride in it.
        let column = h_flex().id("skills-centre").size_full().justify_center().child(
            column
                .debug_selector(|| "skills-column".into())
                .flex_1()
                .min_w_0()
                .max_w(px(column_max))
                .px(px(column_pad)),
        );

        // The popover layer stands above the page: the Add menu, then the
        // modal layer centred on a scrim. Neither joins the column, so
        // neither moves the page's layout.
        let overlay = self.render_skills_dialog(window, cx);
        // The page fills what the centre column leaves after the wire
        // banner and the terminal dock: `flex_1` with `min_h(0)`, never
        // `size_full`. A full-height root plus the dock overflowed the
        // centre cell and pushed the dock below the fold (Y3a).
        // `overflow_hidden` keeps the absolute popover/dialog layer —
        // seated at this relative root — clipped to the page.
        // `min_w(0)` too: a row's unwrapped text otherwise sets the page's
        // min-content width, and the page ran ~480 px past the centre cell.
        let mut root = div().flex_1().min_h_0().min_w_0().w_full().overflow_hidden().relative().child(column);
        // The test hook the corner-stack layout test measures.
        root = root.debug_selector(|| "skills-page".into());
        if self.add_menu_open(cx) {
            root = root.child(self.render_add_menu(column_max, column_pad, cx));
        }
        if let Some(overlay) = overlay {
            root = root.child(overlay);
        }
        root.key_context(SKILLS_CONTEXT)
            .on_action(cx.listener(|this, _: &SkillsUp, _, cx| if this.keys_are_the_lists(cx) { this.skills_move(-1, cx) }))
            .on_action(cx.listener(|this, _: &SkillsDown, _, cx| if this.keys_are_the_lists(cx) { this.skills_move(1, cx) }))
            .on_action(cx.listener(|this, _: &SkillsToggle, window, cx| {
                // A space typed in the search field is a space.
                if this.query.focus_handle(cx).is_focused(window) {
                    cx.propagate();
                } else if this.keys_are_the_lists(cx) {
                    this.skills_toggle_selected(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SkillsEnter, _, cx| if this.keys_are_the_lists(cx) { this.skills_focus_detail(cx) }))
            .on_action(cx.listener(|this, _: &SkillsFind, window, cx| this.skills_focus_search(window, cx)))
            .on_action(cx.listener(|this, _: &SkillsClose, _, cx| this.close_skills(cx)))
            .into_any_element()
    }

    /// The row of the CLI's own list that is this very folder skill:
    /// that CLI loads the person's folders itself (Muse 1.4.25), so its cell
    /// is its own switch, the same one its list below draws.
    fn own_switch(&self, skill: &baaz_core::skill_catalog::CatalogSkill) -> Option<&skills::Skill> {
        let home = std::env::var("HOME").unwrap_or_default();
        let root = self.root();
        self.catalog.rows.iter().find(|row| row.name == skill.name && row.path.as_deref().is_some_and(|path| listed_path(path, &home, &root) == skill.path))
    }

    /// docs/90 4.5: the page's main list, skills ×
    /// providers — one row per skill in the person's and the project's
    /// skill folders and Codex's built-ins, every provider on every row
    /// ([`crate::skill_folders::reach`]): its own switch, "pasted", "built
    /// in", or "not seen" with the reason. Sharing is automatic through the
    /// private homes' links, so there is no Share control. A switch writes
    /// the provider's switch file; it applies to sessions that start after
    /// it. With no skill anywhere, where to put one.
    fn render_folder_skills(&self, cx: &mut Context<Self>) -> AnyElement {
        let (folders, switches) = &self.folders;
        let p = cx.aui().colors;
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap_or_default());
        // The two folders Baaz itself puts skills in.
        let ours = [baaz_core::skill_packs::skills_dir(&home), std::path::Path::new(&self.root()).join(".agents/skills")];
        let mut list = v_flex().w_full();
        let query = self.query.read(cx).value().trim().to_owned();
        let found: Vec<_> = folders.iter().filter(|skill| skills::matches(&skill.name, skill.description.as_deref(), &query)).collect();
        for (i, skill) in found.iter().copied().enumerate() {
            let codex_key = self.codex_keys.get(&skill.path).map(String::as_str);
            let providers: Vec<aui::skills::CatalogProvider> = crate::providers::ProviderId::all()
                .into_iter()
                .filter(|id| crate::provider_status::provider_enabled(*id))
                .map(|id| {
                    let wire = id.as_str();
                    let own = if lists_its_own(id) { self.own_switch(skill) } else { None };
                    let reach = match own {
                        Some(row) => aui::skills::CatalogReach::Loads { on: row.activation.is_on() },
                        None => crate::skill_folders::reach(wire, skill, if wire == "codex" { codex_key.unwrap_or_default() } else { &skill.name }, switches),
                    };
                    aui::skills::CatalogProvider { id: wire.into(), name: id.label().into(), reach }
                })
                .collect();
            let skill_key = skill.path.to_string_lossy().into_owned();
            let model = aui::skills::CatalogRowModel {
                id: skill_key.clone().into(),
                name: skill.name.clone().into(),
                description: skill.description.clone().unwrap_or_default().into(),
                place: skill.source.label().into(),
                providers,
            };
            let codex_key = codex_key.map(str::to_owned);
            let name = skill.name.clone();
            let page = cx.entity().downgrade();
            let root = self.root();
            let own_key = self.own_switch(skill).map(|row| row.id.clone());
            let row = aui::skills::catalog_row(model).on_intent(move |intent, _, cx| {
                if !page.upgrade().is_some_and(|page| page.read(cx).facts.root == root) {
                    return;
                }
                if let Some(key) = own_key.as_ref().filter(|_| crate::providers::ProviderId::parse_known(&intent.provider).is_some_and(lists_its_own)) {
                    let _ = page.update(cx, |page, cx| page.toggle_skill(key, cx));
                    return;
                }
                let key = if intent.provider.as_ref() == "codex" {
                    let Some(key) = &codex_key else { return };
                    key
                } else { &name };
                if let Err(why) = provider::skill_switches::set(&crate::store::support_dir(), &intent.provider, key, intent.on) {
                    crate::baaz_log!("skills: the switch was not saved ({why})");
                }
                // The page's own re-list redraws it (no notify of its own).
                let _ = page.update(cx, |page, cx| page.relist_skills(cx));
            });
            // Only a folder of its own, right inside one of them.
            let folder = skill.path.parent().filter(|folder| folder.parent().is_some_and(|parent| ours.iter().any(|dir| dir == parent))).map(std::path::Path::to_path_buf);
            let row = match folder {
                Some(folder) => {
                    let (page, found, root) = (cx.entity().downgrade(), skill.clone(), self.root());
                    row.on_remove(move |_, _, cx| {
                        let _ = page.update(cx, |page, cx| {
                            if page.facts.root == root {
                                page.open_remove_folder(&found, folder.clone(), cx);
                            }
                        });
                    })
                }
                None => row,
            };
            list = list.child(div().w_full().px(px(SKILLS_ROW_INSET)).when(i > 0, |d| d.border_t_1().border_color(p.line)).child(row));
        }
        if found.is_empty() {
            let none = if folders.is_empty() {
                "No skills in your skill folders yet. A skill in ~/.agents/skills, or this project's .agents/skills, reaches every agent.".to_owned()
            } else {
                format!("No skills match “{query}”.")
            };
            list = list.child(
                div()
                    .w_full()
                    .px(px(SKILLS_ROW_INSET))
                    .py(px(scale::SP_3))
                    .text_role(TextRole::Body, cx)
                    .text_color(p.fg_muted)
                    .child(none),
            );
        }
        v_flex()
            .flex_none()
            .w_full()
            .pt(px(scale::SP_4))
            .child(
                v_flex()
                    .px(px(SKILLS_ROW_INSET))
                    .gap(px(scale::SP_1))
                    .child(div().text_role(TextRole::Body, cx).text_color(p.ink).child("Skills for every agent"))
                    .child(div().text_role(TextRole::Caption, cx).text_color(p.fg_muted).child("Each skill in your skill folders reaches every agent that can load it. A switch applies to sessions you start after it.")),
            )
            .child(list)
            .into_any_element()
    }

    /// The "Add skill ▾" menu (A1): the library two-line rows in order —
    /// New skill…, Install from folder…, Import from Claude Code / Codex
    /// with their "N new · M already here" trails ([`import_trail`]), Ask Muse to write one. It floats in the
    /// popover layer, right-aligned under the header — never in the page
    /// column, so opening it cannot move the page's layout. Every row
    /// carries its menu role and label from the library component.
    fn render_add_menu(&self, column_max: f32, column_pad: f32, cx: &mut Context<Self>) -> AnyElement {
        // One listener per row: the rows share nothing, so no handler
        // moves twice.
        let new = cx.listener(|this: &mut Self, _: &SharedString, window, cx| this.open_new_dialog(window, cx));
        let install =
            cx.listener(|this: &mut Self, _: &SharedString, window, cx| this.choose_install_folder(window, cx));
        let link = cx.listener(|this: &mut Self, _: &SharedString, window, cx| this.open_link_sheet(window, cx));
        let update = cx.listener(|this: &mut Self, link: &SharedString, _, cx| this.read_link(link.to_string(), cx));
        let update = std::rc::Rc::new(update);
        let packs: Vec<AnyElement> = crate::skills_link::update_rows()
            .into_iter()
            .take(3)
            .enumerate()
            .map(|(index, pack)| {
                let update = update.clone();
                menu_row_two_line(("skills-add-update", index), IconName::Refresh, format!("Update from {}", pack.label), pack.commit.get(..7).map_or_else(|| "Added from a folder".to_owned(), |commit| format!("Added at commit {commit}")))
                    .key(pack.link)
                    .on_activate(move |link, window, cx| update(link, window, cx))
                    .into_any_element()
            })
            .collect();
        let import_claude = cx.listener(|this: &mut Self, _: &SharedString, _, cx| {
            this.open_import(skills::ImportSource::ClaudeCode, cx);
        });
        let import_codex = cx.listener(|this: &mut Self, _: &SharedString, _, cx| {
            this.open_import(skills::ImportSource::Codex, cx);
        });
        let ask = cx.listener(|this: &mut Self, _: &SharedString, _, cx| this.ask_muse_to_write(cx));
        // A click outside the card closes the menu. The catcher is
        // transparent, so the page behind it captures unchanged.
        let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| {
            this.set_add_menu(false, cx);
        });
        // "Ask Muse to write one" is Muse's own row: it always opens a Muse
        // session (`/create-skill` is Muse's), so it names its provider
        //  and shows only while Muse is connected — the Import rows name the CLI whose folder they read.
        let muse_connected = crate::connect::connected_choices(&crate::provider_status::live_statuses())
            .iter()
            .any(|id| id.has(provider::ProviderTrait::ManagedSkills));
        // New, Install and Import run the managed provider's CLI too; the
        // link sheet is Baaz's own and takes a folder as well.
        let managed = !managed_missing(cx);
        let card = v_flex()
                    .id("skills-add-menu")
                    .w_full()
                    .role(gpui::Role::Menu)
                    .aria_label("Add skill")
                    .when(managed, |card| card.child(
                        menu_row_two_line(
                            "skills-add-new",
                            IconName::Plus,
                            "New skill…",
                            "Scaffold a skill, here or personal",
                        )
                        .key("new")
                        .on_activate(move |key, window, cx| new(key, window, cx)),
                    ).child(
                        menu_row_two_line(
                            "skills-add-install",
                            IconName::Folder,
                            "Install from folder…",
                            "Validate and preview a skill folder",
                        )
                        .key("install")
                        .on_activate(move |key, window, cx| install(key, window, cx)),
                    ))
                    .child(
                        menu_row_two_line(
                            "skills-add-link",
                            IconName::Globe,
                            format!("{}…", crate::skills_link::TITLE),
                            "For every agent; you choose which",
                        )
                        .key("link")
                        .on_activate(move |key, window, cx| link(key, window, cx)),
                    )
                    .children(packs)
                    .when(managed, |card| card.child(dropdown_separator(cx)).child(
                        menu_row_two_line(
                            "skills-add-import-claude",
                            IconName::Copy,
                            format!("Import from {}", skills::ImportSource::ClaudeCode.label()),
                            "~/.claude/skills",
                        )
                        .key("import-claude")
                        .subtitle_mono()
                        .trailing(self.add_menu_trail(skills::ImportSource::ClaudeCode))
                        .on_activate(move |key, window, cx| import_claude(key, window, cx)),
                    )
                    .child(
                        menu_row_two_line(
                            "skills-add-import-codex",
                            IconName::Copy,
                            format!("Import from {}", skills::ImportSource::Codex.label()),
                            "~/.codex/skills",
                        )
                        .key("import-codex")
                        .subtitle_mono()
                        .trailing(self.add_menu_trail(skills::ImportSource::Codex))
                        .on_activate(move |key, window, cx| import_codex(key, window, cx)),
                    ))
                    .when(muse_connected, |card| {
                        card.child(dropdown_separator(cx)).child(
                            menu_row_two_line(
                                "skills-add-ask",
                                IconName::Sparkle,
                                format!("Ask {} to write one", managed_skills_label()),
                                format!("Drafts /create-skill in a new {} session", managed_skills_label()),
                            )
                            .key("ask")
                            .trailing("uses a turn")
                            .on_activate(move |key, window, cx| ask(key, window, cx)),
                        )
                    });
        // The one floating panel.
        let card = menu_panel(card, cx).flex_none().w(px(ADD_MENU_W));
        // The popover layer, never the column: the menu floats right-
        // aligned under the header and the page's layout does not move.
        popover_layer(
            div()
                .absolute()
                .inset_0()
                .child(dismiss_layer("skills-add-scrim", "Dismiss menu", move |w, cx| dismiss(&(), w, cx)))
                // Seated in the page's centred column, under its Add
                // button (the column's right edge less the rows' inset).
                .child(
                    h_flex().absolute().inset_0().justify_center().child(
                        div().relative().flex_1().min_w_0().max_w(px(column_max)).h_full().child(
                            div()
                                .absolute()
                                .top(px(SKILLS_HEADER_TOP + SKILLS_HEADER_ROW_H))
                                .right(px(column_pad + SKILLS_ROW_INSET))
                                .child(card),
                        ),
                    ),
                ),
        )
        .into_any_element()
    }

    /// The modal layer (A2–A6), centred over a scrim above the list.
    /// Every control carries its role and label.
    fn render_skills_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.dialog.clone() {
            SkillsDialog::Closed => None,
            SkillsDialog::New { scope, error } => Some(self.render_new_dialog(window, cx, scope, error)),
            SkillsDialog::InstallPreview { dir, name, description, tokens, files, diagnostics, scope, armed_replace } => {
                Some(self.render_install_preview(cx, dir, name, description, tokens, files, diagnostics, scope, armed_replace))
            }
            SkillsDialog::Import { source, rows, skipped, loading, error } => {
                Some(self.render_import_dialog(cx, source, rows, skipped, loading, error))
            }
            SkillsDialog::Link(sheet) => Some(self.render_link_sheet(sheet, window, cx)),
            SkillsDialog::Remove { headline, detail, .. } => Some(self.render_remove_dialog(cx, headline, detail)),
        }
    }

    /// New skill… (A2): name and description fields with inline errors, the
    /// scope segmented, Cancel and Create.
    fn render_new_dialog(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        scope: TargetScope,
        error: Option<String>,
    ) -> AnyElement {
        let p = cx.aui().colors;
        let labels: Vec<SharedString> =
            TargetScope::ALL.iter().map(|scope| SharedString::from(scope.label())).collect();
        let active = TargetScope::ALL.iter().position(|kept| *kept == scope).unwrap_or(0);
        let pick_scope = cx.listener(|this: &mut Self, index: &usize, _, cx| {
            if let Some(scope) = TargetScope::ALL.get(*index).copied() {
                this.set_target_scope(scope, cx);
            }
        });
        let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.close_skills_dialog(cx));
        let create = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, window, cx| this.create_new_skill(window, cx));
        let mut card = form_body("New skill", cx)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(scale::SP_2))
                    .child(div().flex_none().ui(TextRole::Caption, cx).text_color(p.fg_muted).child("Name"))
                    .child(
                        aui::data::field_frame("skills-new-name-field", &self.new_name, window, cx)
                            .flex_none()
                            .w_full()
                            .child(
                                Textarea::new(&self.new_name)
                                    .appearance(false)
                                    .bordered(false)
                                    .role_size(TextRole::Body, cx)
                                    .h_auto()
                                    .whitespace_nowrap()
                                    .into_any_element(),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w_full()
                            .ui(TextRole::Caption, cx)
                            .text_color(p.fg_muted)
                            .child("Lowercase letters, digits, hyphens · up to 64."),
                    ),
            )
            .child(
                v_flex()
                    .w_full()
                    .gap(px(scale::SP_2))
                    .child(div().flex_none().ui(TextRole::Caption, cx).text_color(p.fg_muted).child("Description"))
                    .child(
                        aui::data::field_frame("skills-new-desc-field", &self.new_desc, window, cx)
                            .flex_none()
                            .w_full()
                            .child(
                                Textarea::new(&self.new_desc)
                                    .appearance(false)
                                    .bordered(false)
                                    .role_size(TextRole::Body, cx)
                                    .h_auto()
                                    .into_any_element(),
                            ),
                    )
                    .child(
                        div()
                            .flex_none()
                            .w_full()
                            .ui(TextRole::Caption, cx)
                            .text_color(p.fg_muted)
                            .child("Say what it does and when to use it."),
                    ),
            )
            .child(
                segmented("skills-new-scope", labels, active)
                    .accessibility_label("Where the skill lives")
                    .on_select(move |index, window, cx| pick_scope(&index, window, cx)),
            );
        if let Some(error) = error {
            card = card.child(div().flex_none().w_full().ui(TextRole::Body, cx).text_color(p.warning).child(error));
        }
        let actions = [
            button("skills-new-cancel", "Cancel").accessibility_label("Cancel new skill").on_click(cancel),
            button("skills-new-create", "Create skill").accessibility_label("Create skill").on_click(create),
        ];
        SKILLS_FORM.show("New skill", card, actions, cx)
    }

    /// Install from folder…'s preview (A3): name, description, startup
    /// tokens, files, diagnostics, the scope segmented, Cancel and Install
    /// (Replace once armed on an occupied name).
    #[allow(clippy::too_many_arguments)]
    fn render_install_preview(
        &mut self,
        cx: &mut Context<Self>,
        dir: String,
        name: String,
        description: String,
        tokens: u32,
        files: Vec<String>,
        diagnostics: String,
        scope: TargetScope,
        armed_replace: bool,
    ) -> AnyElement {
        let p = cx.aui().colors;
        let labels: Vec<SharedString> =
            TargetScope::ALL.iter().map(|scope| SharedString::from(scope.label())).collect();
        let active = TargetScope::ALL.iter().position(|kept| *kept == scope).unwrap_or(0);
        let pick_scope = cx.listener(|this: &mut Self, index: &usize, _, cx| {
            if let Some(scope) = TargetScope::ALL.get(*index).copied() {
                this.set_target_scope(scope, cx);
            }
        });
        let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.close_skills_dialog(cx));
        let install = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.confirm_install_preview(cx));
        let file_list = if files.is_empty() { "No files found.".to_owned() } else { files.join("\n") };
        let primary = if armed_replace { "Replace" } else { "Install" };
        let hint = match scope {
            TargetScope::Project => "Copies into this project's .agents/skills.",
            TargetScope::Personal => "Installs to your personal skills.",
        };
        let mut install_button =
            button("skills-install-confirm", primary).accessibility_label(format!("{primary} skill"));
        if armed_replace {
            install_button = install_button.danger();
        }
        let card = form_body("Install skill", cx)
            .child(div().flex_none().w_full().ui(TextRole::Body, cx).medium().text_color(p.ink).child(name))
            .child(div().flex_none().w_full().ui(TextRole::Body, cx).text_color(p.fg_muted).child(description))
            .child(
                div()
                    .flex_none()
                    .w_full()
                    .mono(TextRole::Caption, cx)
                    .text_color(p.fg_muted)
                    .child(format!("~{} tokens at startup · {}", format_tokens(tokens), dir)),
            )
            .child(
                div().flex_none().w_full().mono(TextRole::Caption, cx).text_color(p.fg_muted).child(file_list),
            )
            .child(div().flex_none().w_full().ui(TextRole::Body, cx).text_color(p.ink).child(diagnostics))
            .child(
                segmented("skills-install-scope", labels, active)
                    .accessibility_label("Where the skill lands")
                    .on_select(move |index, window, cx| pick_scope(&index, window, cx)),
            )
            .child(div().flex_none().w_full().ui(TextRole::Caption, cx).text_color(p.fg_muted).child(hint));
        let actions = [
            button("skills-install-cancel", "Cancel").accessibility_label("Cancel install").on_click(cancel),
            install_button.on_click(install),
        ];
        SKILLS_FORM.show("Install skill", card, actions, cx)
    }

    /// Import from Claude Code / Codex (A4): the library preview over the
    /// dry-run rows, with the "Adds N tokens" note and the "Nothing is
    /// copied until you import" action row.
    fn render_import_dialog(
        &mut self,
        cx: &mut Context<Self>,
        source: skills::ImportSource,
        rows: Vec<ImportDialogRow>,
        skipped: usize,
        loading: bool,
        error: Option<String>,
    ) -> AnyElement {
        let p = cx.aui().colors;
        if loading {
            let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.close_skills_dialog(cx));
            let card = v_flex()
                .w_full()
                .gap(px(scale::SP_3))
                .child(
                    div()
                        .flex_none()
                        .ui(TextRole::Title, cx)
                        .semibold()
                        .text_color(p.ink)
                        .child(format!("Import from {}", source.label())),
                )
                .child(div().flex_none().ui(TextRole::Body, cx).text_color(p.fg_muted).child("Reading skills…"));
            let action = button("skills-import-cancel", "Cancel").accessibility_label("Cancel import").on_click(cancel);
            return SKILLS_FORM.show(format!("Import from {}", source.label()), card, [action], cx);
        }
        if let Some(error) = error {
            let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.close_skills_dialog(cx));
            let card = v_flex()
                .w_full()
                .gap(px(scale::SP_3))
                .child(
                    div()
                        .flex_none()
                        .ui(TextRole::Title, cx)
                        .semibold()
                        .text_color(p.ink)
                        .child(format!("Import from {}", source.label())),
                )
                .child(div().flex_none().w_full().ui(TextRole::Body, cx).text_color(p.warning).child(error));
            let action = button("skills-import-close", "Close").accessibility_label("Close import").on_click(cancel);
            return SKILLS_FORM.show(format!("Import from {}", source.label()), card, [action], cx);
        }
        let library_rows: Vec<ImportRow> = rows.iter().map(ImportDialogRow::library_row).collect();
        let mut subtitle = format!("{} from {}", if rows.len() == 1 { "1 skill".to_owned() } else { format!("{} skills", rows.len()) }, source.label());
        if skipped > 0 {
            subtitle.push_str(&format!(" · {skipped} skipped"));
        }
        let summary = import_summary_text(&library_rows);
        let toggle = cx.listener(|this: &mut Self, id: &SharedString, _, cx| {
            this.toggle_import_row(id, cx);
        });
        let cancel = cx.listener(|this: &mut Self, _: &ImportPreviewIntent, _, cx| this.close_skills_dialog(cx));
        let run = cx.listener(|this: &mut Self, _: &ImportPreviewIntent, _, cx| this.run_import(cx));
        // One checkbox row per candidate (D61): each skill with its New /
        // Replaces yours / Already installed chip and tokens. The primary
        // label defaults to the picked count, so it follows the checkboxes.
        let mut preview = import_preview(format!("skills-import-{}", source.arg()), format!("Import from {}", source.label()))
            .subtitle(subtitle)
            .summary(summary)
            .hint("Nothing is copied until you import.");
        for row in library_rows {
            preview = preview.row(row);
        }
        preview
            .on_intent(move |intent, window, cx| match intent {
                ImportPreviewIntent::ToggleRow(id) => toggle(&id, window, cx),
                ImportPreviewIntent::Cancel => cancel(&intent, window, cx),
                ImportPreviewIntent::Import => run(&intent, window, cx),
            })
            .into_any_element()
    }

    /// Remove…'s confirm (A6): the heading names the skill; project rows
    /// name the folder path that moves to the Trash.
    fn render_remove_dialog(&mut self, cx: &mut Context<Self>, headline: String, detail: String) -> AnyElement {
        let p = cx.aui().colors;
        let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.close_skills_dialog(cx));
        let remove = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.confirm_remove(cx));
        let card = form_body("Remove skill", cx)
            .child(div().flex_none().w_full().ui(TextRole::Body, cx).text_color(p.ink).child(headline))
            .child(div().flex_none().w_full().mono(TextRole::Caption, cx).text_color(p.fg_muted).child(detail));
        let actions = [
            button("skills-remove-cancel", "Cancel").accessibility_label("Keep skill").on_click(cancel),
            button("skills-remove-confirm", "Remove").accessibility_label("Remove skill").danger().on_click(remove),
        ];
        SKILLS_FORM.show("Remove skill", card, actions, cx)
    }

    /// One live row: name, chips, description, tokens, mode chip, switch.
    fn render_skill_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let skill = self.catalog.rows[index].clone();
        let mut chips = Vec::new();
        // The winner's chip names the loser it shadows (D58).
        for loser in &self.catalog.overridden {
            if loser.name == skill.name && loser.by_scope == skill.scope() {
                chips.push(SkillChip::new(
                    format!("Overrides {} {}", scope_word(&loser.scope), loser.name),
                    ChipTone::Muted,
                ));
            }
        }
        if skill.section() == ScopeSection::Plugins {
            if let Some(name) = skill.path.as_deref().and_then(|path| plugin_name(path)) {
                chips.push(SkillChip::new(format!("{name} plugin"), ChipTone::Muted));
            }
        }
        if !skill.diagnostics.is_empty() {
            let count = skill.diagnostics.len();
            chips.push(SkillChip::new(
                if count == 1 { "1 issue".to_owned() } else { format!("{count} issues") },
                ChipTone::Warning,
            ));
        }
        let mode = match skill.activation {
            Activation::On => Some(SkillMode::Auto),
            Activation::UserInvocableOnly => Some(SkillMode::Only),
            Activation::Off => None,
        };
        let selected = self.selected.as_deref() == Some(skill.id.as_str());
        let model = SkillRowModel {
            id: SharedString::from(skill.id.clone()),
            name: SharedString::from(skill.name.clone()),
            description: SharedString::from(skill.summary()),
            chips,
            tokens: SharedString::from(tokens_cell(&skill)),
            mode,
            on: skill.activation.is_on(),
            dimmed: false,
            selected,
        };
        let pick = cx.listener(|this: &mut Self, row: &SharedString, _, cx| {
            this.select_skill(row.to_string(), cx);
        });
        let flip = cx.listener(|this: &mut Self, row: &SharedString, _, cx| {
            this.toggle_skill(row, cx);
        });
        let set = cx.listener(|this: &mut Self, (row, mode): &(SharedString, SkillMode), _, cx| {
            this.set_skill_mode(row, *mode, cx);
        });
        skill_row(model)
            .on_select(move |row, window, cx| pick(row, window, cx))
            .on_toggle(move |row, window, cx| flip(row, window, cx))
            .on_set_mode(move |row, mode, window, cx| set(&(row.clone(), mode), window, cx))
            .into_any_element()
    }

    /// One dimmed overridden row: viewable, never flippable (D58).
    fn render_overridden_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let loser = self.catalog.overridden[index].clone();
        let key = format!("overridden:{}", loser.name);
        let selected = self.selected.as_deref() == Some(key.as_str());
        let model = SkillRowModel {
            id: SharedString::from(key.clone()),
            name: SharedString::from(loser.name.clone()),
            description: SharedString::from(loser.message()),
            chips: vec![SkillChip::new(loser.chip(), ChipTone::Muted)],
            tokens: SharedString::from("—"),
            mode: None,
            on: false,
            dimmed: true,
            selected,
        };
        let pick = cx.listener(move |this: &mut Self, row: &SharedString, _, cx| {
            this.select_skill(row.to_string(), cx);
        });
        skill_row(model).on_select(move |row, window, cx| pick(row, window, cx)).into_any_element()
    }

    /// The detail pane for the selection: a live skill, or a dimmed loser.
    fn render_skill_detail(&self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = self.selected.clone()?;
        if let Some(name) = key.strip_prefix("overridden:") {
            return Some(self.render_overridden_detail(name, cx));
        }
        let skill = self.catalog.rows.iter().find(|s| s.id == key)?.clone();
        let root = self.root();
        let p = cx.aui().colors;
        let state = match skill.activation {
            Activation::On => SkillState::Automatic,
            Activation::UserInvocableOnly => SkillState::OnlyMention,
            Activation::Off => SkillState::Off,
        };
        let invoke = skill.context_cost.invoke_estimated_tokens.map(|n| format_tokens(n as u32)).unwrap_or_else(|| "—".to_owned());
        let files = skills::skill_files(&skill, &root);
        let file_count = if skill.is_virtual() { "—".to_owned() } else { format!("{}", files.len()) };
        let path = skill.path.clone().unwrap_or_default();

        let mut detail = skill_detail(format!("skill-detail-{}", skill.id), skill.name.clone())
            .scope(skill_scope_chip(&skill))
            .path(path.clone())
            .state(state)
            .stat("At startup", tokens_cell(&skill))
            .stat("When loaded", invoke)
            .stat("Last loaded", "—")
            .stat("Files", file_count)
            .hint("Applies to new sessions")
            .overflow(format!("More actions for {}", skill.name));

        // "What the model sees": the description, verbatim (D60).
        let description = skill.description.clone().unwrap_or_default();
        if !description.trim().is_empty() {
            detail = detail.section(
                "What the model sees",
                div().w_full().ui(TextRole::Body, cx).line_height(gpui::relative(1.5)).text_color(p.ink).child(description.clone()),
            );
        }

        // SKILL.md rendered with the transcript's Markdown renderer (docs/95
        // 3.7): headings, lists, code and tables as in an answer. Its
        // frontmatter is stripped from the body and stands above it as a
        // small Caption header (name, description). A virtual skill has no
        // file: its preview is the inspected description, with no header.
        let body = self.detail_body.clone().filter(|(id, _)| *id == skill.id).map(|(_, text)| text);
        let body_element: AnyElement = match body {
            Some(text) if !text.trim().is_empty() => v_flex()
                .w_full()
                .gap(px(scale::SP_3))
                .when(!skill.is_virtual(), |d| d.child(skill_md_header(&skill.name, &description, cx)))
                .child(markdown(
                    format!("skill-body-{}", skill.id),
                    text,
                    ProseStyle {
                        ink: p.ink,
                        code_ink: p.ink,
                        code_bg: p.surface_2,
                        role: TextRole::Body,
                        paragraph_gap: 8.0,
                    },
                ))
                .into_any_element(),
            _ if self.detail_loading => {
                div().w_full().ui(TextRole::Body, cx).text_color(p.fg_muted).child("Loading…").into_any_element()
            }
            _ => div().w_full().ui(TextRole::Body, cx).text_color(p.fg_muted).child("No preview available.").into_any_element(),
        };
        // Virtual skills read through `inspect`, which carries no body —
        // the section says whose preview it is (D60, K2 gap).
        let body_title = if skill.is_virtual() { "SKILL.md · read-only preview" } else { "SKILL.md" };
        detail = detail.section(body_title, body_element);

        // The file list.
        if !files.is_empty() {
            detail = detail.section(
                "Files",
                div().w_full().mono(TextRole::Caption, cx).text_color(p.fg_muted).child(files.join("\n")),
            );
        }

        // Diagnostics: the only coloured text (D60).
        if !skill.diagnostics.is_empty() {
            let mut diagnostics = v_flex().w_full().gap(px(scale::SP_2));
            for diagnostic in &skill.diagnostics {
                let line = diagnostic.message.clone().unwrap_or_else(|| diagnostic.code.clone());
                diagnostics = diagnostics.child(
                    div().w_full().ui(TextRole::Body, cx).text_color(p.warning).child(format!("{}: {line}", diagnostic.code)),
                );
            }
            detail = detail.section("Diagnostics", diagnostics);
        }

        // The ⋯ menu: Validate and Copy path, with the personal line on
        // personal rows (D60, §7).
        if self.overflow_open(cx) {
            let mut menu = v_flex().w_full().gap(px(scale::SP_2));
            if skill.section() == ScopeSection::Personal {
                menu = menu.child(
                    div().w_full().ui(TextRole::Caption, cx).text_color(p.fg_muted).child("Personal skills apply to every project."),
                );
            }
            let disk = skill.disk_path(&root);
            if let Some(dir) = disk.as_ref().and_then(|file| file.parent().map(|d| d.to_path_buf())) {
                let program = self.program.clone();
                let validate = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                    this.set_overflow(false, cx);
                    let program = program.clone();
                    let dir = dir.clone();
                    this.wire_call(cx, move || skills::validate_skill(&program, &dir), |this, result, cx| {
                        match result {
                            Ok(verdict) => this.overlays.update(cx, |overlays, cx| {
                                overlays.toast("Skill valid", verdict, cx);
                            }),
                            Err(message) => this.overlays.update(cx, |overlays, cx| {
                                overlays.toast("Validate failed", message, cx);
                            }),
                        }
                    });
                });
                menu = menu.child(
                    button("skill-validate", "Validate")
                        .accessibility_label(format!("Validate {}", skill.name))
                        .on_click(validate),
                );
            }
            let copy = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.set_overflow(false, cx);
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(path.clone()));
            });
            menu = menu.child(
                button("skill-copy-path", "Copy path").accessibility_label(format!("Copy {} path", skill.name)).on_click(copy),
            );
            // ⋯ → Remove… (A6): project and personal rows only. Bundled
            // and plugin rows have no Remove — only Off.
            if matches!(skill.section(), ScopeSection::Project | ScopeSection::Personal) {
                let key = skill.id.clone();
                let name = skill.name.clone();
                let remove = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                    this.set_overflow(false, cx);
                    this.open_remove_dialog(&key, cx);
                });
                menu = menu.child(
                    button("skill-remove", "Remove…")
                        .accessibility_label(format!("Remove {name}"))
                        .danger()
                        .on_click(remove),
                );
            }
            detail = detail.section("More actions", menu);
        }

        // Reveal in Finder and Open in editor: real paths only (D60).
        let real = skill.disk_path(&root).filter(|path| path.is_file());
        if real.is_some() {
            detail = detail.action(DetailAction::new("reveal", "Reveal in Finder", false));
        }
        if real.is_some() {
            detail = detail.action(DetailAction::new("open", "Open in editor", true));
        }

        let key = skill.id.clone();
        let on_detail = cx.listener(move |this: &mut Self, intent: &SkillDetailIntent, _, cx| match intent {
            SkillDetailIntent::SetState(state) => this.set_skill_state(&key, *state, cx),
            SkillDetailIntent::Action(action) if action.as_ref() == "overflow" => {
                let open = !this.overflow_open(cx);
                this.set_overflow(open, cx);
            }
            SkillDetailIntent::Action(action) if action.as_ref() == "reveal" => {
                if let Some(row) = this.catalog.find(&key) {
                    if let Some(path) = row.disk_path(&this.root()) {
                        cx.reveal_path(&path);
                    }
                }
            }
            SkillDetailIntent::Action(action) if action.as_ref() == "open" => {
                if let Some(row) = this.catalog.find(&key) {
                    if let Some(path) = row.disk_path(&this.root()) {
                        if crate::system_open::open_detached([&path]).is_err() {
                            crate::baaz_log!("could not open {}", path.display());
                        }
                    }
                }
            }
            SkillDetailIntent::Action(_) => {}
        });
        Some(detail.on_intent(move |intent, window, cx| on_detail(&intent, window, cx)).into_any_element())
    }

    /// A dimmed loser's detail: name, scope, path and why it lost (D58).
    fn render_overridden_detail(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let loser = self.catalog.overridden.iter().find(|o| o.name == name).cloned();
        let (scope, path, message) = match loser {
            Some(loser) => (scope_word(&loser.scope).to_owned(), loser.path.clone().unwrap_or_default(), loser.message()),
            None => ("—".to_owned(), String::new(), "Shadowed by a higher-priority skill.".to_owned()),
        };
        skill_detail(format!("skill-detail-overridden-{name}"), name.to_owned())
            .scope(scope)
            .path(path)
            .state(SkillState::Off)
            .hint("Applies to new sessions")
            .section(
                "Status",
                div().w_full().ui(TextRole::Body, cx).text_color(p.ink).child(message),
            )
            .into_any_element()
    }

    /// The empty list: the search miss, or the empty-project state (D56).
    fn render_skills_empty(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let query = self.query.read(cx).value().trim().to_owned();
        let copy = if !query.is_empty() {
            format!("No skills match “{query}”.")
        } else {
            "No skills in this project yet. Skills in .agents/skills travel with the repo.".to_owned()
        };
        v_flex()
            .w_full()
            .items_center()
            .justify_center()
            .gap(px(scale::SP_3))
            .py(px(EMPTY_PAD_Y))
            .child(div().text_role(TextRole::Subtitle, cx).text_color(p.ink).child("Nothing here"))
            .child(div().text_role(TextRole::Body, cx).text_color(p.fg_muted).child(copy))
            .into_any_element()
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

impl Harness {
    /// What the page needs from the root now (see [`SkillsFacts`]).
    pub(crate) fn skills_facts(&self, cx: &App) -> SkillsFacts {
        let project = self.current_project(cx);
        SkillsFacts {
            root: project
                .map(|project| project.root.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.args.workspace.to_string_lossy().into_owned()),
            project_name: project.map(|project| project.name.clone()).unwrap_or_else(|| "Unfiled".to_owned()),
        }
    }

    /// Run `f` on the page with fresh facts: every root call into the page
    /// goes through here, so the page never lists for a stale project.
    pub(crate) fn with_skills_page<R>(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut SkillsPage, &mut Context<SkillsPage>) -> R) -> R {
        let facts = self.skills_facts(cx);
        self.skills_page.update(cx, |page, cx| {
            page.facts = facts;
            f(page, cx)
        })
    }

    /// Whether the Skills page stands open in the centre.
    pub(crate) fn skills_open(&self, cx: &App) -> bool {
        self.skills_page.read(cx).open
    }

    /// Open the page (the sidebar's Skills row, ⌘K "Skills", `/skills`):
    /// re-list on open ([`SkillsPage::open_skills`]).
    pub(crate) fn open_skills(&mut self, cx: &mut Context<Self>) {
        self.with_skills_page(cx, |page, cx| page.open_skills(cx));
    }

    /// Esc from anywhere the window's Cancel reaches: one layer of the page
    /// per press ([`SkillsPage::close_skills`]).
    pub(crate) fn close_skills(&mut self, cx: &mut Context<Self>) {
        self.skills_page.update(cx, |page, cx| page.close_skills(cx));
        if !self.skills_open(cx) {
            self.refresh_stale_draft(cx);
        }
    }

    /// Re-list the open page for the current project.
    pub(crate) fn relist_skills(&mut self, cx: &mut Context<Self>) {
        self.with_skills_page(cx, |page, cx| page.relist_skills(cx));
    }

    /// Leave the page outright ([`SkillsPage::leave`]).
    pub(crate) fn leave_skills(&mut self, cx: &mut Context<Self>) {
        self.skills_page.update(cx, |page, cx| page.leave(cx));
    }

    #[cfg(feature = "probe")]
    /// The `skills[:…]` step verb ([`SkillsPage::step_skills`]).
    pub(crate) fn step_skills(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        self.with_skills_page(cx, |page, cx| page.step_skills(rest, window, cx))
    }

    /// The page for this frame: push the facts, then compose its view.
    /// Composed uncached: the facts are pushed during the root's render.
    pub(crate) fn compose_skills_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let facts = self.skills_facts(cx);
        self.skills_page.update(cx, |page, _| page.facts = facts);
        self.skills_page.clone().into_any_element()
    }

    /// One event from the page, mapped to the root's own method.
    pub(crate) fn on_skills_page_event(
        &mut self,
        _page: &Entity<SkillsPage>,
        event: &SkillsPageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SkillsPageEvent::OpenProjectMenu => self.open_project_menu(self.current_project.clone(), true, cx),
            // Always on the lane of the provider whose skills the page
            // manages, whatever the remembered provider.
            SkillsPageEvent::AskMuseToWrite => {
                let Some(id) = crate::providers::ProviderId::with(provider::ProviderTrait::ManagedSkills) else { return };
                self.provider_model.update(cx, |model, _| model.aim_next_start(id));
                self.new_session(window, cx);
            }
        }
    }
}

/// The 1 px `line` between two skill rows, inset like the rows' text.
fn skills_row_rule(cx: &App) -> AnyElement {
    div().mx(px(SKILLS_ROW_INSET)).h(px(1.0)).flex_none().bg(cx.aui().colors.line).into_any_element()
}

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

/// The SKILL.md frontmatter as a small header over the rendered body
/// (docs/95 3.7): `name` and `description`, Caption, in a 1 px well.
fn skill_md_header(name: &str, description: &str, cx: &App) -> AnyElement {
    let p = cx.aui().colors;
    let line = |key: &'static str, value: String| {
        h_flex()
            .w_full()
            .items_start()
            .gap(px(scale::SP_2))
            .child(div().flex_none().w(px(scale::SP_6 * 4.0)).mono(TextRole::Caption, cx).text_color(p.fg_muted).child(key))
            .child(div().flex_1().min_w(px(0.0)).ui(TextRole::Caption, cx).text_color(p.fg).child(value))
    };
    let mut header = v_flex()
        .id("skill-md-frontmatter")
        .role(gpui::Role::Group)
        .aria_label("SKILL.md frontmatter")
        .w_full()
        .gap(px(scale::SP_1))
        .px(px(scale::SP_3))
        .py(px(scale::SP_2))
        .rounded(px(scale::R_MD))
        .border_1()
        .border_color(p.line)
        .child(line("name", name.to_owned()));
    if !description.trim().is_empty() {
        header = header.child(line("description", description.to_owned()));
    }
    header.into_any_element()
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {

    /// The CLI's own row and the folder's row are one skill when they
    /// are one file.
    #[test]
    fn the_clis_listed_paths_are_the_folders() {
        use std::path::Path;
        assert_eq!(super::listed_path("$HOME/.agents/skills/a/SKILL.md", "/h", "/r"), Path::new("/h/.agents/skills/a/SKILL.md"));
        assert_eq!(super::listed_path(".claude/skills/b/SKILL.md", "/h", "/r"), Path::new("/r/.claude/skills/b/SKILL.md"));
        assert_eq!(super::listed_path("/x/SKILL.md", "/h", "/r"), Path::new("/x/SKILL.md"));
    }

    /// ,.
    #[test]
    fn skills_are_offered_with_any_provider_and_the_managed_part_with_its_own() {
        use crate::provider_status::{Installed, ProviderStatus};
        use crate::providers::ProviderId;
        let with = |id: ProviderId, installed: Installed, enabled: bool| {
            let mut status = ProviderStatus::checking(id);
            status.installed = installed;
            status.enabled = enabled;
            status
        };
        let yes = || Installed::Yes { version: "1".into(), path: "/x".into() };
        assert!(super::skills_set_up(&[with(ProviderId::Muse, yes(), true)]));
        assert!(!super::skills_set_up(&[with(ProviderId::Muse, yes(), false)]), "switched off");
        assert!(!super::skills_set_up(&[with(ProviderId::Muse, Installed::No, true)]), "not installed");
        assert!(!super::skills_set_up(&[with(ProviderId::Muse, Installed::Unknown, true)]), "not probed yet");
        // Skill folders reach every agent, so any provider offers the
        // page; the managed provider's part stands only where it is.
        let without = [with(ProviderId::Codex, yes(), true), with(ProviderId::Muse, Installed::No, true)];
        assert!(super::skills_set_up(&without) && super::managed_is_missing(&without));
        assert!(super::managed_is_missing(&[with(ProviderId::Muse, yes(), false)]), "switched off");
        assert!(!super::managed_is_missing(&[with(ProviderId::Muse, Installed::Unknown, true)]), "not probed yet");
        assert!(!super::managed_is_missing(&[with(ProviderId::Muse, yes(), true)]));
    }
    use super::*;

    /// Drawing the page reads no skill folder and no switch file: what it
    /// shows is the state its last re-list (opening, a project switch, the
    /// window's focus, a change Baaz made) loaded off the UI thread.
    #[gpui::test]
    fn drawing_the_page_reads_no_skill_folder(cx: &mut gpui::TestAppContext) {
        let state = crate::test_support::hermetic_state("skills-draw-no-scan");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = crate::test_support::boot_harness(vc, &state.2);
        vc.update(|_, cx| cx.set_global(SkillsOffered { offered: true, managed_missing: true }));
        let before = crate::skill_folders::disk_reads_here();
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_skills(cx)));
        assert_eq!(crate::skill_folders::disk_reads_here(), before, "open only scheduled discovery");
        let executor = vc.executor().clone();
        while executor.dispatcher().as_test().unwrap().tick(true) {}
        assert!(crate::skill_folders::disk_reads_here() >= before + 2, "background tasks read the folders and switches before the foreground ran");
        vc.run_until_parked();
        let page = vc.update(|_, cx| baaz.read(cx).skills_page.clone());
        // Exercise both a switch with a filesystem key and the managed Project
        // heading. Keep the focus steady so this frame never starts a CLI.
        vc.update(|window, cx| {
            cx.set_global(SkillsOffered { offered: true, managed_missing: false });
            page.update(cx, |page, _| {
                page.program = "/fixture/unavailable-managed-cli".into();
                page.catalog = catalog();
                page.window_focused = window.is_window_active();
                page.folders.0.push(test_folder_skill());
            });
        });
        for _ in 0..2 {
            let reads = vc.update(|window, cx| {
                page.update(cx, |page, cx| {
                    let before = crate::skill_folders::disk_reads_here();
                    let _ = page.render_page(window, cx);
                    crate::skill_folders::disk_reads_here() - before
                })
            });
            assert_eq!(reads, 0, "a frame of the page read nothing from disk");
            vc.run_until_parked();
        }
        crate::test_support::restore_state(state);
    }

    #[gpui::test]
    fn skills_step_keeps_its_catalog_and_detail_on_first_render(cx: &mut gpui::TestAppContext) {
        let state = crate::test_support::hermetic_state("skills-step-render");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = crate::test_support::boot_harness(vc, &state.2);
        vc.update(|window, cx| {
            cx.set_global(SkillsOffered { offered: true, managed_missing: true });
            let page = baaz.read(cx).skills_page.clone();
            page.update(cx, |page, cx| {
                page.facts.root = "/fixture/another-project".into();
                page.step_skills("page", window, cx).unwrap();
                assert!(page.detail_body.is_some(), "the fixture loaded its preview");
                let rows = page.catalog.rows.len();
                let _ = page.render_page(window, cx);
                assert_eq!(page.catalog.rows.len(), rows, "the first frame wiped the fixture");
                assert!(page.selected.is_some() && page.detail_body.is_some());
            });
        });
        crate::test_support::restore_state(state);
    }

    fn test_folder_skill() -> baaz_core::skill_catalog::CatalogSkill {
        baaz_core::skill_catalog::CatalogSkill {
            name: "review".into(), description: None,
            path: "/fixture/project-a/.agents/skills/review/SKILL.md".into(),
            source: baaz_core::skill_catalog::Source::RepoAgents,
        }
    }

    #[gpui::test]
    fn changing_project_removes_old_folder_switches_before_scanning(cx: &mut gpui::TestAppContext) {
        let state = crate::test_support::hermetic_state("skills-project-change");
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let vc = cx.add_empty_window();
        let baaz = crate::test_support::boot_harness(vc, &state.2);
        vc.update(|_, cx| {
            cx.set_global(SkillsOffered { offered: true, managed_missing: true });
            let page = baaz.read(cx).skills_page.clone();
            page.update(cx, |page, cx| {
                page.folders.0.push(test_folder_skill());
                page.facts.root = "/fixture/project-b".into();
                page.open_skills(cx);
                assert!(page.folders.0.is_empty(), "the previous project's switches still have active paths");
            });
        });
        vc.run_until_parked();
        crate::test_support::restore_state(state);
    }

    fn catalog() -> SkillsCatalog {
        skills::build_catalog(
            "/root",
            serde_json::json!({
                "skills": [
                    {"id": "git", "name": "git", "scope": "project", "activation": "on",
                     "context_cost": {"startup_estimated_tokens": 100}},
                    {"id": "decoction", "name": "decoction", "scope": "project", "activation": "on",
                     "context_cost": {"startup_estimated_tokens": 50}},
                    {"id": "mine", "name": "mine", "scope": "user", "activation": "off",
                     "context_cost": {"startup_estimated_tokens": 200}},
                    {"id": "bundled:plan", "name": "plan", "scope": "bundled", "activation": "on",
                     "context_cost": {"startup_estimated_tokens": 300}}
                ],
                "diagnostics": [
                    {"code": "skill-shadowed",
                     "message": "skill `decoction` skipped because a higher-priority source defines the same id",
                     "scope": "user", "path": "$HOME/.claude/skills/decoction/SKILL.md"}
                ]
            }),
        )
    }

    #[test]
    fn filters_count_every_section() {
        let counts = filter_counts(&catalog());
        assert_eq!(counts, [4, 2, 1, 0, 1]);
    }

    #[test]
    fn visible_rows_group_losers_with_their_section() {
        let rows = visible_rows(&catalog(), SkillsFilter::All, false, "");
        // Project's two live rows, then Personal's off row and its loser,
        // then Built-in's row.
        assert_eq!(rows.len(), 5);
        assert!(matches!(rows[3], VisibleRow::Overridden(_)));
        let personal = visible_rows(&catalog(), SkillsFilter::Personal, false, "");
        assert_eq!(personal.len(), 2);
    }

    #[test]
    fn hide_off_drops_off_rows_and_losers() {
        let rows = visible_rows(&catalog(), SkillsFilter::All, true, "");
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| matches!(row, VisibleRow::Live(_))));
    }

    #[test]
    fn search_reaches_descriptions_and_loser_names() {
        assert_eq!(visible_rows(&catalog(), SkillsFilter::All, false, "git").len(), 1);
        assert_eq!(visible_rows(&catalog(), SkillsFilter::All, false, "decoction").len(), 2);
        assert!(visible_rows(&catalog(), SkillsFilter::All, false, "zzz").is_empty());
    }

    #[test]
    fn the_winner_names_its_loser() {
        let catalog = catalog();
        let loser = &catalog.overridden[0];
        assert_eq!(loser.by_scope, "project");
        assert_eq!(loser.chip(), "Overridden by this project's decoction");
    }

    #[test]
    fn fixtures_load_without_a_cli() {
        let page = fixture_catalog("page");
        assert_eq!(page.rows.len(), 23);
        assert_eq!(page.overridden.len(), 1);
        assert!(page.errors.is_empty());
        let empty = fixture_catalog("empty");
        assert!(empty.section_rows(ScopeSection::Project).is_empty());
    }

    /// docs/90 4.5: skills already here are counted, not hidden
    /// behind "none".
    #[test]
    fn the_import_trail_says_what_is_new_and_what_is_already_here() {
        assert_eq!(import_trail((0, 4)), "4 already here");
        assert_eq!(import_trail((2, 3)), "2 new · 3 already here");
        assert_eq!(import_trail((1, 0)), "1 new");
        assert_eq!(import_trail((0, 0)), "none found");
    }

    #[test]
    fn plugin_paths_name_their_plugin() {
        assert_eq!(plugin_name("plugin://threejs/skills/threejs/SKILL.md"), Some("threejs"));
        assert_eq!(plugin_name("bundled://x/SKILL.md"), None);
    }

    #[test]
    fn taken_names_follow_the_target_scope() {
        let catalog = catalog();
        assert_eq!(taken_names(&catalog, TargetScope::Project), vec!["git", "decoction"]);
        assert_eq!(taken_names(&catalog, TargetScope::Personal), vec!["mine"]);
    }

    #[test]
    fn the_create_skill_draft_is_unsent() {
        assert_eq!(create_skill_draft(), "/create-skill ");
    }

    #[test]
    fn import_rows_classify_and_summarise() {
        let rows = fixture_import_rows();
        assert_eq!(rows.len(), 3);
        assert!(rows[0].selectable());
        assert!(rows[1].selectable());
        assert!(!rows[2].selectable());
        let library: Vec<ImportRow> = rows.iter().map(ImportDialogRow::library_row).collect();
        assert_eq!(selected_rows(&library).len(), 2);
        assert_eq!(added_tokens(&library), 640 + 1120);
        assert_eq!(import_summary_text(&library), "Adds 1.8k tokens · 2 skills");
    }

    #[test]
    fn target_scopes_label_themselves() {
        assert_eq!(TargetScope::ALL, [TargetScope::Project, TargetScope::Personal]);
        assert_eq!(TargetScope::Project.label(), "This project");
        assert_eq!(TargetScope::Personal.label(), "Personal");
    }
}

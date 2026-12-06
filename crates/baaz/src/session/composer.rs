//! The composer's own surfaces: the `/`, `@`, model, effort and mode
//! menus, the prompt history the arrows walk, and pasted or attached images.
//!
//! Part of [`SessionRuntime`] (the model half: what it does to the
//! session) and [`SessionView`] (the drawing half: fields, menus, focus);
//! see [`crate::session`] for what each entity owns and why these are
//! their own files.

use super::*;
use crate::overlays::{EffortOption, EffortOptions, effort_detail, effort_label, muse_efforts};

impl SessionView {
    // ------------------------------------------------------------ the menus

    /// The draft changed: re-derive the caret popovers and step off the
    /// history.
    pub(super) fn on_draft_changed(&mut self, cx: &mut Context<Self>) {
        self.note_draft(cx);
        self.draft_changed(cx);
        self.runtime.as_mut(cx).auto_compact_typed();
        if self.runtime.read(cx).history.walking() {
            self.runtime.as_mut(cx).history.reset();
        }
        let (draft, caret) = self.draft_and_caret(cx);
        let token = caret_token(&draft, caret);
        let composer = self.composer_focus_handle(cx);
        let caret_menu = matches!(self.own_menu(cx).map(|m| m.kind), Some(MenuKind::Command) | Some(MenuKind::Mention));
        match token {
            Some((kind, at, filter)) => {
                let same = self.own_menu(cx).is_some_and(|m| m.kind == kind && m.at == at);
                if same {
                    // The `@` picker narrows to what is typed, its selection
                    // back on the head; the `/` menu keeps its own.
                    if let Some(picker) = self.mention_picker(cx) {
                        picker.update(cx, |picker, cx| picker.set_query(&filter, cx));
                    }
                    self.overlays.update(cx, |overlays, cx| {
                        overlays.edit_menu(
                            None,
                            |menu| {
                                let changed = menu.filter != filter || menu.selected != 0;
                                menu.filter = filter;
                                menu.selected = 0;
                                changed
                            },
                            cx,
                        );
                    });
                } else if kind == MenuKind::Mention {
                    self.open_mention_picker(at, filter, cx);
                } else {
                    let mut menu = Menu::caret(kind, at).of(self.composer.entity_id());
                    menu.filter = filter;
                    self.overlays.update(cx, |overlays, cx| overlays.open_composer_menu(menu, composer, cx));
                }
            }
            None if caret_menu => self.overlays.update(cx, |overlays, cx| overlays.close_menu(cx)),
            None => {}
        }
        if let Some(filter) = self
            .own_menu(cx)
            .filter(|menu| menu.kind == MenuKind::Mention)
            .map(|menu| menu.filter.clone())
        {
            self.refresh_mentions(filter, cx);
        }
        cx.notify();
    }

    pub(super) fn draft_and_caret(&self, cx: &gpui::App) -> (String, usize) {
        let state = self.composer.read(cx);
        (state.value().to_string(), state.cursor())
    }

    /// Toggle the composer's `+` menu (a menu on the overlay stack, so
    /// opening it replaces whatever menu stood open).
    pub fn toggle_plus_menu(&mut self, cx: &mut Context<Self>) {
        if self.plus_open(cx) {
            self.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
        } else {
            let composer = self.composer_focus_handle(cx);
            let menu = Menu::picker(MenuKind::Plus, 0).of(self.composer.entity_id());
            self.overlays.update(cx, |overlays, cx| overlays.open_composer_menu(menu, composer, cx));
        }
        cx.notify();
    }

    /// Open (or close) one of the chip pickers.
    pub fn toggle_picker(&mut self, kind: MenuKind, cx: &mut Context<Self>) {
        let open = self.own_menu(cx).is_some_and(|menu| menu.kind == kind);
        if open {
            self.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
            cx.notify();
            return;
        }
        let selected = match kind {
            MenuKind::Model => {
                self.runtime.update(cx, |rt, cx| rt.load_models(cx));
                // The check follows the chip, not the catalog's active
                // flag: `model_menu_checked` names the row, or no row.
                self.runtime.read(cx).model_menu_checked().unwrap_or(self.runtime.read(cx).models.len())
            }
            MenuKind::Effort => match self.runtime.read(cx).effort_options() {
                EffortOptions::Unavailable(_) => 0,
                listed => {
                    listed.options().and_then(|options| {
                        options.iter().position(|option| option.effort == self.runtime.read(cx).effort)
                    })
                    .unwrap_or(0)
                }
            },
            MenuKind::Mode => self.runtime.read(cx).modes().iter().position(|m| *m == self.runtime.read(cx).mode()).unwrap_or(0),
            MenuKind::Provider => SessionRuntime::provider_rows(self.runtime.read(cx).provider_kind(), self.runtime.read(cx).has_turns())
                .iter()
                .position(|row| row.id == self.runtime.read(cx).provider_kind().as_str())
                .unwrap_or(0),
            _ => 0,
        };
        if kind == MenuKind::Model {
            self.open_model_picker(selected, cx);
        } else {
            let composer = self.composer_focus_handle(cx);
            let menu = Menu::picker(kind, selected).of(self.composer.entity_id());
            self.overlays.update(cx, |overlays, cx| overlays.open_composer_menu(menu, composer, cx));
        }
        cx.notify();
    }

    /// Where the open composer menu's selection is: the picker's, for the
    /// model and `@` pickers, else the menu's own.
    pub(crate) fn menu_selected(&self, cx: &gpui::App) -> Option<usize> {
        if let Some(picker) = self.model_picker(cx) {
            return Some(picker.read(cx).selected());
        }
        if let Some(picker) = self.mention_picker(cx) {
            return Some(picker.read(cx).selected());
        }
        if let Some(picker) = self.folder_picker(cx) {
            return Some(picker.read(cx).selected());
        }
        self.own_menu(cx).map(|menu| menu.selected)
    }

    /// ↑ / ↓ in the open composer menu, wrapping over the rows it has.
    pub fn move_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(picker) = self.model_picker(cx) {
            picker.update(cx, |picker, cx| picker.move_selection(delta, cx));
            return;
        }
        if let Some(picker) = self.mention_picker(cx) {
            picker.update(cx, |picker, cx| picker.move_selection(delta, cx));
            return;
        }
        if let Some(picker) = self.folder_picker(cx) {
            picker.update(cx, |picker, cx| picker.move_selection(delta, cx));
            return;
        }
        let rows = self.menu_rows(cx);
        self.overlays.update(cx, |overlays, cx| overlays.move_selection(delta, rows, cx));
        cx.notify();
    }

    /// How many rows the open menu has, which is what the arrow keys wrap on.
    /// An unanswerable catalog still counts its reason row: zero rows is a
    /// failure, not an empty state, and Enter must land somewhere that acts.
    pub fn menu_rows(&self, cx: &gpui::App) -> usize {
        let menu = self.own_menu(cx);
        match menu.map(|m| m.kind) {
            Some(MenuKind::Model) if self.runtime.read(cx).models.is_empty() && self.runtime.read(cx).models_error.is_some() => 1,
            Some(MenuKind::Model) => self.runtime.read(cx).models.len(),
            Some(MenuKind::Effort) => match self.runtime.read(cx).effort_options().options() {
                Some(options) => options.len(),
                // The reason row, like the model picker's: zero rows is a
                // failure, not an empty state.
                None => 1,
            },
            Some(MenuKind::Mode) => self.runtime.read(cx).modes().len(),
            Some(MenuKind::Provider) => {
                SessionRuntime::provider_rows(self.runtime.read(cx).provider_kind(), self.runtime.read(cx).has_turns()).len()
            }
            Some(MenuKind::Command) => {
                let filter = menu.map(|m| m.filter.clone()).unwrap_or_default();
                let (commands, skill_rows) = self.command_rows(&filter, cx);
                commands.len() + skill_rows.len()
            }
            Some(MenuKind::Mention) => {
                let filter = menu.map(|m| m.filter.clone()).unwrap_or_default();
                self.mention_rows(&filter, cx).len()
            }
            Some(MenuKind::Folder) => self.folder_picker(cx).map_or(0, |picker| picker.read(cx).delegate.rows.len()),
            // The shell's own menus are rendered and driven by the window,
            // not by the composer: no rows here, no Enter here.
            Some(
                MenuKind::Overflow
                | MenuKind::ViewOptions
                | MenuKind::Account
                | MenuKind::Project
                | MenuKind::SessionRow
                | MenuKind::RightViews
                | MenuKind::Plus,
            ) => 0,
            None => 0,
        }
    }

    /// Enter on the open menu.
    pub fn confirm_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((kind, selected, filter)) = self
            .own_menu(cx)
            .map(|m| (m.kind, m.selected, m.filter.clone()))
        else {
            return;
        };
        match kind {
            MenuKind::Model => {
                let selected = self.menu_selected(cx).unwrap_or(selected);
                if let Some(model) = self.runtime.read(cx).models.get(selected).map(|m| m.model_id.clone()) {
                    self.pick_model(&model, cx);
                } else if let Some(reason) = self.runtime.read(cx).models_error.clone() {
                    // The reason row: restates why there is no catalog,
                    // then closes. Every row acts on click; none goes dead.
                    self.toast("Models unavailable", reason, cx);
                    self.close_menu(cx);
                }
            }
            // The slider sets the effort live (D4): Enter only closes.
            MenuKind::Effort if !self.runtime.read(cx).effort_levels().is_empty() => self.close_menu(cx),
            MenuKind::Effort => {
                let listed = self.runtime.read(cx).effort_options();
                if let Some(option) =
                    listed.options().and_then(|options| options.get(selected))
                {
                    let effort = option.effort;
                    self.pick_effort(effort, cx);
                } else if let EffortOptions::Unavailable(reason) = listed {
                    // The reason row: restates why there is no control,
                    // then closes. Every row acts on click; none goes dead.
                    self.toast("Effort unavailable", reason, cx);
                    self.close_menu(cx);
                }
            }
            MenuKind::Mode => {
                if let Some(mode) = self.runtime.read(cx).modes().get(selected).copied() {
                    self.pick_mode(mode, cx);
                }
            }
            MenuKind::Provider => {
                let rows = SessionRuntime::provider_rows_for(
                    self.runtime.read(cx).provider_kind(),
                    self.runtime.read(cx).has_turns(),
                    &crate::settings_providers::live_visible_provider_ids(),
                );
                if let Some(row) = rows.get(selected) {
                    self.pick_provider(&row.id.clone(), cx);
                }
            }
            MenuKind::Command => {
                let (commands, skill_rows) = self.command_rows(&filter, cx);
                if let Some(command) = commands.get(selected).copied() {
                    self.run_command(command, window, cx);
                } else if let Some(skill) = skill_rows.get(selected.saturating_sub(commands.len())) {
                    // docs/85 16.2: a provider that loads no skill folder
                    // gets the skill itself, pasted (capped); docs/90 4.11:
                    // otherwise the mention this provider runs.
                    let insertion = crate::skill_folders::insertion(self.runtime.read(cx).provider_kind().as_str(), skill);
                    self.replace_token(&insertion, window, cx);
                }
            }
            MenuKind::Mention => {
                let selected = self.menu_selected(cx).unwrap_or(selected);
                let rows = self.mention_rows(&filter, cx);
                if let Some(path) = rows.get(selected).cloned() {
                    self.replace_token(&format!("@{path} "), window, cx);
                }
            }
            MenuKind::Folder => {
                if let Some(picker) = self.folder_picker(cx) {
                    picker.update(cx, |picker, cx| picker.confirm(window, cx));
                }
            }
            // Click-driven by the window; Enter stays with the composer.
            MenuKind::Overflow
            | MenuKind::ViewOptions
            | MenuKind::Account
            | MenuKind::Project
                | MenuKind::SessionRow
                | MenuKind::RightViews
                | MenuKind::Plus => {}
        }
    }

    /// A click on a `/` menu row, which names itself rather than its index.
    pub(super) fn select_command(&mut self, id: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(command) = Command::parse(id.as_ref()) {
            self.run_command(command, window, cx);
            return;
        }
        // The same insertion as Enter's (docs/90 4.11): a paste row pastes,
        // a Codex row mentions `$name`.
        let wire = self.runtime.read(cx).provider_kind().as_str();
        let insertion = self.menu_skills(cx).iter().find(|s| s.id == id.as_ref()).map(|s| crate::skill_folders::insertion(wire, s));
        if let Some(insertion) = insertion {
            self.replace_token(&insertion, window, cx);
        }
    }

    pub(super) fn pick_model(&mut self, model_id: &str, cx: &mut Context<Self>) {
        self.runtime.update(cx, |rt, cx| rt.set_model(model_id, cx));
        cx.emit(SessionEvent::ModelSelected { model_id: model_id.to_owned() });
        self.close_menu(cx);
    }
}

impl SessionRuntime {
    /// The model menu's checked row: the row equal to the chip's
    /// [`SessionRuntime::chip_model_id`]. `None` when nothing matches — an empty
    /// chip, or a chip the catalog omits — so the menu checks nothing
    /// rather than the catalog's `is_active` row (or the first row, before
    /// any catalog folds). The caller maps `None` past the last row, which
    /// no row equals, so no check is drawn and the keyboard still wraps.
    pub(super) fn model_menu_checked(&self) -> Option<usize> {
        let id = self.chip_model_id();
        if id.is_empty() {
            return None;
        }
        self.models.iter().position(|m| m.model_id == id)
    }

    /// The effort menu's answer for this session: the current provider's
    /// levels for the currently selected model, or the typed reason there
    /// is no control. muse reads the selected row's own tiers (1.4.9's
    /// `variants`, with its described tiers' text), falling back to the
    /// whole closed enum when the host sends none; Codex
    /// reads the selected model's `supportedReasoningEfforts` with the
    /// provider's own descriptions (or the catalog's union with a note when
    /// the model names no row); Claude Code reads the selected value's own
    /// `supportedEffortLevels`, offering only `Default` with a note before
    /// any catalog folds. Nothing here is a constant shared across
    /// providers: changing the model re-derives the list, so the chooser
    /// follows the selection.
    pub(super) fn effort_options(&self) -> EffortOptions {
        // A catalog that carries its own tiers is read off the row; the
        // others from their CLI's own effort source (5.5 moves these into
        // the adapters' declarations).
        if self.provider_kind().has(provider::ProviderTrait::CatalogEfforts) {
            return self.muse_effort_options();
        }
        match self.provider_kind() {
            ProviderId::ClaudeCode => self.claude_code_efforts(),
            _ => self.codex_effort_options(),
        }
    }

    /// The muse arm of [`SessionRuntime::effort_options`]: the selected
    /// catalog row's tiers, `Default` first and described as the row's
    /// `defaultReasoningEffort` when it names one. A row with no tiers (an
    /// older host, `"unknown"`, or no row at all) offers the whole closed
    /// enum as before — MSP validates the tier. A tier the closed enum
    /// cannot spell is skipped, never fabricated.
    fn muse_effort_options(&self) -> EffortOptions {
        let current = self.model_id();
        let Some(row) = self.models.iter().find(|row| row.model_id == current) else {
            return EffortOptions::Available(muse_efforts());
        };
        let Some(tiers) = row.effort_tiers() else {
            return EffortOptions::Available(muse_efforts());
        };
        let default_detail = match row.default_reasoning_effort.as_deref().and_then(crate::projects::parse_effort) {
            Some(level) => format!("The model's default: {}.", effort_label(Some(level))),
            None => effort_detail(None).to_owned(),
        };
        let mut options = vec![EffortOption { effort: None, detail: default_detail }];
        options.extend(tiers.into_iter().filter_map(|tier| {
            let effort = crate::projects::parse_effort(tier)?;
            Some(EffortOption {
                effort: Some(effort),
                detail: row
                    .effort_description(tier)
                    .map_or_else(|| effort_detail(Some(effort)).to_owned(), str::to_owned),
            })
        }));
        if options.len() == 1 {
            return EffortOptions::Unavailable(format!("{current} accepts no reasoning levels."));
        }
        EffortOptions::Available(options)
    }

    /// The model the effort options read: the session's active (or
    /// pending) one.
    fn effort_model(&self) -> Option<&str> {
        self.models.iter().find(|m| m.is_active).map(|m| m.model_id.as_str()).or(self.pending_model.as_deref())
    }

    /// The muted note the effort menu shows when the session's model names
    /// no catalog row. On Codex the levels are the catalog's union, offered
    /// so the person can steer, and the server validates the pick per turn;
    /// on Claude Code a model no row matches, even after normalising, still
    /// offers the levels every row supports (the intersection). Either way
    /// the note says whose validation the levels carry, by the provider's
    /// own label (rule 14).
    fn off_catalog_note(provider: ProviderId) -> String {
        let label = provider.label();
        format!("Not in {label}'s model list — {label} validates the level")
    }

    /// What the Claude Code effort menu says before any catalog folds: the
    /// picker component has no disabled row, so the menu offers only
    /// `Default`, and this note rides its detail line saying when the
    /// levels arrive. The `--effort` launch flag's levels
    /// (`argv::CLAUDE_EFFORT_LEVELS`) stay argv validation only — never a
    /// menu offered as if the model validated them.
    const CLAUDE_PRE_CATALOG_NOTE: &str =
        "Levels load when the session starts";

    /// The level order a union follows: the closed enum's own spellings,
    /// least to most budget. A catalog id outside this list fails
    /// `parse_effort` at option build and is skipped, never fabricated.
    const CODEX_LEVEL_ORDER: [&str; 8] =
        ["none", "minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

    /// Levels offered when no catalog folded at all: the middle of the
    /// range, the same default the owner's config names.
    const CODEX_EMPTY_CATALOG_LEVELS: [&str; 4] = ["low", "medium", "high", "xhigh"];

    /// The Codex arm of [`SessionRuntime::effort_options`]: the selected
    /// model's levels out of the folded catalog, `Default` first. A level
    /// the closed enum cannot spell is skipped, never fabricated; a model
    /// with no row still offers the catalog's union with the muted note
    /// (the level rides `turn/start` and the server validates it — a
    /// rejection banners, never silences); a model whose row names no
    /// levels explains itself instead of opening an empty menu.
    fn codex_effort_options(&self) -> EffortOptions {
        let current = self.effort_model();
        let Some(model) = current else {
            return EffortOptions::Unavailable(
                "No model is selected, so there is no catalog row to read reasoning levels from."
                    .to_owned(),
            );
        };
        let Some(levels) = self.codex_efforts.get(model) else {
            let union = Self::codex_union_levels(&self.codex_efforts);
            let mut options =
                vec![EffortOption { effort: None, detail: effort_detail(None).to_owned() }];
            options.extend(union.into_iter().filter_map(|id| {
                let effort = crate::projects::parse_effort(&id)?;
                Some(EffortOption {
                    effort: Some(effort),
                    detail: effort_detail(Some(effort)).to_owned(),
                })
            }));
            return EffortOptions::AvailableWithNote {
                options,
                note: Self::off_catalog_note(ProviderId::Codex),
            };
        };
        let mut options = vec![EffortOption { effort: None, detail: effort_detail(None).to_owned() }];
        options.extend(levels.iter().filter_map(|level| {
            let effort = crate::projects::parse_effort(&level.id)?;
            Some(EffortOption {
                effort: Some(effort),
                detail: level
                    .description
                    .clone()
                    .unwrap_or_else(|| effort_detail(Some(effort)).to_owned()),
            })
        }));
        if options.len() == 1 {
            return EffortOptions::Unavailable(format!(
                "{model} advertises no reasoning levels in its catalog row."
            ));
        }
        EffortOptions::Available(options)
    }

    /// The union of level ids every catalog row reports, in
    /// [`Self::CODEX_LEVEL_ORDER`] — or the middle-of-the-range fallback
    /// when no catalog folded at all.
    fn codex_union_levels(
        efforts: &std::collections::HashMap<String, Vec<provider_codex::child::SupportedEffort>>,
    ) -> Vec<String> {
        if efforts.is_empty() {
            return Self::CODEX_EMPTY_CATALOG_LEVELS.into_iter().map(str::to_owned).collect();
        }
        let mut union: std::collections::HashSet<&str> = std::collections::HashSet::new();
        for levels in efforts.values() {
            for level in levels {
                union.insert(level.id.as_str());
            }
        }
        Self::CODEX_LEVEL_ORDER
            .into_iter()
            .filter(|level| union.contains(level))
            .map(str::to_owned)
            .collect()
    }
}

impl SessionView {
    /// Pick a reasoning effort. Applies to a session with turns exactly as
    /// to a fresh one — effort, like model, is switchable mid-session and
    /// rides the next turn — and the chip reads the pick at once.
    pub(super) fn pick_effort(&mut self, effort: Option<ReasoningEffort>, cx: &mut Context<Self>) {
        self.runtime.update(cx, |rt, cx| rt.set_effort(effort, cx));
        self.close_menu(cx);
    }
}

impl SessionRuntime {
    /// Sets the effort without closing the menu: the slider reports each
    /// stop as it is dragged, and the chip's label follows live (D4).
    pub(super) fn set_effort(&mut self, effort: Option<ReasoningEffort>, cx: &mut Context<Self>) {
        if let Some(carried) = &mut self.held_effort {
            *carried = effort;
        }
        if self.effort != effort {
            self.effort = effort;
            cx.emit(SessionEvent::EffortSelected { effort: crate::projects::effort_string(effort) });
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// docs/90 5.7: the effort an agent asked for a session it opened (a
    /// worker, a `session_new`), set before its first send. Not the
    /// person's pick: it becomes no default (no `EffortSelected`).
    pub(crate) fn set_effort_for_agent(&mut self, effort: Option<ReasoningEffort>, cx: &mut Context<Self>) {
        if self.effort != effort {
            self.effort = effort;
            cx.emit(RuntimeEvent::Changed);
        }
    }

    /// [`Self::effort_levels`] for the orchestration tools (docs/90 5.7).
    pub(crate) fn agent_effort_levels(&self) -> Vec<ReasoningEffort> {
        self.effort_levels()
    }

    /// The effort levels the slider walks (no Default), low to high.
    pub(super) fn effort_levels(&self) -> Vec<ReasoningEffort> {
        self.effort_options().options().map(|options| options.iter().filter_map(|o| o.effort).collect()).unwrap_or_default()
    }
}

impl SessionView {
    /// ← / → in the open menu (D4): the effort slider steps a level.
    pub fn menu_sideways(&mut self, delta: isize, cx: &mut Context<Self>) {
        if self.own_menu(cx).map(|m| m.kind) != Some(MenuKind::Effort) {
            return;
        }
        let levels = self.runtime.read(cx).effort_levels();
        if levels.is_empty() {
            return;
        }
        let at = self.runtime.read(cx).effort.and_then(|e| levels.iter().position(|l| *l == e));
        let next = match (at, delta.signum()) {
            (None, 1) => Some(0),
            (None, _) => None,
            (Some(i), d) => Some((i as isize + d).clamp(0, levels.len() as isize - 1) as usize),
        };
        if let Some(next) = next {
            self.runtime.update(cx, |rt, cx| rt.set_effort(Some(levels[next]), cx));
        }
    }
}

impl SessionRuntime {
    /// The Claude Code arm of [`SessionRuntime::effort_options`]: the selected
    /// catalog value's own `supportedEffortLevels`, `Default` first. A row
    /// that names no levels (Haiku, or `supportsEffort: false`) explains
    /// itself instead of listing levels; a resolved full id the menu never
    /// lists (the chip reads "Opus 5 · 1M" after a turn) first resolves to
    /// its catalog row by normalised id, and only a model no row matches
    /// offers the levels every row supports (the intersection); with no
    /// catalog folded yet the menu offers only `Default` with the note
    /// saying the levels load when the session starts. A level the closed
    /// enum cannot spell is skipped, never fabricated.
    fn claude_code_efforts(&self) -> EffortOptions {
        if self.claude_efforts.is_empty() {
            return EffortOptions::AvailableWithNote {
                options: vec![EffortOption {
                    effort: None,
                    detail: effort_detail(None).to_owned(),
                }],
                note: Self::CLAUDE_PRE_CATALOG_NOTE.to_owned(),
            };
        }
        let current = self.effort_model();
        if let Some(levels) = current.and_then(|model| self.claude_efforts.get(model)) {
            return Self::claude_row_options(current.unwrap_or("this model"), levels);
        }
        if let Some(model) = current {
            if let Some(levels) = Self::resolve_claude_row(model, &self.claude_efforts) {
                return Self::claude_row_options(model, &levels);
            }
        }
        EffortOptions::AvailableWithNote {
            options: Self::claude_level_options(&Self::claude_intersection_levels(&self.claude_efforts)),
            note: Self::off_catalog_note(ProviderId::ClaudeCode),
        }
    }

    /// One Claude Code catalog row as a menu: its own levels, or the
    /// no-levels reason when the row names none.
    fn claude_row_options(model: &str, levels: &[String]) -> EffortOptions {
        if levels.is_empty() {
            return EffortOptions::Unavailable(format!(
                "{model} offers no reasoning levels, so there is no effort to set."
            ));
        }
        EffortOptions::Available(Self::claude_level_options(levels))
    }

    /// Resolve an off-catalog Claude Code model id to catalog levels: both
    /// sides normalize through `provider_claude_code::frame::normalize_model_id`
    /// (case, `[...]` context, `-YYYYMMDD` date, leading `claude-`). Rows that
    /// normalize to the same id win; failing that, rows of the same family
    /// (the first `-` segment), so a resolved `claude-opus-5[1m]` finds the
    /// `opus[1m]` row. When several rows match, only the levels every one of
    /// them supports are offered — never one picked by map order, which two
    /// same-family models (`opus`, `opus-4`) would make a coin toss.
    pub(super) fn resolve_claude_row(
        model: &str,
        efforts: &std::collections::HashMap<String, Vec<String>>,
    ) -> Option<Vec<String>> {
        use provider_claude_code::frame::normalize_model_id;
        let want = normalize_model_id(model);
        let family = |id: &str| id.split('-').next().unwrap_or(id).to_owned();
        let pick = |matches: std::collections::HashMap<String, Vec<String>>| match matches.len() {
            0 => None,
            1 => matches.into_values().next(),
            _ => Some(Self::claude_intersection_levels(&matches)),
        };
        let exact: std::collections::HashMap<String, Vec<String>> = efforts
            .iter()
            .filter(|(key, _)| normalize_model_id(key) == want)
            .map(|(key, levels)| (key.clone(), levels.clone()))
            .collect();
        pick(exact).or_else(|| {
            let want_family = family(&want);
            pick(
                efforts
                    .iter()
                    .filter(|(key, _)| family(&normalize_model_id(key)) == want_family)
                    .map(|(key, levels)| (key.clone(), levels.clone()))
                    .collect(),
            )
        })
    }

    /// The levels every catalog row supports, in launch-flag order: rows
    /// that name no levels offer no control at all, so only rows with
    /// levels intersect. An empty intersection is `Default` alone — still
    /// offered with the off-catalog note, never the hardcoded flag list.
    fn claude_intersection_levels(
        efforts: &std::collections::HashMap<String, Vec<String>>,
    ) -> Vec<String> {
        let mut sets: Vec<std::collections::HashSet<&str>> = efforts
            .values()
            .filter(|levels| !levels.is_empty())
            .map(|levels| levels.iter().map(String::as_str).collect())
            .collect();
        let Some(first) = sets.pop() else { return Vec::new() };
        let shared: std::collections::HashSet<&str> =
            sets.into_iter().fold(first, |acc, set| acc.intersection(&set).copied().collect());
        provider_claude_code::argv::CLAUDE_EFFORT_LEVELS
            .into_iter()
            .filter(|level| shared.contains(level))
            .map(str::to_owned)
            .collect()
    }

    /// One effort menu from catalog level ids, `Default` first, with the
    /// static detail lines (the catalog names levels, not descriptions).
    fn claude_level_options(levels: &[String]) -> Vec<EffortOption> {
        let mut options =
            vec![EffortOption { effort: None, detail: effort_detail(None).to_owned() }];
        // The catalog answers in budget order already; keep it, skipping
        // what the closed enum cannot spell.
        for level in levels {
            if let Some(effort) = crate::projects::parse_effort(level) {
                // `Default` is the menu's first row, never a level row.
                if options.iter().any(|option| option.effort == Some(effort)) {
                    continue;
                }
                options.push(EffortOption {
                    effort: Some(effort),
                    detail: effort_detail(Some(effort)).to_owned(),
                });
            }
        }
        options
    }
}

impl SessionView {
    /// The session's project display name, for the empty state. Synced by
    /// the window on every activation, so a rename lands without reopening.
    pub(crate) fn set_project_name(&mut self, name: Option<String>) {
        self.project_name = name;
    }
}

impl SessionRuntime {
    /// A new session's starting effort, from its project's defaults: applied
    /// before the first turn, reporting nothing back — it already is what
    /// the project says.
    pub(crate) fn set_initial_effort(&mut self, effort: Option<ReasoningEffort>, cx: &mut Context<Self>) {
        self.effort = effort;
        cx.emit(RuntimeEvent::Changed);
    }

    /// The effort a branch takes from its source, or a reopened session from
    /// its last time here (F-227): it stands against the provider's report
    /// of the thread's own level until the first turn says it.
    pub(crate) fn hold_effort(&mut self, effort: Option<ReasoningEffort>, cx: &mut Context<Self>) {
        self.held_effort = Some(effort);
        self.set_initial_effort(effort, cx);
    }
}

impl SessionView {
    pub(super) fn pick_mode(&mut self, mode: PermissionMode, cx: &mut Context<Self>) {
        // The picker has no disabled row: an unavailable mode restates its
        // reason and closes, rather than sending a switch the provider
        // refuses (Claude Code: "auto mode unavailable for this model").
        if let Some(reason) = self.runtime.read(cx).mode_unavailable(mode) {
            self.toast(format!("{} unavailable", mode.label()), reason, cx);
            self.close_menu(cx);
            return;
        }
        // The person answered the mode notice: it comes down.
        self.runtime.update(cx, |rt, cx| rt.dismiss_mode_notice(cx));
        self.runtime.update(cx, |rt, cx| rt.set_mode(mode, cx));
        cx.emit(SessionEvent::ModeSelected { mode });
        self.close_menu(cx);
    }

    /// Keep an open mode menu's check on the mode the chip reads. The check
    /// is the menu's keyboard row, picked when it opened: a mode that moves
    /// while it stands open (the provider's report landing, a model pick
    /// leaving Auto) moves the check with it, never leaving it on a mode the
    /// chip no longer names.
    pub(super) fn sync_mode_menu_check(&mut self, cx: &mut Context<Self>) {
        let checked = self.runtime.read(cx).modes().iter().position(|mode| *mode == self.runtime.read(cx).mode()).unwrap_or(0);
        if self.own_menu(cx).is_none() {
            return;
        }
        self.overlays.update(cx, |overlays, cx| {
            overlays.edit_menu(Some(MenuKind::Mode), |menu| std::mem::replace(&mut menu.selected, checked) != checked, cx);
        });
    }
}

impl SessionRuntime {
    /// The mode someone chose for the session, for what outlives it here
    /// (its next open, its branches, the project's next draft): under plan
    /// mode the one it stood in before, and `None` for an Ask its model fell
    /// back to for want of Auto.
    pub(crate) fn chosen_mode(&self) -> Option<PermissionMode> {
        if let Some(before) = self.plan_previous_mode {
            return Some(before);
        }
        let fell_back = self.mode() == PermissionMode::PromptUnmatched && self.mode_unavailable(PermissionMode::OnRequest).is_some();
        (!fell_back).then(|| self.mode())
    }

    /// Why `mode` cannot be picked on the chip's model — "Not available
    /// for Haiku" — when the catalog says that model cannot run it; `None`
    /// when it can, or when nothing says otherwise.
    pub(crate) fn mode_unavailable(&self, mode: PermissionMode) -> Option<String> {
        let model = self.model_id();
        // No catalog folded yet (a draft still opening, a child whose
        // `initialize` has not answered): Claude Code's supplied list
        // speaks for it, so a remembered Haiku never stands in Auto.
        let supplied;
        let limits = if self.mode_limits.is_empty() && self.provider_kind() == ProviderId::ClaudeCode {
            supplied = crate::providers::claude_code_mode_limits();
            &supplied
        } else {
            &self.mode_limits
        };
        if model.is_empty() || !Self::resolve_mode_limits(&model, limits).contains(&mode) {
            return None;
        }
        Some(format!("Not available for {}", self.model_label_for(&model)))
    }

    /// `model`'s human name: its catalog row's label, else Claude Code's
    /// humanised id, else the id itself.
    pub(super) fn model_label_for(&self, model: &str) -> String {
        match self.models.iter().find(|row| row.model_id == model) {
            Some(row) => row.display_label.clone(),
            None if self.provider_kind() == ProviderId::ClaudeCode => {
                crate::providers::claude_code_model_label(model)
            }
            None => model.to_owned(),
        }
    }

    /// The modes `model` cannot run in: its own catalog entry, else — the
    /// stream reports resolved full ids (`claude-haiku-4-5-20251001`)
    /// while the catalog keys on aliases (`haiku`) — the entries that
    /// normalize to the same id, failing that the same family, the way
    /// [`Self::resolve_claude_row`] finds effort levels. With several
    /// matches only the limits every one shares count, so a limit is
    /// never claimed from a sibling row.
    pub(super) fn resolve_mode_limits(
        model: &str,
        limits: &HashMap<String, Vec<PermissionMode>>,
    ) -> Vec<PermissionMode> {
        use provider_claude_code::frame::normalize_model_id;
        if let Some(own) = limits.get(model) {
            return own.clone();
        }
        let want = normalize_model_id(model);
        let family = |id: &str| id.split('-').next().unwrap_or(id).to_owned();
        let shared = |matches: Vec<&Vec<PermissionMode>>| -> Option<Vec<PermissionMode>> {
            let (first, rest) = matches.split_first()?;
            Some(first.iter().copied().filter(|mode| rest.iter().all(|other| other.contains(mode))).collect())
        };
        shared(limits.iter().filter(|(key, _)| normalize_model_id(key) == want).map(|(_, modes)| modes).collect())
            .or_else(|| {
                let want_family = family(&want);
                shared(
                    limits
                        .iter()
                        .filter(|(key, _)| family(&normalize_model_id(key)) == want_family)
                        .map(|(_, modes)| modes)
                        .collect(),
                )
            })
            .unwrap_or_default()
    }
}

impl SessionView {
    /// A click (or Enter) on a provider menu row. A `handoff:<wire>` row
    /// starts a handoff to that backend (a lossy re-prompt, never a lane
    /// swap); a plain wire id keeps the old contract. Picking the
    /// session's own provider just closes the menu — reopening the lane
    /// it already rides is not a swap, and a same-provider pick is a
    /// model change, never a handoff. A fresh session swaps through the
    /// application (nothing sent, nothing to keep); a session with turns
    /// keeps its lane and the plain pick starts a new session on the
    /// other backend instead.
    pub(super) fn pick_provider(&mut self, id: &str, cx: &mut Context<Self>) {
        if let Some(rest) = id.strip_prefix("handoff:") {
            // A row naming no registered provider does nothing.
            let Some(picked) = ProviderId::parse_known(rest) else {
                self.close_menu(cx);
                return;
            };
            if picked == self.runtime.read(cx).provider_kind() {
                self.close_menu(cx);
                return;
            }
            cx.emit(SessionEvent::HandoffRequested { provider: picked, headless: false });
            self.close_menu(cx);
            return;
        }
        let Some(picked) = ProviderId::parse_known(id) else {
            self.close_menu(cx);
            return;
        };
        if picked == self.runtime.read(cx).provider_kind() {
            self.close_menu(cx);
            return;
        }
        // A disabled provider left the menu, but a scripted verb can still
        // name it: refuse with the way back instead of switching.
        if !crate::settings_providers::live_visible_provider_ids().contains(&picked) {
            self.toast(
                format!("{} is disabled", picked.label()),
                "Enable it in Settings → Providers first.",
                cx,
            );
            self.close_menu(cx);
            return;
        }
        if self.runtime.read(cx).has_turns() {
            // A session cannot change provider in place: the hand-off
            // confirm says what crosses over, once (D4).
            cx.emit(SessionEvent::HandoffRequested { provider: picked, headless: false });
        } else {
            cx.emit(SessionEvent::SwitchProvider { provider: picked });
        }
        self.close_menu(cx);
    }

    /// Open the provider menu (never a toggle): the row menu's Continue
    /// in… on this session (docs/82 8.5).
    pub(crate) fn open_provider_menu(&mut self, cx: &mut Context<Self>) {
        if self.own_menu(cx).is_none_or(|menu| menu.kind != MenuKind::Provider) {
            self.toggle_picker(MenuKind::Provider, cx);
        }
    }

    pub(super) fn close_menu(&mut self, cx: &mut Context<Self>) {
        self.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
        cx.notify();
    }

    /// Close the composer's `+` menu, if open (its outside press). Reports
    /// whether anything closed.
    pub fn close_plus_menu(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.plus_open(cx) {
            return false;
        }
        self.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
        cx.notify();
        true
    }

    /// Whether the `+` menu stands open (the overlay stack's
    /// [`MenuKind::Plus`]).
    pub(crate) fn plus_open(&self, cx: &gpui::App) -> bool {
        self.own_menu(cx).is_some_and(|menu| menu.kind == MenuKind::Plus)
    }

    /// The open menu, unless it is another composer's (F-341): a worker
    /// beside its lead opened its model menu in both.
    pub(crate) fn own_menu<'a>(&self, cx: &'a gpui::App) -> Option<&'a Menu> {
        let mine = self.composer.entity_id();
        self.overlays.read(cx).menu().filter(|menu| menu.composer.is_none_or(|composer| composer == mine))
    }
}

impl SessionRuntime {
    /// The provider menu's rows for a session on `current`.
    ///
    /// Every provider by mark and name, the current one checked (D4). A
    /// fresh session swaps to the pick; a session with turns keeps its
    /// lane, so the pick opens the hand-off confirm and the menu reads
    /// "Continue in…" (docs/82 8.5). Row ids are plain wire ids, what
    /// [`SessionView::pick_provider`] parses back (it still reads a
    /// `handoff:<wire>` id from a scripted verb).
    pub(super) fn provider_rows(current: ProviderId, has_turns: bool) -> Vec<ProviderRow> {
        Self::provider_rows_for(current, has_turns, &ProviderId::all())
    }

    /// [`Self::provider_rows`] over `ids`: the live menu passes only the
    /// enabled providers, so a disabled provider disappears from the
    /// composer's provider menu (and from the new-session provider
    /// choice, which opens the same menu).
    pub(super) fn provider_rows_for(
        current: ProviderId,
        has_turns: bool,
        ids: &[ProviderId],
    ) -> Vec<ProviderRow> {
        let mut rows = Vec::new();
        // The session's own lane always stays, even switched off mid-run:
        // its rows explain the lane it already rides.
        let mut ids: Vec<ProviderId> = ids.to_vec();
        if !ids.contains(&current) {
            ids.push(current);
        }
        ids.sort_by_key(|id| ProviderId::all().iter().position(|all| all == id).unwrap_or(99));
        // D4 (docs/41 §2.10; the owner, 2026-10-13): just the providers —
        // mark and name, the current one checked. A session with turns cannot
        // switch in place, so picking another opens the hand-off confirm.
        let _ = has_turns;
        for id in ids {
            rows.push(ProviderRow { id: id.as_str().to_owned(), label: id.label().to_owned(), detail: String::new() });
        }
        rows
    }
}

impl SessionView {
    /// Run one client-side slash command (spec §3.10).
    ///
    /// `argument` is whatever followed the command when it was typed; the `/`
    /// menu always passes an empty one, because a menu row carries no text.
    pub fn run_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) {
        self.run_command_with(command, String::new(), window, cx);
    }

    /// [`SessionView::run_command`] with whatever followed the command.
    pub(crate) fn run_command_with(&mut self, command: Command, argument: String, window: &mut Window, cx: &mut Context<Self>) {
        // docs/90 3.7: `/goal` with nothing after it (a menu row, or typed
        // alone) waits in the composer for its condition or verb.
        if command == Command::Goal && argument.trim().is_empty() {
            if self.own_menu(cx).is_some() {
                self.replace_token("/goal ", window, cx);
            } else {
                self.composer.update(cx, |state, cx| state.set_value("/goal ", window, cx));
            }
            return;
        }
        self.replace_token("", window, cx);
        match command {
            // `/goal <condition>` sets one; `/goal pause|resume|clear` are verbs.
            Command::Goal => {
                let line = format!("/goal {}", argument.trim());
                self.runtime.update(cx, |rt, cx| rt.send_with_goal(line, cx));
            }
            Command::Model => self.toggle_picker(MenuKind::Model, cx),
            Command::Effort => self.toggle_picker(MenuKind::Effort, cx),
            Command::Mode => self.toggle_picker(MenuKind::Mode, cx),
            Command::Plan => {
                let on = !self.runtime.read(cx).plan;
                self.runtime.update(cx, |rt, cx| rt.set_plan(on, cx));
            }
            Command::Compact => self.runtime.update(cx, |rt, cx| rt.compact(cx)),
            Command::Clear => cx.emit(SessionEvent::NewSession),
            // `/continue` (or `/handoff`) opens the provider menu, which reads "Continue
            // in…" on a session with turns: a pick there is the hand-off.
            // With no turns there is nothing to carry, so it says so
            // instead of opening a menu whose picks would only swap.
            Command::Handoff => {
                if self.runtime.read(cx).has_turns() {
                    self.toggle_picker(MenuKind::Provider, cx);
                } else {
                    self.runtime.update(cx, |rt, cx| rt.set_banner("Nothing to continue yet — send a turn first.", None, cx));
                }
            }
            Command::Logout => cx.emit(SessionEvent::Logout),
            Command::Status | Command::Usage => {
                let detail = self.runtime.read(cx).status_text(cx);
                cx.emit(SessionEvent::Status { detail });
            }
            Command::Help => {
                let composer = self.composer_focus_handle(cx);
                let menu = Menu::caret(MenuKind::Command, 0).of(self.composer.entity_id());
                self.overlays.update(cx, |overlays, cx| overlays.open_composer_menu(menu, composer, cx));
                cx.notify();
            }
            // `/fork` with nothing named opens the turn picker; `/fork <n>`
            // forks the nth newest completed turn with no picker in between.
            Command::Fork => {
                let argument = argument.trim();
                if argument.is_empty() {
                    cx.emit(SessionEvent::ForkPicker);
                } else {
                    match argument.parse::<usize>() {
                        Ok(n) => self.runtime.update(cx, |rt, cx| rt.fork_nth(n, cx)),
                        Err(_) => self.runtime.update(cx, |rt, cx| rt.set_banner("`/fork` takes a turn number, e.g. `/fork 2`.", None, cx)),
                    }
                }
            }
            // `/name Fix the parser` renames; `/name` on its own opens the
            // row's field, and `/name ` with nothing after it clears the name.
            Command::Name => {
                let text = argument.trim();
                match (text.is_empty(), argument.is_empty()) {
                    (true, true) => cx.emit(SessionEvent::RenameStart),
                    (true, false) => cx.emit(SessionEvent::Rename { name: None }),
                    _ => cx.emit(SessionEvent::Rename { name: Some(text.to_owned()) }),
                }
            }
            Command::Archive => cx.emit(SessionEvent::Archive),
            Command::Empty => cx.emit(SessionEvent::ToggleEmpty),
            Command::Resume => cx.emit(SessionEvent::Resume),
            Command::Search => cx.emit(SessionEvent::Search),
            Command::Project => cx.emit(SessionEvent::Projects),
            // Window-level commands: the session cannot act on the window, so
            // it hands them up. They reach the same `run_window_command` the
            // ⌘K palette uses, which is what keeps the two routes honest —
            // these also appear in the composer's own `/` menu (it is
            // built from `Command::ALL`), and a menu row that did nothing
            // would be worse than no row. `/skills` typed as a whole draft
            // arrives here too: the page opens, and no turn is ever sent.
            Command::RightBrowser
            | Command::RightGit
            | Command::RightFiles
            | Command::Terminal
            | Command::Skills
            | Command::NextWaiting
            | Command::NewTerminalCmd => cx.emit(SessionEvent::WindowCommand(command)),
        }
    }
}

impl SessionRuntime {
    /// The `/status` and `/usage` body: everything the session knows about
    /// itself, from the fold rather than from what the app last sent.
    pub(super) fn status_text(&self, cx: &gpui::App) -> String {
        let branch = self.session().and_then(|s| s.branch.clone()).unwrap_or_else(|| "—".to_owned());
        let queued = self.store.side().queued.len();
        let _ = cx;
        // Context only where the provider reported it; cost only where it
        // reports one (Claude Code) — docs/82 5.5.
        let (prompt, output, cost) = self.turn_totals();
        let (prompt, output, total) = match self.context() {
            Some(meter) if self.provider_kind().has(provider::ProviderTrait::LiveContextMeter) => {
                (meter.prompt_tokens, meter.output_tokens, meter.total_tokens)
            }
            _ => (prompt, output, prompt + output),
        };
        let context = self.context().map_or_else(|| "not reported".to_owned(), |meter| meter.label());
        let cost = if cost > 0.0 { format!("\nCost: ${cost:.4}") } else { String::new() };
        // docs/85 16.1: the one usage line this sheet gains — the rest is
        // Settings › Usage.
        let cache = match self.cache_pct() {
            Some(pct) => format!("\nCache: {pct}% of input read from cache (Settings › Usage has every session)"),
            None => String::new(),
        };
        // Rule 13: only where the provider has a plan mode.
        let plan = match self.plan_support() {
            provider::PlanMode::None => "",
            _ if self.plan => "\nPlan mode: on",
            _ => "\nPlan mode: off",
        };
        format!(
            "Model: {}\nApproval mode: {}\nReasoning effort: {}{plan}\nContext: {context}\nSession tokens: {prompt} prompt · {output} output · {total} total{cost}{cache}\nQueued: {queued}\nSession: {}\nWorkspace: {}\nBranch: {branch}",
            self.model(),
            self.mode_label(),
            crate::overlays::effort_label(self.effort),
            self.session_id,
            self.workspace,
        )
    }
}

impl SessionView {
    /// Replace the `/…` or `@…` token the caret is in with `insertion`.
    pub(super) fn replace_token(&mut self, insertion: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.own_menu(cx).map(|m| m.at) else { return };
        let (draft, caret) = self.draft_and_caret(cx);
        if at > draft.len() || caret > draft.len() || at > caret {
            self.close_menu(cx);
            return;
        }
        let mut next = String::with_capacity(draft.len() + insertion.len());
        next.push_str(&draft[..at]);
        next.push_str(insertion);
        next.push_str(&draft[caret..]);
        let offset = at + insertion.len();
        let position = position_of(&next, offset);
        self.composer.update(cx, |state, cx| {
            state.set_value(next, window, cx);
            state.set_cursor_position(position, window, cx);
        });
        self.note_draft(cx);
        self.close_menu(cx);
    }

    // ---------------------------------------------------------------- history

    /// ↑ on the first line of the draft.
    pub fn history_prev(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let draft = self.composer.read(cx).value().to_string();
        if let Some(text) = self.runtime.update(cx, |rt, _| rt.history.prev(&draft)) {
            self.set_history_value(text, window, cx);
        }
    }

    /// ↓ on the last line of the draft.
    pub fn history_next(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.runtime.update(cx, |rt, _| rt.history.next()) {
            self.set_history_value(text, window, cx);
        }
    }

    /// Whether the caret is on the draft's first (or last) line, which is what
    /// arms ↑ and ↓ for the history rather than for the editor.
    pub fn caret_edges(&self, cx: &gpui::App) -> (bool, bool) {
        let state = self.composer.read(cx);
        let value = state.value();
        let line = state.cursor_position().line;
        let last = value.matches('\n').count() as u32;
        (line == 0, line >= last)
    }

    /// Setting the value fires `InputEvent::Change`, which would reset the
    /// cursor the walk depends on, so the walk's own writes are marked.
    pub(super) fn set_history_value(&mut self, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let position = position_of(&text, text.len());
        self.composer.update(cx, |state, cx| {
            state.set_value(text, window, cx);
            state.set_cursor_position(position, window, cx);
        });
        self.note_draft(cx);
        cx.notify();
    }
}

impl SessionRuntime {
    // ----------------------------------------------------------------- images

    /// An image offered to a provider that takes none (docs/82 0.7): it
    /// never becomes a chip that would be refused at send.
    pub(super) fn refuse_images(&mut self) {
        self.banner = Some(format!("Images are not available in {}.", self.provider_kind().label()));
        self.banner_action = None;
    }
}

impl SessionView {
    /// ⌘V of files copied in Finder (docs/90 11.8, F-150): they attach as
    /// a drop of them would — an image as an image, a folder or a text file
    /// as its chip — instead of their paths pasting as text. Returns `false`
    /// when the clipboard holds no files.
    pub fn paste_files(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(item) = cx.read_from_clipboard() else { return false };
        let paths: Vec<std::path::PathBuf> = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().to_vec()),
                _ => None,
            })
            .flatten()
            .collect();
        if paths.is_empty() {
            return false;
        }
        self.runtime.update(cx, |rt, cx| rt.attach_paths(paths, cx));
        true
    }

    /// ⌘V with an image on the clipboard.
    ///
    /// Returns `false` when the clipboard holds no image, or the provider
    /// takes none, so the caller can let the textarea's own paste have the
    /// keystroke.
    pub fn paste_image(&mut self, cx: &mut Context<Self>) -> bool {
        // A provider that takes no images: ⌘V is the text field's own paste
        // (docs/82 5.5) — never an image refused after the press.
        if !self.runtime.read(cx).offers(provider::Capability::ImageInput) {
            return false;
        }
        let Some(item) = cx.read_from_clipboard() else { return false };
        let mut pasted = false;
        for entry in item.into_entries() {
            if let ClipboardEntry::Image(image) = entry {
                self.runtime.update(cx, |rt, cx| rt.attach_bytes("pasted", image.bytes.clone(), cx));
                pasted = true;
            }
        }
        pasted
    }

    /// ⌘V of a long text (docs/90 7.4, F-083): over 20 lines or 2 kB it
    /// goes into the composer as a "Pasted text · N lines" file chip — the
    /// chip a dropped text file gets — instead of a wall of text in the
    /// field. Returns `false` for anything else (a short snippet, no text),
    /// so the caller hands the keystroke to the textarea's own paste.
    pub fn paste_long_text(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) else { return false };
        if !crate::attachments::folds_paste(&text) {
            return false;
        }
        self.runtime.update(cx, |rt, cx| rt.attach_pasted_text(&text, cx))
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
impl SessionRuntime {
    /// The attached files' names, for the window's tests.
    pub(crate) fn attached_names_for_test(&self) -> Vec<String> {
        self.files.iter().map(|file| file.name.clone()).collect()
    }
}

impl SessionRuntime {
    /// A long paste as a file chip ([`SessionView::paste_long_text`]).
    /// `false` when the turn already carries the most files it can, with
    /// the banner saying so — the paste then goes nowhere rather than into
    /// the field behind the person's back.
    pub(super) fn attach_pasted_text(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        if self.files.len() >= attachments::MAX_FILES {
            self.banner = Some(format!("at most {} files per turn; the paste was not attached", attachments::MAX_FILES));
            cx.emit(RuntimeEvent::Changed);
            return true;
        }
        self.file_seq += 1;
        self.files.push(attachments::pasted_text(format!("file-{}", self.file_seq), text));
        cx.emit(SessionEvent::DraftChanged);
        cx.emit(RuntimeEvent::Changed);
        true
    }

    /// The `+` menu's "Attach file or photo", and the drop of files from
    /// Finder. Image extensions attach as images; everything else is extracted
    /// to text by `attachments` (MSP has no file part to carry the bytes).
    pub fn attach_paths(&mut self, paths: Vec<PathBuf>, cx: &mut Context<Self>) {
        cx.emit(SessionEvent::DraftChanged);
        for path in paths {
            let ext =
                path.extension().and_then(|e| e.to_str()).unwrap_or_default().to_lowercase();
            if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
                if !self.offers(provider::Capability::ImageInput) {
                    self.refuse_images();
                    continue;
                }
                self.image_seq += 1;
                let id = format!("img-{}", self.image_seq);
                // The chip goes up now; the read, the decode and the
                // thumbnail happen on the background executor and replace it
                // when they land (finding `performance-14`). A ten-megabyte
                // photo used to stall the frame it was dropped on.
                self.images.push(images::placeholder(id.clone(), images::display_name(&path)));
                let work_id = id.clone();
                self.wire_call(
                    cx,
                    move || images::from_path(work_id, &path),
                    move |this: &mut Self, decoded, cx| this.resolve_image(&id, decoded, cx),
                );
                continue;
            }
            if self.files.len() >= attachments::MAX_FILES {
                self.banner = Some(format!(
                    "at most {} files per turn; the rest were not attached",
                    attachments::MAX_FILES
                ));
                continue;
            }
            self.file_seq += 1;
            let id = format!("file-{}", self.file_seq);
            match attachments::from_path(id.clone(), &path) {
                Ok(file) => self.files.push(file),
                // D4: a file that cannot be read stays as a failed chip, the
                // reason as its meta, until ✕ removes it — no retry.
                Err(reason) => {
                    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                    self.failed_chips.push((id, name, short_reason(&reason)));
                }
            }
        }
        cx.emit(RuntimeEvent::Changed);
    }

    pub(super) fn attach_bytes(&mut self, name: &str, bytes: Vec<u8>, cx: &mut Context<Self>) {
        if !self.offers(provider::Capability::ImageInput) {
            self.refuse_images();
            cx.emit(RuntimeEvent::Changed);
            return;
        }
        self.image_seq += 1;
        let id = format!("img-{}", self.image_seq);
        let chip_name = if name.is_empty() { "pasted image".to_owned() } else { name.to_owned() };
        // Same split as a dropped file (finding `performance-14`): the
        // clipboard already handed over the bytes, but the decode and the
        // thumbnail are the expensive half and they do not belong on a frame.
        self.images.push(images::placeholder(id.clone(), chip_name));
        let (work_id, name) = (id.clone(), name.to_owned());
        self.wire_call(
            cx,
            move || images::from_bytes(work_id, name, &bytes),
            move |this: &mut Self, decoded, cx| this.resolve_image(&id, decoded, cx),
        );
        cx.emit(RuntimeEvent::Changed);
    }

    /// A background decode landed: swap the placeholder chip for the image, or
    /// take it away and say why.
    ///
    /// A chip the person removed while the decode ran is simply gone, and the
    /// result is dropped with it — removing a chip means removing it.
    pub(super) fn resolve_image(&mut self, id: &str, decoded: Result<images::Image, String>, cx: &mut Context<Self>) {
        let Some(slot) = self.images.iter().position(|image| image.id == id) else { return };
        match decoded {
            Ok(image) => self.images[slot] = image,
            Err(reason) => {
                // D4: the chip stays, failed, with the reason as its meta.
                let failed = self.images.remove(slot);
                self.failed_chips.push((failed.id, failed.name, short_reason(&reason)));
            }
        }
        cx.emit(RuntimeEvent::Changed);
    }

    /// A chip's ✕: whatever the chip stands for (an image, a file, a quote,
    /// a failed read) leaves the outgoing turn.
    pub(super) fn remove_chip(&mut self, id: &str, cx: &mut Context<Self>) {
        self.images.retain(|image| image.id != id);
        self.files.retain(|file| file.id != id);
        self.quotes.retain(|quote| quote.id != id);
        self.failed_chips.retain(|(chip, _, _)| chip != id);
        cx.emit(SessionEvent::DraftChanged);
        cx.emit(RuntimeEvent::Changed);
    }

    /// D4: a Browse annotation batch is waiting in the draft; it goes out
    /// with the next turn and draws as that turn.
    pub(crate) fn set_annotation_draft(&mut self, batch: crate::sent::SentAnnotations, cx: &mut Context<Self>) {
        self.annotation_draft.push(batch);
        cx.emit(RuntimeEvent::Changed);
    }

    /// D4: remembers what this turn goes out with — pictures (copied into
    /// the session's sent folder), files, quotations, a Browse annotation
    /// batch — so its bubble can show them; the wire carries text only.
    /// Kept under `turn_id`, the optimistic bubble's id until the echo
    /// names the provider's turn. Clears the quotations and the batch; the
    /// caller clears the rest. The pictures' and pastes' files are named
    /// here and written off the UI thread, a moment after the bubble shows.
    /// File creation and row insertion share the database writer's queue.
    /// Returns the owned paths a refused send may discard.
    pub(super) fn record_sent(&mut self, text: &str, turn_id: &str, cx: &mut Context<Self>) -> Vec<String> {
        use aui_protocol::{Attachment, AttachmentKind, UploadState};
        let mut attachments = Vec::new();
        let mut writes: Vec<(std::path::PathBuf, SentBytes)> = Vec::new();
        let mut created = Vec::new();
        let batches = std::mem::take(&mut self.annotation_draft);
        for image in &self.images {
            // A batch's own screenshot is its strip, not a tile.
            if batches.iter().any(|a| a.screenshot.is_some()) && image.name == crate::browser::ANNOTATION_SHOT_NAME {
                continue;
            }
            let path = crate::sent::picture_path(&self.session_id, crate::sent::extension_for(&image.media_type));
            created.push(path.to_string_lossy().into_owned());
            attachments.push(Attachment {
                name: image.name.clone(),
                kind: AttachmentKind::Image,
                size_bytes: Some(base64_decoded_len(&image.base64_data)),
                meta: None,
                state: UploadState::Ready,
                path: Some(path.to_string_lossy().into_owned()),
                quote_of: None,
            });
            writes.push((path, SentBytes::Base64(image.base64_data.clone())));
        }
        for file in &self.files {
            // A folded paste (docs/90 7.4) has no file behind it: its words
            // are kept in the session's sent folder so the sent chip opens
            // them in the pane (a small `.txt` reads there as text), and the
            // chip says how long it is.
            let (path, meta) = if file.is_pasted() {
                let path = crate::sent::picture_path(&self.session_id, "txt");
                writes.push((path.clone(), SentBytes::Plain(file.text.clone().into_bytes())));
                created.push(path.to_string_lossy().into_owned());
                (Some(path.to_string_lossy().into_owned()), Some(file.detail()))
            } else {
                (file.path.clone(), None)
            };
            attachments.push(Attachment {
                name: file.name.clone(),
                kind: AttachmentKind::File,
                size_bytes: Some(file.size_bytes),
                meta,
                state: UploadState::Ready,
                path,
                quote_of: None,
            });
        }
        for quote in std::mem::take(&mut self.quotes) {
            if let (Some(source), Some(span)) = (&quote.source, &quote.span) {
                self.sent_quote_spans.insert((source.clone(), quote.text.clone()), span.clone());
            }
            attachments.push(quote_attachment(quote));
        }
        self.failed_chips.clear();
        if attachments.is_empty() && batches.is_empty() {
            return created;
        }
        let mut batches = batches.into_iter();
        let item = crate::sent::SentItem { text: text.to_owned(), attachments, annotations: batches.next(), additional_annotations: batches.collect(), turn_id: turn_id.to_owned() };
        self.sent_items.push(item.clone());
        if writes.is_empty() {
            crate::sent::append(&self.provider_id, &self.session_id, item);
        } else {
            let (provider, session) = (self.provider_id.clone(), self.session_id.clone());
            let all_paths = created.clone();
            let reply = crate::db::queued_call(crate::db::path(), move |db| {
                let mut item = item;
                let mut failed = Vec::new();
                let mut saved = Vec::new();
                for (path, bytes) in writes {
                    if let Err(error) = crate::sent::write_picture(&path, &bytes.decoded()) {
                        crate::baaz_log!("sent: could not keep {}: {error}", path.display());
                        failed.push(path.to_string_lossy().into_owned());
                    } else {
                        saved.push(path);
                    }
                }
                clear_missing_paths(std::slice::from_mut(&mut item), &failed);
                if let Err(error) = crate::db::attachments::append(&mut db.conn, &provider, &session, &item) {
                    crate::baaz_log!("sent: could not record the turn's attachments: {error}");
                    for path in saved {
                        let _ = std::fs::remove_file(&path);
                        failed.push(path.to_string_lossy().into_owned());
                    }
                }
                failed
            });
            self.wire_call(cx, move || reply.wait().unwrap_or(all_paths), |rt, failed, cx| {
                if !failed.is_empty() {
                    clear_missing_paths(&mut rt.sent_items, &failed);
                    cx.emit(RuntimeEvent::SentItemsChanged);
                }
            });
        }
        created
    }

    /// Whether an attachment is still being read and decoded, which is what
    /// keeps the send button down until it lands (finding `performance-14`).
    pub fn attachments_pending(&self) -> bool {
        self.images.iter().any(|image| image.pending)
    }
}

fn clear_missing_paths(items: &mut [crate::sent::SentItem], missing: &[String]) {
    for attachment in items.iter_mut().flat_map(|item| &mut item.attachments) {
        if attachment.path.as_ref().is_some_and(|path| missing.contains(path)) {
            attachment.path = None;
        }
    }
}

/// What a sent picture or paste writes to its file: a picture is decoded
/// on the writing thread too.
enum SentBytes {
    Base64(String),
    Plain(Vec<u8>),
}

impl SentBytes {
    fn decoded(self) -> Vec<u8> {
        use base64::Engine as _;
        match self {
            // An undecodable picture keeps an empty file, as it always has.
            Self::Base64(data) => base64::engine::general_purpose::STANDARD.decode(data).unwrap_or_default(),
            Self::Plain(bytes) => bytes,
        }
    }
}

/// The byte length padded standard base64 `data` decodes to, without
/// decoding it.
fn base64_decoded_len(data: &str) -> u64 {
    let padding = data.bytes().rev().take_while(|b| *b == b'=').count().min(2);
    ((data.len() / 4) * 3).saturating_sub(padding) as u64
}

impl SessionView {
    /// Z7a: attach already-held screenshot bytes (a browser page capture) as
    /// an image chip. The existing image path owns the decode off the frame;
    /// this is its entry point for bytes that never touched the filesystem.
    pub(crate) fn attach_screenshot(&mut self, name: String, bytes: Vec<u8>, cx: &mut Context<Self>) {
        self.runtime.update(cx, |rt, cx| rt.attach_bytes(&name, bytes, cx));
    }

    /// Z7a: append a text block (browser annotations) to the draft without
    /// clobbering what is already typed. An empty draft takes the block as
    /// is; otherwise a blank line separates the two.
    pub(crate) fn append_draft_block(
        &mut self,
        block: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let current = self.draft_text(cx);
        let next = if current.trim().is_empty() {
            block
        } else {
            format!("{}\n\n{block}", current.trim_end())
        };
        self.set_draft(next, window, cx);
        self.on_draft_changed(cx);
    }

    /// Open the system picker for a file. Image extensions attach as images;
    /// everything else is extracted to text, so the prompt accepts any file.
    /// The composer takes the keyboard first, so what is typed once the picker
    /// closes lands beside the attachment (F-169).
    pub fn prompt_for_image(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_composer(window, cx);
        let paths = crate::file_panel::pick_paths(true, false, true, None, cx);
        self.tasks.push(cx.spawn(async move |this, cx| {
            let Some(paths) = paths.await else { return };
            let _ = this.update(cx, |this, cx| this.runtime.update(cx, |rt, cx| rt.attach_paths(paths, cx)));
        }));
    }

    /// Type a menu sigil (`@` or `/`) into the draft so its caret menu opens:
    /// what the `+` menu's Mention and commands rows do. The text goes through
    /// `set_draft`, so the caret lands at the end and the popover opens exactly
    /// as if the person had typed it.
    pub(super) fn insert_sigil(&mut self, sigil: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (draft, _) = self.draft_and_caret(cx);
        let mut next = draft;
        if !next.is_empty() && !next.ends_with(char::is_whitespace) {
            next.push(' ');
        }
        next.push_str(sigil);
        self.set_draft(next, window, cx);
        self.on_draft_changed(cx);
        self.focus_composer(window, cx);
    }
}

/// One provider menu row: the id the pick parses back, the label the row
/// shows, and the detail line under it.
pub(super) struct ProviderRow {
    /// The pick id: a plain wire id, or `handoff:<wire>` for the handoff row.
    pub id: String,
    /// The row's label.
    pub label: String,
    /// The row's detail line.
    pub detail: String,
}

/// A failure's reason short enough for a chip's meta: the last clause of a
/// reader's message (`notes.pdf: couldn't be read` → `couldn't be read`).
pub(super) fn short_reason(reason: &str) -> String {
    reason.rsplit_once(": ").map(|(_, tail)| tail).unwrap_or(reason).trim().to_owned()
}

/// A composer quote as the sent bubble's attachment: the words in `name`,
/// the source turn in `quote_of`, and a code quote's language — then, for
/// lines from the right pane, their location after a newline — in `meta`
/// (`code` / `code:<lang>[\n<location>]`, read by
/// `aui::transcript::quote_code` / `quote_location`; docs/43 §0, docs/82
/// 7.1).
pub(crate) fn quote_attachment(quote: super::QuoteDraft) -> aui_protocol::Attachment {
    use aui_protocol::{Attachment, AttachmentKind, UploadState};
    let location = quote.location.as_ref().map(|at| at.label());
    let meta = quote.code.map(|(lang, _)| aui::transcript::quote_meta_with_note(&lang, location.as_deref(), quote.note.as_deref()));
    Attachment { name: quote.text, kind: AttachmentKind::Quote, size_bytes: None, meta, state: UploadState::Ready, path: None, quote_of: quote.source }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod quote_tests {
    use super::super::{QuoteDraft, QuoteLocation, QuoteSide};
    use super::quote_attachment;
    use aui::transcript::{quote_code, quote_location, quote_source_line};

    fn draft(code: Option<(&str, usize)>, location: Option<QuoteLocation>) -> QuoteDraft {
        QuoteDraft { id: "q".into(), text: "x".into(), source: None, code: code.map(|(l, n)| (l.into(), n)), span: None, location, note: None }
    }

    /// docs/90 10.1: a comment's note rides in the sent quote's meta and
    /// reads back beside its location; a plain quote carries none.
    #[test]
    fn a_comment_round_trips_its_note_through_the_bubble_meta() {
        let at = QuoteLocation { path: "brief.md".into(), first: 3, last: 4, side: QuoteSide::File };
        let mut comment = draft(Some(("", 2)), Some(at.clone()));
        comment.note = Some("Who owns it?".into());
        let a = quote_attachment(comment);
        assert_eq!(quote_location(&a), Some("brief.md:3–4"));
        assert_eq!(aui::transcript::quote_note(&a), Some("Who owns it?"));
        assert_eq!(aui::transcript::quote_note(&quote_attachment(draft(Some(("", 2)), Some(at)))), None);
    }

    /// (d) The sent quote's meta carries the location, and reads back.
    #[test]
    fn a_pane_quote_round_trips_through_the_bubble_meta() {
        let at = QuoteLocation { path: "src/a b:c.rs".into(), first: 40, last: 42, side: QuoteSide::DiffOld };
        let a = quote_attachment(draft(Some(("diff", 3)), Some(at)));
        assert_eq!(a.meta.as_deref(), Some("code:diff\nsrc/a b:c.rs:40–42 (removed)"));
        assert_eq!(quote_code(&a), Some("diff"));
        assert_eq!(quote_location(&a), Some("src/a b:c.rs:40–42 (removed)"));
        assert_eq!(quote_source_line(quote_code(&a), quote_location(&a)), "from src/a b:c.rs:40–42 (removed) · diff");
    }

    /// (d) Transcript quotes write the metas they always did.
    #[test]
    fn transcript_quotes_keep_their_old_metas() {
        assert_eq!(quote_attachment(draft(None, None)).meta, None);
        assert_eq!(quote_attachment(draft(Some(("", 2)), None)).meta.as_deref(), Some("code"));
        let a = quote_attachment(draft(Some(("rust", 2)), None));
        assert_eq!(a.meta.as_deref(), Some("code:rust"));
        assert_eq!((quote_code(&a), quote_location(&a)), (Some("rust"), None));
    }
}

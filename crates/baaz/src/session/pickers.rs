//! The composer's [`Picker`]s: the chip menus (model, effort, mode,
//! provider and the new-session row's folder), the `/` command menu and
//! the `@` file mention at the caret.
//!
//! All of them keep the composer's caret: the draft holds the keyboard, and
//! the composer's own menu keys (↑ ↓ ← → ↩, see [`SessionView::move_menu`]
//! and [`SessionView::confirm_menu`]) drive whichever is open through its
//! [`PickerHandle`]. The rows come from the session each frame the picker
//! draws (the catalog, the modes, the ranked files, the commands); the
//! picker keeps where the selection is and draws the library's component.
//!
//! Part of [`SessionView`]; see [`crate::session`] for what the entity owns.

use super::*;
use aui::picker::{Picker, PickerDelegate, PickerFrame, PickerHandle};
use crate::providers::ProviderMark as _;

/// A chip menu: one picker for the five chips.
pub(crate) type ChipPicker = Picker<ChipDelegate>;
/// The `@` file mention.
pub(crate) type MentionPicker = Picker<MentionDelegate>;
/// The `/` command menu.
pub(crate) type CommandPicker = Picker<CommandDelegate>;

/// What the new-session row shows, set by the
/// window when an unsent draft activates.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct NewRow {
    /// The folder control's text: the project's name, or the folder's
    /// last component for an unfiled draft.
    pub(crate) folder: String,
    /// The worktree toggle's state (`true` = the draft runs in its own
    /// worktree), or `None` where it cannot have one: not a git
    /// repository, no project, or a draft with no lane to move.
    pub(crate) worktree: Option<bool>,
}

/// The folder picker's "Choose a folder…" row id.
pub(crate) const CHOOSE_FOLDER_ROW: &str = "choose-folder";

/// The prefix of a folder-picker project row's id (`p:<project id>`).
pub(crate) const PROJECT_ROW_PREFIX: &str = "p:";

/// What a folder-picker pick asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum FolderPick {
    /// Move the draft into this project.
    Project(String),
    /// The native folder panel, then the folder as a project.
    Choose,
}

impl FolderPick {
    /// The pick a row id names.
    pub(crate) fn from_row(id: &str) -> Option<Self> {
        if id == CHOOSE_FOLDER_ROW {
            return Some(Self::Choose);
        }
        id.strip_prefix(PROJECT_ROW_PREFIX).map(|project| Self::Project(project.to_owned()))
    }
}

/// The effort slider's ↩: it sets the level live (D4), so the key only
/// closes the menu.
const SLIDER_CLOSE: &str = "__effort_slider_close";

/// Which chip a [`ChipDelegate`] hangs from, and so which component draws it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Chip {
    /// The model chip.
    Model,
    /// The effort chip, as the slider (D4, docs/41 §2.10): the levels as
    /// stops, Default a row under the separator.
    EffortSlider,
    /// The effort chip, as rows: no levels to slide over (only Default, or
    /// the reason row).
    Effort,
    /// The approval-mode chip.
    Mode,
    /// The provider chip.
    Provider,
    /// The new-session row's folder control.
    Folder,
}

impl Chip {
    /// The menu the chip opens.
    pub(crate) fn kind(self) -> MenuKind {
        match self {
            Chip::Model => MenuKind::Model,
            Chip::EffortSlider | Chip::Effort => MenuKind::Effort,
            Chip::Mode => MenuKind::Mode,
            Chip::Provider => MenuKind::Provider,
            Chip::Folder => MenuKind::Folder,
        }
    }

    fn anchor(self) -> ComposerChipAnchor {
        match self {
            Chip::Model => ComposerChipAnchor::Model,
            Chip::EffortSlider | Chip::Effort => ComposerChipAnchor::Effort,
            Chip::Mode => ComposerChipAnchor::Mode,
            Chip::Provider => ComposerChipAnchor::Provider,
            Chip::Folder => ComposerChipAnchor::Folder,
        }
    }
}

/// A chip menu's rows and the words around them, pushed by the session
/// each frame (the folder's when it opens: the window owns the projects).
#[derive(Clone, Default)]
pub(crate) struct ChipFacts {
    /// The rows, in order: for the slider, every level and the Default row.
    pub(crate) rows: Vec<PickerRow>,
    /// The line under the rows (the model picker's unlisted-model note).
    pub(crate) note: Option<SharedString>,
    /// The menu's heading where it differs from the chip's own word (the
    /// provider menu's "Continue in…").
    pub(crate) title: Option<SharedString>,
    /// The slider's stop: the level in force, among the non-Default rows.
    pub(crate) current: Option<usize>,
}

/// One chip menu: the rows, and which component draws them. A pick is the
/// row's id; the session maps it onto the chip's own work.
pub(crate) struct ChipDelegate {
    pub(crate) chip: Chip,
    pub(crate) facts: ChipFacts,
}

impl PickerDelegate for ChipDelegate {
    type Row = PickerRow;
    type Pick = SharedString;

    fn match_count(&self) -> usize {
        self.facts.rows.len()
    }

    fn match_id(&self, ix: usize) -> Option<SharedString> {
        self.facts.rows.get(ix).map(|row| row.id.clone())
    }

    fn confirm(&self, ix: usize) -> Option<SharedString> {
        if self.chip == Chip::EffortSlider {
            return Some(SLIDER_CLOSE.into());
        }
        self.match_id(ix)
    }

    fn confirm_id(&self, id: &SharedString) -> Option<SharedString> {
        Some(id.clone())
    }

    fn label(&self) -> SharedString {
        match self.chip {
            Chip::Model => "Model",
            Chip::EffortSlider | Chip::Effort => "Reasoning effort",
            Chip::Mode => "Mode",
            Chip::Provider => "Provider",
            Chip::Folder => "Folder",
        }
        .into()
    }

    fn render_match(&self, ix: usize, _selected: bool) -> PickerRow {
        self.facts.rows[ix].clone()
    }

    fn render_picker(&self, rows: Vec<PickerRow>, frame: PickerFrame, _window: &mut Window, _cx: &mut Context<ChipPicker>) -> AnyElement {
        let (select, dismiss) = (frame.select.clone(), frame.dismiss.clone());
        let captures = crate::runtime::captures();
        if self.chip == Chip::EffortSlider {
            let default = crate::overlays::effort_row_id(None);
            let (defaults, levels): (Vec<PickerRow>, Vec<PickerRow>) = rows.into_iter().partition(|row| row.id.as_ref() == default);
            let default_row = defaults.into_iter().next().unwrap_or_else(|| {
                PickerRow::new(default.clone(), crate::overlays::effort_label(None), crate::overlays::effort_detail(None))
            });
            // A stop moved is a pick by id (the level, live); a click on
            // Default is too. Neither runs ↩'s close.
            let change = select.clone();
            let menu = effort_slider_menu("effort-menu", levels, self.facts.current, default_row, true)
                .align_end(true)
                .on_change(move |id, window, cx| change(id, window, cx))
                .on_pick(move |id, window, cx| select(id, window, cx))
                .on_close(move |window, cx| dismiss(window, cx));
            let menu = if captures { menu.at_rest() } else { menu };
            return menu.into_any_element();
        }
        let menu = match self.chip {
            Chip::Model => model_menu("model-menu", rows, frame.selected, true).align_end(true),
            Chip::Effort => effort_menu("effort-menu", rows, frame.selected, true).align_end(true),
            Chip::Mode => mode_menu("mode-menu", rows, frame.selected, true).align_end(true),
            Chip::Provider => provider_menu("provider-menu", rows, frame.selected, true),
            Chip::Folder | Chip::EffortSlider => aui::composer::folder_menu("folder-menu", rows, frame.selected, true),
        };
        let menu = match (&self.facts.title, &self.facts.note) {
            (Some(title), _) => menu.title(title.clone()),
            (None, Some(note)) => menu.note(note.clone()),
            (None, None) => menu,
        };
        let menu = menu
            .on_pick(move |id, window, cx| select(id, window, cx))
            .on_close(move |window, cx| dismiss(window, cx));
        let menu = if captures { menu.at_rest() } else { menu };
        menu.into_any_element()
    }
}

/// The `@` picker's rows, pushed by the session each frame.
#[derive(Default)]
pub(crate) struct MentionDelegate {
    /// The ranked paths for the filter.
    pub(crate) paths: Vec<String>,
    /// What has been typed after the `@`.
    pub(crate) filter: String,
    /// The rows' height cap: the room above the composer.
    pub(crate) max_rows: f32,
}

impl PickerDelegate for MentionDelegate {
    type Row = MentionItem;
    type Pick = String;

    fn match_count(&self) -> usize {
        self.paths.len()
    }

    fn update_matches(&mut self, query: &str) {
        query.clone_into(&mut self.filter);
    }

    fn match_id(&self, ix: usize) -> Option<SharedString> {
        self.paths.get(ix).map(|path| path.clone().into())
    }

    fn confirm(&self, ix: usize) -> Option<String> {
        self.paths.get(ix).cloned()
    }

    fn confirm_id(&self, id: &SharedString) -> Option<String> {
        Some(id.to_string())
    }

    fn label(&self) -> SharedString {
        "Files".into()
    }

    fn render_match(&self, ix: usize, _selected: bool) -> MentionItem {
        let path = &self.paths[ix];
        let name = path.rsplit('/').next().unwrap_or(path).to_owned();
        MentionItem::new(path.clone(), MentionIcon::Glyph(IconName::File), name, path.clone()).detail_mono().matching(&self.filter)
    }

    fn render_picker(&self, rows: Vec<MentionItem>, frame: PickerFrame, _window: &mut Window, _cx: &mut Context<MentionPicker>) -> AnyElement {
        let (select, hover) = (frame.select.clone(), frame.hover.clone());
        let picker = mention_picker("mention-picker", self.filter.clone(), vec![MentionSection::new("Files", rows)], frame.selected)
            .label(frame.label)
            .max_rows_height(self.max_rows);
        let picker = if crate::runtime::captures() { picker.at_rest() } else { picker };
        // The pointer moving over a row makes it the selection, so an arrow
        // continues from the row that is lit (the library only reports a
        // real move, so a resting pointer never takes the highlight).
        picker.on_select(move |id, window, cx| select(id, window, cx)).on_hover(move |ix, window, cx| hover(ix, window, cx)).into_any_element()
    }
}

/// The `/` menu's rows, pushed by the session each frame: the commands
/// that start with what was typed, then the skills.
#[derive(Default)]
pub(crate) struct CommandDelegate {
    /// The commands the filter leaves.
    pub(crate) commands: Vec<Command>,
    /// The skills the filter leaves.
    pub(crate) skills: Vec<skills::Skill>,
    /// The session provider's wire id: a skill row reads as this provider
    /// mentions it (docs/90 4.11, `$name` on Codex).
    pub(crate) wire: &'static str,
    /// What has been typed after the `/`.
    pub(crate) filter: String,
    /// The rows' height cap: the room above the composer.
    pub(crate) max_rows: f32,
}

impl PickerDelegate for CommandDelegate {
    type Row = CommandItem;
    type Pick = SharedString;

    fn match_count(&self) -> usize {
        self.commands.len() + self.skills.len()
    }

    fn update_matches(&mut self, query: &str) {
        query.clone_into(&mut self.filter);
    }

    fn match_id(&self, ix: usize) -> Option<SharedString> {
        match self.commands.get(ix) {
            Some(command) => Some(command.slash().into()),
            None => self.skills.get(ix - self.commands.len()).map(|skill| skill.id.clone().into()),
        }
    }

    fn confirm(&self, ix: usize) -> Option<SharedString> {
        self.match_id(ix)
    }

    fn confirm_id(&self, id: &SharedString) -> Option<SharedString> {
        Some(id.clone())
    }

    fn label(&self) -> SharedString {
        "Commands".into()
    }

    fn render_match(&self, ix: usize, _selected: bool) -> CommandItem {
        if let Some(command) = self.commands.get(ix) {
            return CommandItem::new(command.slash(), command.slash(), command.description());
        }
        let skill = &self.skills[ix - self.commands.len()];
        // D64: Only / skills are marked with their mode; the rest wear
        // their scope.
        let tag = if matches!(skill.activation, crate::skills::Activation::UserInvocableOnly) {
            format!("Only /{}", skill.name)
        } else {
            skill.scope().to_owned()
        };
        CommandItem::new(skill.id.clone(), crate::skill_folders::mention(self.wire, skill), skill.summary()).source_tag(tag)
    }

    fn render_picker(&self, mut rows: Vec<CommandItem>, frame: PickerFrame, _window: &mut Window, _cx: &mut Context<CommandPicker>) -> AnyElement {
        let skills = rows.split_off(self.commands.len());
        let sections = [("Commands", rows), ("Skills", skills)]
            .into_iter()
            .filter(|(_, items)| !items.is_empty())
            .map(|(title, items)| CommandSection::new(title, items))
            .collect();
        let (select, hover) = (frame.select.clone(), frame.hover.clone());
        let menu = command_menu("command-menu", format!("/{}", self.filter), sections, frame.selected)
            .label(frame.label)
            .max_rows_height(self.max_rows);
        let menu = if crate::runtime::captures() { menu.at_rest() } else { menu };
        // The pointer moving over a row makes it the selection, so an arrow
        // continues from the row that is lit rather than the last one the
        // keyboard reached (live, 2026-10-16).
        menu.on_select(move |id, window, cx| select(id, window, cx)).on_hover(move |ix, window, cx| hover(ix, window, cx)).into_any_element()
    }
}

impl SessionView {
    /// The open chip menu.
    pub(crate) fn chip_picker(&self, cx: &gpui::App) -> Option<Entity<ChipPicker>> {
        self.own_menu(cx)?;
        self.overlays.read(cx).stack.view_as::<ChipPicker>(crate::overlay_stack::LayerKind::Menu)
    }

    /// The open `@` picker.
    pub(crate) fn mention_picker(&self, cx: &gpui::App) -> Option<Entity<MentionPicker>> {
        self.own_menu(cx)?;
        self.overlays.read(cx).stack.view_as::<MentionPicker>(crate::overlay_stack::LayerKind::Menu)
    }

    /// The open `/` menu.
    pub(crate) fn command_picker(&self, cx: &gpui::App) -> Option<Entity<CommandPicker>> {
        self.own_menu(cx)?;
        self.overlays.read(cx).stack.view_as::<CommandPicker>(crate::overlay_stack::LayerKind::Menu)
    }

    /// Put the open `chip` menu's selection (its check) on row `ix`; any
    /// other menu is left alone.
    pub(super) fn check_chip(&self, chip: Chip, ix: usize, cx: &mut Context<Self>) {
        if let Some(picker) = self.chip_picker(cx).filter(|picker| picker.read(cx).delegate.chip == chip) {
            picker.update(cx, |picker, cx| picker.select(ix, cx));
        }
    }

    /// Whichever of this composer's pickers is open, for the menu keys.
    pub(crate) fn menu_picker(&self, cx: &gpui::App) -> Option<Box<dyn PickerHandle>> {
        if let Some(picker) = self.chip_picker(cx) {
            return Some(Box::new(picker));
        }
        if let Some(picker) = self.mention_picker(cx) {
            return Some(Box::new(picker));
        }
        self.command_picker(cx).map(|picker| Box::new(picker) as Box<dyn PickerHandle>)
    }

    /// Where the open composer menu's selection is.
    #[cfg(test)]
    pub(crate) fn menu_selected(&self, cx: &gpui::App) -> Option<usize> {
        self.menu_picker(cx).map(|picker| picker.selected(cx))
    }

    /// ↑ / ↓ in the open composer menu, wrapping over the rows it has.
    pub fn move_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        if let Some(picker) = self.menu_picker(cx) {
            picker.move_selection(delta, cx);
        }
    }

    /// How many rows the open menu has, which is what the arrow keys wrap
    /// on. An unanswerable catalog still counts its reason row: zero rows
    /// is a failure, not an empty state, and Enter must land somewhere
    /// that acts. The shell's own menus are driven by the window: none here.
    #[cfg(test)]
    pub fn menu_rows(&self, cx: &gpui::App) -> usize {
        self.menu_picker(cx).map_or(0, |picker| picker.match_count(cx))
    }

    /// Enter on the open menu: the highlighted row's pick, acted on here —
    /// the keys reach this inside the view's own update, where the pickers'
    /// hooks (a click's way) would re-enter it.
    pub fn confirm_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(picker) = self.chip_picker(cx) {
            let (chip, pick) = (picker.read(cx).delegate.chip, picker.read(cx).confirmed());
            if let Some(id) = pick {
                self.on_chip_pick(chip, &id, cx);
            }
        } else if let Some(path) = self.mention_picker(cx).and_then(|picker| picker.read(cx).confirmed()) {
            self.insert_mention(&path, window, cx);
        } else if let Some(id) = self.command_picker(cx).and_then(|picker| picker.read(cx).confirmed()) {
            self.select_command(&id, window, cx);
        }
    }

    /// Open `menu` (one of the composer's) drawn by `picker`: closing it
    /// hands the keyboard back to the composer, and its own dismissal (a
    /// press outside) closes it.
    fn open_picker_menu<D: PickerDelegate>(&mut self, menu: Menu, picker: Entity<Picker<D>>, cx: &mut Context<Self>) {
        let composer = self.composer_focus_handle(cx);
        let owner = cx.entity_id();
        let dismissed = cx.subscribe(&picker, |this: &mut Self, _, _: &gpui::DismissEvent, cx| this.close_menu(cx));
        let entry = crate::overlay_stack::Entry::new(crate::overlay_stack::Layer::Menu(menu.of(self.composer.entity_id())))
            .restore_to(composer)
            .owner(owner)
            .view(picker.into())
            .keep(dismissed);
        self.overlays.update(cx, |overlays, cx| overlays.push(entry, cx));
    }

    /// Open `chip`'s menu on `facts`, the selection on `selected` (one past
    /// the last row is "no row": the chip names something the list lacks).
    fn open_chip(&mut self, chip: Chip, facts: ChipFacts, selected: usize, cx: &mut Context<Self>) {
        let pick = cx.listener(move |this: &mut Self, id: &SharedString, _, cx| this.on_chip_pick(chip, id, cx));
        let picker = cx.new(|cx| {
            let mut picker = Picker::new(ChipDelegate { chip, facts }, cx).on_pick(pick);
            picker.select(selected, cx);
            picker
        });
        self.open_picker_menu(Menu::picker(chip.kind()), picker, cx);
    }

    /// Open (or close) one of the chip pickers.
    pub fn toggle_picker(&mut self, kind: MenuKind, cx: &mut Context<Self>) {
        if self.own_menu(cx).is_some_and(|menu| menu.kind == kind) {
            self.close_menu(cx);
            return;
        }
        let chip = match kind {
            MenuKind::Model => {
                self.runtime.update(cx, |rt, cx| rt.load_models(cx));
                Chip::Model
            }
            MenuKind::Effort if self.runtime.read(cx).effort_levels().is_empty() => Chip::Effort,
            MenuKind::Effort => Chip::EffortSlider,
            MenuKind::Mode => Chip::Mode,
            MenuKind::Provider => Chip::Provider,
            _ => return,
        };
        let rt = self.runtime.read(cx);
        let selected = match chip {
            // The check follows the chip, not the catalog's active flag:
            // `model_menu_checked` names the row, or no row.
            Chip::Model => rt.model_menu_checked().unwrap_or(rt.picks.models.len()),
            Chip::Effort | Chip::EffortSlider => rt
                .effort_options()
                .options()
                .and_then(|options| options.iter().position(|option| option.effort == rt.picks.effort))
                .unwrap_or(0),
            Chip::Mode => rt.mode_menu_selection(),
            Chip::Provider => {
                let rows = self.provider_choices(cx);
                rows.iter().position(|row| row.id == rt.provider_choice_id()).unwrap_or(rows.len())
            }
            Chip::Folder => 0,
        };
        let facts = self.chip_facts(chip, cx).unwrap_or_default();
        self.open_chip(chip, facts, selected, cx);
        cx.notify();
    }

    /// What `chip`'s menu lists now. `None` for the folder picker, whose
    /// rows the window pushed when it opened.
    fn chip_facts(&self, chip: Chip, cx: &gpui::App) -> Option<ChipFacts> {
        let rt = self.runtime.read(cx);
        let facts = match chip {
            Chip::Model => ChipFacts { rows: self.model_menu_rows(cx), note: rt.unlisted_model_note().map(SharedString::from), ..ChipFacts::default() },
            Chip::EffortSlider => {
                // D4 (docs/41 §2.10; the owner chose the slider, 2026-10-14):
                // the levels as stops, Default a row under the separator.
                let listed = rt.effort_options();
                let options = listed.options().unwrap_or_default();
                let mut rows: Vec<PickerRow> = options
                    .iter()
                    .filter(|o| o.effort.is_some())
                    .map(|o| PickerRow::new(crate::overlays::effort_row_id(o.effort), crate::overlays::effort_label(o.effort), o.detail.clone()))
                    .collect();
                // The Default row's own detail: the model's default level
                // where the provider names one (muse 1.4.9). A note says
                // more than the base line, and the row has one line: the
                // two joined cut the note off.
                let base = options
                    .iter()
                    .find(|o| o.effort.is_none())
                    .map_or_else(|| crate::overlays::effort_detail(None).to_owned(), |o| o.detail.clone());
                let detail = listed.note().map_or(base, str::to_owned);
                rows.insert(0, PickerRow::new(crate::overlays::effort_row_id(None), crate::overlays::effort_label(None), detail));
                let current = rt.picks.effort.and_then(|e| rt.effort_levels().iter().position(|l| *l == e));
                ChipFacts { rows, current, ..ChipFacts::default() }
            }
            Chip::Effort => {
                // The rows come from the provider for the selected model,
                // never from a constant: a model change re-derives them.
                // With no control the menu carries the typed reason row,
                // the way the model picker does for an empty catalog.
                let listed = rt.effort_options();
                let mut rows: Vec<PickerRow> = listed
                    .options()
                    .unwrap_or_default()
                    .iter()
                    .map(|o| PickerRow::new(crate::overlays::effort_row_id(o.effort), crate::overlays::effort_label(o.effort), o.detail.clone()))
                    .collect();
                if let (true, crate::overlays::EffortOptions::Unavailable(reason)) = (rows.is_empty(), &listed) {
                    rows.push(PickerRow::new(crate::overlays::EFFORT_UNAVAILABLE_ROW.to_owned(), "Effort unavailable".to_owned(), reason.clone()));
                }
                // The off-catalog note rides the Default row's muted detail
                // line: the rows stay the levels, and the note explains
                // whose validation they carry.
                if let (Some(note), Some(first)) = (listed.note(), rows.first_mut()) {
                    *first = PickerRow::new(crate::overlays::effort_row_id(None), crate::overlays::effort_label(None), note.to_owned());
                }
                ChipFacts { rows, ..ChipFacts::default() }
            }
            Chip::Mode => {
                // The session provider's own modes, in its words: the
                // registry's declaration, never a fixed list.
                let rows = match rt.agent_modes() {
                    Some(modes) => modes.available.into_iter().map(|mode| PickerRow::new(mode.id, mode.name, "")).collect(),
                    None => rt
                        .provider_kind()
                        .descriptor()
                        .modes
                        .iter()
                        .map(|declared| {
                            // An unavailable mode says why on its detail
                            // line; the pick restates it rather than
                            // switching.
                            let detail = rt.mode_unavailable(declared.id).unwrap_or_else(|| declared.description.to_owned());
                            PickerRow::new(format!("{:?}", declared.id), declared.label, detail)
                        })
                        .collect(),
                };
                ChipFacts { rows, ..ChipFacts::default() }
            }
            Chip::Provider => {
                // A started session hands its conversation off to the
                // selected provider.
                let title = if rt.has_turns() { "Continue in…" } else { "Provider" };
                ChipFacts { rows: provider_picker_rows(self.provider_choices(cx)), title: Some(title.into()), ..ChipFacts::default() }
            }
            Chip::Folder => return None,
        };
        Some(facts)
    }

    /// The open chip menu, its rows pushed in (it draws right after, in this
    /// same frame), with the chip it hangs from.
    pub(super) fn render_pickers(&self, cx: &mut Context<Self>) -> Vec<(ComposerChipAnchor, AnyElement)> {
        let Some(picker) = self.chip_picker(cx) else { return Vec::new() };
        let chip = picker.read(cx).delegate.chip;
        if let Some(facts) = self.chip_facts(chip, cx) {
            picker.update(cx, |picker, cx| picker.push_facts(cx, |delegate| delegate.facts = facts));
        }
        vec![(chip.anchor(), picker.into_any_element())]
    }

    /// A chip-menu pick: the row's id, mapped onto the chip's work.
    fn on_chip_pick(&mut self, chip: Chip, id: &SharedString, cx: &mut Context<Self>) {
        match chip {
            Chip::Model => self.on_model_pick(id, cx),
            Chip::EffortSlider if id.as_ref() == SLIDER_CLOSE => self.close_menu(cx),
            Chip::EffortSlider if id.as_ref() == crate::overlays::effort_row_id(None) => self.pick_effort(None, cx),
            // A stop: the level, live; the menu stays open.
            Chip::EffortSlider => {
                if let Some(effort) = self.runtime.read(cx).effort_levels().into_iter().find(|e| crate::overlays::effort_row_id(Some(*e)) == id.as_ref()) {
                    self.runtime.update(cx, |rt, cx| rt.set_effort(Some(effort), cx));
                }
            }
            Chip::Effort if id.as_ref() == crate::overlays::EFFORT_UNAVAILABLE_ROW => {
                // The reason row: restates why there is no control, then
                // closes. Every row acts on click; none goes dead.
                if let crate::overlays::EffortOptions::Unavailable(reason) = self.runtime.read(cx).effort_options() {
                    self.toast("Effort unavailable", reason, cx);
                }
                self.close_menu(cx);
            }
            Chip::Effort => {
                let effort = self.runtime.read(cx).effort_options().options().and_then(|options| {
                    options.iter().find(|o| crate::overlays::effort_row_id(o.effort) == id.as_ref()).map(|o| o.effort)
                });
                if let Some(effort) = effort {
                    self.pick_effort(effort, cx);
                }
            }
            Chip::Mode if self.runtime.read(cx).agent_modes().is_some() => self.pick_agent_mode(id.to_string(), cx),
            Chip::Mode => {
                let mode = self.runtime.read(cx).modes().into_iter().find(|m| format!("{m:?}") == id.as_ref());
                if let Some(mode) = mode {
                    self.pick_mode(mode, cx);
                }
            }
            Chip::Provider => self.pick_provider(id.as_ref(), cx),
            Chip::Folder => {
                if let Some(pick) = FolderPick::from_row(id) {
                    self.close_menu(cx);
                    cx.emit(SessionEvent::FolderPicked { pick });
                }
            }
        }
    }

    /// Open the new-session row's folder picker on `rows` (the window
    /// lists them: the projects, the draft's first, then "Choose a
    /// folder…"), the selection on the first. A pick goes up to the window,
    /// which moves the draft.
    pub(crate) fn open_folder_picker(&mut self, rows: Vec<PickerRow>, cx: &mut Context<Self>) {
        self.open_chip(Chip::Folder, ChipFacts { rows, ..ChipFacts::default() }, 0, cx);
    }

    /// Whether the open menu is the folder picker.
    fn folder_open(&self, cx: &gpui::App) -> bool {
        self.own_menu(cx).is_some_and(|menu| menu.kind == MenuKind::Folder)
    }

    /// The folder control: closes its picker when open, else asks the
    /// window for the rows (it owns the projects).
    pub(crate) fn toggle_folder_picker(&mut self, cx: &mut Context<Self>) {
        if self.folder_open(cx) {
            self.close_menu(cx);
        } else if self.runtime.read(cx).new_row().is_some() && !self.runtime.read(cx).is_moving() {
            cx.emit(SessionEvent::FolderMenu);
        }
    }

    #[cfg(feature = "probe")]
    /// `folder`: open the new-session row's folder picker. Fails when the
    /// session shows no row, the draft is moving, or the picker is open.
    pub(crate) fn step_folder(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if self.runtime.read(cx).new_row().is_none() {
            return Err("the open session shows no new-session row".into());
        }
        if self.runtime.read(cx).is_moving() {
            return Err("the draft is already moving".into());
        }
        if self.folder_open(cx) {
            return Err("the folder picker is already open".into());
        }
        cx.emit(SessionEvent::FolderMenu);
        Ok(())
    }

    /// Open the caret menu of `kind` (`/` or `@`) for the token at byte
    /// `at`, narrowed to `filter`.
    pub(super) fn open_caret_picker(&mut self, kind: MenuKind, at: usize, filter: &str, cx: &mut Context<Self>) {
        let menu = Menu::caret(kind, at);
        if kind == MenuKind::Mention {
            let pick = cx.listener(|this: &mut Self, path: &String, window, cx| this.insert_mention(path, window, cx));
            let picker = cx.new(|cx| Picker::new(MentionDelegate::default(), cx).on_pick(pick));
            picker.update(cx, |picker, cx| picker.set_query(filter, cx));
            self.open_picker_menu(menu, picker, cx);
        } else {
            let pick = cx.listener(|this: &mut Self, id: &SharedString, window, cx| this.select_command(id, window, cx));
            let picker = cx.new(|cx| Picker::new(CommandDelegate::default(), cx).on_pick(pick));
            picker.update(cx, |picker, cx| picker.set_query(filter, cx));
            self.open_picker_menu(menu, picker, cx);
        }
    }

    /// An `@` pick: the path, in place of the token.
    fn insert_mention(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.replace_token(&format!("@{path} "), window, cx);
    }

    /// Push the open `/` or `@` menu's rows for its query — on every draft
    /// change, so a ↩ in the same tick picks from them, and each frame it
    /// draws (`max_rows`, with the skills and files that landed since) —
    /// and hand back the picker to draw. `None` when no caret menu is open,
    /// or its query leaves no row: then it draws nothing.
    pub(super) fn push_caret_rows(&self, max_rows: Option<f32>, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some(picker) = self.command_picker(cx) {
            let (commands, skills) = self.command_rows(&picker.read(cx).query(cx), cx);
            let empty = commands.is_empty() && skills.is_empty();
            let wire = self.runtime.read(cx).provider_kind().as_str();
            picker.update(cx, |picker, cx| {
                picker.push_facts(cx, |delegate| {
                    (delegate.commands, delegate.skills, delegate.wire) = (commands, skills, wire);
                    delegate.max_rows = max_rows.unwrap_or(delegate.max_rows);
                })
            });
            return (!empty).then(|| picker.into_any_element());
        }
        let picker = self.mention_picker(cx)?;
        let paths = self.mention_rows(&picker.read(cx).query(cx), cx);
        let empty = paths.is_empty();
        picker.update(cx, |picker, cx| {
            picker.push_facts(cx, |delegate| {
                delegate.paths = paths;
                delegate.max_rows = max_rows.unwrap_or(delegate.max_rows);
            })
        });
        (!empty).then(|| picker.into_any_element())
    }

    /// A model-picker pick: the model (the reason row restates why there is
    /// no catalog, then closes), or a model and its level in one press.
    fn on_model_pick(&mut self, id: &SharedString, cx: &mut Context<Self>) {
        if id.as_ref() == MODEL_UNAVAILABLE_ROW {
            if let Some(reason) = self.runtime.read(cx).picks.models_error.clone() {
                self.toast("Models unavailable", reason, cx);
            }
            self.close_menu(cx);
            return;
        }
        let id = id.to_string();
        self.pick_model(&id, cx);
    }
}

/// The provider menu's rows: each provider's mark, name and detail.
pub(super) fn provider_picker_rows(rows: Vec<super::composer::ProviderRow>) -> Vec<PickerRow> {
    rows.into_iter().map(|row| {
        let mark = if row.id.starts_with("acp:") {
            Some(ProviderId::Acp.icon())
        } else {
            ProviderId::parse_known(&row.id).map(|id| id.icon())
        };
        let row = PickerRow::new(row.id, row.label, row.detail);
        match mark {
            Some(mark) => row.mark(mark),
            None => row,
        }
    }).collect()
}

#[cfg(test)]
mod tests;

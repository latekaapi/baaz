//! "Add skills from a link" (docs/90 4.4): the Skills page's link sheet, the
//! preview of what the link holds, and the agent's `skills_add`, which opens
//! the same sheet and waits for the person. Reading and installing are
//! [`baaz_core::skill_packs`]; nothing is written before a tick.

use std::path::PathBuf;
use std::sync::Arc;

use aui::data::button;
use aui::skills::{format_tokens, import_preview, ImportPreviewIntent, ImportRow, ImportStatus as LibraryImportStatus};
use aui_tokens::{scale, ActiveAui as _, AuiStyled as _, TextRole};
use baaz_core::skill_packs::{self, Pack};
use baaz_core::skills::ImportStatus;
use gpui::{div, prelude::*, px, AnyElement, Context, SharedString, Window};
use gpui_kit::component::input::Textarea;
use gpui_kit::base::{h_flex, v_flex};
use serde_json::{json, Value};

use crate::app::Harness;
use crate::skills_page::{SkillsDialog, SkillsPage};
use crate::terminal::service::PaneCall;
use crate::wire::WireCall as _;

/// The sheet's title and the menu row's words.
pub(crate) const TITLE: &str = "Add skills from a link";

/// The link sheet: the link being read, or what it holds and what is ticked.
#[derive(Clone, Debug)]
pub enum LinkSheet {
    /// Waiting for a link (in [`SkillsPage::link`]).
    Ask {
        /// The link is being read.
        reading: bool,
        /// Why the last one could not be.
        error: Option<String>,
    },
    /// What the link holds.
    Pick {
        /// The pack, in its temporary copy until the sheet closes.
        pack: Arc<Pack>,
        /// The names ticked.
        ticked: Vec<String>,
    },
}

/// An agent's `skills_add` waiting on the sheet: however the sheet goes, it
/// is answered once.
pub(crate) struct LinkAsk {
    call: Option<PaneCall>,
    /// The page was opened for the ask, so it closes with it.
    pub(crate) opened_page: bool,
}

impl LinkAsk {
    fn answer(mut self, outcome: Result<Value, String>) {
        if let Some(call) = self.call.take() {
            call.answer(outcome);
        }
    }
}

impl Drop for LinkAsk {
    fn drop(&mut self) {
        if let Some(call) = self.call.take() {
            call.answer(Ok(json!({"declined": true, "note": "the person closed the sheet; no skill was added"})));
        }
    }
}

/// The person's home, Baaz's state and the Trash. A run on redirected state
/// (a capture, the check build, a test) keeps all three inside it: it never
/// writes the person's `~/.agents`.
fn places() -> (PathBuf, PathBuf, PathBuf) {
    let state = crate::store::support_dir();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    match home {
        Some(home) if !cfg!(test) && !crate::runtime::state_isolated() => (home, state, baaz_core::skills::trash_dir()),
        _ => (state.join("home"), state.clone(), state.join("trash")),
    }
}

/// The packs the Add menu offers Update for.
pub(crate) fn update_rows() -> Vec<skill_packs::Pin> {
    let (home, state, _) = places();
    skill_packs::packs(&state, &home)
}

/// One skill of the pack as the preview's row: what it may do before what
/// it says, since the line is cut at the end.
fn library_row(skill: &skill_packs::PackSkill, ticked: bool) -> ImportRow {
    let licence = if skill.licence.is_empty() { "No licence named" } else { skill.licence.as_str() };
    let scripts = match skill.scripts {
        0 => String::new(),
        1 => " · 1 script".to_owned(),
        n => format!(" · {n} scripts"),
    };
    let words = if skill.description.trim().is_empty() { "No description." } else { skill.description.trim() };
    let status = match skill.status {
        ImportStatus::New => LibraryImportStatus::New,
        ImportStatus::Replaces => LibraryImportStatus::Replaces,
        ImportStatus::Installed => LibraryImportStatus::Installed,
    };
    let line = match status {
        // Its box is dead: the line says why (F-221).
        LibraryImportStatus::Installed => "Already in your skills, the same as here.".to_owned(),
        _ => format!("{licence}{scripts} · {words}"),
    };
    let row = ImportRow::new(skill.name.clone(), skill.name.clone(), line, status, format_tokens(skill.tokens), skill.tokens).excerpt(skill.first_lines.clone());
    if ticked { row } else { row.unchecked() }
}

impl SkillsPage {
    /// Open the sheet, empty.
    pub(crate) fn open_link_sheet(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.set_add_menu(false, cx);
        self.link.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.set_dialog(SkillsDialog::Link(LinkSheet::Ask { reading: false, error: None }), cx);
        window.focus(&gpui::Focusable::focus_handle(self.link.read(cx), cx), cx);
    }

    /// Enter in the link field is Continue.
    pub(crate) fn read_typed_link(&mut self, cx: &mut Context<Self>) {
        let link = self.link.read(cx).value().trim().to_owned();
        if !link.is_empty() && matches!(self.dialog, SkillsDialog::Link(LinkSheet::Ask { reading: false, .. })) {
            self.read_link(link, cx);
        }
    }

    /// Read `link` and show what it holds: the sheet's Continue, a pack's
    /// Update, an agent's `skills_add`.
    pub(crate) fn read_link(&mut self, link: String, cx: &mut Context<Self>) {
        self.set_add_menu(false, cx);
        self.set_dialog(SkillsDialog::Link(LinkSheet::Ask { reading: true, error: None }), cx);
        self.wire_call(
            cx,
            move || skill_packs::read(&link, &places().0),
            |this, read, cx| {
                // Closed while it read: nothing to show, and nobody asks.
                if !matches!(this.dialog, SkillsDialog::Link(LinkSheet::Ask { reading: true, .. })) {
                    return;
                }
                let sheet = match read {
                    Ok(pack) => {
                        let ticked = pack.skills.iter().filter(|skill| skill.status != ImportStatus::Installed).map(|skill| skill.name.clone()).collect();
                        LinkSheet::Pick { pack: Arc::new(pack), ticked }
                    }
                    Err(why) => {
                        if let Some(ask) = this.link_ask.take() {
                            ask.answer(Err(why.clone()));
                        }
                        LinkSheet::Ask { reading: false, error: Some(why) }
                    }
                };
                this.set_dialog(SkillsDialog::Link(sheet), cx);
            },
        );
    }

    /// Tick or untick one skill; one already there has no tick.
    pub(crate) fn toggle_link_skill(&mut self, name: &str, cx: &mut Context<Self>) {
        let SkillsDialog::Link(LinkSheet::Pick { pack, ticked }) = &self.dialog else { return };
        if !pack.skills.iter().any(|skill| skill.name == name && skill.status != ImportStatus::Installed) {
            return;
        }
        let mut ticked = ticked.clone();
        match ticked.iter().position(|held| held == name) {
            Some(at) => drop(ticked.remove(at)),
            None => ticked.push(name.to_owned()),
        }
        let pack = pack.clone();
        self.set_dialog(SkillsDialog::Link(LinkSheet::Pick { pack, ticked }), cx);
    }

    /// Add the ticked skills. `Err` when nothing is ticked.
    pub(crate) fn add_ticked(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let SkillsDialog::Link(LinkSheet::Pick { pack, ticked }) = &self.dialog else { return Err("no link is open".into()) };
        if ticked.is_empty() {
            return Err("no skill is ticked".into());
        }
        let (pack, ticked) = (pack.clone(), ticked.clone());
        // The ask outlives the sheet: it is answered by what landed.
        let ask = self.link_ask.take();
        self.set_dialog(SkillsDialog::Closed, cx);
        self.wire_call(
            cx,
            move || {
                let (home, state, trash) = places();
                skill_packs::install(&pack, &ticked, &home, &state, &trash)
            },
            move |this, landed, cx| {
                let opened_page = ask.as_ref().is_some_and(|ask| ask.opened_page);
                if let Some(ask) = ask {
                    ask.answer(landed.clone().map(|names| json!({"added": names, "where": "~/.agents/skills", "note": "every agent's new sessions see them"})));
                }
                match landed {
                    Ok(names) => {
                        this.overlays.update(cx, |overlays, cx| overlays.toast("Skills added", format!("{} in ~/.agents/skills. New sessions see them.", names.join(", ")), cx));
                        if opened_page {
                            this.leave(cx);
                        } else {
                            this.relist_skills(cx);
                        }
                    }
                    Err(why) => this.land_failure("Skills were not added", why, cx),
                }
            },
        );
        Ok(())
    }

    /// The sheet, as [`SkillsPage::render_skills_dialog`] draws it.
    pub(crate) fn render_link_sheet(&mut self, sheet: LinkSheet, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        match sheet {
            LinkSheet::Ask { reading, error } => self.render_link_ask(reading, error, window, cx),
            LinkSheet::Pick { pack, ticked } => self.render_link_pick(&pack, &ticked, cx),
        }
    }

    fn render_link_ask(&mut self, reading: bool, error: Option<String>, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let cancel = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.close_skills_dialog(cx));
        let read = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.read_typed_link(cx));
        let hint = if reading { "Reading the skills in it…" } else { "A git repository, a GitHub folder, owner/repo, or a folder on this Mac. You choose what is added next." };
        let mut card = v_flex()
            .w_full()
            .gap(px(scale::SP_3))
            .child(div().flex_none().text_role(TextRole::Title, cx).text_color(p.ink).child(TITLE))
            .child(
                aui::data::field_frame("skills-link-field", &self.link, window, cx).flex_none().w_full().child(
                    Textarea::new(&self.link)
                        .appearance(false)
                        .bordered(false)
                        .role_size(TextRole::Body, cx)
                        .h_auto()
                        .whitespace_nowrap()
                        .into_any_element(),
                ),
            )
            .child(div().flex_none().w_full().ui(TextRole::Caption, cx).text_color(p.fg_muted).child(hint));
        if let Some(error) = error {
            card = card.child(div().flex_none().w_full().ui(TextRole::Body, cx).text_color(p.warning).child(error));
        }
        let mut go = button("skills-link-read", "Continue").primary().accessibility_label("Read the link");
        go = if reading { go.disabled(true) } else { go.on_click(read) };
        card = card.child(
            h_flex()
                .flex_none()
                .w_full()
                .justify_end()
                .gap(px(scale::SP_2))
                .child(button("skills-link-cancel", "Cancel").accessibility_label("Cancel adding skills").on_click(cancel))
                .child(go),
        );
        self.dialog_shell(TITLE, card.into_any_element(), cx)
    }

    fn render_link_pick(&mut self, pack: &Pack, ticked: &[String], cx: &mut Context<Self>) -> AnyElement {
        let rows: Vec<ImportRow> = pack.skills.iter().map(|skill| library_row(skill, ticked.contains(&skill.name))).collect();
        let found = if rows.len() == 1 { "1 skill".to_owned() } else { format!("{} skills", rows.len()) };
        let mut subtitle = format!("{found} in {}", pack.label);
        if !pack.commit.is_empty() {
            subtitle.push_str(&format!(" at {}", &pack.commit[..pack.commit.len().min(7)]));
        }
        if !pack.skipped.is_empty() {
            subtitle.push_str(&format!(" · left out: {}", pack.skipped.join(", ")));
        }
        let toggle = cx.listener(|this: &mut Self, id: &SharedString, _, cx| this.toggle_link_skill(id, cx));
        let cancel = cx.listener(|this: &mut Self, _: &ImportPreviewIntent, _, cx| this.close_skills_dialog(cx));
        let add = cx.listener(|this: &mut Self, _: &ImportPreviewIntent, _, cx| {
            // The button is dead with nothing ticked.
            let _ = this.add_ticked(cx);
        });
        let count = ticked.len();
        let mut preview = import_preview("skills-link-pick", TITLE)
            .subtitle(subtitle)
            .summary(format!("Copied to ~/.agents/skills, which every agent reads. {}", crate::skills_page::import_summary_text(&rows)))
            .hint("Nothing in the link is run.")
            .primary_label(match count {
                0 => "Add".to_owned(),
                1 => "Add 1 skill".to_owned(),
                n => format!("Add {n} skills"),
            });
        for row in rows {
            preview = preview.row(row);
        }
        preview
            .on_intent(move |intent, window, cx| match intent {
                ImportPreviewIntent::ToggleRow(id) => toggle(&id, window, cx),
                ImportPreviewIntent::Cancel => cancel(&intent, window, cx),
                ImportPreviewIntent::Import => add(&intent, window, cx),
            })
            .into_any_element()
    }
}

impl Harness {
    /// `skills_add {source}`: the agent's way to the same sheet. It opens for
    /// the person and the call waits on them; only for the session they are
    /// looking at, so another one never takes the screen.
    pub(crate) fn skills_add_call(&mut self, call: PaneCall, cx: &mut Context<Self>) {
        let source = call.params.get("source").and_then(Value::as_str).map(str::trim).unwrap_or_default().to_owned();
        match skill_packs::PackSource::parse(&source, &places().0) {
            Err(why) => return call.answer(Err(why)),
            // docs/90 12.5: an agent names no folder on this Mac; the person
            // may, in the same sheet.
            Ok(from) if !from.from_web() => {
                return call.answer(Err(format!(
                    "skills_add takes a link on the web (https://…, git@host:owner/repo, owner/repo), not a folder on this Mac. If the person wants {source}, they can add it: Skills › Add skill › {TITLE}"
                )))
            }
            Ok(_) => {}
        }
        self.open_link_ask(call, source, cx);
    }

    /// The sheet for a `source` already checked; the call waits on it.
    pub(crate) fn open_link_ask(&mut self, call: PaneCall, source: String, cx: &mut Context<Self>) {
        let browsing = <crate::layout::Layout as crate::layout::LayoutGlobal>::get(cx).mode == crate::layout::Mode::Browse;
        if browsing || self.session_in_front(cx).as_deref() != Some(call.session.as_str()) {
            return call.answer(Err(format!("the person is looking at something else, so the sheet was not opened. Ask them to add it themselves: Skills › Add skill › {TITLE}, with {source}")));
        }
        let busy = self.skills_page.read(cx).link_ask.is_some();
        if busy {
            return call.answer(Err("another link is already waiting for the person".into()));
        }
        let opened_page = !self.skills_open(cx);
        if opened_page {
            self.open_skills(cx);
        }
        self.with_skills_page(cx, |page, cx| {
            page.link_ask = Some(LinkAsk { call: Some(call), opened_page });
            page.read_link(source, cx);
        });
    }
}

#[cfg(feature = "probe")]
/// What the `skills:link` capture draws: a pack's sheet, read from nothing.
pub(crate) fn fixture_sheet() -> LinkSheet {
    let skill = |name: &str, description: &str, licence: &str, scripts: usize, tokens: u32, status: ImportStatus, first_lines: &str| skill_packs::PackSkill {
        name: name.into(),
        description: description.into(),
        licence: licence.into(),
        scripts,
        tokens,
        first_lines: first_lines.into(),
        dir: PathBuf::new(),
        status,
    };
    let skills = vec![
        skill("changelog", "Write the changelog entry for what changed since the last tag.", "MIT", 0, 420, ImportStatus::New, "# Changelog\nRead every commit since the last tag and group the changes by what a person would notice, then write one line for each of them.\nNever mention internal refactors."),
        skill("release-notes", "Turn merged pull requests into release notes people can read.", "MIT", 2, 980, ImportStatus::Replaces, "Run scripts/collect.sh first.\nGroup the pull requests by label."),
        skill("review-pr", "Review a pull request against the project's own rules.", "Apache 2.0", 0, 1310, ImportStatus::Installed, "# Reviewing"),
        skill("spellcheck", "", "", 1, 160, ImportStatus::New, ""),
    ];
    let pack = Pack::listed("acme/skills", "acme/skills", "4f2c9ab0d1e2", skills, vec!["hooks".into(), "MCP servers".into()]);
    LinkSheet::Pick { pack: Arc::new(pack), ticked: vec!["changelog".into(), "release-notes".into()] }
}

#[cfg(all(test, feature = "probe"))]
mod tests {
    /// docs/90 12.5: the sheet's row says what the skill tells an agent, in
    /// the skill's own words.
    #[test]
    fn a_row_shows_the_skills_first_lines() {
        let super::LinkSheet::Pick { pack, .. } = super::fixture_sheet() else { panic!("a listed pack") };
        let row = super::library_row(&pack.skills[1], true);
        assert_eq!(row.excerpt.as_ref(), "Run scripts/collect.sh first.\nGroup the pull requests by label.");
    }
}

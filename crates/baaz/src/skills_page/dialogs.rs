//! The Skills page's menus and dialogs: Add, New, install preview, import and remove.
use super::*;

impl SkillsPage {
    /// The "Add skill ▾" menu (A1): the library two-line rows in order —
    /// New skill…, Install from folder…, Import from Claude Code / Codex
    /// with their "N new · M already here" trails ([`import_trail`]), Ask Muse to write one. It floats in the
    /// popover layer, right-aligned under the header — never in the page
    /// column, so opening it cannot move the page's layout. Every row
    /// carries its menu role and label from the library component.
    pub(super) fn render_add_menu(&self, column_max: f32, column_pad: f32, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn render_skills_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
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
    pub(super) fn render_new_dialog(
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
    pub(super) fn render_install_preview(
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
    pub(super) fn render_import_dialog(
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
    pub(super) fn render_remove_dialog(&mut self, cx: &mut Context<Self>, headline: String, detail: String) -> AnyElement {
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
}

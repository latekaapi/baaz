//! The Skills page's detail pane: a skill's SKILL.md and an overridden skill's note.
use super::*;

impl SkillsPage {
    /// The detail pane for the selection: a live skill, or a dimmed loser.
    pub(super) fn render_skill_detail(&self, _window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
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
    pub(super) fn render_overridden_detail(&self, name: &str, cx: &mut Context<Self>) -> AnyElement {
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
}

/// The SKILL.md frontmatter as a small header over the rendered body
/// (docs/95 3.7): `name` and `description`, Caption, in a 1 px well.
pub(super) fn skill_md_header(name: &str, description: &str, cx: &App) -> AnyElement {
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

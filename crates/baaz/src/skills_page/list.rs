//! The Skills page's list: the page frame, each folder's skills, a skill's row and the empty state.
use super::*;

impl SkillsPage {
    /// The page: header, provider line, banner, meter, filter, list and
    /// detail. Every interactive element carries an accessibility role and
    /// a human label.
    pub(super) fn render_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn own_switch(&self, skill: &baaz_core::skill_catalog::CatalogSkill) -> Option<&skills::Skill> {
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
    pub(super) fn render_folder_skills(&self, cx: &mut Context<Self>) -> AnyElement {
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

    /// One live row: name, chips, description, tokens, mode chip, switch.
    pub(super) fn render_skill_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn render_overridden_row(&self, index: usize, cx: &mut Context<Self>) -> AnyElement {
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

    /// The empty list: the search miss, or the empty-project state (D56).
    pub(super) fn render_skills_empty(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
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

/// The 1 px `line` between two skill rows, inset like the rows' text.
pub(super) fn skills_row_rule(cx: &App) -> AnyElement {
    div().mx(px(SKILLS_ROW_INSET)).h(px(1.0)).flex_none().bg(cx.aui().colors.line).into_any_element()
}

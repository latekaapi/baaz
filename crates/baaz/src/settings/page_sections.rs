use super::*;

impl SettingsPage {
    /// Git & worktrees: the branch prefix a session's
    /// worktree branch starts with as a one-line field, where
    /// the per-project worktree default lives, and archiving a session when
    /// its pull request merges. Moved here from General.
    pub(super) fn settings_git_page(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let field = aui::data::field_frame("settings-branch-prefix", &self.branch_prefix, window, cx)
            .flex_none()
            .w(px(SHORTCUT_SEARCH_W))
            .role(gpui::Role::TextInput)
            .aria_label("Worktree branch prefix")
            .child(
                gpui_kit::component::input::Textarea::new(&self.branch_prefix)
                    .appearance(false)
                    .bordered(false)
                    .role_size(TextRole::Body, cx)
                    .h_auto()
                    .whitespace_nowrap()
                    .into_any_element(),
            );
        let prefix = div().debug_selector(|| "settings-branch-prefix-row".into()).child(
            settings_row("Branch prefix")
                .description("A session in its own worktree works on a new branch named with this prefix.")
                .control(field),
        );
        let pull_requests = vec![self.settings_switch_row(
            "archive_on_merge",
            ARCHIVE_ON_MERGE_LABEL,
            ARCHIVE_ON_MERGE_DETAIL,
            crate::layout::Layout::get(cx).archive_on_merge,
            cx,
        )];
        settings_sections_stack()
            .child(
                section("Worktrees")
                    .rows(vec![prefix.into_any_element()])
                    .note("Whether a project's new sessions start in their own worktree is set per project, from its ⋯ menu in the sidebar."),
            )
            .child(self.settings_group("Pull requests", pull_requests, cx))
            .into_any_element()
    }

    /// General: the three model-spending switches under "Model
    /// housekeeping", the transcript's fold and where files open. The
    /// worktree and pull-request rows live on Git & worktrees (8.8), so the
    /// page fits the window without scrolling.
    pub(super) fn settings_general_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = vec![
            self.settings_switch_row(
                "auto_title",
                "Name sessions automatically",
                "Each of these spends one short call on the cheapest model. Naming runs after a session's first message.",
                crate::layout::Layout::get(cx).auto_title,
                cx,
            ),
            self.settings_switch_row(
                "auto_summary",
                "Summarise sessions in the sidebar",
                "Show the last request beside the last reply; rewrite poor ones.",
                crate::layout::Layout::get(cx).auto_summary,
                cx,
            ),
            self.settings_switch_row(
                "handoff_model_summary",
                "Summarise when a session continues in another provider",
                "A cheap model writes the summary the next provider reads (one short turn).",
                crate::layout::Layout::get(cx).handoff_model_summary,
                cx,
            ),
        ];
        let transcript = vec![self.settings_switch_row(
            "fold_finished_turns",
            "Fold finished turns",
            "When a turn ends, its tool calls and in-between notes fold into one \"Worked for …\" row above the answer.",
            crate::layout::Layout::get(cx).fold_finished_turns,
            cx,
        )];
        settings_sections_stack()
            .child(self.settings_group("Model housekeeping", rows, cx))
            .child(self.settings_group("Transcript", transcript, cx))
            .child(self.settings_editor_group(cx))
            .into_any_element()
    }

    /// Appearance: the theme (task 2.9), text size and density (task 2.10,
    /// through `TextRole` and `Metrics`), and the sidebar's summary line
    /// (moved here from Sidebar: it changes how the list looks, not what
    /// it holds).
    pub(super) fn settings_appearance_page(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::layout::{DensityPref, TextSizePref, ThemePref};
        let active = ThemePref::ALL.iter().position(|pref| *pref == crate::layout::Layout::get(cx).theme).unwrap_or(0);
        let set = cx.listener(|_: &mut Self, index: &usize, _, cx| {
            if let Some(pref) = ThemePref::ALL.get(*index) {
                cx.emit(SettingsEvent::Theme(*pref));
            }
        });
        let theme = settings_row("Theme")
            .description("System follows macOS as it switches between light and dark.")
            .control(
                div().debug_selector(|| "settings-theme".into()).child(
                    segmented("settings-theme", ThemePref::ALL.iter().map(|pref| SharedString::from(pref.label())).collect(), active)
                        .accessibility_label("Theme")
                        .on_select(move |index, window, cx| set(&index, window, cx)),
                ),
            )
            .into_any_element();
        let size_active = TextSizePref::ALL.iter().position(|pref| *pref == crate::layout::Layout::get(cx).text_size).unwrap_or(0);
        let set_size = cx.listener(|_: &mut Self, index: &usize, _, cx| {
            if let Some(pref) = TextSizePref::ALL.get(*index) {
                cx.emit(SettingsEvent::TextSize(*pref));
            }
        });
        let text_size = settings_row("Text size")
            .description("Large sets every piece of text one step up.")
            .control(
                div().debug_selector(|| "settings-text-size".into()).child(
                    segmented("settings-text-size", TextSizePref::ALL.iter().map(|pref| SharedString::from(pref.label())).collect(), size_active)
                        .accessibility_label("Text size")
                        .on_select(move |index, window, cx| set_size(&index, window, cx)),
                ),
            )
            .into_any_element();
        let density_active = DensityPref::ALL.iter().position(|pref| *pref == crate::layout::Layout::get(cx).density).unwrap_or(0);
        let set_density = cx.listener(|_: &mut Self, index: &usize, _, cx| {
            if let Some(pref) = DensityPref::ALL.get(*index) {
                cx.emit(SettingsEvent::Density(*pref));
            }
        });
        let density = settings_row("Density")
            .description("Compact uses smaller text and shorter rows.")
            .control(
                div().debug_selector(|| "settings-density".into()).child(
                    segmented("settings-density", DensityPref::ALL.iter().map(|pref| SharedString::from(pref.label())).collect(), density_active)
                        .accessibility_label("Density")
                        .on_select(move |index, window, cx| set_density(&index, window, cx)),
                ),
            )
            .into_any_element();
        let summary = self.settings_switch_row(
            "summary_line",
            SUMMARY_LINE_LABEL,
            SUMMARY_LINE_DETAIL,
            crate::layout::Layout::get(cx).summary_line,
            cx,
        );
        settings_sections_stack()
            .child(self.settings_group("Window", vec![theme, text_size, density], cx))
            .child(self.settings_group("Sidebar", vec![summary], cx))
            .into_any_element()
    }



    /// General › Files: "Open files in" — Default app plus
    /// each editor found in `/Applications` and `~/Applications`, as a chip
    /// whose menu lists them. The file preview's open button, a Changes
    /// row's and the session ⋯ menu's "Open project in …" all follow it.
    fn settings_editor_group(&self, cx: &mut Context<Self>) -> AnyElement {
        use aui::composer::{model_menu, PickerRow};
        let p = cx.aui().colors;
        let open = self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::EditorMenu);
        let label = crate::open_in::choice_label(cx);
        let chip = button("settings-open-in", label.clone())
            .trailing(aui_icons::icon(IconName::ChevronDown).size(px(scale::ICON_SM)).color(p.fg_muted))
            .menu_open(open)
            .accessibility_label(format!("Open files in, {label}. Change"))
            .on_click(cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                let open = !this.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::EditorMenu);
                this.set_menu(crate::overlay_stack::Layer::EditorMenu, open, cx);
            }));
        let mut anchor = div().relative().flex_none().child(div().debug_selector(|| "settings-open-in".into()).child(chip));
        if open {
            let found = crate::open_in::detected();
            let mut rows = vec![PickerRow::new(baaz_core::editors::DEFAULT_APP, "Default app", "macOS picks by file type")];
            rows.extend(found.iter().map(|f| PickerRow::new(f.editor.id, f.editor.name, f.app.to_string_lossy().into_owned())));
            let selected = crate::open_in::chosen(cx)
                .and_then(|c| found.iter().position(|f| f.editor.id == c.editor.id))
                .map_or(0, |i| i + 1);
            let pick = cx.entity().downgrade();
            let close = pick.clone();
            anchor = anchor.child(
                model_menu("settings-open-in-menu", rows, selected, true)
                    .align_end(true)
                    .drop_down(true)
                    .title("Open files in")
                    .on_pick(move |row, _, cx| {
                        let id = row.to_string();
                        let _ = pick.update(cx, |this, cx| {
                            crate::layout::Layout::stage(cx, |layout| {
                                layout.open_in = (id != baaz_core::editors::DEFAULT_APP).then_some(id);
                            });
                            this.set_menu(crate::overlay_stack::Layer::EditorMenu, false, cx);
                            crate::layout::Layout::save(cx);
                        });
                    })
                    .on_close(move |_, cx| {
                        let _ = close.update(cx, |this, cx| {
                            this.set_menu(crate::overlay_stack::Layer::EditorMenu, false, cx);
                        });
                    }),
            );
        }
        let row = settings_row("Open files in")
            .description("Where a file preview, a Changes row and a session's folder open. An editor that takes a line opens at the selected line.")
            .control(anchor);
        self.settings_group("Files", vec![row.into_any_element()], cx)
    }

    /// The Search group: the four engines as one segmented choice. The
    /// address field commits to the chosen one from the next Enter on.
    fn settings_browser_search_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let active = SearchEngine::ALL.iter().position(|e| *e == crate::layout::Layout::get(cx).search_engine).unwrap_or(0);
        let set = cx.listener(|_: &mut Self, index: &usize, _, cx| {
            if let Some(engine) = SearchEngine::ALL.get(*index) {
                set_search_engine(*engine, cx);
            }
        });
        let control = div().debug_selector(|| "settings-search-engine".into()).child(
            segmented("settings-search-engine", SearchEngine::ALL.iter().map(|e| SharedString::from(e.name())).collect(), active)
                .accessibility_label("Default search engine")
                .on_select(move |index, w, cx| set(&index, w, cx)),
        );
        self.settings_group(
            "Search",
            vec![settings_row("Default search engine").description("What the address field searches with.").control(control).into_any_element()],
            cx,
        )
    }

    /// The Downloads group: the current folder and its Change row,
    /// which opens the same folder panel Add project uses.
    /// Settings › Browser › Assistant (R3 board 4a/4b): the provider and
    /// model a browser chat starts with, as one chip — the provider's mark,
    /// the model's name, a chevron — whose menu lists every usable
    /// provider's models, the cheapest marked. The default (nothing
    /// stored) is the first connected provider's cheapest model.
    fn settings_browser_assistant_group(&self, cx: &mut Context<Self>) -> AnyElement {
        use aui::composer::{model_menu, PickerRow};
        let p = cx.aui().colors;
        let statuses = crate::provider_status::live_statuses();
        let current = crate::browser::assistant::current_choice(cx);
        let mut anchor = div().relative().flex_none();
        let chip_label = current.as_ref().map(|c| c.label).unwrap_or("No provider connected");
        let mut chip = button("settings-assistant-model", chip_label)
            .trailing(aui_icons::icon(IconName::ChevronDown).size(px(scale::ICON_SM)).color(p.fg_muted))
            .menu_open(self.assistant_menu_open(cx))
            .accessibility_label(format!("Assistant model, {chip_label}. Change"))
            .on_click(cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                let open = !this.assistant_menu_open(cx);
                this.set_menu(crate::overlay_stack::Layer::AssistantMenu, open, cx);
            }));
        if let Some(choice) = current.as_ref() {
            chip = chip.leading(aui_icons::provider_mark(choice.provider.icon()).size(px(scale::ICON_DEFAULT)));
        }
        let chip = div().debug_selector(|| "settings-assistant-model".into()).child(chip);
        anchor = anchor.child(chip);
        if self.assistant_menu_open(cx) {
            let choices: Vec<crate::browser::assistant::ModelChoice> = ProviderId::all()
                .into_iter()
                .filter(|id| crate::settings_providers::usable_provider(&statuses, *id))
                .flat_map(crate::browser::assistant::model_choices)
                .collect();
            let rows: Vec<PickerRow> = choices
                .iter()
                .map(|c| {
                    let row = PickerRow::new(format!("{}/{}", c.provider.as_str(), c.model), c.label, c.provider.label()).mark(c.provider.icon());
                    if c.cheapest { row.badge("cheapest") } else { row }
                })
                .collect();
            let selected = current
                .as_ref()
                .and_then(|cur| choices.iter().position(|c| c.provider == cur.provider && c.model == cur.model))
                .unwrap_or(0);
            let pick = cx.entity().downgrade();
            let close = pick.clone();
            anchor = anchor.child(
                model_menu("settings-assistant-menu", rows, selected, true)
                    .align_end(true)
                    .drop_down(true)
                    .title("Browser chats start on")
                    .on_pick(move |row, _, cx| {
                        let (provider, model) = row.split_once('/').unwrap_or((row.as_ref(), ""));
                        let (provider, model) = (provider.to_owned(), model.to_owned());
                        let _ = pick.update(cx, |this, cx| {
                            crate::layout::Layout::stage(cx, |layout| layout.assistant = crate::browser::assistant::AssistantPrefs { provider: Some(provider), model: Some(model) });
                            this.set_menu(crate::overlay_stack::Layer::AssistantMenu, false, cx);
                            crate::layout::Layout::save(cx);
                        });
                    })
                    .on_close(move |_, cx| {
                        let _ = close.update(cx, |this, cx| {
                            this.set_menu(crate::overlay_stack::Layer::AssistantMenu, false, cx);
                        });
                    }),
            );
        }
        let row = settings_row("Provider and model")
            .description("Used by ⌘J, the card and Ask in the Field. New chats start with it; an open chat keeps its model.")
            .control(anchor);
        self.settings_group("Assistant", vec![row.into_any_element()], cx)
    }

    /// Settings › Browser › Agents (R3 board 4a; owner 8 Nov:
    /// built in R3): Ask or Auto before acting on a page, what a chat may do
    /// with your own tabs, and the per-site rules — each rule one row with
    /// its remove button. "Always on this site" on an approval adds one.
    fn settings_browser_agents_group(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::browser::agents::{ActMode, SiteRule, YourTabs};
        let row = |_id: &'static str, label: &'static str, detail: &'static str, control: AnyElement| -> AnyElement {
            settings_row(label).description(detail).control(control).into_any_element()
        };
        let agents = crate::layout::Layout::get(cx).agents.clone();
        let act_index = match agents.act {
            ActMode::Ask => 0,
            ActMode::Auto => 1,
        };
        let act = segmented("settings-agents-act", vec!["Ask".into(), "Auto".into()], act_index)
            .accessibility_label("Before acting on a page")
            .on_select({
                let set = cx.listener(|_: &mut Self, index: &usize, _, cx| {
                    crate::layout::Layout::update(cx, |layout| layout.agents.act = if *index == 0 { ActMode::Ask } else { ActMode::Auto });
                });
                move |index, w, cx| set(&index, w, cx)
            });
        let tabs_index = match agents.your_tabs {
            YourTabs::Yes => 0,
            YourTabs::ReadOnly => 1,
        };
        let tabs = segmented("settings-agents-tabs", vec!["Yes".into(), "Read only".into()], tabs_index)
            .accessibility_label("Your own tabs")
            .on_select({
                let set = cx.listener(|_: &mut Self, index: &usize, _, cx| {
                    let tabs = if *index == 0 { YourTabs::Yes } else { YourTabs::ReadOnly };
                    crate::layout::Layout::update(cx, |layout| layout.agents.your_tabs = tabs);
                });
                move |index, w, cx| set(&index, w, cx)
            });
        let mut rows = vec![
            row(
                "settings-agents-act-row",
                "Before acting on a page",
                "Auto still asks before Send, Pay, Delete, Upload and signing in.",
                act.into_any_element(),
            ),
            row(
                "settings-agents-tabs-row",
                "Your own tabs",
                "Yes: a chat works in the tab you're on and asks nothing for it. Read only: it reads your tabs and never acts on them.",
                tabs.into_any_element(),
            ),
        ];
        // Chromium keeps the two apart; without it there is nothing to say.
        if cfg!(feature = "cef") {
            let clear = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::ClearSessionSignIns));
            rows.push(row(
                "settings-agents-signins-row",
                "Sessions’ sign-ins",
                "Pages in your sessions don’t use Browse’s sign-ins. Sign in once on a session’s page and every session has it.",
                button("settings-agents-signins-clear", "Clear…")
                    .accessibility_label("Clear your sessions’ sign-ins")
                    .on_click(clear)
                    .into_any_element(),
            ));
        }
        let sites = settings_row("Sites").description(if agents.sites.is_empty() {
            agents.sites_summary()
        } else {
            // The rows below name every rule; the line says what removing
            // one does.
            "Remove a rule to be asked again on that site.".to_owned()
        });
        rows.push(sites.into_any_element());
        for (index, (host, rule)) in agents.sites.iter().enumerate() {
            let word = match rule {
                SiteRule::Always => "Always here",
                SiteRule::Never => "Never here",
            };
            let host_owned = host.clone();
            let remove = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                crate::layout::Layout::update(cx, |layout| layout.agents.set_site(&host_owned, None));
            });
            rows.push(
                site_row(
                    host,
                    Some(word),
                    button(SharedString::from(format!("settings-agents-site-remove-{index}")), "Remove")
                        .accessibility_label(SharedString::from(format!("Remove the rule for {host}")))
                        .on_click(move |e, w, cx| remove(e, w, cx)),
                    cx,
                ),
            );
        }
        self.settings_group("Agents", rows, cx)
    }

    /// R4 "Your data" (board R4Daily 2a): Import from Chrome and the sites
    /// history never records, each with Remove. History's size and Clear…
    /// moved to Settings › Data › History (8.8).
    fn settings_browser_data_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let import = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::ImportChrome));
        let mut rows = vec![
            settings_row("Import from Chrome")
                .description("Bookmarks and history. Chrome is only read; nothing in it changes.")
                .control(
                    button("settings-browser-import-open", "Import…")
                        .accessibility_label("Import bookmarks and history from Chrome")
                        .on_click(move |e, w, cx| import(e, w, cx)),
                )
                .into_any_element(),
        ];
        let sites = self.facts.excluded_sites.clone();
        rows.push(
            settings_row("Never remembered")
                .description(if sites.is_empty() {
                    "None. “Never remember this site” in the Field (⌘L) adds the page you’re on.".to_owned()
                } else {
                    "History never records these sites. Remove one to record it again.".to_owned()
                })
                .into_any_element(),
        );
        for (index, site) in sites.into_iter().enumerate() {
            let owned = site.clone();
            let remove = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SettingsEvent::IncludeSite(owned.clone()));
            });
            rows.push(site_row(
                &site,
                None,
                button(SharedString::from(format!("settings-forgotten-remove-{index}")), "Remove")
                    .accessibility_label(SharedString::from(format!("Record {site} again")))
                    .on_click(move |e, w, cx| remove(e, w, cx)),
                cx,
            ));
        }
        self.settings_group("Your data", rows, cx)
    }

    /// Browser › Site permissions: every site with a kept
    /// answer or zoom, each with Edit (its own page) and Remove.
    fn settings_browser_sites_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let origins = self.facts.sites.origins();
        let mut rows = vec![settings_row("Sites")
            .description(if origins.is_empty() {
                "None yet. \u{201C}Always allow\u{201D} or \u{201C}Always block\u{201D} on a site\u{2019}s ask keeps the answer here.".to_owned()
            } else {
                "Answers kept for good, and pages you zoomed. Remove a site to be asked again.".to_owned()
            })
            .into_any_element()];
        for (index, origin) in origins.iter().enumerate() {
            let host = crate::browser::history::host_of(origin);
            let summary = site_summary(&self.facts.sites, origin);
            let (edit_origin, remove_origin) = (origin.clone(), origin.clone());
            let edit = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SettingsEvent::Navigate(site_subpage(&edit_origin)));
            });
            let remove = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                cx.emit(SettingsEvent::ClearSite(remove_origin.clone()));
            });
            let actions = h_flex()
                .gap(px(scale::SP_2))
                .child(
                    button(SharedString::from(format!("settings-site-edit-{index}")), "Edit")
                        .accessibility_label(SharedString::from(format!("Edit the settings for {host}")))
                        .on_click(move |e, w, cx| edit(e, w, cx)),
                )
                .child(
                    button(SharedString::from(format!("settings-site-remove-{index}")), "Remove")
                        .accessibility_label(SharedString::from(format!("Remove the settings for {host}")))
                        .on_click(move |e, w, cx| remove(e, w, cx)),
                );
            rows.push(site_row(origin, Some(&summary), actions, cx));
        }
        self.settings_group("Site permissions", rows, cx)
    }

    /// One site's page: each permission kind's kept answer
    /// as Ask / Allow / Block, the agents' rule for the site, its zoom, and
    /// Forget. Opened from Site permissions › Edit, the page menu's "Site
    /// settings…" and the address line's site information.
    pub(super) fn settings_site_page(&self, cx: &mut Context<Self>) -> AnyElement {
        use baaz_browser_core::sites::Answer;
        use crate::browser::agents::SiteRule;
        let page = self.state.section.clone();
        let Some(origin) = site_subpage_origin(&page).map(str::to_owned) else {
            return div().into_any_element();
        };
        let host = crate::browser::history::host_of(&origin);
        let sites = &self.facts.sites;
        let mut keys: Vec<(String, String)> = SITE_PERMISSION_ROWS.iter().map(|(key, label)| ((*key).to_owned(), (*label).to_owned())).collect();
        for (key, _) in sites.answers(&origin) {
            if !keys.iter().any(|(k, _)| *k == key) {
                keys.push((key, "Another device".to_owned()));
            }
        }
        let mut permissions = Vec::new();
        for (index, (key, label)) in keys.into_iter().enumerate() {
            let current = match sites.answer(&origin, &key) {
                None => 0,
                Some(Answer::Allow) => 1,
                Some(Answer::Block) => 2,
            };
            let (origin_owned, key_owned) = (origin.clone(), key.clone());
            let set = cx.listener(move |_: &mut Self, index: &usize, _, cx| {
                let answer = match *index {
                    1 => Some(Answer::Allow),
                    2 => Some(Answer::Block),
                    _ => None,
                };
                cx.emit(SettingsEvent::SetSitePermission { origin: origin_owned.clone(), key: key_owned.clone(), answer });
            });
            let control = segmented(SharedString::from(format!("settings-site-permission-{index}")), vec!["Ask".into(), "Allow".into(), "Block".into()], current)
                .accessibility_label(SharedString::from(format!("{label} on {host}")))
                .on_select(move |index, w, cx| set(&index, w, cx));
            permissions.push(settings_row(label).control(control).into_any_element());
        }
        // The agents' rule is the host's (Settings › Browser › Agents › Sites).
        let rule = crate::layout::Layout::get(cx).agents.site(&host);
        let rule_index = match rule {
            None => 0,
            Some(SiteRule::Always) => 1,
            Some(SiteRule::Never) => 2,
        };
        let rule_host = host.clone();
        let set_rule = cx.listener(move |_: &mut Self, index: &usize, _, cx| {
            let rule = match *index {
                1 => Some(SiteRule::Always),
                2 => Some(SiteRule::Never),
                _ => None,
            };
            crate::layout::Layout::update(cx, |layout| layout.agents.set_site(&rule_host, rule));
        });
        let agents = settings_row("Agents on this site")
            .description(match rule {
                None => "As Settings \u{203A} Browser \u{203A} Agents says.",
                Some(SiteRule::Always) => "Agents act here without asking.",
                Some(SiteRule::Never) => "Agents may not act here.",
            })
            .control(
                segmented("settings-site-agents", vec!["Default".into(), "Always".into(), "Never".into()], rule_index)
                    .accessibility_label(SharedString::from(format!("Agents on {host}")))
                    .on_select(move |index, w, cx| set_rule(&index, w, cx)),
            )
            .into_any_element();
        let zoom = sites.zoom(&origin);
        let mut zoom_row = settings_row("Zoom").description(match zoom {
            Some(zoom) => format!("{zoom}% on every page of this site"),
            None => "100% (pages here open at the normal size)".to_owned(),
        });
        if zoom.is_some() {
            let reset_origin = origin.clone();
            let reset = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::ResetSiteZoom(reset_origin.clone())));
            zoom_row = zoom_row.control(
                button("settings-site-zoom-reset", "Reset")
                    .accessibility_label(SharedString::from(format!("Reset the zoom for {host}")))
                    .on_click(move |e, w, cx| reset(e, w, cx)),
            );
        }
        let forget_origin = origin.clone();
        let forget = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::ClearSite(forget_origin.clone())));
        let forget_row = settings_row("Forget this site\u{2019}s settings")
            .description("Every answer above goes back to Ask and the zoom to 100%.")
            .control(
                button("settings-site-forget", "Forget")
                    .danger()
                    .accessibility_label(SharedString::from(format!("Forget the settings for {host}")))
                    .on_click(move |e, w, cx| forget(e, w, cx)),
            )
            .into_any_element();
        settings_sections_stack()
            .child(
                section(origin.clone())
                    .rows(permissions)
                    .note("Ask shows the strip above the page the next time the site asks."),
            )
            .child(self.settings_group("Agents", vec![agents], cx))
            .child(self.settings_group("Page", vec![zoom_row.into_any_element(), forget_row], cx))
            .into_any_element()
    }

    /// R4 Ad blocking: the switch and the sites ads are allowed on.
    fn settings_browser_adblock_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let prefs = crate::layout::Layout::get(cx).adblock.clone();
        let mut rows = vec![self.settings_switch_row(
            "adblock_enabled",
            "Block ads and trackers",
            "EasyList and EasyPrivacy, refreshed weekly. Pages load without them; nothing you browse is sent anywhere.",
            prefs.enabled,
            cx,
        )];
        rows.push(
            settings_row("Allowed sites")
                .description(if prefs.allowed.is_empty() {
                    "Ads are blocked on every site. “Allow ads on this site” in the Field (⌘L) makes an exception.".to_owned()
                } else {
                    "Ads are allowed on these sites:".to_owned()
                })
                .into_any_element(),
        );
        for (index, site) in prefs.allowed.iter().enumerate() {
            let owned = site.clone();
            let remove = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                crate::layout::Layout::update(cx, |layout| {
                    layout.adblock.toggle(&owned);
                });
                crate::browser::adblock::apply(&crate::layout::Layout::get(cx).adblock);
            });
            rows.push(site_row(
                site,
                None,
                button(SharedString::from(format!("settings-adblock-remove-{index}")), "Remove")
                    .accessibility_label(SharedString::from(format!("Block ads on {site} again")))
                    .on_click(move |e, w, cx| remove(e, w, cx)),
                cx,
            ));
        }
        self.settings_group("Ad blocking", rows, cx)
    }

    fn settings_browser_downloads_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let dir = browser_download_dir(crate::layout::Layout::get(cx));
        let row = div().debug_selector(|| "settings-browser-downloads".into()).child(
            settings_row("Downloads folder").description(tilde_path(&dir)).control(
                div().debug_selector(|| "settings-downloads-change".into()).child(
                    button("settings-downloads-change", "Change…")
                        .accessibility_label("Change downloads folder")
                        .on_click(cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                            this.choose_downloads_folder(cx);
                        })),
                ),
            ),
        );
        self.settings_group("Downloads", vec![row.into_any_element()], cx)
    }

    /// The Chromium row: everything Chromium owns — passwords, cookies,
    /// site settings — lives at `chrome://settings`, opened in a Browse
    /// tab.
    fn settings_browser_chromium_group(&self, cx: &mut Context<Self>) -> AnyElement {
        let open = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| {
            cx.emit(SettingsEvent::OpenChromiumSettings);
        });
        let row = div().debug_selector(|| "settings-browser-chromium".into()).child(
            settings_row("Chromium settings")
                .description("Browse’s passwords, cookies, site settings and everything else Chromium owns.")
                .control(
                    button("settings-browser-chromium", "Open chrome://settings")
                        .trailing(aui_icons::icon(IconName::External).size(px(scale::ICON_SM)))
                        .accessibility_label("Open Chromium settings")
                        .on_click(open),
                ),
        );
        self.settings_group("Chromium", vec![row.into_any_element()], cx)
    }

    /// Browser (B2a-H6): tabs, search, downloads, the Chromium row — and
    /// the Default-browser row below, which B2a-H7 owns. The
    /// Default-browser row renders the cached `https` handler only — the
    /// Browse view owns the LaunchServices lookup — and Make default
    /// claims `http` and `https` for Baaz (macOS shows its own
    /// confirmation and applies it asynchronously, so the row waits until
    /// the next re-read). The button is the only place that ever changes
    /// the system default. Under `BAAZ_DETERMINISTIC=1` the row wears its
    /// fixed capture text instead, so captures never depend on the
    /// machine's handler.
    pub(super) fn settings_browser_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let handler = self.facts.default_browser.clone();
        let status = crate::default_browser::row_status_text(
            handler.as_deref(),
            self.facts.default_browser_pending,
        );
        // B2a-H7
        let mut row = settings_row("Default browser").description(status);
        if crate::default_browser::offers_make_default(handler.as_deref()) {
            let make = cx.listener(|_: &mut Self, _: &(), _, cx| cx.emit(SettingsEvent::MakeDefaultBrowser));
            row = row.control(
                button("settings-browser-make-default", "Make default")
                    .accessibility_label("Make Baaz your default browser")
                    .on_click(move |_, window, cx| make(&(), window, cx)),
            );
        }
        // Chromium owns its settings UI, so the row shows only where the
        // engine can load `chrome://` pages (the `cef` backend) — anywhere
        // else it would be a dead row.
        let mut page = settings_sections_stack()
            .child(self.settings_browser_data_group(cx))
            .child(self.settings_browser_sites_group(cx))
            .child(self.settings_browser_assistant_group(cx))
            .child(self.settings_browser_agents_group(cx))
            .child(self.settings_browser_search_group(cx))
            .child(self.settings_browser_adblock_group(cx))
            .child(self.settings_browser_downloads_group(cx));
        if cfg!(feature = "cef") {
            page = page.child(self.settings_browser_chromium_group(cx));
        }
        page.child(
            section("Default browser")
                .row(row)
                .note("Links from other apps open as person tabs in Browse."),
        )
        .into_any_element()
    }

    /// Data: where Baaz keeps its data (the folder, with
    /// Reveal in Finder, and what each file holds), Export (a new folder
    /// of the person's own data, [`baaz_core::data_export`]), and the two
    /// histories with Clear…, each through its confirm dialog that names
    /// what goes.
    pub(super) fn settings_data_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let reveal = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.reveal_data_folder(cx));
        // The size, as plain text: Baaz keeps it small by
        // itself, so there is nothing to press.
        let place_text = match self.facts.storage {
            Some(size) => format!(
                "{} · uses {}, of which session text and search {}",
                data_folder_label(),
                baaz_core::store::human_bytes(size.total),
                baaz_core::store::human_bytes(size.search)
            ),
            None => data_folder_label(),
        };
        let place = settings_row("Baaz folder")
            .description(place_text)
            .control(
                button("settings-data-reveal", "Reveal in Finder")
                    .accessibility_label("Reveal the Baaz folder in Finder")
                    .on_click(reveal),
            )
            .into_any_element();
        let export = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.export_data(cx));
        let export = settings_row("Export your data")
            .description("A new folder with your sessions, prompt history, projects, settings, shortcuts and the browser's history and bookmarks. Never sign-ins, cookies or keys.")
            .control(
                button("settings-data-export", "Export…")
                    .accessibility_label("Export your Baaz data to a folder")
                    .on_click(export),
            )
            .into_any_element();
        let pages = self.facts.history_pages;
        let browsing = format!(
            "{} · kept {} days · never from an agent’s tabs",
            if pages == 1 { "1 page".to_owned() } else { format!("{pages} pages") },
            crate::browser::history::KEEP_DAYS
        );
        let clear_browsing = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::ClearHistory));
        let clear_prompts = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::ClearPromptHistory));
        let histories = vec![
            settings_row("Browsing history")
                .description(browsing)
                .control(
                    button("settings-history-clear", "Clear…")
                        .accessibility_label("Clear browsing history")
                        .on_click(clear_browsing),
                )
                .into_any_element(),
            settings_row("Prompt history")
                .description("The messages you sent, kept per project for ↑ in the composer. Sessions stay.")
                .control(
                    button("settings-prompt-history-clear", "Clear…")
                        .accessibility_label("Clear prompt history")
                        .on_click(clear_prompts),
                )
                .into_any_element(),
        ];
        // The last crash report, when Baaz kept one: shown in
        // Finder or copied to pass on. Nothing is ever sent.
        let mut where_rows = vec![place];
        // What an update set aside (A-069): told once at launch, kept here.
        if let Some(kept) = &self.facts.kept {
            let restore = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::RestoreKept));
            where_rows.push(
                settings_row("Earlier Baaz data")
                    .description(crate::dialogs::kept_detail(kept))
                    .control(
                        button("settings-data-restore", "Bring it back…")
                            .accessibility_label("Bring back the Baaz data an update set aside")
                            .on_click(restore),
                    )
                    .into_any_element(),
            );
        }
        if let Some(report) = self.facts.last_crash.clone() {
            let when = std::fs::metadata(&report)
                .and_then(|meta| meta.modified())
                .ok()
                .map(|at| chrono::DateTime::<chrono::Local>::from(at).format("%-d %b %Y, %H:%M").to_string())
                .unwrap_or_default();
            let reveal_report = report.clone();
            let reveal = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, _| {
                if !crate::runtime::captures() {
                    crate::open_in::reveal_folder(reveal_report.clone());
                }
            });
            let copy = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                let text = std::fs::read_to_string(&report).unwrap_or_default();
                cx.write_to_clipboard(gpui::ClipboardItem::new_string(text));
            });
            where_rows.push(
                settings_row("Last crash report")
                    .description(format!("{when} \u{b7} kept on this Mac, never sent"))
                    .control(
                        h_flex()
                            .gap(px(scale::SP_2))
                            .child(button("settings-crash-copy", "Copy").accessibility_label("Copy the last crash report").on_click(copy))
                            .child(button("settings-crash-reveal", "Reveal").accessibility_label("Reveal the last crash report in Finder").on_click(reveal)),
                    )
                    .into_any_element(),
            );
        }
        settings_sections_stack()
            .child(section("Where it lives").rows(where_rows).note(
                "baaz.db holds sessions, prompt history and usage; layout.json your settings; projects.json your projects; \
                 Browser/browser.db the browser's history, bookmarks and site settings; transcript.db each session's text and the search index. \
                 Providers keep their transcripts in their own folders.",
            ))
            .child(self.settings_group("Export", vec![export], cx))
            .child(self.settings_group("History", histories, cx))
            .into_any_element()
    }

    /// Sidebar: the branch name — plus the note that grouping and
    /// sort live in the sidebar's view menu (the summary line lives on
    /// Appearance). The active
    /// session's project marks itself with an accent bar in every mode; no
    /// switch gates it anymore.
    pub(super) fn settings_sidebar_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = vec![
            self.settings_switch_row(
                "group_branch",
                "Branch name",
                "Show each project's git branch on its row.",
                crate::layout::Layout::get(cx).group_branch,
                cx,
            ),
        ];
        settings_sections_stack()
            .child(
                section("Project rows")
                    .rows(rows)
                    .note("Grouping and sort live in the sidebar's view menu."),
            )
            .into_any_element()
    }

    /// Notifications (task 3.3, 3.5, docs/90 9.6): when macOS has Baaz's
    /// notifications off — refused, or the alert never answered — a row
    /// says so with Open System Settings; then which moves post a Mac notification,
    /// the sound, and the Dock badge. macOS asks permission the first time
    /// one fires; the note says so, since the switches cannot.
    pub(super) fn settings_notifications_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let prefs = crate::layout::Layout::get(cx).notify_prefs();
        // docs/90 9.6: when macOS will not show them, the page says
        // so above the switches, with the way to turn them on.
        let off = crate::attention::Notifier::authorization().off().then(|| {
            settings_row(NOTIFICATIONS_OFF)
                .description("Baaz's switches below take effect once macOS allows them.")
                .control(
                    div().debug_selector(|| "settings-notifications-open-system".into()).child(
                        button("settings-notifications-open-system", "Open System Settings")
                            .accessibility_label("Open the Notifications settings for Baaz in System Settings")
                            .on_click(|_, _, cx| cx.open_url(&notification_settings_url())),
                    ),
                )
                .into_any_element()
        });
        let events = vec![
            self.settings_switch_row("notify_needs_you", "Needs you", "A session waits for your approval or answer.", prefs.needs_you, cx),
            self.settings_switch_row("notify_done", "Finished", "A turn finished while you were in another session or app.", prefs.done, cx),
            self.settings_switch_row("notify_failed", "Failed", "A turn stopped with an error.", prefs.failed, cx),
        ];
        // MacOS has a switch of its own for the badge.
        let badge = if prefs.badge && crate::attention::Notifier::badge_hidden() {
            "macOS hides it. Turn on “Badge application icon” for Baaz in System Settings › Notifications."
        } else {
            "Count the sessions that need you on the Dock icon."
        };
        let extras = vec![
            self.settings_switch_row("notify_sound", "Sound", "Play a short sound with each notification.", prefs.sound, cx),
            self.settings_switch_row("notify_badge", "Dock badge", badge, prefs.badge, cx),
        ];
        let mut stack = settings_sections_stack();
        if let Some(off) = off {
            stack = stack.child(section("macOS").rows(vec![off]));
        }
        stack
            .child(
                section("Notify me when")
                    .rows(events)
                    .note("Nothing is sent for the session you are looking at. macOS asks once, when Baaz starts, whether to allow notifications."),
            )
            .child(section("Also").rows(extras))
            .into_any_element()
    }
}

//! Settings › Browser: its groups (search, assistant, agents, data, sites, ad blocking, downloads, Chromium) and a site's own page.
use super::*;

impl SettingsPage {
    /// The Search group: the four engines as one segmented choice. The
    /// address field commits to the chosen one from the next Enter on.
    pub(super) fn settings_browser_search_group(&self, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn settings_browser_assistant_group(&self, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn settings_browser_agents_group(&self, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn settings_browser_data_group(&self, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn settings_browser_sites_group(&self, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn settings_browser_adblock_group(&self, cx: &mut Context<Self>) -> AnyElement {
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

    pub(super) fn settings_browser_downloads_group(&self, cx: &mut Context<Self>) -> AnyElement {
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
    pub(super) fn settings_browser_chromium_group(&self, cx: &mut Context<Self>) -> AnyElement {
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
}

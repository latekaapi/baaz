//! Settings › Providers: the overview, the default-provider group and each provider's own page.
use super::*;

impl SettingsPage {
    /// Built-in providers link to their own pages. Configured agents have
    /// cards here, above the picker and provider setup actions.
    pub(super) fn settings_providers_overview(&self, _window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let statuses = crate::provider_status::live_statuses();
        let mut rows = Vec::new();
        for status in statuses.iter().filter(|status| status.provider != ProviderId::Acp) {
            let wire = status.provider.as_str().to_owned();
            let open = cx.listener({
                let wire = wire.clone();
                move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                    cx.emit(SettingsEvent::Navigate(format!("providers/{wire}")));
                }
            });
            let provider = status.provider;
            let enabled = status.enabled;
            let flip = cx.listener(move |_: &mut Self, _: &SwitchIntent, _, cx| {
                cx.emit(SettingsEvent::FlipProvider { id: provider, on: !enabled });
            });
            let name = status.provider.label();
            // The way forward (Sign in, Install…) while the provider cannot
            // run, else the "Offer in the composer" switch (N-49); then the
            // drill-in into the provider's page.
            let lead: AnyElement = match crate::settings_providers::overview_control(status) {
                crate::settings_providers::OverviewControl::Action(def) => {
                    let intent = cx.listener(|this: &mut Self, intent: &aui::screens::ProviderIntent, _, cx| this.provider_intent(intent.clone(), cx));
                    let action = def.action();
                    let id: SharedString = wire.clone().into();
                    let mut b = button(SharedString::from(format!("settings-provider-action-{wire}")), def.label.clone())
                        .accessibility_label(format!("{} {name}", def.label));
                    if def.style == aui::screens::ActionStyle::Primary {
                        b = b.primary();
                    }
                    b.on_click(move |_, window, cx| intent(&aui::screens::ProviderIntent { id: id.clone(), action }, window, cx)).into_any_element()
                }
                crate::settings_providers::OverviewControl::Offer(on) => h_flex()
                    .gap(px(scale::SP_2))
                    .items_center()
                    .child(div().text_role(TextRole::Caption, cx).text_color(p.fg_muted).child("Offer in the composer"))
                    .child(
                        switch(SharedString::from(format!("settings-enable-{wire}")), on, false)
                            .accessibility_label(SharedString::from(format!("Offer {name} in the composer")))
                            .on_intent(move |intent, window, cx| flip(&intent, window, cx)),
                    )
                    .into_any_element(),
            };
            let control = h_flex()
                .gap(px(scale::SP_3))
                .items_center()
                .child(lead)
                .child(
                    icon_button(SharedString::from(format!("settings-provider-open-{wire}")), IconName::Chevron)
                        .ghost()
                        .accessibility_label(format!("{name} settings, {}. Open the {name} page.", status.headline_text()))
                        .on_click(open),
                );
            rows.push(settings_row(name).description(status.headline_text().to_string()).control(control).into_any_element());
        }
        let setup = cx.listener(|_: &mut Self, _: &(), _, cx| cx.emit(SettingsEvent::OpenConnect));
        settings_sections_stack()
            .child(self.settings_group("Providers", rows, cx))
            .child(self.settings_agent_cards(cx))
            .child(self.settings_default_provider_group(&statuses, cx))
            .child(
                h_flex()
                    .w_full()
                    .flex_none()
                    .items_center()
                    .gap(px(scale::SP_3))
                    .child(
                        div()
                            .flex_1()
                            .text_role(TextRole::Caption, cx)
                            .text_color(p.fg_muted)
                            .child("Signing a CLI out signs it out on this Mac.".to_string()),
                    )
                    .child(
                        button("settings-providers-setup", "Set up providers…")
                            .accessibility_label("Set up providers")
                            .on_click(move |_, window, cx| setup(&(), window, cx)),
                    ),
            )
            .into_any_element()
    }

    /// "New sessions": the connect footer's own picker — "New sessions
    /// start in [mark Name ⌄]", Connected providers only, the current one
    /// checked — writing the same default (`provider.json`). With nothing
    /// Connected the row says so instead. Under the Providers group, so the
    /// menu, which hangs above its chip, opens over the rows and never
    /// under the page's top edge.
    pub(super) fn settings_default_provider_group(
        &self,
        statuses: &[crate::provider_status::ProviderStatus],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // With no pick, the first in the one order stands (as at boot).
        let current = self.facts.new_provider.unwrap_or_else(ProviderId::first);
        let row: AnyElement = match crate::connect::default_picker_for(statuses, current, self.default_menu_open(cx)) {
            Some(picker) => {
                let weak = cx.entity().downgrade();
                let render = || aui::screens::default_provider_picker(
                    "settings-default-provider",
                    picker,
                    move |intent, _window, cx| {
                        let _ = weak.update(cx, |this, cx| this.default_provider_intent(intent, cx));
                    },
                    cx,
                );
                let control = if let Some((agent, _)) = crate::runtime::acp_agents().and_then(|catalog| catalog.default_agent()) {
                    crate::providers::with_agent_name(agent.name, render)
                } else {
                    render()
                };
                h_flex()
                    .id("settings-default-provider-row")
                    .w_full()
                    .py(px(SETTINGS_ROW_PAD_Y))
                    .role(gpui::Role::Group)
                    .aria_label("Default provider for new sessions")
                    .child(control)
                    .into_any_element()
            }
            None => settings_row("No provider is connected yet")
                .description("New sessions start in the first one you connect.")
                .into_any_element(),
        };
        self.settings_group("New sessions", vec![row], cx)
    }

    /// One provider sub-page: the provider's card (and the import offer
    /// under it). Its "Use my own MCP servers" switch lives on Settings ›
    /// MCP (8.8).
    pub(super) fn settings_provider_subpage(&self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(id) = provider_subpage_id(&self.state.section) else {
            return self.settings_providers_overview(window, cx);
        };
        let statuses = crate::provider_status::live_statuses();
        let status = statuses.iter().find(|s| s.provider == id);
        let Some(status) = status else {
            return self.settings_providers_overview(window, cx);
        };
        let model = self.model.read(cx);
        let data = crate::settings_providers::with_busy(
            crate::settings_providers::card_data(status, &model.codex_login, self.details_open.contains(&id)),
            model.busy.get(&id).copied(),
        );
        let intent = cx.listener(move |this: &mut Self, intent: &aui::screens::ProviderIntent, _, cx| {
            this.provider_intent(intent.clone(), cx);
        });
        let assist = cx.listener(|this: &mut Self, key: &gpui::SharedString, _, cx| {
            this.model.update(cx, |model, cx| model.codex_assist_link(key, cx));
        });
        // The card sits on the page itself (the D5 board), not inside a
        // settings group.
        let card = aui::screens::provider_card(format!("settings-card-{}", id.as_str()), &data)
            .on_intent(move |event, window, cx| intent(&event, window, cx))
            .on_assist(move |key, window, cx| assist(&key, window, cx))
            .into_any_element();
        // The P7 offer sits under Details, inside the card's frame (the
        // board). The provider card has no footer slot, so the two share
        // one flat card here, a 1 px line between them.
        let card = match self.facts.import_line.as_ref() {
            Some(line) => {
                let open = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::OpenImportSheet));
                let line = crate::import_ui::card_line_row(id, line, open, cx);
                aui::data::card().flush().label(format!("{} account", id.label())).section(card).section(line).into_any_element()
            }
            None => card,
        };
        let stack = settings_sections_stack().child(card).child(section("Session names").row(settings_row("Automatic names").description(super::general::naming_model(id))));
        // docs/93: Claude Code's added accounts, under its card.
        let stack = if id == ProviderId::ClaudeCode { stack.child(self.claude_accounts_section(window, cx)) } else { stack };
        stack.into_any_element()
    }
}

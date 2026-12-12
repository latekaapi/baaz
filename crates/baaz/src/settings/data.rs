//! Settings › Data.
use super::*;

impl SettingsPage {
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
}

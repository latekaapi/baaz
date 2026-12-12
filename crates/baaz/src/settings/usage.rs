//! Settings › Usage.
use super::*;

impl SettingsPage {
    /// Archived: archived sessions grouped by project, each with
    /// Unarchive. Empty state: one muted line.
    /// Memory: per project, a plain list of the notes its
    /// agents share — title, type and day; the title opens the note in the
    /// right pane, the bin deletes it. No editor.
    /// Settings › Usage — the limits and the ledger table;
    /// the range and split are this page's own.
    pub(super) fn settings_usage_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let Some(model) = self.facts.usage.clone() else { return settings_sections_stack().into_any_element() };
        aui::screens::usage_page("settings-usage", model)
            .bare()
            .on_intent({
                let page = cx.entity().downgrade();
                move |intent, _, cx| {
                    let _ = page.update(cx, |this, cx| {
                        match intent {
                            aui::screens::UsageIntent::Range(i) => this.state.usage_range = Some(i),
                            aui::screens::UsageIntent::Split(i) => this.state.usage_split = Some(i),
                        }
                        cx.emit(SettingsEvent::UsageView);
                    });
                }
            })
            .into_any_element()
    }
}

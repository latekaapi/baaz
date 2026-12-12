//! Settings › Archived.
use super::*;

impl SettingsPage {
    pub(super) fn settings_archived_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let archived: Vec<&ArchivedRow> = self.facts.archived.iter().collect();
        if archived.is_empty() {
            return v_flex()
                .w_full()
                .child(
                    div()
                        .id("settings-archived-empty")
                        .w_full()
                        .text_role(TextRole::Body, cx)
                        .text_color(p.fg_muted)
                        .role(gpui::Role::Label)
                        .aria_label("No archived sessions")
                        .child("No archived sessions.".to_string()),
                )
                .into_any_element();
        }
        let mut order: Vec<String> = Vec::new();
        let mut by_project: std::collections::HashMap<String, Vec<&ArchivedRow>> =
            std::collections::HashMap::new();
        for entry in archived {
            let name = entry.project.clone();
            by_project.entry(name.clone()).or_default().push(entry);
            if !order.contains(&name) {
                order.push(name);
            }
        }
        let mut column = settings_sections_stack();
        for name in order {
            let rows = by_project.remove(&name).unwrap_or_default();
            let mut els = Vec::new();
            for entry in rows {
                let id = entry.id.clone();
                let unarchive = cx.listener(move |_: &mut Self, _: &(), _, cx| {
                    cx.emit(SettingsEvent::Unarchive(id.clone()));
                });
                els.push(
                    settings_row(entry.label.clone())
                        .description(entry.updated.format("%Y-%m-%d").to_string())
                        .control(
                            button(SharedString::from(format!("settings-unarchive-{}", entry.id)), "Unarchive")
                                .accessibility_label(format!("Unarchive {}", entry.label))
                                .on_click(move |_, window, cx| unarchive(&(), window, cx)),
                        )
                        .into_any_element(),
                );
            }
            column = column.child(self.settings_group(&name, els, cx));
        }
        column.into_any_element()
    }
}

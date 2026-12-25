//! Settings › General.
use super::*;

/// What naming costs, on the switch. The model is on each provider's page ([`naming_model`]).
pub(super) const NAMING_DETAIL: &str = "Up to two short calls after the first message may count toward your usage. Each provider's page says which model it uses.";

/// What names a session of `provider`: on that provider's own page.
pub(super) fn naming_model(provider: ProviderId) -> String {
    match provider {
        ProviderId::ClaudeCode => "Haiku writes them.".to_owned(),
        ProviderId::Codex => format!("The session's model writes them, at {} effort.", crate::utility::CODEX_UTILITY_EFFORT),
        ProviderId::Acp => "Not written for these sessions: they keep their first words.".to_owned(),
        // The one that shares its child names through a session on the side (`app/titles.rs`).
        _ => "Spark 1.3 writes them when available, otherwise the default model.".to_owned(),
    }
}

pub(super) const UPDATE_LABEL: &str = "Check for Baaz updates";
pub(super) const UPDATE_DETAIL: &str = "Ask GitHub once a day for the latest release. No identifiers or usage data are sent.";

impl SettingsPage {
    /// General covers model use, transcript folding, the editor and updates.
    pub(super) fn settings_general_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = vec![
            self.settings_switch_row(
                "auto_title",
                "Name sessions automatically",
                NAMING_DETAIL,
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
        let updates = vec![self.settings_switch_row(
            "check_updates", UPDATE_LABEL, UPDATE_DETAIL, crate::layout::Layout::get(cx).check_updates, cx,
        )];
        settings_sections_stack()
            .child(self.settings_group("Model housekeeping", rows, cx))
            .child(self.settings_group("Transcript", transcript, cx))
            .child(self.settings_editor_group(cx))
            .child(self.settings_group("Updates", updates, cx))
            .into_any_element()
    }
}

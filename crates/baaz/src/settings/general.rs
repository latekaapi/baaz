//! Settings › General.
use super::*;

/// One line per provider. The retry belongs to naming, not every setting on the page.
pub(super) fn naming_detail() -> String {
    format!(
        "Up to two short calls after the first message may count toward your usage.\n\
         {} uses Haiku.\n\
         {} uses the session model at {} effort.\n\
         {} uses Spark 1.3 when available, otherwise its default.\n\
         {} sessions skip automatic naming.",
        ProviderId::ClaudeCode.label(),
        ProviderId::Codex.label(),
        crate::utility::CODEX_UTILITY_EFFORT,
        crate::providers::shared_label(),
        ProviderId::Acp.label(),
    )
}

impl SettingsPage {
    /// General: the three model-spending switches under "Model
    /// housekeeping", the transcript's fold and where files open. The
    /// worktree and pull-request rows live on Git & worktrees (8.8), so the
    /// page fits the window without scrolling.
    pub(super) fn settings_general_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let rows = vec![
            self.settings_switch_row(
                "auto_title",
                "Name sessions automatically",
                &naming_detail(),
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
}

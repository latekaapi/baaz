//! Settings › Sidebar.
use super::*;

impl SettingsPage {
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
}

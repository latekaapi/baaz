//! Settings › Git.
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
}

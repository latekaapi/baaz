//! What the window does for the Skills page.
use super::*;

impl Harness {
    /// What the page needs from the root now (see [`SkillsFacts`]).
    pub(crate) fn skills_facts(&self, cx: &App) -> SkillsFacts {
        let project = self.current_project(cx);
        SkillsFacts {
            root: project
                .map(|project| project.root.to_string_lossy().into_owned())
                .unwrap_or_else(|| self.args.workspace.to_string_lossy().into_owned()),
            project_name: project.map(|project| project.name.clone()).unwrap_or_else(|| "Unfiled".to_owned()),
        }
    }

    /// Run `f` on the page with fresh facts: every root call into the page
    /// goes through here, so the page never lists for a stale project.
    pub(crate) fn with_skills_page<R>(&mut self, cx: &mut Context<Self>, f: impl FnOnce(&mut SkillsPage, &mut Context<SkillsPage>) -> R) -> R {
        let facts = self.skills_facts(cx);
        self.skills_page.update(cx, |page, cx| {
            page.facts = facts;
            f(page, cx)
        })
    }

    /// Whether the Skills page stands open in the centre.
    pub(crate) fn skills_open(&self, cx: &App) -> bool {
        self.skills_page.read(cx).open
    }

    /// Open the page (the sidebar's Skills row, ⌘K "Skills", `/skills`):
    /// re-list on open ([`SkillsPage::open_skills`]).
    pub(crate) fn open_skills(&mut self, cx: &mut Context<Self>) {
        // Settings draws over the page: opened from there (`/skills`, an
        // agent's skill link or open-skill), the page is the destination.
        if self.settings_open(cx) {
            self.exit_settings_for_navigation(cx);
        }
        self.with_skills_page(cx, |page, cx| page.open_skills(cx));
    }

    /// Esc from anywhere the window's Cancel reaches: one layer of the page
    /// per press ([`SkillsPage::close_skills`]).
    pub(crate) fn close_skills(&mut self, cx: &mut Context<Self>) {
        self.skills_page.update(cx, |page, cx| page.close_skills(cx));
        if !self.skills_open(cx) {
            self.refresh_stale_draft(cx);
        }
    }

    /// Re-list the open page for the current project.
    pub(crate) fn relist_skills(&mut self, cx: &mut Context<Self>) {
        self.with_skills_page(cx, |page, cx| page.relist_skills(cx));
    }

    /// Leave the page outright ([`SkillsPage::leave`]).
    pub(crate) fn leave_skills(&mut self, cx: &mut Context<Self>) {
        self.skills_page.update(cx, |page, cx| page.leave(cx));
    }

    #[cfg(feature = "probe")]
    /// The `skills[:…]` step verb ([`SkillsPage::step_skills`]).
    pub(crate) fn step_skills(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if self.settings_open(cx) {
            self.exit_settings_for_navigation(cx);
        }
        self.with_skills_page(cx, |page, cx| page.step_skills(rest, window, cx))
    }

    /// The page for this frame: push the facts, then compose its view.
    /// Composed uncached: the facts are pushed during the root's render.
    pub(crate) fn compose_skills_page(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let facts = self.skills_facts(cx);
        self.skills_page.update(cx, |page, _| page.facts = facts);
        self.skills_page.clone().into_any_element()
    }

    /// One event from the page, mapped to the root's own method.
    pub(crate) fn on_skills_page_event(
        &mut self,
        _page: &Entity<SkillsPage>,
        event: &SkillsPageEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SkillsPageEvent::OpenProjectMenu => self.open_project_menu(self.current_project.clone(), true, cx),
            // Always on the lane of the provider whose skills the page
            // manages, whatever the remembered provider.
            SkillsPageEvent::AskMuseToWrite => {
                let Some(id) = crate::providers::ProviderId::with(provider::ProviderTrait::ManagedSkills) else { return };
                self.provider_model.update(cx, |model, _| model.aim_next_start(id));
                self.new_session(window, cx);
            }
        }
    }
}

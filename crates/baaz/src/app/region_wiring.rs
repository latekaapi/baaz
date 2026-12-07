//! Map the window's region events to shell actions.

use super::*;

impl Harness {
    pub(super) fn subscribe_to_regions(
        &mut self,
        search: &Entity<crate::search_palette::SearchPalette>,
        api_key: &Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // The right pane's asks (persist, open on a kind, a URL, a draft…).
        let pane = self.right_pane.clone();
        self.window_sync.observers.push(cx.subscribe_in(&pane, window, Self::on_right_pane_event));
        // The dock's asks (a link, a busy tab's close, a block for the draft).
        let dock = self.terminal_dock.clone();
        self.window_sync.observers.push(cx.subscribe_in(&dock, window, Self::on_terminal_dock_event));
        let skills = self.skills_page.clone();
        self.window_sync.observers.push(cx.subscribe_in(&skills, window, Self::on_skills_page_event));
        let settings = self.settings_page.clone();
        self.window_sync.observers.push(cx.subscribe_in(&settings, window, Self::on_settings_event));
        let connect = self.connect_screen.clone();
        self.window_sync.observers.push(cx.subscribe_in(&connect, window, Self::on_connect_event));
        // The setup sheet's host draws every setup sheet (it keeps the
        // terminals across them): its dismissal pops the overlay stack.
        let setup = self.setup.clone();
        self.window_sync.observers.push(cx.subscribe(&setup, |this: &mut Self, setup, _: &gpui::DismissEvent, cx| {
            this.dismiss_overlay_view(setup.entity_id(), cx);
        }));
        let model = self.provider_model.clone();
        self.window_sync.observers.push(cx.subscribe(&model, Self::on_provider_model_event));
        // The Browse view's asks (task 4.5b): its pages changed (the root's
        // half of the reconcile), the discard sweep, the done task folders.
        // `browser.db` landings redraw the view itself, never the root.
        let browser = self.browser.clone();
        self.window_sync.observers.push(cx.subscribe_in(&browser, window, Self::on_browser_event));
        // The Bookmarks and History page (docs/82 8.6): made here, where the
        // window is (its search field needs one), owned by the Browse view.
        let data = browser.read(cx).data.clone();
        let library = cx.new(|cx| crate::browser::library::LibraryPage::new(data, window, cx));
        self.window_sync.observers.push(cx.subscribe_in(&library, window, |this, _, event: &crate::browser::library::LibraryEvent, window, cx| {
            this.on_library_event(event.clone(), window, cx);
        }));
        browser.update(cx, |browser, _| browser.library = Some(library));
        // The sidebar column's intents and wake-ups (task 4.7).
        let sidebar = self.sidebar_pane.clone();
        self.window_sync.observers.push(cx.subscribe_in(&sidebar, window, Self::on_sidebar_event));
        // The default-browser cache (B2a-H7b): render reads the cache only,
        // so the LaunchServices lookup runs at launch and on every regained
        // focus (`Self::on_window_activation`).
        self.browser.update(cx, |browser, cx| browser.refresh_default_browser_cache(cx));
        self.window_sync.observers.push(cx.subscribe(search, |this: &mut Self, _, event: &crate::search_palette::SearchEvent, cx| {
            match event {
                crate::search_palette::SearchEvent::QueryChanged => this.refresh_search(cx),
                crate::search_palette::SearchEvent::ResultsChanged => {
                    if let Some(view) = this.palette_view(cx) {
                        view.update(cx, |palette, cx| palette.select(0, cx));
                    }
                    cx.notify();
                }
            }
        }));
        // Enter submits the API-key form.
        self.window_sync.observers.push(cx.subscribe(api_key, |this: &mut Self, _, event: &InputEvent, cx| {
            if let InputEvent::PressEnter { .. } = event {
                this.submit_api_key(cx);
            }
        }));
    }
}

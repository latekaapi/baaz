//! A live page keeps the store it opened in. If its tab changes sign-ins,
//! [`Harness::settle_page_signins`] drops the page so it can be rebuilt.

use super::*;
use aui_webview::WryDataStore;
use baaz_browser_core::signins::{self, SignIns};

/// Apply the profile at the Chromium constructor boundary.
#[cfg(any(feature = "cef", test))]
pub(super) fn open_cef<W, T>(
    owner: &SignIns, root: &std::path::Path, window: &W, url: &str, rgba: (u8, u8, u8, u8),
    construct: impl FnOnce(&W, &str, (f32, f32), (f32, f32), (u8, u8, u8, u8), Option<&str>) -> T,
) -> T {
    let profile = owner.folder(root);
    construct(window, url, (0.0, 0.0), (0.0, 0.0), rgba, profile.as_deref())
}

/// Apply the data store before WebKit loads its first URL.
pub(super) fn open_webkit<W, T>(
    owner: &SignIns, window: &W, url: &str, rgba: (u8, u8, u8, u8),
    construct: impl FnOnce(&W, &str, (f32, f32), (f32, f32), Option<(u8, u8, u8, u8)>, WryDataStore) -> T,
) -> T {
    let store = match owner {
        SignIns::Browse => WryDataStore::Default,
        SignIns::Sessions | SignIns::Space(_) => WryDataStore::NonPersistent,
    };
    construct(window, url, (0.0, 0.0), (0.0, 0.0), Some(rgba), store)
}

impl Harness {
    /// Whose sign-ins tab `id`'s page uses: a project session's tab the
    /// sessions', everything else Browse's — the person's tabs, a browser
    /// chat's, in their space's own when it keeps its own.
    pub(crate) fn tab_signins(&self, id: TabId, cx: &gpui::App) -> SignIns {
        let browser = self.browser.read(cx);
        let Some(tab) = browser.tabs.get(id) else { return SignIns::Browse };
        if let Owner::Session(session) = &tab.owner {
            if !self.is_browser_chat(session, cx) {
                return SignIns::Sessions;
            }
        }
        match &tab.space {
            Some(space) if browser.tabs.spaces.iter().any(|s| s.id == *space && s.own_signins) => SignIns::Space(space.clone()),
            _ => SignIns::Browse,
        }
    }

    /// Drop tab `id`'s live page when it was built in other sign-ins than
    /// its tab has now (kept, handed to a session, its space's switch): it
    /// loads again at its address when it next shows. False when the page
    /// stays, or there is none.
    pub(super) fn settle_page_signins(&mut self, id: TabId, cx: &mut Context<Self>) -> bool {
        let wanted = self.tab_signins(id, cx);
        let browser = self.browser.read(cx);
        if !browser.states.contains_key(&id) || browser.page_signins.get(&id).is_none_or(|built| *built == wanted) {
            return false;
        }
        crate::baaz_log!("browser: tab {} changes sign-ins; its page loads again", id.0);
        self.drop_tab_page(id, cx);
        true
    }

    /// [`Self::settle_page_signins`] for tabs that just changed owner.
    pub(crate) fn settle_moved_tabs(&mut self, tabs: impl IntoIterator<Item = TabId>, cx: &mut Context<Self>) {
        for id in tabs {
            self.settle_page_signins(id, cx);
        }
    }

    /// Let go of tab `id`'s live page, everywhere it is held: the tab keeps
    /// its address and builds a new page when it next shows.
    pub(super) fn drop_tab_page(&mut self, id: TabId, cx: &mut Context<Self>) {
        self.terminal_service.unregister_tab_page(id.0);
        let keys: Vec<String> = self.browser.update(cx, |browser, _| {
            browser.states.remove(&id);
            browser.page_signins.remove(&id);
            let keys = browser.agent_tabs.iter().filter(|(_, tab)| **tab == id).map(|(key, _)| key.clone()).collect();
            browser.agent_tabs.retain(|_, tab| *tab != id);
            keys
        });
        for key in keys {
            self.terminal_service.unregister_browser(&key);
        }
    }

    /// The Page's "Open in Browse": a session's address opens as the
    /// person's own tab, loaded new with Browse's sign-ins, and the session
    /// keeps its page. With no session open the Page shows the person's tab
    /// already, and a blank page has no address: Browse just shows.
    pub(crate) fn open_page_in_browse(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.ensure_tabs_loaded(cx);
        let owner = self.shown_tab_owner(cx);
        let url = matches!(owner, Owner::Session(_)).then(|| self.pane_tab(cx)).flatten().and_then(|tab| {
            let browser = self.browser.read(cx);
            let live = browser.states.get(&tab).map(|state| state.read(cx).url().to_string());
            live.or_else(|| browser.tabs.get(tab).map(|tab| tab.url.clone()))
        });
        // The tab first: entering Browse with none opens a blank one.
        let space = self.browser.read(cx).browse_space();
        let opened = url.filter(|url| !url.is_empty() && !tabs::is_blank_url(url)).map(|url| {
            self.browser.update(cx, |browser, cx| {
                let after = browser.tabs.active_of(&Owner::Person, space.as_deref());
                let id = browser.tabs.open(space, Owner::Person, &url, after);
                browser.tabs_changed(cx);
                id
            })
        });
        self.browser.update(cx, |browser, cx| browser.set_session_tab(None, cx));
        self.set_mode(crate::layout::Mode::Browse, window, cx);
        if let Some(id) = opened {
            self.select_browse_sidebar_tab(id, window, cx);
        }
    }

    /// Settings › Browser › Agents › Clear…: asks first.
    pub(crate) fn ask_clear_session_signins(&mut self, cx: &mut Context<Self>) {
        self.set_dialog(
            cx,
            crate::overlays::Dialog {
                title: "Clear your sessions\u{2019} sign-ins?".to_owned(),
                detail: "Every site is signed out in your sessions\u{2019} pages, and what those pages stored on this Mac goes with it, a dev server\u{2019}s data too. Browse keeps its sign-ins. This can\u{2019}t be undone.".to_owned(),
                kind: aui::overlay::DialogKind::Warning,
                primary: "Clear sign-ins",
                action: crate::overlays::DialogAction::ClearSessionSignIns,
                archive_target: None,
            },
        );
    }

    /// Clear the sessions' sign-ins now (confirmed): their pages close, the
    /// next ones open in an empty profile, and the old one is deleted. Pages
    /// in Browse are not touched.
    pub(crate) fn clear_session_signins_now(&mut self, cx: &mut Context<Self>) {
        let root = signins::root();
        let old = match signins::renew_sessions(&root) {
            Ok(old) => old,
            Err(error) => {
                crate::baaz_log!("browser: the sessions' sign-ins did not clear: {error}");
                self.overlays.update(cx, |o, cx| o.toast("Couldn\u{2019}t clear the sign-ins", "Baaz couldn\u{2019}t write to its folder. Nothing changed.", cx));
                return;
            }
        };
        self.browser.update(cx, |browser, cx| {
            if browser.peek.as_ref().is_some_and(|peek| peek.signins == SignIns::Sessions) {
                browser.close_peek(cx);
            }
        });
        let open: Vec<TabId> = {
            let browser = self.browser.read(cx);
            browser.states.keys().copied().filter(|id| self.tab_signins(*id, cx) == SignIns::Sessions).collect()
        };
        for id in open {
            self.drop_tab_page(id, cx);
        }
        #[cfg(feature = "cef")]
        aui_cef::forget_profile(&old);
        crate::baaz_log!("browser: the sessions' sign-ins are cleared ({old} let go)");
        // The pages above close on Chromium's own time. What it still writes
        // to the old folder after this goes at the next launch.
        let executor = cx.background_executor().clone();
        cx.background_executor()
            .spawn(async move {
                executor.timer(std::time::Duration::from_secs(2)).await;
                signins::sweep_sessions(&root);
            })
            .detach();
        self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
        self.overlays.update(cx, |o, cx| o.toast("Sign-ins cleared", "Your sessions\u{2019} pages are signed out. Browse is as it was.", cx));
    }

    /// The site information's line on the shown page's sign-ins.
    pub(crate) fn shown_signins_line(&self, cx: &gpui::App) -> Option<String> {
        let id = self.browser.read(cx).browse_centre_shown(cx)?;
        Some(match self.tab_signins(id, cx) {
            SignIns::Browse => "Uses Browse\u{2019}s sign-ins.".to_owned(),
            SignIns::Sessions => "Uses your sessions\u{2019} sign-ins, not Browse\u{2019}s.".to_owned(),
            SignIns::Space(space) => {
                let browser = self.browser.read(cx);
                let name = browser.tabs.spaces.iter().find(|s| s.id == space).map(|s| s.name.as_str()).unwrap_or_default();
                format!("Uses the sign-ins of \u{201C}{name}\u{201D} only.")
            }
        })
    }

    /// The hand-over's second line: whose sign-in a page asks for, when it is
    /// a session's own page. A browser chat's is Browse's, as ever.
    pub(crate) fn sign_in_note(&self, ask: &automation::PersonAsk, session: &str, cx: &gpui::App) -> Option<gpui::SharedString> {
        (ask.kind == "login" && !self.is_browser_chat(session, cx)).then(|| "For your sessions, not Browse".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wk_session_and_browse_receive_different_data_stores() {
        let store = |owner| open_webkit(
            &owner, &(), "https://example.com/", (0, 0, 0, 0), |_, _, _, _, _, store| store,
        );
        assert_eq!(store(SignIns::Browse), WryDataStore::Default);
        assert_eq!(store(SignIns::Sessions), WryDataStore::NonPersistent);
        assert_eq!(store(SignIns::Space("work".into())), WryDataStore::NonPersistent);
    }

    #[test]
    fn cef_session_and_browse_receive_different_request_context_configs() {
        let root = std::env::temp_dir().join(format!("baaz-store-selection-{}", std::process::id()));
        let profile = |owner| open_cef(
            &owner, &root, &(), "https://example.com/", (0, 0, 0, 0), |_, _, _, _, _, profile| profile.map(str::to_owned),
        );
        assert_eq!(profile(SignIns::Browse), None);
        let sessions = profile(SignIns::Sessions).expect("sessions use a named profile");
        let space = profile(SignIns::Space("work".into())).expect("space uses a named profile");
        assert_ne!(sessions, "Default");
        assert_ne!(space, "Default");
        assert_ne!(sessions, space);
    }
}

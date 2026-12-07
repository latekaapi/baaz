//! Browser chats (docs/27 §6, R3): a Baaz session of kind `browser`, started
//! in the hidden browser workspace on Settings › Browser › Assistant's
//! provider and model, held by the window beside the centre's session.
//!
//! The chat's view is never the centre's: it lives in
//! [`Harness::browser_chat`] (set only through
//! [`Harness::set_browser_chat`], which subscribes it), which
//! [`Harness::find_view`] also searches, so
//! the provider open lands on it ([`Harness::land_provider_draft`]) exactly as
//! it lands on a parked draft. Its record is hidden from the Sessions
//! sidebar; the line, the card and its task folder reach it.

use gpui::{AppContext as _, Context, Window};
use crate::layout::LayoutGlobal as _;

use super::Harness;
use crate::browser::assistant::{self, ModelChoice};
use crate::session::{SessionHost, SessionView};

impl Harness {
    /// The provider and model a new browser chat starts with, or `None`
    /// when no provider can start a session.
    pub(crate) fn assistant_choice(&self, cx: &gpui::App) -> Option<ModelChoice> {
        assistant::current_choice(cx)
    }

    /// The browser chat's session id, if one is open.
    pub(crate) fn browser_chat_id(&self, cx: &gpui::App) -> Option<String> {
        self.registry.browser_chat().map(|view| view.read(cx).rt(cx).session_id.clone())
    }

    /// Start a browser chat and send `ask` as its first turn: the view is
    /// drawn at once (the card shows it opening), the provider's child
    /// answers in the background, and the queued send goes out when it
    /// lands. Returns the provisional id, or `None` when no provider can
    /// start (the caller says so in the card).
    pub(crate) fn start_browser_chat(&mut self, ask: String, window: &mut Window, cx: &mut Context<Self>) -> Option<String> {
        let choice = self.assistant_choice(cx)?;
        let workspace = assistant::browser_workspace_dir().to_string_lossy().into_owned();
        let request_id = provider::new_request_id();
        self.register_terminal_session(&request_id, std::path::PathBuf::from(workspace.clone()), choice.provider.as_str(), cx);
        // Hidden before the open runs, as side sessions are: a crash between
        // the open and the record still keeps it out of the sidebar.
        self.set_override(
            &request_id,
            |meta| {
                meta.hidden = true;
                meta.browser_chat = true;
            },
            cx,
        );
        let mode = self.provider_open_mode(choice.provider, Some(&workspace), None, cx);
        let host = SessionHost {
            provider_id: choice.provider.as_str().to_owned(),
            workspace: workspace.clone(),
            overlays: self.overlays.clone(),
            capture: self.capture.clone(),
            terminal_host: Some(self.terminal_host(cx)),
        };
        let view = cx.new(|cx| SessionView::new_provider_opening(request_id.clone(), mode, host, window, cx));
        // The chat's thread starts on its model where the provider takes it
        // there (see `note_fresh_thread`); its ask is queued at once, so the
        // model is never switched or restarted afterwards.
        let start_model = (!choice.model.is_empty() && choice.provider.has(provider::ProviderTrait::ModelAtThreadStart))
            .then(|| choice.model.to_owned());
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, _| rt.note_fresh_thread(start_model.clone())));
        if !choice.model.is_empty() {
            view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.set_model(choice.model, cx)));
        }
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.send_or_queue(ask, cx)));
        self.set_browser_chat(view, cx);
        self.open_state.starts_in_flight.insert(request_id.clone());
        self.spawn_provider_open(choice.provider, None, workspace, request_id.clone(), mode, start_model, cx);
        cx.notify();
        Some(request_id)
    }

    /// Point the card at an existing browser chat, `session`
    /// (its task folder's Open chat): the view must still be live.
    pub(crate) fn show_browser_chat(&mut self, session: &str, cx: &mut Context<Self>) -> bool {
        match self.find_view(session, cx) {
            Some(view) => {
                self.set_browser_chat(view, cx);
                cx.notify();
                true
            }
            None => false,
        }
    }

    /// Make `view` the card's chat and subscribe it (docs/81 A F5). One
    /// chat at a time in the card; the one it replaces parks in the MRU —
    /// busy, so its child is not killed mid-turn (F7), or idle, since with
    /// one chat per tab (owner 2026-11-29) the person comes back to its tab
    /// and finds it there. Idle parked views are capped like any other.
    pub(crate) fn set_browser_chat(&mut self, view: gpui::Entity<SessionView>, cx: &mut Context<Self>) {
        // Shown again from its folder: it leaves the MRU for the line.
        self.registry.forget_view(&view);
        if let Some(old) = self.registry.replace_browser_chat(view.clone()).filter(|old| *old != view) {
            if self.active.as_ref() != Some(&old) {
                let id = old.read(cx).rt(cx).session_id.clone();
                self.registry.park(id, old, cx);
            }
        }
        self.resubscribe_live_views(cx);
        // Its turn and its asks move the agent card over the page.
        self.watch_browser_chat(cx);
    }

    /// Whether `session` is a browser chat (by its record).
    pub(crate) fn is_browser_chat(&self, session: &str, cx: &gpui::App) -> bool {
        self.session_list.read(cx).overrides.get(session).is_some_and(|meta| meta.browser_chat)
    }
}

/// One chat per tab (owner 2026-11-29): which chat a tab has, the card
/// following the tab in front, and a chat ending with its last tab.
impl Harness {
    /// The browser chat `tab` has, if any.
    pub(crate) fn chat_of_tab(&self, tab: crate::browser::TabId, cx: &gpui::App) -> Option<String> {
        self.browser.read(cx).agent_window.tab_chats.get(&tab).cloned()
    }

    /// The tabs `session`'s chat has, in tab order.
    pub(crate) fn tabs_of_chat(&self, session: &str, cx: &gpui::App) -> Vec<crate::browser::TabId> {
        let browser = self.browser.read(cx);
        browser.tabs.tabs.iter().map(|tab| tab.id).filter(|id| browser.agent_window.tab_chats.get(id).is_some_and(|chat| chat == session)).collect()
    }

    /// Give `tab` (one of the person's tabs, its page built) to `session`'s
    /// chat: the chat may read and act on it (read only under Settings ›
    /// Browser › Agents › Your own tabs › Read only), and with `current` it
    /// is the page the chat's tools use when they name no tab — the tab in
    /// front, so the person watches the work.
    pub(crate) fn bind_chat_tab(&mut self, session: &str, tab: crate::browser::TabId, current: bool, cx: &mut Context<Self>) {
        self.browser.update(cx, |browser, _| browser.agent_window.tab_chats.insert(tab, session.to_owned()));
        let Some(state) = self.browser.read(cx).states.get(&tab).cloned() else { return };
        let read_only = crate::layout::Layout::get(cx).agents.your_tabs == crate::browser::agents::YourTabs::ReadOnly;
        self.terminal_service.page_tools.grant_tab(session, tab.0, state.clone(), read_only);
        if current {
            self.terminal_service.page_tools.register_browser(session, state);
            self.browser.update(cx, |browser, _| browser.agent_tabs.insert(session.to_owned(), tab));
        }
    }

    /// The card shows the chat of the tab in front, and that tab is its
    /// chat's page. Moving to a tab with no chat closes a card that showed
    /// another tab's chat: the next ask there starts the tab's own chat. A
    /// chat with no tab at all (an older chat opened from its task folder,
    /// a probe fixture) stays where it is. Runs with every floats sync (each
    /// tab switch, close and page change queues one), outside render.
    pub(crate) fn follow_shown_tab_chat(&mut self, cx: &mut Context<Self>) {
        if crate::layout::Layout::get(cx).mode != crate::layout::Mode::Browse {
            return;
        }
        let shown = self.browser.read(cx).browse_centre_shown(cx);
        let wanted = shown.and_then(|tab| self.chat_of_tab(tab, cx));
        if let (Some(tab), Some(chat)) = (shown, wanted.as_ref()) {
            if self.browser.read(cx).agent_tabs.get(chat) != Some(&tab) {
                self.bind_chat_tab(chat, tab, true, cx);
            }
        }
        let have = self.browser_chat_id(cx);
        if wanted == have || (wanted.is_none() && have.as_ref().is_some_and(|chat| self.tabs_of_chat(chat, cx).is_empty())) {
            return;
        }
        match wanted.and_then(|chat| self.find_view(&chat, cx)) {
            Some(view) => self.set_browser_chat(view, cx),
            None => {
                if let Some(old) = self.registry.take_browser_chat() {
                    let id = old.read(cx).rt(cx).session_id.clone();
                    self.registry.park(id, old, cx);
                    self.watch_browser_chat(cx);
                }
                if self.browser.read(cx).agent_window.card_ui != crate::app::agent_window::CardUi::Closed {
                    self.browser.update(cx, |browser, cx| browser.set_agent_card(crate::app::agent_window::CardUi::Closed, cx));
                }
            }
        }
    }

    /// `tab` closed: it leaves its chat, and a chat with no tab left ends —
    /// its turn stops and it can no longer reach any page.
    pub(crate) fn release_tab_chat(&mut self, tab: crate::browser::TabId, cx: &mut Context<Self>) {
        let Some(chat) = self.browser.update(cx, |browser, _| browser.agent_window.tab_chats.remove(&tab)) else { return };
        if self.browser.read(cx).agent_window.tab_chats.values().any(|other| *other == chat) {
            return;
        }
        self.terminal_service.page_tools.revoke_grants(&chat);
        self.browser.update(cx, |browser, _| browser.agent_tabs.remove(&chat));
        if let Some(view) = self.find_view(&chat, cx) {
            if view.read(cx).rt(cx).busy() {
                view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.interrupt(cx)));
            }
        }
        // The card closes with it (owner 2026-11-29: "Closing the tab still
        // kept that chat open?").
        if self.browser_chat_id(cx).as_deref() == Some(chat.as_str()) {
            if let Some(old) = self.registry.take_browser_chat() {
                self.registry.park(chat, old, cx);
                self.watch_browser_chat(cx);
            }
            self.browser.update(cx, |browser, cx| browser.set_agent_card(crate::app::agent_window::CardUi::Closed, cx));
        }
    }

    /// A chat's provisional id became the id its provider minted: its tabs,
    /// their grants and its current page follow (rule 10).
    pub(crate) fn rekey_browser_chat_tabs(&mut self, old: &str, new: &str, cx: &mut Context<Self>) {
        let tabs = self.tabs_of_chat(old, cx);
        if tabs.is_empty() {
            return;
        }
        let current = self.browser.update(cx, |browser, _| browser.agent_tabs.remove(old));
        self.terminal_service.page_tools.revoke_grants(old);
        for tab in tabs {
            self.bind_chat_tab(new, tab, current == Some(tab), cx);
        }
    }
}

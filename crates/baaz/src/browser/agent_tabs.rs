//! The agent's `browser_tabs` tool on the window (task 4.5 split of
//! `browser/mod.rs`).

use super::*;
use crate::layout::LayoutGlobal as _;

impl Harness {
    /// Answers the agent's `browser_tabs` (docs/27 §6.1): only ever this
    /// session's tabs. A coding session's tabs are its own (its task
    /// folder), opened hidden so a background session moves nothing the
    /// person sees. A browser chat's tabs are the person's tabs it has
    /// (owner 2026-11-29: one chat per tab, working in front of them): the
    /// tab it was asked in and the tabs it opened, which open in front among
    /// the person's tabs and join the chat.
    pub(crate) fn agent_tabs_call(&mut self, call: crate::terminal::service::TabsCall, cx: &mut Context<Self>) {
        use serde_json::{json, Value};
        self.ensure_tabs_loaded(cx);
        let session = call.session.clone();
        let chat = self.is_browser_chat(&session, cx);
        let owner = Owner::Session(session.clone());
        let tab_id = call.params.get("tab").and_then(Value::as_u64).map(TabId);
        let mine = |this: &Self, id: TabId| {
            this.browser.read(cx).tabs.get(id).is_some_and(|tab| tab.owner == owner) || this.chat_of_tab(id, cx).as_deref() == Some(session.as_str())
        };
        // A refusal says what to do instead: a tab of the person's that is
        // not this chat's is read and acted on through the other tools,
        // never managed here.
        let refused = |this: &Self| match tab_id.filter(|id| this.browser.read(cx).tabs.get(*id).is_some()) {
            Some(id) => format!(
                "tab {} is the person's, not this session's: read it and act on it with tab={} in the other browser tools. To open one of its links in a tab of your own, browser_tabs op=open with the link's address from browser_snapshot",
                id.0, id.0
            ),
            None => String::from("no such tab in this session: browser_tabs lists them"),
        };
        let outcome: Result<Value, String> = match call.params.get("op").and_then(Value::as_str).unwrap_or("list") {
            "list" => {
                let current = self.browser.read(cx).agent_tabs.get(&session).copied().or_else(|| self.browser.read(cx).tabs.active_of(&owner, None));
                let tabs: Vec<Value> = self
                    .browser
                    .read(cx)
                    .tabs
                    .tabs
                    .iter()
                    .filter(|tab| mine(self, tab.id))
                    .map(|tab| json!({"tab": tab.id.0, "url": tab.url, "title": tab.title, "current": Some(tab.id) == current}))
                    .collect();
                // docs/90 2.8: a worker with no tab of its own sees its
                // lead's, to read (the other tools refuse acting on them).
                let lead = tabs.is_empty().then(|| self.terminal_service.worker_lead(&session)).flatten();
                match lead {
                    Some(lead) => {
                        let lead_owner = Owner::Session(lead.clone());
                        let current = self.browser.read(cx).agent_tabs.get(&lead).copied().or_else(|| self.browser.read(cx).tabs.active_of(&lead_owner, None));
                        let tabs: Vec<Value> = self
                            .browser
                            .read(cx)
                            .tabs
                            .tabs
                            .iter()
                            .filter(|tab| tab.owner == lead_owner)
                            .map(|tab| json!({"tab": tab.id.0, "url": tab.url, "title": tab.title, "current": Some(tab.id) == current, "lead": true}))
                            .collect();
                        Ok(json!({"tabs": tabs, "note": "you have no tab of your own: these are your lead's, to read and never act on; browser_navigate opens your own"}))
                    }
                    None => Ok(json!({ "tabs": tabs })),
                }
            }
            "open" => {
                let url = call.params.get("url").and_then(Value::as_str).unwrap_or(BLANK).to_owned();
                if !crate::terminal::service::browser_url_allowed(&url) {
                    Err(format!("refused URL: {url} (tabs open http, https, file, or about:blank)"))
                } else if chat {
                    let space = self.browser.read(cx).browse_space();
                    let after = self.browser.read(cx).agent_tabs.get(&session).copied().filter(|id| self.browser.read(cx).tabs.get(*id).is_some_and(|tab| tab.owner == Owner::Person));
                    let id = self.browser.update(cx, |browser, _| browser.tabs.open(space, Owner::Person, &url, after));
                    self.browser.update(cx, |browser, _| browser.agent_window.tab_chats.insert(id, session.clone()));
                    self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
                    let key = session.clone();
                    self.run_on_main(cx, move |this, window, cx| this.show_chat_tab(&key, id, window, cx));
                    Ok(json!({"tab": id.0, "url": url, "current": true}))
                } else if let Some(main) = self.window_sync.handle {
                    let space = self.browser.read(cx).browse_space();
                    let id = self.browser.update(cx, |browser, _| browser.tabs.open(space, owner.clone(), &url, None));
                    self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
                    let this = cx.entity();
                    let key = session.clone();
                    cx.defer(move |cx| {
                        let _ = main.update(cx, move |_, window, cx| {
                            this.update(cx, |this, cx| {
                                // docs/90 8.2 (F-105): the opened tab becomes the
                                // session's page and the pane shows it, as
                                // `browser_navigate` does — the person watches
                                // the page the agent works in.
                                this.ensure_tab_page(&key, id, window, cx);
                                this.browser.update(cx, |browser, cx| {
                                    browser.tabs.activate(id);
                                    browser.tabs_changed(cx);
                                });
                                this.show_browser_for_agent(&key, cx);
                                this.sleep_old_session_pages(cx);
                            });
                        });
                    });
                    Ok(json!({"tab": id.0, "url": url, "current": true}))
                } else {
                    Err(String::from("the window is not ready"))
                }
            }
            "close" => match tab_id.filter(|id| mine(self, *id)) {
                Some(id) => {
                    self.terminal_service.unregister_tab_page(id.0);
                    let key = if chat { super::HOME_KEY.to_owned() } else { session.clone() };
                    self.run_on_main(cx, move |this, window, cx| this.close_tab(&key, id, window, cx));
                    Ok(json!({"closed": id.0}))
                }
                None => Err(refused(self)),
            },
            "activate" => match tab_id.filter(|id| mine(self, *id)) {
                Some(id) if chat => {
                    let key = session.clone();
                    self.run_on_main(cx, move |this, window, cx| this.show_chat_tab(&key, id, window, cx));
                    Ok(json!({"current": id.0}))
                }
                Some(id) => {
                    self.browser.update(cx, |browser, _| browser.tabs.activate(id));
                    self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
                    let key = session.clone();
                    self.run_on_main(cx, move |this, window, cx| {
                        this.ensure_tab_page(&key, id, window, cx);
                        this.sleep_old_session_pages(cx);
                    });
                    Ok(json!({"current": id.0}))
                }
                None => Err(refused(self)),
            },
            // The service's own op: a page tool named a tab whose page sleeps.
            crate::terminal::service::WAKE_TAB => match tab_id.filter(|id| mine(self, *id)) {
                Some(id) => {
                    let key = if chat { super::HOME_KEY.to_owned() } else { session.clone() };
                    let agent = session.clone();
                    self.run_on_main(cx, move |this, window, cx| {
                        if chat {
                            this.ensure_tab_page(&key, id, window, cx);
                            this.bind_chat_tab(&agent, id, false, cx);
                            return;
                        }
                        // It wakes where it is: the session's current page stays.
                        let current = this.browser.read(cx).agent_tabs.get(&key).copied();
                        this.ensure_tab_page(&key, id, window, cx);
                        if let Some(current) = current.filter(|current| *current != id) {
                            if let Some(state) = this.browser.read(cx).states.get(&current).cloned() {
                                this.register_tab_page(&key, current, &state, cx);
                            }
                        }
                        this.sleep_old_session_pages(cx);
                    });
                    Ok(json!({"waking": id.0}))
                }
                None => Err(refused(self)),
            },
            "name" => match tab_id.filter(|id| mine(self, *id)) {
                Some(id) => {
                    let name = call.params.get("name").and_then(Value::as_str).unwrap_or("").to_owned();
                    let url = self.browser.read(cx).tabs.get(id).map(|tab| tab.url.clone()).unwrap_or_default();
                    self.browser.update(cx, |browser, _| browser.tabs.set_url_title(id, &url, &name));
                    self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
                    Ok(json!({"named": id.0}))
                }
                None => Err(refused(self)),
            },
            other => Err(format!("unknown op {other}: list, open, close, activate or name")),
        };
        crate::terminal::service::answer_tabs(&call, outcome);
    }

    /// Bring a browser chat's tab `id` to the front, its page built, as the
    /// chat's current page: the person watches what it does there.
    pub(crate) fn show_chat_tab(&mut self, session: &str, id: TabId, window: &mut Window, cx: &mut Context<Self>) {
        if self.browser.read(cx).tabs.get(id).is_none() {
            return;
        }
        if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
            self.select_browse_sidebar_tab(id, window, cx);
        } else {
            self.ensure_tab_page(super::HOME_KEY, id, window, cx);
        }
        self.bind_chat_tab(session, id, true, cx);
    }
}

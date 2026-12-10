//! Switching modes keeps your place: in Browse the sidebar's
//! footer says what waits on the person ("Needs you" with its count) and
//! names the session Sessions stood on; in Sessions a session that owns
//! pages says "N pages" on its row and in its header, and the click opens
//! them.
//!
//! "The session Sessions stood on" is the open session: a mode switch
//! leaves it open ([`Harness::set_mode`]), so Browse names it and the way
//! back lands on it. With nothing open it is the newest listed session.
//!
//! Part of [`Harness`]; see [`crate::app`] for what the entity owns.

use super::*;

use aui::screens::sidebar::LastSession;

use crate::browser::Owner;
use crate::sidebar::SessionRow as _;

/// What the pages of a session open on: its Page in the pane when it owns
/// one, Browse on its task folder when it owns several (the Page shows one
/// page at a time; its Recent pages menu lists the others too since A-017,
/// but the task folder is where several are laid out side by side).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PagesOpen {
    /// One page: Sessions, the session open, its Page in the pane.
    Page(crate::browser::TabId),
    /// Several: Browse on the session's own tab, its task folder listing
    /// every page.
    Browse(crate::browser::TabId),
}

/// Where a session's pages open, from what it owns (`tabs`, strip order)
/// and which of them is its active one. `None` when it owns none.
pub(crate) fn pages_open(tabs: &[crate::browser::TabId], active: Option<crate::browser::TabId>) -> Option<PagesOpen> {
    let first = *tabs.first()?;
    let shown = active.filter(|id| tabs.contains(id)).unwrap_or(first);
    Some(if tabs.len() == 1 { PagesOpen::Page(shown) } else { PagesOpen::Browse(shown) })
}

impl Harness {
    /// Set the window's mode, idempotently: asking for the current mode
    /// sets nothing (in Browse it still ensures the blank tab, so
    /// `mode:browse` twice never strands an empty centre) and never
    /// toggles. The open session, the sidebar's scroll and the shown tab
    /// are single states that a switch leaves alone. Browse's right pane
    /// stands closed: the Sessions pane waits aside and comes back
    /// ([`layout::Layout::enter_browse`]).
    pub(crate) fn set_mode(&mut self, mode: layout::Mode, window: &mut Window, cx: &mut Context<Self>) {
        if layout::Layout::get(cx).mode == mode {
            if mode == layout::Mode::Browse {
                self.ensure_browse_tab(window, cx);
            }
            return;
        }
        layout::Layout::stage(cx, |layout| layout.mode = mode);
        // The Skills page stands in the Sessions centre: the web page the
        // person switched to is what shows.
        self.leave_skills(cx);
        // One sidebar for both modes (owner, 2026-10-12): the switch lives
        // in the chrome row, so a mode change never opens or closes the
        // column on its own.
        // The switch leaves the address field (its dropdown belongs to
        // Browse's centre) and resets the page-holds edge.
        // `leave_browse_address` skips its refocus off Browse.
        self.browser.update(cx, |browser, _| browser.browse_last_holds = false);
        self.leave_browse_address(window, cx);
        // A menu belongs to the mode it opened in; left open it would hide a
        // page. (A modal follows the mode: its entry's host is `Modal`.)
        self.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
        // The CEF claim check filters `BaazBrowse` rows by this flag, set
        // here (never read from gpui state inside the router callback).
        crate::keymap::set_claim_live_browse(mode == layout::Mode::Browse);
        layout::Layout::update(cx, |layout| match mode {
            layout::Mode::Browse => layout.enter_browse(),
            layout::Mode::Sessions => layout.leave_browse(),
        });
        // The sidebar's new rows fade in (the pane asks for its own frames
        // while the fade runs).
        let at = cx.background_executor().now();
        self.sidebar_pane.update(cx, |pane, _| pane.start_mode_fade(at));
        if mode == layout::Mode::Browse {
            self.ensure_browse_tab(window, cx);
        }
        self.prewarm_browser_if_needed(cx);
        self.refresh_right_now(cx);
    }

    /// Common window chrome, with a title and actions only in Sessions.
    pub(super) fn render_bar_chrome(&self, window: &mut Window, cx: &mut Context<Self>) -> BarChrome {
        let lead = self.render_sidebar_toggle(cx);
        let switch_to = cx.entity().downgrade();
        let shown = match crate::layout::Layout::get(cx).mode {
            layout::Mode::Browse => aui::screens::sidebar::Mode::Browse,
            _ => aui::screens::sidebar::Mode::Sessions,
        };
        let switch = aui::screens::sidebar::mode_switch("bar-modes", shown)
            .on_switch(move |mode, window, cx| {
                let target = match mode {
                    aui::screens::sidebar::Mode::Sessions => layout::Mode::Sessions,
                    aui::screens::sidebar::Mode::Browse => layout::Mode::Browse,
                };
                let _ = switch_to.update(cx, |this, cx| this.set_mode(target, window, cx));
            })
            .into_any_element();
        if crate::layout::Layout::get(cx).mode == layout::Mode::Browse {
            // Browse: the page controls and the address live in the sidebar's
            // own header; the centre is the page, so the row shows nothing.
            BarChrome { lead, switch: Some(switch), title: None, right: None, end: None }
        } else {
            BarChrome {
                lead,
                switch: Some(switch),
                title: Some(self.render_session_title(window, cx)),
                right: Some(self.session_header_actions(cx)),
                end: Some(self.session_header_end(cx)),
            }
        }
    }

    /// Browse's footer facts: how many sessions wait on the
    /// person (the Sessions nav row's own count) and the session Sessions
    /// stood on — the open one (its chain head, as its row names it), else
    /// the newest listed one — with its row's state mark.
    pub(crate) fn browse_context(&self, cx: &gpui::App) -> (u32, Option<LastSession>) {
        let visible = self.visible_sessions(cx);
        let needs_you = crate::attention::waiting(visible.iter()).len() as u32;
        let open = self.active_id(cx).map(|id| self.chain_head(&id, cx));
        let last = match open {
            Some(head) => {
                let entry = visible.iter().find(|entry| entry.id == head);
                let title = self.collapsed_head_label(&head, cx).unwrap_or_else(|| crate::sidebar::UNNAMED.to_owned());
                Some(last_session(head, title, entry))
            }
            None => visible.first().map(|entry| last_session(entry.id.clone(), entry.label.clone(), Some(entry))),
        };
        (needs_you, last)
    }

    /// The Browse footer's "Needs you": back to Sessions showing only what
    /// waits (the nav row's filter, turned on) with the first waiting
    /// session open — the sidebar's order, as ⌘⇧J walks it. Nothing waiting
    /// does nothing.
    pub(crate) fn back_to_needs_you(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let visible = self.visible_sessions(cx);
        let order: Vec<String> = crate::attention::waiting(visible.iter()).into_iter().map(|row| row.id.clone()).collect();
        let Some(first) = crate::attention::next_waiting(&order, None) else { return };
        if !crate::attention::Notifier::filter_on(cx) {
            self.toggle_needs_you_filter(cx);
        }
        self.set_mode(crate::layout::Mode::Sessions, window, cx);
        if self.active_id(cx).map(|id| self.chain_head(&id, cx)).as_deref() != Some(first.as_str()) {
            self.resume_quiet(first, window, cx);
        }
    }

    /// The Browse footer's last session: back to Sessions on it — it is
    /// still open when it was the open one, so only the mode moves.
    pub(crate) fn back_to_session(&mut self, session_id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.set_mode(crate::layout::Mode::Sessions, window, cx);
        if self.active_id(cx).map(|id| self.chain_head(&id, cx)).as_deref() != Some(session_id.as_str()) {
            self.resume_quiet(session_id, window, cx);
        }
    }

    /// The pages `session_id` owns, in strip order, and its active one.
    fn session_pages(&self, session_id: &str, cx: &gpui::App) -> (Vec<crate::browser::TabId>, Option<crate::browser::TabId>) {
        let browser = self.browser.read(cx);
        let owner = Owner::Session(session_id.to_owned());
        let tabs = browser.tabs.ordered_tabs(&owner, None).iter().map(|tab| tab.id).collect();
        (tabs, browser.tabs.active_of(&owner, None))
    }

    /// "N pages" on a row or in the header: one page opens
    /// on the session's Page (Sessions, the session open, the pane on its
    /// Page on that tab); several open Browse on the session's own tab,
    /// where its task folder lists every page. False when it owns none.
    pub(crate) fn open_session_pages(&mut self, session_id: String, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.ensure_tabs_loaded(cx);
        let (tabs, active) = self.session_pages(&session_id, cx);
        match pages_open(&tabs, active) {
            None => false,
            Some(PagesOpen::Page(tab)) => {
                self.browser.update(cx, |browser, _| browser.tabs.activate(tab));
                self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
                if crate::layout::Layout::get(cx).mode == crate::layout::Mode::Browse {
                    self.set_mode(crate::layout::Mode::Sessions, window, cx);
                }
                if self.active_id(cx).as_deref() == Some(session_id.as_str()) {
                    self.open_right_on(crate::layout::RightKind::Browser, cx);
                } else {
                    // The pane opens on the Page wherever the landing restores
                    // it from (as the row's "N running" does for Tasks).
                    let mut state = self
                        .session_list
                        .read(cx)
                        .overrides
                        .get(&session_id)
                        .and_then(|meta| meta.right.clone())
                        .unwrap_or_default();
                    state.open = true;
                    state.kind = crate::layout::RightKind::Browser;
                    self.store_right_state_cheap(&session_id, state, cx);
                    self.resume_quiet(session_id, window, cx);
                    self.open_right_on(crate::layout::RightKind::Browser, cx);
                }
                true
            }
            Some(PagesOpen::Browse(tab)) => {
                self.set_mode(crate::layout::Mode::Browse, window, cx);
                self.browse_sidebar_tab(tab, false, window, cx);
                true
            }
        }
    }

    /// The open session's page count, for the header's "N pages" (zero
    /// with no session open or no pages).
    pub(crate) fn active_page_count(&self, cx: &gpui::App) -> u32 {
        let Some(id) = self.active_id(cx) else { return 0 };
        let browser = self.browser.read(cx);
        if !browser.tabs_loaded {
            return 0;
        }
        // A blank tab is no page (see `session_page_counts`).
        browser.tabs.tabs_of(&Owner::Session(id)).iter().filter(|tab| !crate::browser::tabs::is_blank_url(&tab.url)).count() as u32
    }

    #[cfg(feature = "probe")]
    /// `pages-fixture` (or `pages-fixture:<session_id>[,<n>]`): capture aid — `n` pages (2 by
    /// default, at most 9) owned by that sidebar row (the open session with
    /// no id), as tabs of its own on fixed `example.com` paths; no page is
    /// loaded. No such row (or no session open), a bad count, or a session
    /// that already owns pages fails the step.
    pub(crate) fn step_pages_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (named, count) = match rest.split_once(',') {
            Some((id, n)) => (id.trim(), n.trim().parse::<u32>().map_err(|_| format!("pages-fixture: `{n}` is not a count"))?),
            None => (rest.trim(), 2),
        };
        if !(1..=9).contains(&count) {
            return Err(format!("pages-fixture takes 1 to 9 pages, not {count}"));
        }
        let id = if named.is_empty() {
            self.active_id(cx).ok_or("pages-fixture: no session is open and none was named")?
        } else if self.session_list.read(cx).sessions.iter().any(|entry| entry.id == named) {
            named.to_owned()
        } else {
            return Err(format!("no session row `{named}`"));
        };
        let id = id.as_str();
        self.ensure_tabs_loaded(cx);
        let owner = Owner::Session(id.to_owned());
        if !self.browser.read(cx).tabs.tabs_of(&owner).is_empty() {
            return Err(format!("`{id}` already owns pages"));
        }
        for n in 1..=count {
            let url = format!("https://example.com/page-{n}");
            self.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), &url, None));
        }
        self.browser.update(cx, |browser, cx| browser.tabs_changed(cx));
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `browse-footer:<needs-you|last>`: the Browse footer's row click.
    /// Outside Browse, or a row the footer does not show, fails the step.
    pub(crate) fn step_browse_footer(&mut self, rest: &str, window: &mut Window, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if crate::layout::Layout::get(cx).mode != crate::layout::Mode::Browse {
            return Err("browse-footer: not in Browse".into());
        }
        let (needs_you, last) = self.browse_context(cx);
        match rest.trim() {
            "needs-you" if needs_you > 0 => self.back_to_needs_you(window, cx),
            "needs-you" => return Err("browse-footer: nothing waits on you".into()),
            "last" => match last {
                Some(last) => self.back_to_session(last.id.to_string(), window, cx),
                None => return Err("browse-footer: no session to go back to".into()),
            },
            other => return Err(format!("browse-footer takes needs-you or last, not `{other}`")),
        }
        Ok(())
    }
}

/// The footer's last-session row for `id`, its words and its row's state.
fn last_session(id: String, title: String, entry: Option<&SessionEntry>) -> LastSession {
    let (state, unread) = entry.map_or((aui_tokens::AgentState::Idle, false), |entry| {
        (entry.state(), entry.session_state() == crate::sidebar::SessionState::DoneUnread)
    });
    LastSession { id: id.into(), title: title.into(), state, unread }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::{pages_open, PagesOpen};
    use crate::browser::TabId;

    #[test]
    fn one_page_opens_the_page_and_several_open_browse_on_the_active_one() {
        let (a, b) = (TabId(1), TabId(2));
        assert_eq!(pages_open(&[], None), None, "no pages: nothing to open");
        assert_eq!(pages_open(&[a], None), Some(PagesOpen::Page(a)));
        assert_eq!(pages_open(&[a, b], Some(b)), Some(PagesOpen::Browse(b)), "the session's active page");
        assert_eq!(pages_open(&[a, b], None), Some(PagesOpen::Browse(a)), "else its first");
        assert_eq!(pages_open(&[a, b], Some(TabId(9))), Some(PagesOpen::Browse(a)), "an active id it no longer owns is ignored");
    }
}

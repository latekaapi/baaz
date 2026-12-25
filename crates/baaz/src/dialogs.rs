//! What floats over the window: the modal, the toast stack and the header's
//! menus.
//!
//! [`crate::overlays`] owns the state — which modal is up, which menu is open,
//! where its selection sits, what the menus are built from. The modal is its
//! own view, [`DialogView`] (plan 4.6): this module owns it, the root's side
//! that opens it and maps its buttons, and the elements of the menus the
//! **window** anchors. The palette is its own view too
//! ([`crate::palette`]); the two menus the sidebar anchors live in
//! [`crate::sidebar_view`], and the composer's own chip menus in
//! [`crate::session`], because a picker is anchored to the affordance that
//! opened it and only its owner knows where that is.
//!
//! Everything here goes through `aui::overlay::popover_layer`, so the paint
//! order stays the single one the library defines, and a deterministic capture
//! draws the dialog and the toast stack settled rather than rising in: an
//! enter presence never lands on the same frame twice.

use aui::feedback::ToastKind;
use aui::keys::{Cancel, Confirm};
use aui::nav::{view_menu, MenuRow};
use aui::overlay::{
    anchored_menu, dialog, popover_layer, DialogKind, MenuAlign, MenuSide,
};
use aui::transcript::handoff_confirm;
use aui_tokens::{scale, AuiStyled, TextRole};
use gpui::{
    div, prelude::*, px, AnyElement, Context, SharedString, Window,
};
use aui::interact::dismiss_layer;
use aui::util::v_flex;

use crate::app::Harness;
use crate::layout::{self, RightKind};
use crate::overlays::{Command, Dialog, DialogAction, Menu, MenuKind, PaletteKind};
use crate::wire::WireCall;
use crate::{files, skills};
use crate::layout::LayoutGlobal as _;

/// A form's stable card and scrim IDs. Skills, MCP, and configured agents
/// share the same compact arrangement of the library's modal parts.
pub(crate) struct FormDialog {
    card: &'static str,
    scrim: &'static str,
}

pub(crate) const SKILLS_FORM: FormDialog = FormDialog { card: "skills-dialog-card", scrim: "skills-dialog-scrim" };
pub(crate) const AGENT_FORM: FormDialog = FormDialog { card: "settings-agent-sheet", scrim: "settings-agent-sheet-scrim" };
pub(crate) const MCP_FORM: FormDialog = FormDialog { card: "settings-mcp-sheet", scrim: "settings-mcp-sheet-scrim" };

/// The form panel supplies the inset on all sides, so its header takes just
/// the height of the title line.
pub(crate) fn form_body(title: impl Into<SharedString>, cx: &gpui::App) -> gpui::Div {
    let header = aui::overlay::modal_header(title, None, None, cx)
        .h_auto().px_0().border_b_0();
    v_flex().w_full().gap(px(scale::SP_3)).child(header)
}

impl FormDialog {
    pub(crate) fn show<const N: usize>(
        &self,
        title: impl Into<SharedString>,
        body: gpui::Div,
        actions: [aui::data::Button; N],
        cx: &gpui::App,
    ) -> AnyElement {
        let actions = actions.into_iter().map(|button| button.into_any_element()).collect();
        let footer = aui::overlay::modal_footer(None, actions).px_0().pb_0().gap(px(scale::SP_2));
        let panel = aui::overlay::modal_panel(520.0, cx)
            .id(self.card)
            .p(px(aui::overlay::MODAL_PAD))
            .role(gpui::Role::Dialog)
            .aria_label(title.into())
            .child(body.child(footer));
        aui::screens::sheet_scrim(self.scrim, panel, None)
    }
}

/// The overflow row that hands a worktree's changes to the project root.
const MOVE_BACK_LABEL: &str = "Move back to project folder";
/// The overflow row that closes a worker's task merged by hand.
const MARK_MERGED_LABEL: &str = "Mark as merged";
/// The overflow row that lets a worker stopped at its budget go on.
const GIVE_MORE_LABEL: &str = "Give it more time and tokens";
/// The overflow row that undoes the newest undoable turn.
const UNDO_LAST_LABEL: &str = "Undo last turn";
/// The header menu's Run rows.
const RUN_LABEL: &str = "Run";
const SHOW_RUN_LABEL: &str = "Show run";
const STOP_RUN_LABEL: &str = "Stop run";

/// What only the open session has, after the session menu's own rows in
/// the header's ⋯ (the header's ⋯ IS the session's one menu),
/// in row order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostRow {
    Run,
    ShowRun,
    StopRun,
    UndoLastTurn,
    MoveBack,
    GiveMore,
    MarkMerged,
    OpenProject,
}

/// The header ⋯'s own rows after the session menu's: Run — or Show run and
/// Stop run while it runs — only where the session's folder declares `run`
/// (`run`), Undo last turn only while a finished turn can be
/// undone (`undo_last`), Move back only for a worktree session
/// whose provider can resume it in the project folder (`move_back`),
/// Give it more only for a worker Baaz stopped at its budget, and Mark as
/// merged only for one whose task ended with its work still on its own
/// branch (`worker`),
/// and "Open project in …" (`open_project`, the row's words)
/// only while Settings › General › "Open files in" names an installed
/// editor. Rename, Pin, Fork, Continue in…, Move to project,
/// Reveal folder, Archive and Delete… are the session menu's
/// ([`Harness::row_menu_offers`]), drawn by the same builder as the row's.
fn host_rows(run: Option<crate::project_run::RunOffer>, undo_last: bool, move_back: bool, worker: Option<&crate::orchestra::WorkerOffer>, open_project: Option<String>) -> (Vec<SharedString>, Vec<HostRow>) {
    use crate::project_run::RunOffer;
    let mut rows: Vec<SharedString> = Vec::new();
    let mut actions = Vec::new();
    match run {
        Some(RunOffer::Idle) => {
            rows.push(RUN_LABEL.into());
            actions.push(HostRow::Run);
        }
        Some(RunOffer::Running) => {
            rows.push(SHOW_RUN_LABEL.into());
            actions.push(HostRow::ShowRun);
            rows.push(STOP_RUN_LABEL.into());
            actions.push(HostRow::StopRun);
        }
        None => {}
    }
    if undo_last {
        rows.push(UNDO_LAST_LABEL.into());
        actions.push(HostRow::UndoLastTurn);
    }
    if move_back {
        rows.push(MOVE_BACK_LABEL.into());
        actions.push(HostRow::MoveBack);
    }
    if worker.is_some_and(|offer| offer.more) {
        rows.push(GIVE_MORE_LABEL.into());
        actions.push(HostRow::GiveMore);
    }
    if worker.is_some_and(|offer| offer.merged) {
        rows.push(MARK_MERGED_LABEL.into());
        actions.push(HostRow::MarkMerged);
    }
    if let Some(label) = open_project {
        rows.push(label.into());
        actions.push(HostRow::OpenProject);
    }
    (rows, actions)
}

/// The session's one menu seated under the header's ⋯: the library's
/// [`aui::screens::sidebar::session_menu_on`], built at draw time (it keeps
/// its submenu's hover in window state), its submenu on the left so it
/// opens inside the window.
/// What the session menu reports a pick through.
type SessionMenuHandler = std::rc::Rc<dyn Fn(aui::screens::sidebar::SidebarIntent, &mut Window, &mut gpui::App)>;

#[derive(IntoElement)]
struct HeaderSessionMenu {
    session: aui::nav::SessionSummary,
    offers: aui::screens::sidebar::RowMenuOffers,
    on_intent: SessionMenuHandler,
}

impl RenderOnce for HeaderSessionMenu {
    fn render(self, window: &mut Window, cx: &mut gpui::App) -> impl IntoElement {
        aui::screens::sidebar::session_menu_on(
            "overflow",
            &self.session,
            &self.offers,
            aui::overlay::SubmenuSide::Left,
            Some(self.on_intent),
            window,
            cx,
        )
    }
}

/// The modal dialog as its own view (plan 4.6): the dialog's content, its
/// focus, its buttons. The root opens it ([`Harness::set_dialog`]), pushes
/// what it reads from the root each frame ([`DialogFacts`]), and maps its
/// buttons ([`DialogEvent`]) onto the root's own work; Escape, the scrim and
/// ✕ dismiss it through the overlay stack ([`gpui::DismissEvent`]).
pub(crate) struct DialogView {
    dialog: Dialog,
    /// What the root pushed this frame.
    facts: DialogFacts,
    focus: gpui::FocusHandle,
}

/// What the dialog reads from the root, pushed each frame it draws.
#[derive(Default)]
pub(crate) struct DialogFacts {
    /// The handoff confirm's frozen facts, when the dialog is the handoff
    /// confirm.
    handoff: Option<crate::handoff::HandoffConfirmState>,
    /// Drawn settled (a scripted capture): no rising in.
    still: bool,
}

/// A dialog button pressed.
#[derive(Clone, Debug)]
pub(crate) enum DialogEvent {
    /// The primary button: `action` on the `target` that rode the dialog.
    Primary { action: DialogAction, target: Option<String> },
    /// The secondary button (Cancel, Dismiss, "Not now").
    Secondary { action: DialogAction },
    /// Open the release page from About.
    ViewRelease,
}

impl gpui::EventEmitter<DialogEvent> for DialogView {}

/// A handler that has the view emit `make()`'s event.
fn emitter<V: gpui::EventEmitter<E>, E: 'static>(cx: &mut Context<V>, make: impl Fn() -> E + 'static) -> impl Fn(&mut Window, &mut gpui::App) + 'static {
    let me = cx.entity().downgrade();
    move |_, cx| {
        let _ = me.update(cx, |_, cx| cx.emit(make()));
    }
}
impl gpui::EventEmitter<gpui::DismissEvent> for DialogView {}

impl gpui::Focusable for DialogView {
    fn focus_handle(&self, _: &gpui::App) -> gpui::FocusHandle {
        self.focus.clone()
    }
}

impl DialogView {
    fn new(dialog: Dialog, cx: &mut Context<Self>) -> Self {
        DialogView { dialog, facts: DialogFacts::default(), focus: cx.focus_handle() }
    }

    /// The modal layer around `card`: the menu key context on the dialog's
    /// focus, Escape popping the overlay stack like anywhere else (a menu
    /// opened over the dialog closes first).
    fn layer(&self, card: AnyElement, cx: &mut Context<Self>) -> AnyElement {
        popover_layer(
            div()
                .absolute()
                .inset_0()
                .key_context(aui::keys::MENU_CONTEXT)
                .track_focus(&self.focus)
                .on_action(cx.listener(|_, _: &Cancel, _, cx| cx.emit(gpui::DismissEvent)))
                // ⏎ acknowledges information without following links. A dialog that
                // would do something waits for its own button, and an error
                // that came up while the person typed is not closed unread.
                .on_action(cx.listener(|this, _: &Confirm, _, cx| {
                    if matches!(this.dialog.action, DialogAction::Dismiss | DialogAction::About { .. })
                        && this.dialog.kind == aui::overlay::DialogKind::Info
                    {
                        cx.emit(gpui::DismissEvent);
                    }
                }))
                .child(card),
        )
        .into_any_element()
    }

    /// The handoff confirm: the library's own dialog — the destination row,
    /// the Carried / Not carried lists the card draws, the pack size and the
    /// honest fresh-start note — over the same modal layer every other
    /// dialog uses. Cancel closes it (the frozen facts leave with it);
    /// Continue starts the run.
    fn render_handoff(&self, state: crate::handoff::HandoffConfirmState, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let action = self.dialog.action;
        let target = self.dialog.archive_target.clone();
        let model = if state.to_model.trim().is_empty() { "provider default".to_owned() } else { state.to_model };
        let build = |cx: &mut Context<Self>| handoff_confirm(
            "handoff-confirm",
            crate::handoff::wire_provider(state.to),
            model,
            &state.carried,
            &state.lost,
            Some(state.pack_tokens),
        )
        .on_primary(emitter(cx, move || DialogEvent::Primary { action, target: target.clone() }))
        .on_secondary(emitter(cx, move || DialogEvent::Secondary { action }))
        .on_dismiss(emitter(cx, || gpui::DismissEvent));
        let build = |cx: &mut Context<Self>| {
            let card = build(cx);
            if crate::runtime::captures() { card.at_rest() } else { card }
        };
        let name = state.agent.as_deref().and_then(|id| crate::runtime::acp_agents()?.select(Some(id))).map(|agent| agent.name);
        let card = if let Some(name) = name {
            crate::providers::with_agent_name(name, || build(cx).render(window, cx).into_any_element())
        } else {
            build(cx).into_any_element()
        };
        self.layer(card, cx)
    }
}

impl Render for DialogView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.dialog.action == DialogAction::HandoffConfirm {
            if let Some(state) = self.facts.handoff.clone() {
                return self.render_handoff(state, window, cx);
            }
        }
        let modal = &self.dialog;
        let (title, detail, kind, primary_label, action, target) =
            (modal.title.clone(), modal.detail.clone(), modal.kind, modal.primary, modal.action, modal.archive_target.clone());
        let danger = matches!(
            action,
            DialogAction::Archive
                | DialogAction::RemoveProject
                | DialogAction::QuitWithWorkRunning
                | DialogAction::CloseTerminalTab
                | DialogAction::ProviderSignOut
                | DialogAction::DeleteSpace
                | DialogAction::ClearHistory
                | DialogAction::ClearSessionSignIns
                | DialogAction::ClearPromptHistory
                | DialogAction::TrashTranscript
                | DialogAction::DeleteSession
                | DialogAction::UndoChanges
                | DialogAction::StopTurn
                | DialogAction::AgentPush
        );
        // A dialog whose primary already dismisses it needs no second
        // dismissal. About can offer the packaged notices instead. The danger
        // dialog keeps Cancel beside Archive; the others keep Dismiss beside
        // Reconnect / Sign in / Done.
        let secondary = match (danger, action) {
            (true, _) => Some("Cancel"),
            (false, DialogAction::Dismiss | DialogAction::About { notices: false }) => None,
            (false, DialogAction::About { notices: true }) => Some("Third-party notices"),
            (false, DialogAction::RunProject) => Some("Cancel"),
            (false, DialogAction::SetupWorktree) => Some("Skip"),
            (false, _) => Some("Dismiss"),
        };
        // Critical errors (`DialogKind::Error`) lead the library dialog with
        // the error mascot (56 pt, at the head of the body) in place of the
        // kind tile; confirmations keep the tile, and the toast stack stays
        // text-only.
        let mascot = (kind == DialogKind::Error).then(|| crate::mascot::error_mascot(crate::mascot::ErrorMascot::classify(&title, &detail)));
        let mut card = dialog("dialog", title).kind(kind).danger(danger).primary(primary_label);
        let version = crate::updates::available(layout::Layout::get(cx));
        if let (DialogAction::About { .. }, Some(tag)) = (action, version) {
            let tag = tag.to_owned();
            let view = cx.entity().downgrade();
            card = card.rich_body(move |p, cx| {
                let view = view.clone();
                let row = crate::updates::notice("about-release", &tag).on_action(move |_, cx| {
                    let _ = view.update(cx, |_, cx| cx.emit(DialogEvent::ViewRelease));
                });
                v_flex().gap(px(scale::SP_4))
                    .child(div().w_full().text_role(TextRole::Body, cx).text_color(p.fg_muted).child(detail.clone()))
                    .child(row)
                    .into_any_element()
            });
        } else {
            card = card.body(detail);
        }
        if let Some(mascot) = mascot {
            card = card.leading(mascot);
        }
        if let Some(secondary) = secondary {
            card = card.secondary(secondary);
        }
        let card = card
            .on_primary(emitter(cx, move || DialogEvent::Primary { action, target: target.clone() }))
            .on_secondary(emitter(cx, move || DialogEvent::Secondary { action }))
            .on_dismiss(emitter(cx, || gpui::DismissEvent));
        // A scripted capture draws the dialog settled rather than rising in:
        // the enter presence never lands on the same frame twice.
        let card = if self.facts.still { card.at_rest() } else { card };
        self.layer(card.into_any_element(), cx)
    }
}

impl Harness {
    /// Put a modal up: an entry on the overlay stack, one at a time (a new
    /// one replaces the one up). Escape pops the newest entry, so a menu
    /// opened over it closes first.
    pub(crate) fn set_dialog(&mut self, cx: &mut Context<Self>, dialog: Dialog) {
        // The row under the pointer is under the dialog now.
        self.sidebar_pane.update(cx, |pane, cx| pane.close_row_detail(cx));
        let view = cx.new(|cx| DialogView::new(dialog.clone(), cx));
        // Its buttons run on the main window (a dialog Browse hosts in the
        // overlay window must not open, focus or measure there).
        let pressed = cx.subscribe(&view, |this: &mut Self, _, event: &DialogEvent, cx| {
            let event = event.clone();
            this.run_on_main(cx, move |this, window, cx| this.on_dialog_event(event, window, cx));
        });
        // Dismissing it (Escape, the scrim) runs what `close_dialog` does:
        // the handoff confirm's facts leave with it.
        let entry = crate::overlay_stack::Entry::new(crate::overlay_stack::Layer::Dialog(dialog))
            .on_close(|layer, this: &mut Harness, cx| {
                this.handoff_state.confirm = None;
                // an agent waiting on an undo confirm hears no.
                if let crate::overlay_stack::Layer::Dialog(dialog) = layer {
                    if dialog.action == DialogAction::UndoChanges {
                        this.decline_undo_dialog(dialog.archive_target.as_deref(), cx);
                    }
                    if dialog.action == DialogAction::AgentPush {
                        this.decline_agent_push(dialog.archive_target.as_deref(), cx);
                    }
                }
            })
            .keep(pressed);
        self.push_overlay_view(entry, &view, cx);
        // A modal takes the keyboard: left in the composer, what the person
        // typed went to a field they could not reach and Return sent it
        //. In Browse the panel that hosts it takes it itself.
        if !self.modal_overlay_wanted(cx) {
            self.run_on_main(cx, |this, window, cx| {
                if let Some(focus) = this.dialog_focus(cx) {
                    window.focus(&focus, cx);
                }
            });
        }
    }

    pub(crate) fn close_dialog(&mut self, cx: &mut Context<Self>) {
        // The handoff confirm's facts leave with it: dismissing any other
        // way confirms nothing afterwards.
        self.handoff_state.confirm = None;
        self.overlays.update(cx, |overlays, cx| overlays.close_dialog(cx));
    }

    /// The quit confirmation (D52): names the running command. `others`
    /// counts the running commands past the named one, so a second tab is
    /// not a surprise after the first is confirmed. Pure, so the naming
    /// has a test without a window. Tests only; the window asks through [`Self::quit_dialog`].
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn quit_terminal_dialog(command: &str, others: usize) -> Dialog {
        Self::quit_dialog(&[], Some((command, others))).expect("a running command asks")
    }

    /// The quit confirmation for everything still working:
    /// the sessions with a turn running, by name and count, and the
    /// terminal's running command. `None` when nothing is running. Pure.
    pub(crate) fn quit_dialog(working: &[String], command: Option<(&str, usize)>) -> Option<Dialog> {
        let sessions = match working {
            [] => None,
            [one] => Some(format!("\u{201C}{one}\u{201D} is still working.")),
            [first, rest @ ..] => Some(format!(
                "{total} sessions are still working, including \u{201C}{first}\u{201D}.",
                total = rest.len() + 1
            )),
        };
        let terminal = command.map(|(command, others)| {
            if others == 0 {
                format!("`{command}` is still running.")
            } else {
                format!(
                    "{total} terminal commands are still running, including `{command}`.",
                    total = others + 1
                )
            }
        });
        let (title, detail) = match (sessions, terminal) {
            (None, None) => return None,
            (Some(sessions), None) => (
                if working.len() == 1 { "Quit while an agent is working?" } else { "Quit while agents are working?" },
                format!("{sessions} Quitting stops {}; each session picks up when you next send to it.", if working.len() == 1 { "it" } else { "them" }),
            ),
            (None, Some(terminal)) => {
                let them = if command.is_some_and(|(_, others)| others > 0) { "them" } else { "it" };
                ("Quit with a terminal command running?", format!("{terminal} Quitting stops {them}."))
            }
            (Some(sessions), Some(terminal)) => {
                ("Quit while work is running?", format!("{sessions} {terminal} Quitting stops all of it."))
            }
        };
        Some(Dialog {
            title: title.into(),
            detail,
            kind: DialogKind::Warning,
            primary: "Quit",
            action: DialogAction::QuitWithWorkRunning,
            archive_target: None,
        })
    }

    /// The close-tab confirmation (D52), or `None` when the tab is idle: a
    /// busy tab asks first, naming its running command; an idle tab closes
    /// without asking. Pure, so both halves have a test without a window.
    pub(crate) fn close_tab_dialog(tab_id: &str, running_command: Option<&str>) -> Option<Dialog> {
        let command = running_command?;
        Some(Dialog {
            title: format!("Close this terminal while `{command}` is running?"),
            detail: "Closing the tab stops the command.".into(),
            kind: DialogKind::Warning,
            primary: "Close Tab",
            action: DialogAction::CloseTerminalTab,
            archive_target: Some(tab_id.to_owned()),
        })
    }

    /// ⌘Q with a turn or a terminal command running asks first through
    /// [`Self::quit_dialog`], naming them. Returns `true` when it asked —
    /// the caller must not quit.
    pub(crate) fn maybe_confirm_quit(&mut self, cx: &mut Context<Self>) -> bool {
        let working = self.working_session_names(cx);
        let running = self.terminal_dock.read(cx).host().read(cx).running_terminals(cx);
        let command = running.first().map(|(_, command)| (command.as_str(), running.len() - 1));
        let Some(dialog) = Self::quit_dialog(&working, command) else { return false };
        self.set_dialog(cx, dialog);
        true
    }

    /// The names of the sessions with a turn running — open, parked or the
    /// browser chat — as their rows read them.
    pub(crate) fn working_session_names(&self, cx: &gpui::App) -> Vec<String> {
        self.registry
            .iter_running(self.active.as_ref(), cx)
            .iter()
            .map(|runtime| {
                let id = runtime.read(cx).session_id.clone();
                if self.is_browser_chat(&id, cx) {
                    return "Browser assistant".to_owned();
                }
                self.session_list.read(cx).sessions
                    .iter()
                    .find(|entry| entry.id == id)
                    .map(|entry| entry.label.clone())
                    .filter(|label| !label.trim().is_empty())
                    .unwrap_or_else(|| "New session".to_owned())
            })
            .collect()
    }

    /// The close-tab dialog's primary button: the tab id rode the dialog,
    /// so dismissing it any other way already dropped the target.
    pub(crate) fn confirm_close_terminal_tab(&mut self, cx: &mut Context<Self>) {
        let target = self.overlays.read(cx).dialog().and_then(|d| {
            (d.action == DialogAction::CloseTerminalTab).then(|| d.archive_target.clone()).flatten()
        });
        self.close_dialog(cx);
        if let Some(id) = target {
            self.terminal_dock.update(cx, |dock, cx| dock.close_tab_now(&id, cx));
        }
    }

    /// The two lists the `/` and `@` menus are built from, walked per root
    /// on the background executor: at boot, when a session view for a root
    /// opens and the cache lacks that root, and when a new session starts.
    ///
    /// Neither is on the wire: skills reach MSP only as `toolCall` items, and
    /// a mention is plain text inside the prompt (research §1.5). Skills are
    /// listed with the root as the working directory.
    pub(crate) fn load_menu_sources(&mut self, root: std::path::PathBuf, cx: &mut Context<Self>) {
        // `/` and `$HOME` are not workspaces (D39), and walking either to fill
        // a picker costs the whole disk. Every caller derives its root from
        // something that can fall back to the launch directory, which a bundle
        // opened from Finder starts at `/` — so the rule is enforced here,
        // once, rather than at each call site.
        if !crate::projects::is_workspace_root(&root) {
            crate::baaz_log!("menu sources: {} is not a workspace; not walking it", root.display());
            return;
        }
        if self.overlays.read(cx).has_root(&root.to_string_lossy()) {
            return;
        }
        let program = self.args.program.clone();
        let work = move || {
            // The `/` menu reads the page's catalog (D64): one list with
            // `--workspace --trust-workspace`, fully parsed.
            let catalog = skills::list_catalog(&program, &root.to_string_lossy());
            let (skills, files, root) = (catalog.rows, files::walk(&root), root);
            (skills, files, root)
        };
        self.wire_call(cx, work, |this, (skills, files, root), cx| {
            let key = root.to_string_lossy().into_owned();
            if files.truncated {
                // The toast names the project the walk ran in, so a person
                // with eight roots knows whose picker is short.
                let name = this
                    .session_list.read(cx).projects
                    .find_by_root(&root)
                    .map(|p| p.name.clone())
                    .unwrap_or_else(|| key.clone());
                crate::baaz_log!(
                    "@ mention index stopped at {} files; some workspace files are not mentionable",
                    files::CAP
                );
                this.overlays.update(cx, |overlays, cx| {
                    overlays.toast(
                        "@ mentions shortened",
                        format!("{name} holds more than {} files; some are not mentionable.", files::CAP),
                     cx);
                });
            }
            this.overlays.update(cx, |overlays, cx| overlays.insert_root(key, files, skills, cx));
        });
    }





    /// The open session's provider, for the menus that offer per provider.
    pub(crate) fn active_provider(&self, cx: &gpui::App) -> Option<crate::providers::ProviderId> {
        self.active.as_ref().map(|view| view.read(cx).rt(cx).provider_kind())
    }


    /// The native folder panel, directories only: a chosen folder is adopted
    /// exactly like a recent workspace. Cancel does nothing.
    ///
    /// The three `baaz:` lines are the diagnosis trail for "Choose
    /// folder… does nothing": the select line says the row fired, the entry
    /// line says the panel was asked for, and the resolution line says what
    /// the panel answered. They stay because this will regress.
    pub(crate) fn choose_project_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        crate::baaz_log!("choose_project_folder: opening the folder panel");
        let paths = crate::file_panel::pick_paths(false, true, true, Some("Add"), cx);
        self.tasks.push(cx.spawn_in(window, async move |this, cx| {
            let Some(roots) = paths.await.filter(|paths| !paths.is_empty()) else {
                crate::baaz_log!("choose_project_folder: panel cancelled");
                return;
            };
            crate::baaz_log!("choose_project_folder: panel chose {}", roots.len());
            let _ = this.update_in(cx, |this, window, cx| this.adopt_dropped(roots, window, cx));
        }));
    }

    /// Run one palette row by its id.
    ///
    /// A click already knows which row it hit, so it comes straight here
    /// rather than rebuilding every row to turn the id back into an index and
    /// the index back into the same id (finding `performance-7`).
    pub(crate) fn run_palette_row(&mut self, kind: PaletteKind, id: SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.overlays.update(cx, |overlays, cx| overlays.close_palette(cx));
        // A palette action executed leaves Settings (no restore: the
        // destination owns the next route) — except pane/terminal commands,
        // which are ignored with no state change while the page stands
        // open (B11b), like their keybindings.
        if self.settings_open(cx) {
            if kind == PaletteKind::Commands
                && Command::parse(&id).is_some_and(|command| command.is_pane_or_terminal())
            {
                return;
            }
            self.exit_settings_for_navigation(cx);
        }
        match kind {
            PaletteKind::Search => {
                if let Some(session_id) = id.strip_prefix("s:") {
                    // Open the session at the matched text.
                    let query = self.search_palette(cx).read(cx).hit_words(session_id, cx);
                    self.open_session_at(session_id, &query, window, cx);
                } else if let Some(rest) = id.strip_prefix("f:") {
                    self.reveal_created(rest, cx);
                }
            }
            PaletteKind::Resume => self.resume(id.to_string(), window, cx),
            // Picking a project starts a session there (and makes it
            // current); so does the one folder chosen or dropped. A folder from
            // "Folders you worked in" is only adopted: its sessions are there.
            PaletteKind::Projects => {
                if id.as_ref() == "choose" {
                    self.choose_project_folder(window, cx);
                } else if let Some(project) = id.strip_prefix("p:") {
                    self.new_session_in(Some(project.to_owned()), window, cx);
                } else if let Some(root) = id.strip_prefix("a:") {
                    self.adopt_root(std::path::Path::new(root), cx);
                }
            }
            PaletteKind::Fork => {
                self.with_session(cx, |view, vc| view.runtime().clone().update(vc, |rt, cx| rt.fork(Some(id.to_string()), cx)));
            }
            PaletteKind::Commands => {
                // docs/90 8.5: ⌘K's session rows and its last row,
                // "Search sessions for '<query>'".
                if let Some(session_id) = id.strip_prefix("s:") {
                    self.resume(session_id.to_owned(), window, cx);
                    return;
                }
                if let Some(query) = id.strip_prefix(crate::palette::SEARCH_ROW) {
                    self.open_search(window, cx);
                    self.search_field(cx).update(cx, |state, cx| state.set_value(query.to_owned(), window, cx));
                    self.refresh_search(cx);
                    return;
                }
                if let Some(command) = Command::parse(&id) {
                    if !self.run_window_command(command, window, cx) {
                        self.with_session(cx, |view, cx| view.run_command(command, window, cx));
                    }
                }
            }
        }
    }

    /// The tests' way into [`Self::run_palette_row`]: run one palette row
    /// by its id, exactly as a click or ↩ would.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn run_palette_row_for_test(
        &mut self,
        kind: PaletteKind,
        id: SharedString,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.run_palette_row(kind, id, window, cx);
    }

    /// Run one window-level ⌘K command, returning whether it was one.
    ///
    /// Window commands act on the window itself — the right pane, the
    /// terminal dock, the Skills page — so they run here on [`Harness`],
    /// before the session delegation in [`Self::run_palette_row`], which
    /// does nothing when no session is open. Session commands return
    /// `false` and keep their old path. Both sides list their variants
    /// explicitly, with no `_` arm: adding a command must force a decision
    /// about which side it is on.
    pub(crate) fn run_window_command(&mut self, command: Command, window: &mut Window, cx: &mut Context<Self>) -> bool {
        match command {
            Command::Skills => {
                // Typed `/skills` reaches here even where no menu lists it.
                if crate::skills_page::skills_offered(cx) {
                    self.set_mode(crate::layout::Mode::Sessions, window, cx);
                    self.open_skills(cx);
                } else {
                    self.overlays.update(cx, |overlays, cx| {
                        overlays.toast("Skills isn\u{2019}t set up", "Set it up in Settings \u{203A} Providers.", cx)
                    });
                }
                true
            }
            Command::NextWaiting => {
                self.jump_to_next_waiting(window, cx);
                true
            }
            // A-024: `/usage` opens where the usage numbers are, rather
            // than the `/status` sheet its row used to share.
            Command::Usage => {
                self.open_settings_page("usage", cx);
                true
            }
            Command::RightBrowser => {
                self.select_right(RightKind::Browser, cx);
                true
            }
            Command::RightGit => {
                // B8: `/changes` (and `/diff`) open the merged Changes view, without
                // ever toggling it shut when it already shows.
                self.select_right(RightKind::Changes, cx);
                true
            }
            Command::RightFiles => {
                self.select_right(RightKind::Files, cx);
                true
            }
            Command::Terminal => {
                self.toggle_terminal(window, cx);
                true
            }
            Command::NewTerminalCmd => {
                self.new_terminal(window, cx);
                true
            }
            Command::Model
            | Command::Goal
            | Command::Effort
            | Command::Mode
            | Command::Plan
            | Command::Compact
            | Command::Status
            | Command::Clear
            | Command::Project
            | Command::Handoff
            | Command::Fork
            | Command::Name
            | Command::Resume
            | Command::Search
            | Command::Archive
            | Command::Empty
            | Command::Logout
            | Command::Help => false,
        }
    }

    /// Open a header/footer menu, replacing whatever is open. Clicking its
    /// own button again closes it. Opening the account menu refreshes its
    /// usage cards first (throttled): the popover renders from the live
    /// statuses, so the refresh must land before this frame's render.
    pub(crate) fn open_menu(&mut self, kind: MenuKind, cx: &mut Context<Self>) {
        if kind == MenuKind::Account {
            self.refresh_account_usage(cx);
        }
        // One menu at a time (the stack holds one menu): an open `+` menu
        // closes through the session view that draws it, so it redraws.
        if let Some(view) = self.active.clone() {
            view.update(cx, |view, cx| view.close_plus_menu(cx));
        }
        let already = self.overlays.read(cx).menu().is_some_and(|m| m.kind == kind);
        self.overlays.update(cx, |overlays, cx| {
            if already {
                overlays.close_menu(cx);
            } else {
                overlays.open(Menu::picker(kind), cx);
            }
        });
    }

    /// The header's ⋯: the session's one menu — the same
    /// builder, offers and order as its sidebar row's ⋯ and right-click
    /// ([`aui::screens::sidebar::session_menu_on`], [`Self::row_menu_offers`]
    /// on the row the open session is listed under), followed by the rows
    /// only the open session has ([`host_rows`]). The row's intents run
    /// through [`Self::sidebar_intent`] exactly as a row's click does;
    /// Rename opens the sidebar first, so its field is on screen.
    pub(crate) fn render_overflow_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.overlays.read(cx).is_open(MenuKind::Overflow) {
            return None;
        }
        let head = self.active_id(cx).map(|id| self.chain_head(&id, cx))?;
        let entry = self.session_list.read(cx).sessions.iter().find(|entry| entry.id == head).cloned();
        let name = self
            .collapsed_head_label(&head, cx)
            .or_else(|| entry.as_ref().map(|entry| entry.label.clone()))
            .unwrap_or_else(|| crate::sidebar::UNNAMED.to_owned());
        let mut session = aui::nav::SessionSummary::new(head.clone(), name, aui_tokens::AgentState::Idle, "");
        session.pinned = entry.as_ref().is_some_and(|entry| entry.pinned);
        let folder = self.active.as_ref().and_then(|view| crate::open_in::project_folder(view.read(cx).rt(cx).workspace_path()));
        let open_project = folder.as_ref().and_then(|_| crate::open_in::project_label(cx));
        let (labels, actions) = host_rows(self.run_offer(cx), self.undo_last_offered(cx), self.move_back_offered(cx), self.worker_offer(cx), open_project);
        let mut offers = self.row_menu_offers(&head, cx);
        offers.host_rows = labels;
        let me = cx.entity().downgrade();
        let on_intent: SessionMenuHandler = std::rc::Rc::new(move |intent, window, cx| {
            let actions = actions.clone();
            let folder = folder.clone();
            let _ = me.update(cx, |this, cx| this.header_menu_intent(intent, &actions, folder.as_deref(), window, cx));
        });
        // Below-end of the `…` button that opened it — `anchored_menu` flips
        // above and slides inside the window on overflow. No button bounds
        // yet: no menu this frame, never the old `top(48) right(8)` corner
        // (the button is always rendered, so the notify lands next frame).
        let Some(trigger) = self.overlays.read(cx).anchor(crate::overlays::Anchor::Overflow) else {
            cx.notify();
            return None;
        };
        // A click anywhere outside closes it: the catcher is a sibling of
        // the menu inside the same draw.
        let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| {
            this.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
        });
        let catcher = dismiss_layer("overflow-scrim", "Dismiss menu", move |w, cx| dismiss(&(), w, cx));
        let menu = HeaderSessionMenu { session, offers, on_intent };
        Some(
            div().absolute().inset_0().child(catcher).child(anchored_menu(trigger, MenuSide::Below, MenuAlign::End, menu))
            .into_any_element(),
        )
    }

    /// One pick in the header's ⋯ ([`Self::render_overflow_menu`]): the
    /// menu closes, then a host row does its work and every other row goes
    /// where the sidebar row's same row goes. A press on the menu's own
    /// surface, or on Move to project (whose submenu opens on hover), keeps
    /// it open.
    fn header_menu_intent(
        &mut self,
        intent: aui::screens::sidebar::SidebarIntent,
        actions: &[HostRow],
        folder: Option<&std::path::Path>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        use aui::nav::RowAction;
        use aui::screens::sidebar::SidebarIntent;
        if matches!(intent, SidebarIntent::MenuBackdrop) {
            return;
        }
        self.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
        match intent {
            SidebarIntent::DismissMenus => {}
            SidebarIntent::RowAction(_, RowAction::Host(index)) => match actions.get(usize::from(index)).copied() {
                Some(HostRow::Run) => {
                    if let Err(why) = self.press_run(cx) {
                        self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't run", why, cx));
                    }
                }
                Some(HostRow::ShowRun) => self.select_right(crate::layout::RightKind::Tasks, cx),
                Some(HostRow::StopRun) => {
                    if let Err(why) = self.stop_project_run(cx) {
                        self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't stop it", why, cx));
                    }
                }
                Some(HostRow::UndoLastTurn) => {
                    if let Err(why) = self.undo_last_turn(cx) {
                        crate::baaz_log!("undo: last turn not asked ({why})");
                    }
                }
                Some(HostRow::MoveBack) => {
                    if let Err(why) = self.move_back_to_root(cx) {
                        self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't move back", why, cx));
                    }
                }
                Some(HostRow::GiveMore) => self.give_worker_more(cx),
                Some(HostRow::MarkMerged) => self.mark_worker_merged(cx),
                Some(HostRow::OpenProject) => {
                    if let Some(folder) = folder {
                        crate::open_in::open_path(folder, None, cx);
                    }
                }
                None => {}
            },
            intent => {
                if matches!(intent, SidebarIntent::RowAction(_, RowAction::Rename)) {
                    crate::layout::Layout::stage(cx, |layout| layout.sidebar_open = true);
                }
                self.sidebar_intent(intent, window, cx);
            }
        }
    }

    /// The right pane's view menu, anchored under the tab
    /// row's `＋`: Changes, Files, Page, Terminal, Tasks — the shown one
    /// checked — open the pane on that view, as their tabs and the centre
    /// header's toggles do (Terminal moves the terminal into the pane). In
    /// Sessions a second block stacks a view below the top one: "Changes below", "Files below", "Terminal below", "Tasks
    /// below" — not the Page, which is top-only, and not the view on top —
    /// checked while it shows, and picking the checked one closes the
    /// lower pane. Browse keeps one body, so no second block.
    pub(crate) fn render_right_views_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        if !self.overlays.read(cx).is_open(MenuKind::RightViews) {
            return None;
        }
        let live = crate::layout::Layout::get(cx);
        let shown = layout::right_kind(live);
        let lower = live.shown_lower();
        let mut rows: Vec<MenuRow> =
            RightKind::ALL.into_iter().map(|kind| MenuRow::Toggle { label: kind.label().into(), checked: kind == shown }).collect();
        let below: Vec<RightKind> = if live.mode == layout::Mode::Browse {
            Vec::new()
        } else {
            RightKind::BELOW.into_iter().filter(|kind| *kind != shown).collect()
        };
        if !below.is_empty() {
            rows.push(MenuRow::Separator);
            rows.extend(below.iter().map(|kind| MenuRow::Toggle { label: format!("{} below", kind.label()).into(), checked: lower == Some(*kind) }));
        }
        let activate = cx.listener(move |this: &mut Self, index: &usize, window, cx| {
            this.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
            if let Some(kind) = RightKind::ALL.get(*index) {
                this.select_right(*kind, cx);
                return;
            }
            // The separator is index `ALL.len()`; the rows below follow it.
            if let Some(kind) = index.checked_sub(RightKind::ALL.len() + 1).and_then(|at| below.get(at)).copied() {
                let pick = (lower != Some(kind)).then_some(kind);
                if let Err(why) = this.set_right_lower(pick, window, cx) {
                    crate::baaz_log!("views menu: lower pane not set ({why})");
                }
            }
        });
        // No `＋` bounds yet: no menu this frame (the button is drawn
        // whenever the pane is, so the notify lands next frame).
        let Some(trigger) = self.right_pane.read(cx).cache.views_menu_seat else {
            cx.notify();
            return None;
        };
        let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| {
            this.overlays.update(cx, |overlays, cx| overlays.close_menu(cx));
        });
        let catcher = dismiss_layer("right-views-scrim", "Dismiss menu", move |w, cx| dismiss(&(), w, cx));
        Some(
            div()
                .absolute()
                .inset_0()
                .child(catcher)
                .child(anchored_menu(
                    trigger,
                    MenuSide::Below,
                    MenuAlign::Start,
                    view_menu("right-views", rows).at_rest().on_activate(move |i, w, cx| activate(&i, w, cx)),
                ))
                .into_any_element(),
        )
    }


    /// ← / → in the open composer menu (D4): the effort slider steps a
    /// level.
    pub(crate) fn menu_sideways(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(view) = self.active.clone() else { return };
        view.update(cx, |view, cx| view.menu_sideways(delta, cx));
    }

    /// ↑/↓ in an open menu, wrapping over the rows the menu actually has.
    pub(crate) fn move_menu(&mut self, delta: isize, cx: &mut Context<Self>) {
        let Some(view) = self.active.clone() else { return };
        // The composer draws its menus: the session view (or the menu's
        // picker) redraws, never the root.
        view.update(cx, |view, cx| view.move_menu(delta, cx));
    }




    /// The modal for this frame — its facts pushed first (the dialog draws
    /// right after, in this same frame) — or `None` when none is up.
    pub(crate) fn compose_dialog(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let view = self.overlays.read(cx).stack.view_as::<DialogView>(crate::overlay_stack::LayerKind::Dialog)?;
        let facts = DialogFacts { handoff: self.handoff_state.confirm.clone(), still: crate::runtime::captures() };
        view.update(cx, |dialog, _| dialog.facts = facts);
        Some(view.into_any_element())
    }

    /// The modal's focus handle, while one is up.
    pub(crate) fn dialog_focus(&self, cx: &gpui::App) -> Option<gpui::FocusHandle> {
        use gpui::Focusable as _;
        self.overlays.read(cx).stack.view_as::<DialogView>(crate::overlay_stack::LayerKind::Dialog).map(|view| view.focus_handle(cx))
    }

    /// What the modal's buttons asked for.
    fn on_dialog_event(&mut self, event: DialogEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            DialogEvent::Primary { action, target } => self.run_dialog_primary(action, target, window, cx),
            DialogEvent::ViewRelease => {
                self.close_dialog(cx);
                self.view_release(window, cx);
            }
            DialogEvent::Secondary { action } => {
                if let DialogAction::About { notices: true } = action {
                    if let Some(path) = bundled_notices().filter(|_| !crate::runtime::captures()) {
                        cx.open_with_system(&path);
                    }
                } else if action == DialogAction::UndoChanges {
                    let target = self.overlays.read(cx).dialog().and_then(|d| d.archive_target.clone());
                    self.close_dialog(cx);
                    self.decline_undo_dialog(target.as_deref(), cx);
                } else if action == DialogAction::AgentPush {
                    let target = self.overlays.read(cx).dialog().and_then(|d| d.archive_target.clone());
                    self.close_dialog(cx);
                    self.decline_agent_push(target.as_deref(), cx);
                } else {
                    self.close_dialog(cx);
                }
            }
        }
    }

    /// The modal's primary button: `action` on the `target` that rode the
    /// dialog. The archive target stays on the dialog until its own button
    /// runs: closing it any other way drops the target with it.
    fn run_dialog_primary(&mut self, action: DialogAction, target: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        if action == DialogAction::Archive {
            self.confirm_archive_dialog(window, cx);
            return;
        }
        // The provider wire id rode the dialog: confirming signs that
        // provider out for real, then re-probes so its card follows.
        if action == DialogAction::ProviderSignOut {
            let id = target.as_deref().and_then(crate::providers::ProviderId::parse_known);
            if let Some(id) = id {
                self.confirm_provider_signout(id, window, cx);
            } else {
                self.close_dialog(cx);
            }
            return;
        }
        if action == DialogAction::RemoveProject {
            self.confirm_remove_project(cx);
            return;
        }
        // The space id rode the dialog: confirming deletes it and closes
        // its tabs; closing any other way keeps everything.
        if action == DialogAction::DeleteSpace {
            self.close_dialog(cx);
            if let Some(space) = target.as_deref() {
                self.delete_space_now(space, window, cx);
            }
            return;
        }
        if action == DialogAction::SpaceSignIns {
            self.close_dialog(cx);
            if let Some(space) = target.as_deref() {
                self.toggle_space_signins(space, cx);
            }
            return;
        }
        if action == DialogAction::ClearHistory {
            self.close_dialog(cx);
            self.clear_history_now(cx);
            return;
        }
        if action == DialogAction::ClearSessionSignIns {
            self.close_dialog(cx);
            self.clear_session_signins_now(cx);
            return;
        }
        if action == DialogAction::ClearPromptHistory {
            self.close_dialog(cx);
            self.clear_prompt_history_now(cx);
            return;
        }
        if action == DialogAction::RevealCrash {
            self.close_dialog(cx);
            if let Some(report) = target.as_deref().filter(|_| !crate::runtime::captures()) {
                crate::open_in::reveal_folder(std::path::PathBuf::from(report));
            }
            return;
        }
        if action == DialogAction::RestoreKept {
            self.close_dialog(cx);
            if let Some(archive) = target.as_deref() {
                self.restore_kept(std::path::Path::new(archive), cx);
            }
            return;
        }
        // The transcript's paths rode the dialog: only this button moves
        // them, and only to the Trash.
        if action == DialogAction::TrashTranscript {
            self.close_dialog(cx);
            self.trash_transcript(target, cx);
            return;
        }
        // Delete: the session id rode the dialog; only this
        // button deletes.
        if action == DialogAction::DeleteSession {
            self.confirm_delete_dialog(target, window, cx);
            return;
        }
        // Undo: the session and the ask rode the dialog.
        if action == DialogAction::UndoChanges {
            self.confirm_undo_dialog(target, cx);
            return;
        }
        // Stop: the session rode the dialog.
        if action == DialogAction::StopTurn {
            self.confirm_stop_dialog(target, cx);
            return;
        }
        // Run (docs/90 11.8): the command it showed rode the dialog.
        if action == DialogAction::RunProject {
            self.close_dialog(cx);
            if let Err(why) = target.as_deref().map_or(Ok(()), |command| self.confirm_run(command, cx)) {
                self.overlays.update(cx, |overlays, cx| overlays.toast("Couldn't run", why, cx));
            }
            return;
        }
        // A new worktree's setup: its folder and command rode it.
        if action == DialogAction::SetupWorktree {
            self.close_dialog(cx);
            self.confirm_worktree_setup(target.as_deref(), cx);
            return;
        }
        // An agent's push: the ask's number rode the dialog.
        if action == DialogAction::AgentPush {
            self.close_dialog(cx);
            self.confirm_agent_push(target.as_deref(), cx);
            return;
        }
        // Confirmed through its own path, like Archive: the tab id rode
        // the dialog, so closing any other way already dropped it.
        if action == DialogAction::CloseTerminalTab {
            self.confirm_close_terminal_tab(cx);
            return;
        }
        // The handoff confirm runs before the dialog closes: its frozen
        // facts leave with the dialog.
        if action == DialogAction::HandoffConfirm {
            self.confirm_handoff(window, cx);
            return;
        }
        self.close_dialog(cx);
        match action {
            DialogAction::Dismiss | DialogAction::About { .. } => {}
            DialogAction::Reconnect => self.retry_hub(cx),
            DialogAction::QuitWithWorkRunning => cx.quit(),
            // Confirmed through the early returns above.
            DialogAction::Archive
            | DialogAction::RemoveProject
            | DialogAction::CloseTerminalTab
            | DialogAction::ProviderSignOut
            | DialogAction::DeleteSpace
            | DialogAction::ClearHistory
            | DialogAction::ClearSessionSignIns
            | DialogAction::ClearPromptHistory
            | DialogAction::RevealCrash
            | DialogAction::RestoreKept
            | DialogAction::SpaceSignIns
            | DialogAction::TrashTranscript
            | DialogAction::DeleteSession
            | DialogAction::UndoChanges
            | DialogAction::StopTurn
            | DialogAction::AgentPush
            | DialogAction::RunProject
            | DialogAction::SetupWorktree
            | DialogAction::HandoffConfirm => {}
        }
    }

    #[cfg(feature = "probe")]
    /// `error-dialog:<offline|blocked|sorry>`: capture aid that raises a
    /// critical error dialog through the same [`Self::set_dialog`] path a
    /// real failure takes, so the screenshot shows the production render —
    /// never a hardcoded render branch. Scripting only, like the other
    /// capture aids (`title-land:`, `row-detail:`); free, it reaches the
    /// wire nowhere. The payload picks the sprite family (empty means
    /// `sorry`); any other payload is an `Err` and raises nothing.
    pub(crate) fn step_error_dialog(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        use crate::overlays::{Dialog, DialogAction};
        let dialog = match rest.trim().to_lowercase().as_str() {
            "offline" => Dialog {
                title: crate::conn::provider_title(&provider::ProviderError::Unavailable { reason: String::new() }),
                detail: "The connection to the agent dropped before the turn finished. \
                    Reconnect and the open session resumes where it stopped."
                    .into(),
                kind: DialogKind::Error,
                primary: "Reconnect",
                action: DialogAction::Reconnect,
                archive_target: None,
            },
            "blocked" => Dialog {
                title: "Usage limit exceeded".into(),
                detail: "This login's plan allows no more turns until the quota resets. \
                    Sign in with a login that still has room, or wait for the reset."
                    .into(),
                kind: DialogKind::Error,
                primary: "Dismiss",
                action: DialogAction::Dismiss,
                archive_target: None,
            },
            "" | "sorry" => Dialog {
                title: format!("{} hit an internal error", crate::providers::shared_label()),
                detail: "The turn failed inside the agent before producing anything. \
                    Nothing was billed for the attempt; retry the turn or start a new session."
                    .into(),
                kind: DialogKind::Error,
                primary: "Dismiss",
                action: DialogAction::Dismiss,
                archive_target: None,
            },
            other => return Err(format!("unknown error-dialog family {other:?} (expected offline, blocked or sorry)")),
        };
        self.set_dialog(cx, dialog);
        Ok(())
    }

    /// The one-time notice after Baaz quit unexpectedly: off
    /// the UI thread, macOS's own report of a native crash is copied in, and
    /// the newest report the person has not been told of raises a dialog
    /// whose primary shows it in Finder. Told once (`crash::mark_seen`);
    /// Settings › Data keeps it with Copy. Never in a test or a capture.
    pub(crate) fn check_last_crash(&mut self, cx: &mut Context<Self>) {
        if cfg!(all(test, feature = "probe")) || crate::runtime::captures() {
            return;
        }
        let state = crate::store::support_dir();
        crate::baaz_log!("crash: looking for a report Baaz has not told of");
        let work = move || {
            // Only crashes since the previous launch on this state; the
            // first launch on it copies none and stamps itself (docs/90 9.2).
            let system = std::env::var_os("HOME")
                .map(|home| std::path::PathBuf::from(home).join("Library/Logs/DiagnosticReports"))
                .unwrap_or_default();
            baaz_core::crash::collect_at_launch(
                &state,
                &system,
                baaz_core::crash::own_bundle_id().as_deref(),
                std::time::SystemTime::now(),
            );
            let unseen = baaz_core::crash::unseen(&state);
            if let Some(report) = &unseen {
                baaz_core::crash::mark_seen(&state, report);
            }
            unseen
        };
        self.wire_call(cx, work, |this: &mut Self, unseen, cx| {
            let Some(report) = unseen else { return };
            crate::baaz_log!("crash: told of {}", report.display());
            this.show_crash_notice(&report, cx);
        });
    }

    /// Transcript retention, once per launch off the UI
    /// thread: a session archived and untouched for more than six months
    /// gives up its stored turns when its provider can still reopen it.
    pub(crate) fn prune_old_transcripts(&mut self, cx: &mut Context<Self>) {
        if cfg!(all(test, feature = "probe")) || crate::runtime::captures() {
            return;
        }
        let cutoff = chrono::Utc::now().timestamp_millis() - crate::transcripts::KEEP_ARCHIVED_DAYS * 24 * 3600 * 1000;
        let list = self.session_list.read(cx);
        let old: Vec<(String, String, Option<i64>)> = list
            .sessions
            .iter()
            .filter(|entry| entry.archived && entry.updated.timestamp_millis() < cutoff)
            .map(|entry| (entry.provider.as_str().to_owned(), entry.id.clone(), list.index.get(&entry.id).and_then(|e| e.updated_at_us)))
            .collect();
        if old.is_empty() {
            return;
        }
        let state = crate::store::support_dir();
        self.wire_call(cx, move || crate::transcripts::prune_archived(&state, &old), |_this, pruned, _cx| {
            if pruned > 0 {
                crate::baaz_log!("transcripts: pruned {pruned} long-archived session(s)");
            }
        });
    }

    /// The one-time notice after an update set the earlier state aside
    /// (A-069): off the UI thread, the newest kept generation with sessions
    /// or projects the person has not been told of raises a dialog whose
    /// primary brings it back. Told once ([`baaz_core::restore::mark_told`]);
    /// Settings › Data keeps the offer. After a relaunch that brought one
    /// back, a toast says what came back. Never in a test or a capture.
    pub(crate) fn check_kept_state(&mut self, cx: &mut Context<Self>) {
        if cfg!(all(test, feature = "probe")) || crate::runtime::captures() {
            return;
        }
        if let Some(restored) = baaz_core::restore::take_last_run() {
            let body = format!(
                "{} and {} from before the update are back. The kept copy stays where it was.",
                plural(restored.sessions, "session"),
                plural(restored.projects, "project")
            );
            self.overlays.update(cx, |overlays, cx| overlays.toast("Your earlier data is back", body, cx));
        }
        let state = crate::store::support_dir();
        let work = move || {
            let kept = baaz_core::restore::kept(&state).ok().flatten().filter(|kept| !kept.told);
            if let Some(kept) = &kept {
                let _ = baaz_core::restore::mark_told(&state, &kept.archive);
            }
            kept
        };
        self.wire_call(cx, work, |this: &mut Self, kept, cx| {
            let Some(kept) = kept else { return };
            crate::baaz_log!("kept state: told of {}", kept.archive.display());
            this.show_kept_notice(&kept, cx);
        });
    }

    /// The kept-state dialog: what was set aside, where, and a primary that
    /// says the restart (a silent relaunch read as a crash, 20 Dec 2026).
    pub(crate) fn show_kept_notice(&mut self, kept: &baaz_core::restore::Kept, cx: &mut Context<Self>) {
        self.set_dialog(
            cx,
            Dialog {
                title: "Your earlier Baaz data is kept".into(),
                detail: kept_detail(kept),
                kind: DialogKind::Info,
                primary: "Restart and bring back",
                action: DialogAction::RestoreKept,
                archive_target: Some(kept.archive.to_string_lossy().into_owned()),
            },
        );
    }

    /// Bring it back: record the request, then relaunch, so the merge runs
    /// before any store opens. A capture records nothing.
    pub(crate) fn restore_kept(&mut self, archive: &std::path::Path, cx: &mut Context<Self>) {
        if crate::runtime::captures() {
            return;
        }
        let state = crate::store::support_dir();
        let restarted = baaz_core::restore::request(&state, archive).and_then(|()| crate::relaunch::relaunch());
        match restarted {
            Ok(()) => {
                crate::baaz_log!("kept state: bringing back {} after a relaunch", archive.display());
                cx.quit();
            }
            Err(error) => {
                crate::baaz_log!("kept state: could not relaunch ({error})");
                self.overlays.update(cx, |overlays, cx| {
                    overlays.toast("Couldn't restart Baaz", "Quit and open Baaz again to bring your earlier data back.", cx)
                });
            }
        }
    }

    #[cfg(feature = "probe")]
    /// `kept-fixture` / `kept-fixture:notice`: capture aid. Makes this run
    /// answer as if an update had set aside 134 sessions and 6 projects
    /// (nothing is written), so Settings › Data shows the offer; `notice`
    /// also raises the launch notice through the production path. Free.
    pub(crate) fn step_kept_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let kept = baaz_core::restore::Kept {
            archive: crate::store::support_dir().join("pre-91-2026-12-09"),
            sessions: 134,
            projects: 6,
            told: false,
        };
        baaz_core::restore::set_cached(Some(kept.clone()));
        match rest {
            "" => Ok(()),
            "notice" => {
                self.show_kept_notice(&kept, cx);
                Ok(())
            }
            other => Err(format!("kept-fixture: unknown payload {other:?} (empty or notice)")),
        }
    }

    /// The notice itself: "Show report" reveals `report` in Finder.
    pub(crate) fn show_crash_notice(&mut self, report: &std::path::Path, cx: &mut Context<Self>) {
        self.set_dialog(
            cx,
            Dialog {
                title: "Baaz quit unexpectedly".into(),
                detail: "Its report is kept on this Mac; nothing was sent anywhere. Settings \u{203a} Data keeps the last one, with Copy, if you want to pass it on.".into(),
                kind: DialogKind::Info,
                primary: "Show report",
                action: DialogAction::RevealCrash,
                archive_target: Some(report.to_string_lossy().into_owned()),
            },
        );
    }

    #[cfg(feature = "probe")]
    /// `crash-fixture` / `crash-fixture:notice`: capture aid.
    /// Writes a fixed crash report into this run's state dir (dated 1 Nov
    /// 2026, 09:30, so the Data row reads the same in every shot); `notice`
    /// also raises the one-time notice through the production path. Free.
    pub(crate) fn step_crash_fixture(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let state = crate::store::support_dir();
        let Some(report) = baaz_core::crash::write_panic_report(&state, "a fixture crash", "src/fixture.rs:1", "(no frames)") else {
            return Err("crash-fixture: could not write the report".into());
        };
        let fixed = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_793_525_400);
        if let Ok(file) = std::fs::File::options().write(true).open(&report) {
            let _ = file.set_modified(fixed);
        }
        match rest {
            "" => Ok(()),
            "notice" => {
                self.show_crash_notice(&report, cx);
                Ok(())
            }
            other => Err(format!("crash-fixture: unknown payload {other:?} (empty or notice)")),
        }
    }

    /// Baaz → About Baaz. Names the web engine the bundle carries: Baaz refuses nothing over its age, it only says which it is.
    pub(crate) fn show_about(&mut self, cx: &mut Context<Self>) {
        self.set_dialog(
            cx,
            Dialog {
                title: "About Baaz".into(),
                detail: format!(
                    "Baaz {} \u{2014} a native macOS workspace for the coding agents you already use.\n\nWeb engine: {}.\n\nKeys: docs/08-keymap.md. App: docs/02-app.md.",
                    env!("CARGO_PKG_VERSION"),
                    engine_line()
                ),
                kind: DialogKind::Info,
                primary: "OK",
                action: DialogAction::About { notices: bundled_notices().is_some() },
                archive_target: None,
            },
        );
    }

    /// The corner stack (D4, docs/41 §2.11): the newest toast,
    /// right-aligned. The host places it — in
    /// Sessions 12 from the sheet's right with its bottom 8 above the
    /// composer ([`Self::corner_above_band`]), with no composer 12 above
    /// the sheet's bottom ([`Self::corner_at_sheet_bottom`]); in Browse in
    /// the corner window over the page ([`Self::corner_in_overlay`]).
    pub(crate) fn render_corner_stack(&self, hosted: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toast = self.render_toast_pill(hosted, cx)?;
        Some(v_flex().flex_none().items_end().child(toast).into_any_element())
    }

    /// The corner stack's inset from the sheet's right (and bottom) edge.
    const CORNER_INSET: f32 = 12.0;

    /// The stack over the composer band: its bottom 8 above the band's top
    /// (the composer's top edge), 12 from the sheet's right.
    pub(crate) fn corner_above_band(stack: AnyElement) -> AnyElement {
        div().absolute().right(px(Self::CORNER_INSET)).bottom(gpui::relative(1.0)).pb(px(scale::SP_3)).child(stack).into_any_element()
    }

    /// The stack where the sheet has no composer: 12 above its bottom, 12
    /// from its right.
    pub(crate) fn corner_at_sheet_bottom(stack: AnyElement) -> AnyElement {
        div().absolute().right(px(Self::CORNER_INSET)).bottom(px(Self::CORNER_INSET)).child(stack).into_any_element()
    }

    /// Whether the stack lives in the corner window: Browse, where the
    /// native page draws above everything the main window paints (memory
    /// `feedback-native-page-above-gpui`) — always in Browse, page or not,
    /// so a page loading under a toast never moves it. Settings hides the
    /// page, so the stack draws in the window there.
    pub(crate) fn corner_in_overlay(&self, cx: &gpui::App) -> bool {
        crate::layout::Layout::get(cx).mode == layout::Mode::Browse && !self.settings_open(cx)
    }

    /// The newest toast as the stack's chip, with `+n` while more wait. The
    /// same [`ToastData`](aui::feedback::ToastData) as ever. Three actions
    /// exist: Open, which takes the person to the session a screenshot,
    /// notes or a hand-off went to; Show log, which opens a failed setup's
    /// log with the system's app for it; and Undo — one hidden row, one
    /// "Clear empty" batch, one archived session, one import, or one undone
    /// turn or reverted file — whichever the newest toast was for.
    fn render_toast_pill(&self, hosted: bool, cx: &mut Context<Self>) -> Option<AnyElement> {
        let toasts = self.overlays.read(cx).toasts.clone();
        let newest = toasts.last()?.clone();
        let queued = toasts.len().saturating_sub(1);
        let tone = match newest.kind {
            ToastKind::Ok => aui::feedback::ToastTone::Success,
            ToastKind::Warn => aui::feedback::ToastTone::Warning,
            ToastKind::Neutral => aui::feedback::ToastTone::Neutral,
        };
        let newest_id = newest.id.to_string();
        let dismiss = newest_id.clone();
        let close = self.main_listener(hosted, cx, move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            this.overlays.update(cx, |overlays, cx| overlays.dismiss_toast(&dismiss, cx));
        });
        // Keyed by the toast, so a new one plays its own enter.
        let mut chip = aui::feedback::toast_chip(gpui::ElementId::Name(format!("toast-chip-{newest_id}").into()), tone, newest.title.clone(), newest.body.clone())
            .queued(queued)
            .at_rest(crate::runtime::captures())
            .on_close(close);
        if let Some(first) = newest.actions.first() {
            let action = newest_id;
            let open = crate::overlays::toast_open_target(&first.id).map(str::to_owned);
            let file = crate::overlays::toast_file_target(&first.id).map(std::path::Path::to_path_buf);
            let act = self.main_listener(hosted, cx, move |this: &mut Self, _: &gpui::ClickEvent, window, cx| {
                match (open.clone(), file.clone()) {
                    (Some(session), _) => this.open_parcel_target(session, window, cx),
                    (None, Some(file)) => cx.open_with_system(&file),
                    (None, None) => this.undo_newest(cx),
                }
                this.overlays.update(cx, |overlays, cx| overlays.dismiss_toast(&action, cx));
            });
            chip = chip.action(first.label.clone(), act);
        }
        Some(chip.into_any_element())
    }

    #[cfg(feature = "probe")]
    /// `toast:<title>|<body>`: capture aid that raises a toast through the
    /// same [`Overlays::toast`](crate::overlays::Overlays::toast) path a
    /// production note takes, so the screenshot shows the production
    /// render — never a hardcoded branch. Scripting only, like the other
    /// capture aids (`title-land:`, `row-detail:`); free, it reaches the
    /// wire nowhere. An empty title is an `Err` and raises nothing.
    pub(crate) fn step_toast(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (title, body) = rest.split_once('|').unwrap_or((rest, ""));
        let (title, body) = (title.trim(), body.trim());
        if title.is_empty() {
            return Err("toast needs a title (`toast:<title>|<body>`)".to_owned());
        }
        self.overlays.update(cx, |overlays, cx| {
            overlays.toast(title, body, cx);
        });
        Ok(())
    }
}

/// "1 session", "134 sessions".
pub(crate) fn plural<N: From<u8> + PartialEq + std::fmt::Display>(n: N, noun: &str) -> String {
    if n == N::from(1) { format!("1 {noun}") } else { format!("{n} {noun}s") }
}

/// What the kept-state notice and Settings › Data say about a kept
/// generation: the counts, where it is, and that bringing it back restarts.
pub(crate) fn kept_detail(kept: &baaz_core::restore::Kept) -> String {
    let name = kept.archive.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    format!(
        "This update set aside {} and {} from before it, untouched, in the Baaz folder ({name}). \
         Bring them back to see them in the sidebar again: Baaz restarts to do it, and the kept copy stays.",
        plural(kept.sessions, "session"),
        plural(kept.projects, "project")
    )
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;

fn bundled_notices() -> Option<std::path::PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let macos = exe.parent()?;
    let path = macos.parent()?.join("Resources/THIRD-PARTY-NOTICES");
    (macos.ends_with("MacOS") && path.is_file()).then_some(path)
}

/// The web engine the running bundle carries, from its Info.plist's
/// `BaazEngine` (written by `scripts/bundle.sh`); "a development
/// build" outside a bundle.
pub(crate) fn engine_line() -> String {
    let plist = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().and_then(std::path::Path::parent).map(|contents| contents.join("Info.plist")))
        .and_then(|path| std::fs::read_to_string(path).ok());
    plist.as_deref().and_then(engine_from_plist).unwrap_or_else(|| "a development build".to_owned())
}

/// `BaazEngine`'s string in an Info.plist's text.
fn engine_from_plist(text: &str) -> Option<String> {
    let after = &text[text.find("<key>BaazEngine</key>")? + "<key>BaazEngine</key>".len()..];
    let start = after.find("<string>")? + "<string>".len();
    let end = after[start..].find("</string>")?;
    Some(after[start..start + end].trim().to_owned()).filter(|engine| !engine.is_empty())
}

#[cfg(test)]
mod engine_tests {
    #[test]
    fn the_engine_reads_from_the_bundles_plist() {
        let plist = "<dict>\n    <key>CFBundleVersion</key>\n    <string>0.1.0</string>\n    <key>BaazEngine</key>\n    <string>Chromium 154.0.8037.94 (CEF 154.0.33)</string>\n</dict>";
        assert_eq!(super::engine_from_plist(plist).as_deref(), Some("Chromium 154.0.8037.94 (CEF 154.0.33)"));
        assert_eq!(super::engine_from_plist("<dict></dict>"), None);
    }
}

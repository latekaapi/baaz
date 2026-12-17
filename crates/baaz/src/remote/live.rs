//! A phone's command on a live session. Each op is the runtime's own verb
//! (the spec's command table), so a phone's answer is the same press as the
//! card's on the Mac: nothing parallel to drift.
//!
//! The command gate has already checked the card is still pending (from
//! [`facts`], read off the session's cards now): an ask answered on the
//! Mac first is refused `ask_settled` before it reaches here.

use baaz_remote::asks::{approval_ask, pending_asks};
use baaz_remote::command::SessionFacts;
use baaz_remote::wire::{ErrorCode, Op, PlanAction as WirePlan};
use gpui::{App, Entity};

use crate::session::runtime::SessionRuntime;
use crate::transcript::PlanAction;

/// What the gate needs to know of a live session: what its provider lets
/// a phone do, and the asks its cards show now — the transcript's, then
/// the approvals a provider raised beside it (an approval pulled from the
/// provider's pending set is the transcript card itself, with its choices).
pub(crate) fn facts(runtime: &SessionRuntime) -> SessionFacts {
    let mut caps = vec!["plan".to_owned()];
    if crate::providers::capability_state(runtime.provider_kind(), provider::Capability::TurnControl).allows_attempt() {
        caps.push("stop".to_owned());
    }
    let mut asks = runtime.session().map(pending_asks).unwrap_or_default();
    for waiting in runtime.asks.waiting_approvals() {
        if !asks.iter().any(|ask| ask.id == waiting.id) {
            let headline = waiting.headline.lines().next().unwrap_or_default().to_owned();
            asks.push(approval_ask(&waiting.id, headline, &waiting.headline, waiting.options.clone()));
        }
    }
    SessionFacts { caps, asks }
}

/// Run a checked op on the session's runtime. `Err` names an op that does
/// not act on a live session here (a new session, a diff).
pub(crate) fn run(runtime: &Entity<SessionRuntime>, op: &Op, cx: &mut App) -> Result<(), ErrorCode> {
    match op {
        Op::Send { text, .. } => runtime.update(cx, |rt, cx| rt.send_or_queue(text.clone(), cx)),
        Op::Decide { ask_id, choice, .. } => runtime.update(cx, |rt, cx| rt.decide(ask_id.clone(), choice.clone(), None, cx)),
        Op::Answer { ask_id, selected, .. } => runtime.update(cx, |rt, cx| rt.answer_question(ask_id, selected.clone(), cx)),
        Op::Plan { ask_id, action, .. } => {
            // Refine is the phone's reply box, not a plan action.
            let action = match action {
                WirePlan::Accept => PlanAction::Accept,
                WirePlan::Reject => PlanAction::Reject,
                WirePlan::Unknown => return Err(ErrorCode::BadRequest),
            };
            runtime.update(cx, |rt, cx| {
                rt.plan_action(ask_id, action, cx);
            });
        }
        Op::Stop { .. } => runtime.update(cx, |rt, cx| rt.person_interrupt(cx)),
        Op::NewSession { .. } | Op::DiffFiles { .. } | Op::DiffFile { .. } | Op::Unsupported => return Err(ErrorCode::Unsupported),
    }
    Ok(())
}

/// The projects a phone can start a session in (with their folders) and
/// the providers it can start one on, read from what the window lists.
pub(crate) fn catalog(projects: &baaz_core::projects::Projects) -> (Vec<(baaz_remote::wire::Project, std::path::PathBuf)>, Vec<baaz_remote::wire::ProviderInfo>) {
    let projects = projects
        .projects
        .iter()
        .map(|p| {
            // The folder's own name only: a path never leaves the Mac.
            let folder = p.root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
            (baaz_remote::wire::Project { id: p.id.clone(), name: p.name.clone(), folder, ..baaz_remote::wire::Project::default() }, p.root.clone())
        })
        .collect();
    let providers = crate::providers::ProviderId::all()
        .into_iter()
        .filter(|id| *id != crate::providers::ProviderId::Acp)
        .map(|id| {
            let mut caps = vec!["plan".to_owned()];
            if crate::providers::capability_state(id, provider::Capability::TurnControl).allows_attempt() {
                caps.push("stop".to_owned());
            }
            baaz_remote::wire::ProviderInfo { id: id.as_str().to_owned(), label: id.label().to_owned(), enabled: crate::provider_status::provider_enabled(id), caps }
        })
        .collect();
    (projects, providers)
}

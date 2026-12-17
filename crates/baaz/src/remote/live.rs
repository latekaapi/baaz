//! A phone's command on a live session. Each op is the runtime's own verb
//! (the spec's command table), so a phone's answer is the same press as the
//! card's on the Mac: nothing parallel to drift.
//!
//! The command gate has already checked the card is still pending (from
//! [`facts`], read off the session's cards now): an ask answered on the
//! Mac first is refused `ask_settled` before it reaches here.

use baaz_remote::asks::{approval_ask, pending_asks};
use baaz_remote::command::SessionFacts;
use baaz_remote::wire::{Choice, Controls, ErrorCode, Op, PlanAction as WirePlan};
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
    SessionFacts { caps, asks, controls: Some(controls(runtime)), mode_cap: None }
}

/// What a phone may change on a live session now, from its own runtime:
/// models only where the provider has a catalog and takes a session
/// setting, levels only where the model has them, modes never Full access.
pub(crate) fn controls(runtime: &SessionRuntime) -> Controls {
    let kind = runtime.provider_kind();
    let allows = |capability| crate::providers::capability_state(kind, capability).allows_attempt();
    let config = allows(provider::Capability::SessionConfig);
    let models: Vec<Choice> = if config && allows(provider::Capability::ModelCatalog) {
        runtime.listed_models().into_iter().map(|(id, label, _)| Choice { id, label }).collect()
    } else {
        Vec::new()
    };
    let efforts: Vec<String> = runtime.agent_effort_levels().into_iter().filter_map(|level| crate::projects::effort_string(Some(level))).collect();
    Controls {
        model: Some(runtime.model_id()).filter(|id| !id.is_empty() && !models.is_empty()),
        models,
        effort: crate::projects::effort_string(runtime.effort_pick()).filter(|_| !efforts.is_empty()),
        efforts,
        modes: if config { phone_modes(kind) } else { Vec::new() },
        mode: config.then(|| crate::projects::mode_name(runtime.mode()).to_owned()),
        plan: (!matches!(runtime.plan_support(), provider::PlanMode::None)).then(|| runtime.session().is_some_and(|s| s.plan)),
    }
}

/// The modes a phone may pick on a provider, in its picker's order and
/// words: every one but Full access.
pub(crate) fn phone_modes(kind: crate::providers::ProviderId) -> Vec<Choice> {
    kind.descriptor()
        .modes
        .iter()
        .filter(|declared| declared.id != aui_protocol::PermissionMode::AllowAll)
        .map(|declared| Choice { id: crate::projects::mode_name(declared.id).to_owned(), label: declared.label.to_owned() })
        .collect()
}

/// The mode a session started from the phone stands in: the project's
/// default for the provider, never wider. "Full access" runs with nobody
/// asked, and the person is away: it starts in the default, which asks.
pub(crate) fn phone_start_mode(projects: &baaz_core::projects::Projects, project_id: &str, provider: crate::providers::ProviderId) -> aui_protocol::PermissionMode {
    let mode = projects.picks(projects.resolve(None, Some(project_id))).mode_for(provider.as_str()).unwrap_or_default();
    if mode == aui_protocol::PermissionMode::AllowAll {
        aui_protocol::PermissionMode::default()
    } else {
        mode
    }
}

/// A mode by its wire id; Full access is never one a phone sets.
pub(crate) fn phone_mode(id: &str) -> Option<aui_protocol::PermissionMode> {
    serde_json::from_value(serde_json::Value::String(id.to_owned())).ok().filter(|mode| *mode != aui_protocol::PermissionMode::AllowAll)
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
        Op::SetModel { model, .. } => runtime.update(cx, |rt, cx| rt.set_model(model, cx)),
        Op::SetEffort { effort, .. } => {
            let Some(effort) = crate::projects::parse_effort(effort) else { return Err(ErrorCode::BadRequest) };
            runtime.update(cx, |rt, cx| rt.set_effort(Some(effort), cx));
        }
        Op::SetMode { mode, .. } => {
            // The gate has checked it; this is the last word all the same.
            let Some(mode) = phone_mode(mode) else { return Err(ErrorCode::BadRequest) };
            runtime.update(cx, |rt, cx| rt.set_mode(mode, cx));
        }
        Op::SetPlan { on, .. } => runtime.update(cx, |rt, cx| rt.set_plan(*on, cx)),
        Op::NewSession { .. }
        | Op::DiffFiles { .. }
        | Op::DiffFile { .. }
        | Op::Rename { .. }
        | Op::Archive { .. }
        | Op::Unarchive { .. }
        | Op::Move { .. }
        | Op::Unsupported => return Err(ErrorCode::Unsupported),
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
            let allows = |capability| crate::providers::capability_state(id, capability).allows_attempt();
            if allows(provider::Capability::TurnControl) {
                caps.push("stop".to_owned());
            }
            // What a new session may start with: the provider's own
            // catalog before any session asks it (a live session's list
            // replaces it, in the bridge).
            let offline = id.descriptor().model_menu.offline_catalog.map(|catalog| catalog(None)).unwrap_or_default();
            let models: Vec<Choice> = if allows(provider::Capability::ModelCatalog) && allows(provider::Capability::SessionConfig) {
                offline.iter().filter(|row| !row.hidden).map(|row| Choice { id: row.id.clone(), label: row.label.clone() }).collect()
            } else {
                Vec::new()
            };
            if !models.is_empty() {
                caps.push("models".to_owned());
            }
            let efforts = offline.iter().find(|row| row.is_default).or(offline.first()).map(|row| row.efforts.clone()).unwrap_or_default();
            baaz_remote::wire::ProviderInfo {
                id: id.as_str().to_owned(),
                label: id.label().to_owned(),
                enabled: crate::provider_status::provider_enabled(id),
                caps,
                models,
                efforts,
                modes: if allows(provider::Capability::SessionConfig) { phone_modes(id) } else { Vec::new() },
            }
        })
        .collect();
    (projects, providers)
}

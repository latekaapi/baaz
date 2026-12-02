//! Neutral commands into MSP, view events out through the fold.
//!
//! This is where every wire spelling lives: the only crate in the seam
//! allowed to depend on `provider_muse::client`. Each [`Command`] arm builds the
//! typed schema params, makes the one matching client call, and maps the
//! result back to a neutral [`Ack`]; transport failures map to
//! [`ProviderError`] with no wire type leaking across.

use crate::client::schema::{
    AccountLoginStartParams, AccountLoginType, ApprovalDecideParams,
    ApprovalMode, ApprovalRequirementRef, ApprovalSubject, ItemReadOutputParams,
    ModelSelection, SessionCompactParams, SessionForkParams, SessionListParams,
    SessionReadParams, SessionResumeParams, SessionSetApprovalModeParams, SessionSetModelParams,
    SessionStartParams, SessionUserShellParams, TurnInterruptParams, TurnStartParams,
    TurnSteerParams, TurnUnqueueParams, TurnCancelParams, UserInputAnswer, UserInputAnswerParams,
    UserInputCancelParams, UserInputClarification, UserInputClarifyParams, UserInputRequestParams,
    ApprovalRequestParams, ViewPageDirection, ViewPageParams, ViewSubscribeParams,
    ViewUnsubscribeParams, GoalClearParams, GoalPauseParams, GoalResumeParams, GoalSetParams,
};
use crate::client::{MuseClient, MuseError};
use provider::{Ack, Command, ModelSummary, PendingApproval, PendingQuestion, ProviderError,
    QuestionAnswer, SessionSummary, SubmissionPart};

/// The longest headline a pending-item summary may be. Headlines are taps
/// on the shoulder, not content — the full card arrives as a delta.
const HEADLINE_LIMIT: usize = 120;

/// Shorten `text` to one line of at most [`HEADLINE_LIMIT`] characters.
fn headline(mut text: String) -> String {
    text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if text.chars().count() > HEADLINE_LIMIT {
        let cut: String = text.chars().take(HEADLINE_LIMIT - 1).collect();
        format!("{cut}…")
    } else {
        text
    }
}

/// Which of Muse's `goal/*` verbs a neutral `SetGoal` is (docs/90 3.8).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum GoalVerb {
    Set,
    Pause,
    Resume,
    Clear,
}

/// The verb for `objective` / `paused`, given the goal Muse holds now
/// (`(objective, status)` from its last `session/goalChanged`): the paused
/// goal's own objective resumes it rather than setting it again.
fn goal_verb(held: Option<(&str, &str)>, objective: Option<&str>, paused: bool) -> GoalVerb {
    match (objective, paused) {
        (None, _) => GoalVerb::Clear,
        (Some(_), true) => GoalVerb::Pause,
        (Some(objective), false) if held.is_some_and(|(held, status)| held.trim() == objective.trim() && status == "paused") => GoalVerb::Resume,
        (Some(_), false) => GoalVerb::Set,
    }
}

/// The closed neutral approval mode, translated to the wire's closed mode.
fn approval_mode(mode: aui_protocol::PermissionMode) -> ApprovalMode {
    match mode {
        aui_protocol::PermissionMode::AllowAll => ApprovalMode::AllowAll,
        aui_protocol::PermissionMode::OnRequest => ApprovalMode::OnRequest,
        aui_protocol::PermissionMode::PromptUnmatched => ApprovalMode::PromptUnmatched,
        aui_protocol::PermissionMode::DenyUnmatched => ApprovalMode::DenyUnmatched,
    }
}

/// The seam's neutral effort level, translated to MSP's closed tier. The
/// spelling is MSP's own (`"high"`, `"xhigh"` — the same strings
/// [`crate::MuseAdapter`] callers store), so this is a rename and nothing
/// more. An unknown spelling omits the field rather than guessing: `None`
/// is exactly today's behaviour, byte for byte.
fn reasoning_effort(level: Option<&str>) -> Option<crate::client::schema::ReasoningEffort> {
    use crate::client::schema::ReasoningEffort as Wire;
    match level {
        Some("none") => Some(Wire::None),
        Some("minimal") => Some(Wire::Minimal),
        Some("low") => Some(Wire::Low),
        Some("medium") => Some(Wire::Medium),
        Some("high") => Some(Wire::High),
        Some("xhigh") => Some(Wire::Xhigh),
        Some("max") => Some(Wire::Max),
        Some("ultra") => Some(Wire::Ultra),
        _ => None,
    }
}

/// The text parts of a submission, joined: what a retraction hands back
/// when the submission carried no display text.
fn submission_text(parts: &[SubmissionPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            SubmissionPart::Text(text) => Some(text.as_str()),
            SubmissionPart::Image { .. } => None,
        })
        .collect::<Vec<_>>()
        .join("")
}

/// A neutral submission part, translated to the wire's content part.
fn input_part(part: SubmissionPart) -> crate::client::schema::TurnInputPart {
    use crate::client::schema::TurnInputPart as Wire;
    match part {
        SubmissionPart::Text(text) => Wire::text(text),
        SubmissionPart::Image { base64_data, media_type, size } => {
            let mut part = Wire::image(base64_data, media_type);
            if let Some((width, height)) = size {
                part.width = Some(width);
                part.height = Some(height);
            }
            part
        }
    }
}

/// MSP's per-stage race guard, carried across the seam as an opaque string.
/// The neutral side never looks inside: [`Command::DecideApproval`] echoes
/// the token [`Command::ListPending`] minted, and only this adapter
/// encodes and decodes it.
fn encode_stage_token(requirement: &ApprovalRequirementRef) -> String {
    crate::fold::stage_token(requirement)
}

/// Decode a stage token back to MSP's guard. A token this adapter did not
/// mint is a refusal, not a guess.
fn decode_stage_token(token: &str) -> Result<ApprovalRequirementRef, ProviderError> {
    crate::fold::parse_stage_token(token).ok_or_else(|| ProviderError::Rejected {
        reason: "the approval stage token is not one this backend issued".into(),
    })
}

/// A neutral answer, translated to the wire's answer.
fn answer(answer: QuestionAnswer) -> UserInputAnswer {
    UserInputAnswer {
        free_text: answer.free_text,
        note: answer.note,
        question_id: answer.question_id,
        selected_label: answer.selected_label,
        selected_labels: answer.selected_labels,
    }
}

/// One-line summary of what an approval gates, from its subject.
pub fn approval_headline(request: &ApprovalRequestParams) -> String {
    let subject: &ApprovalSubject = &request.subject;
    if let Some(command) = &subject.command {
        return headline(format!("Run `{command}`"));
    }
    if let Some(path) = &subject.path {
        match &subject.access {
            Some(access) => return headline(format!("{access} `{path}`")),
            None => return headline(format!("Access `{path}`")),
        }
    }
    if let Some(host) = &subject.host {
        return headline(format!("Connect to {host}"));
    }
    headline(format!("Approval ({})", subject.kind))
}

/// One-line summary of what a question asks: its first header, else its
/// first question text.
pub fn question_headline(request: &UserInputRequestParams) -> String {
    match request.questions.first() {
        Some(question) if !question.header.is_empty() => headline(question.header.clone()),
        Some(question) => headline(question.question.clone()),
        None => format!("Question {}", request.user_input_id),
    }
}

/// A transport failure, translated to the neutral error. The wire detail
/// stays behind the seam; only the human reason crosses it.
pub fn transport_error(error: MuseError) -> ProviderError {
    crate::errors::refusal(&error)
}

/// The shape-only translation: the child gone or slow is `Unavailable`,
/// anything else `Rejected` with the wire's words. What
/// [`crate::errors::refusal`] falls back to for errors that carry no kind.
pub(crate) fn transport_error_unclassified(error: &MuseError) -> ProviderError {
    match error {
        MuseError::Closed => {
            ProviderError::Unavailable { reason: "the agent process exited".into() }
        }
        MuseError::Timeout(method) => {
            ProviderError::Unavailable { reason: format!("the agent never answered {method}") }
        }
        MuseError::Io(io) => {
            ProviderError::Unavailable { reason: format!("agent I/O failed: {io}") }
        }
        MuseError::Rpc(rpc) => {
            ProviderError::Rejected { reason: format!("refused ({}): {}", rpc.code, rpc.message) }
        }
        MuseError::Json(json) => {
            ProviderError::Rejected { reason: format!("unusable answer: {json}") }
        }
        MuseError::Protocol(line) => {
            ProviderError::Rejected { reason: format!("unframable reply: {line}") }
        }
    }
}

/// Reach a fold behind whatever lock its owner keeps it under: the
/// adapter's own mutex, or the hub's fold-and-routes lock.
pub trait FoldAccess {
    /// Run `f` with the fold held.
    fn with_fold(&self, f: &mut dyn FnMut(&mut crate::fold::MuseFold));

    /// The workspace roots a turn of `session_id` runs in, when they are not
    /// the session's own (docs/90 10.8): a branch moved to its worktree.
    fn turn_roots(&self, _session_id: &str) -> Option<Vec<String>> {
        None
    }
}

impl FoldAccess for std::sync::Mutex<crate::fold::MuseFold> {
    fn with_fold(&self, f: &mut dyn FnMut(&mut crate::fold::MuseFold)) {
        f(&mut self.lock().expect("fold mutex"));
    }
}

/// Run one neutral command against the client. One arm per [`Command`]
/// variant; each builds the typed params, makes the one matching call, and
/// maps the result to a neutral [`Ack`]. Paging also takes the fold: it is
/// the one command whose ack carries transcript, so its page is folded to
/// deltas before it crosses the seam.
///
/// `terminal` is the relay's route for this command — the `(session_id,
/// config)` the adapter resolved before dispatch — or `None` when there is
/// no route (no relay was set, or `initialize` did not grant `sessionMcp`).
/// A fresh open mints its session id client-side from `request_id` exactly
/// then, so the host could register it with the service before the send; a
/// resume names the stored session and only gains the bridge config.
/// Without a route both arms send byte-identical params to what they always
/// sent.
pub fn dispatch(
    client: &MuseClient,
    fold: &dyn FoldAccess,
    command: Command,
    terminal: Option<(String, crate::client::schema::SessionConfig)>,
) -> Result<Ack, ProviderError> {
    match command {
        Command::OpenSession { request_id, workspace, model, model_provider, mode, env: _ } => {
            let (session_id, config) = match terminal {
                Some((id, config)) => (Some(id), Some(config)),
                None => (None, None),
            };
            let result = client
                .session_start(&SessionStartParams {
                    approval_mode: mode.map(approval_mode),
                    command_id: request_id,
                    config,
                    model_id: model,
                    permission_profile: None,
                    provider_id: model_provider,
                    session_id,
                    workspace_root: workspace,
                    workspace_roots: None,
                })
                .map_err(transport_error)?;
            Ok(Ack::Session {
                session_id: result.session.session_id,
                title: result.session.title,
            })
        }
        // MSP stores the mode with the session and resumes and forks it
        // as stored: neither call takes one.
        Command::ResumeSession { request_id, session_id, cursor, metadata_only, mode: _, workspace: _, env: _ } => {
            let config = terminal.map(|(_, config)| config);
            let result = client
                .session_resume(&SessionResumeParams {
                    command_id: request_id,
                    config,
                    cursor,
                    exclude_items: metadata_only.then_some(true),
                    history: None,
                    permission_profile: None,
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::Session {
                session_id: result.session.session_id,
                title: result.session.title,
            })
        }
        Command::ForkSession { request_id, session_id, through_turn, metadata_only, mode: _, workspace: _ } => {
            let result = client
                .session_fork(&SessionForkParams {
                    command_id: request_id,
                    cut_point: through_turn.map(|last_turn_id| {
                        crate::client::schema::ForkCutPoint { last_turn_id }
                    }),
                    exclude_items: metadata_only.then_some(true),
                    session_id,
                    config: None,
                })
                .map_err(transport_error)?;
            Ok(Ack::Session {
                session_id: result.session.session_id,
                title: result.session.title,
            })
        }
        Command::ListSessions { cursor, limit, workspace, updated_after } => {
            let result = client
                .session_list(&SessionListParams {
                    cursor,
                    limit,
                    updated_after,
                    workspace_root: workspace,
                })
                .map_err(transport_error)?;
            Ok(Ack::SessionIndex {
                sessions: result.sessions.into_iter().map(summary_of).collect(),
                next_cursor: result.next_cursor,
            })
        }
        Command::ReadSession { session_id, metadata_only } => {
            let result = client
                .session_read(&SessionReadParams {
                    exclude_items: metadata_only.then_some(true),
                    session_id,
                })
                .map_err(transport_error)?;
            let first_shell_command = first_shell_command(&result);
            Ok(Ack::SessionRead {
                session_id: result.session.session_id,
                title: result.session.title,
                first_shell_command,
            })
        }
        Command::CompactSession { request_id, session_id, through_turn, .. } => {
            let result = client
                .session_compact(&SessionCompactParams {
                    command_id: request_id,
                    session_id,
                    turn_id: through_turn,
                })
                .map_err(transport_error)?;
            if result.status == crate::client::schema::CompactStatus::Noop {
                return Ok(Ack::Noop { reason: result.reason.unwrap_or_else(|| "nothing to summarize".to_owned()) });
            }
            Ok(Ack::Accepted)
        }
        Command::SelectModel { request_id, session_id, model, model_provider } => {
            client
                .session_set_model(&SessionSetModelParams {
                    command_id: request_id,
                    model: ModelSelection {
                        display_label: None,
                        model_id: model,
                        profile_id: None,
                        provider_id: model_provider,
                    },
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::SelectApprovalMode { request_id, session_id, mode } => {
            client
                .session_set_approval_mode(&SessionSetApprovalModeParams {
                    command_id: request_id,
                    mode: approval_mode(mode),
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        // Muse's plan mode is a skill the prompt reaches (`PlanMode::Skill`):
        // there is no mode to switch, so the command is never offered.
        // Muse's own goal (docs/90 3.8, probed in docs/90-evidence/3.8):
        // Baaz drives it, so Baaz's pill and Muse's goal card are one state.
        // An objective that is the paused goal's own resumes it; any other
        // sets it; `paused` pauses; no objective clears.
        Command::SetGoal { request_id, session_id, objective, paused } => {
            let mut held: Option<(String, String)> = None;
            fold.with_fold(&mut |fold| {
                held = fold.side(&session_id).and_then(|side| side.goal.as_ref()).map(|goal| (goal.objective.clone(), goal.status.clone()));
            });
            let held = held.as_ref().map(|(objective, status)| (objective.as_str(), status.as_str()));
            let result = match goal_verb(held, objective.as_deref(), paused) {
                GoalVerb::Clear => client.goal_clear(&GoalClearParams { command_id: request_id, session_id }),
                GoalVerb::Pause => client.goal_pause(&GoalPauseParams { command_id: request_id, session_id }),
                GoalVerb::Resume => client.goal_resume(&GoalResumeParams { command_id: request_id, session_id }),
                GoalVerb::Set => client.goal_set(&GoalSetParams { command_id: request_id, objective: objective.unwrap_or_default(), session_id }),
            };
            result.map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::SetPlanMode { .. } => Err(ProviderError::unsupported(
            "set-plan-mode",
            "Muse plans through its `plan` skill, reached by the prompt, not a mode",
        )),
        Command::RunShell { request_id, session_id, command } => {
            client
                .session_user_shell(&SessionUserShellParams {
                    command_id: request_id,
                    command_text: command,
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::SubmitInput { request_id, session_id, parts, display_text, effort } => {
            // The wire never gives a prompt back: a retraction or an unqueue
            // names the submission by its command id alone, so the words
            // are remembered before the command leaves.
            let text = display_text.clone().unwrap_or_else(|| submission_text(&parts));
            fold.with_fold(&mut |fold| fold.record_command(&session_id, &request_id, &text));
            let command_id = request_id.clone();
            let session = session_id.clone();
            // The wire's sticky replacement of the session's roots, the first
            // being the working folder; sent on every turn, so a turn never
            // depends on an earlier one having landed.
            let workspace_roots = fold.turn_roots(&session_id);
            let result = client
                .turn_start(&TurnStartParams {
                    command_id: request_id,
                    display_text,
                    if_busy: None,
                    input: parts.into_iter().map(input_part).collect(),
                    reasoning_effort: reasoning_effort(effort.as_deref()),
                    session_id,
                    user_shell: None,
                    workspace_roots,
                })
                .map_err(transport_error)?;
            let queued = result.disposition == crate::client::schema::TurnStartDisposition::Queued;
            if queued {
                fold.with_fold(&mut |fold| fold.record_queued(&session, &result.turn_id, &command_id, &text));
            }
            Ok(Ack::TurnAccepted { turn_id: result.turn_id, queued })
        }
        Command::SteerInput { request_id, session_id, expected_turn, parts, effort } => {
            let steered = submission_text(&parts);
            fold.with_fold(&mut |fold| fold.record_command(&session_id, &request_id, &steered));
            client
                .turn_steer(&TurnSteerParams {
                    command_id: request_id,
                    expected_turn_id: expected_turn,
                    input: parts.into_iter().map(input_part).collect(),
                    reasoning_effort: reasoning_effort(effort.as_deref()),
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::InterruptTurn { request_id, session_id, turn, retract } => {
            client
                .turn_interrupt(&TurnInterruptParams {
                    command_id: request_id,
                    retract: Some(retract),
                    session_id,
                    turn_id: turn,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::CancelTurn { request_id, session_id, turn } => {
            client
                .turn_cancel(&TurnCancelParams {
                    command_id: request_id,
                    session_id,
                    turn_id: turn,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::ReclaimQueued { request_id, session_id, turn } => {
            client
                .turn_unqueue(&TurnUnqueueParams {
                    command_id: request_id,
                    session_id,
                    turn_id: turn,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::ListModels { session } => {
            let result = client
                .model_list(&crate::client::schema::ModelListParams { session_id: session })
                .map_err(transport_error)?;
            Ok(Ack::ModelCatalog { models: model_summaries(&result.models), provider: result.provider_id })
        }
        Command::DecideApproval { request_id, session_id, approval, choice, stage_token, feedback } => {
            let Some(token) = stage_token else {
                return Err(ProviderError::Rejected {
                    reason: "this backend stages its approvals: decide with the stage token, not without one"
                        .into(),
                });
            };
            let requirement_id = decode_stage_token(&token)?;
            client
                .approval_decide(&ApprovalDecideParams {
                    approval_id: approval,
                    choice_id: choice,
                    command_id: request_id,
                    feedback,
                    requirement_id,
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::ListPending { session_id } => {
            let result = client
                .approval_list_pending(&crate::client::schema::ApprovalListPendingParams {
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::PendingWork {
                approvals: result
                    .approvals
                    .iter()
                    .map(|approval| PendingApproval {
                        id: approval.approval_id.clone(),
                        session_id: approval.session_id.clone(),
                        headline: approval_headline(approval),
                        stage_token: Some(encode_stage_token(
                            &approval.current_requirement_id,
                        )),
                    })
                    .collect(),
                questions: result
                    .user_inputs
                    .iter()
                    .map(|prompt| PendingQuestion {
                        id: prompt.user_input_id.clone(),
                        session_id: prompt.session_id.clone(),
                        headline: question_headline(prompt),
                    })
                    .collect(),
            })
        }
        Command::AnswerQuestion { request_id, session_id, question, answers } => {
            client
                .user_input_answer(&UserInputAnswerParams {
                    answers: answers.into_iter().map(answer).collect(),
                    command_id: request_id,
                    session_id,
                    user_input_id: question,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::DismissQuestion { request_id, session_id, question, reason } => {
            client
                .user_input_cancel(&UserInputCancelParams {
                    command_id: request_id,
                    reason,
                    session_id,
                    user_input_id: question,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::ClarifyQuestion { request_id, session_id, question, text } => {
            client
                .user_input_clarify(&UserInputClarifyParams {
                    clarification: UserInputClarification {
                        content: text,
                        format: "text".into(),
                    },
                    command_id: request_id,
                    session_id,
                    user_input_id: question,
                })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::PageTranscript { session_id, after, limit, backward } => {
            let page = client
                .view_page(&ViewPageParams {
                    anchor: None,
                    cursor: after,
                    direction: page_direction(backward),
                    limit,
                    session_id,
                })
                .map_err(transport_error)?;
            let mut page = Some(page);
            let mut folded = Err(ProviderError::Rejected { reason: "the page never folded".into() });
            fold.with_fold(&mut |fold| {
                if let Some(page) = page.take() {
                    folded = fold_page(fold, page);
                }
            });
            let (deltas, next_cursor) = folded?;
            Ok(Ack::TranscriptPage { deltas, next_cursor })
        }
        Command::FollowSession { session_id, after } => {
            client
                .view_subscribe(&ViewSubscribeParams { after, session_id })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::UnfollowSession { session_id } => {
            client
                .view_unsubscribe(&ViewUnsubscribeParams { session_id })
                .map_err(transport_error)?;
            Ok(Ack::Accepted)
        }
        Command::ReadStoredOutput { session_id, item, output, offset, length } => {
            let result = client
                .item_read_output(&ItemReadOutputParams {
                    item_id: item,
                    length_bytes: length,
                    offset_bytes: Some(offset),
                    output_ref: output,
                    session_id,
                })
                .map_err(transport_error)?;
            Ok(Ack::StoredOutput { content: result.content, complete: result.eof })
        }
        Command::ReadAccount => Ok(crate::usage::account_ack(client.account_read().map_err(transport_error)?)),
        Command::ReadUsage => {
            let value = client.request("usage/read", None).map_err(transport_error)?;
            Ok(Ack::Usage { report: crate::usage::report_from_read(&value) })
        }
        Command::BeginLogin { api_key } => {
            let result = client
                .account_login_start(&AccountLoginStartParams {
                    api_key: api_key.clone(),
                    r#type: if api_key.is_some() {
                        AccountLoginType::ApiKey
                    } else {
                        AccountLoginType::DeviceCode
                    },
                })
                .map_err(transport_error)?;
            Ok(Ack::LoginChallenge {
                verification_url: result.verification_url,
                user_code: result.user_code,
            })
        }
        Command::CancelLogin => {
            let result = client.account_login_cancel().map_err(transport_error)?;
            Ok(Ack::LoginCancelled { cancelled: result.cancelled })
        }
        Command::LogOut => Ok(crate::usage::account_ack(client.account_logout().map_err(transport_error)?)),
    }
}

/// One `session/list` row as the seam's row.
pub(crate) fn summary_of(session: crate::client::schema::Session) -> SessionSummary {
    SessionSummary {
        session_id: session.session_id,
        title: session.title,
        name: session.name,
        first_prompt: session.first_user_prompt,
        workspace: session.workspace_root,
        branch: session.branch,
        created_at: session.created_at,
        last_activity_at: session.last_activity_at,
        updated_at: session.updated_at,
        running: matches!(session.status, crate::client::schema::SessionStatus::Running),
        turns: session.turn_count,
        attention: session
            .attention
            .unwrap_or_default()
            .iter()
            .filter_map(|flag| flag.as_wire().map(provider::facts::Attention::parse))
            .collect(),
    }
}

/// The first `userShell` command in a read's history, verbatim (markers and
/// all), skipping blank ones. The server decides what it serves: `mode:
/// inline` fills `items`, a snapshot fills `snapshot.state.items`, and both
/// carry the same item schema — reading only one would be a label that
/// depended on how big the session happened to be.
pub(crate) fn first_shell_command(read: &crate::client::schema::SessionReadResult) -> Option<String> {
    let inline = read.history.items.iter().flatten();
    let snapshot = read.history.snapshot.iter().flat_map(|s| s.state.items.iter());
    inline
        .chain(snapshot)
        .filter(|item| item.kind == crate::client::schema::ItemKind::UserShell)
        .filter_map(|item| item.command_text.clone())
        .find(|text| !text.trim().trim_start_matches(['!', '$']).trim().is_empty())
}

/// Fold one page of transcript notifications to deltas. Paging is the one
/// command whose ack carries transcript, so it needs the fold — it lives on
/// the adapter, next to the pump, rather than in [`dispatch`].
pub fn fold_page(
    fold: &mut crate::fold::MuseFold,
    page: crate::client::schema::ViewPageResult,
) -> Result<(Vec<provider::Delta>, Option<String>), ProviderError> {
    let mut deltas = Vec::new();
    for event in page.events {
        let params = serde_json::to_value(&event.params).map_err(|error| {
            ProviderError::Rejected { reason: format!("unusable page event: {error}") }
        })?;
        let (cursor, session_id) = match &params {
            serde_json::Value::Object(map) => (
                map.get("viewCursor").and_then(|cursor| cursor.as_str()).map(str::to_owned),
                map.get("sessionId").and_then(|id| id.as_str()).map(str::to_owned),
            ),
            _ => (None, None),
        };
        deltas.extend(fold.apply(crate::client::MuseEvent::Notification {
            method: event.method,
            params,
            cursor,
            session_id,
        }));
    }
    Ok((deltas, page.next_cursor))
}

/// The model the person's own Muse settings name
/// (`~/.config/muse/settings.json`), which a session started with none runs.
fn configured_model() -> Option<String> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(std::path::PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| std::path::PathBuf::from(home).join(".config")))?;
    let text = std::fs::read_to_string(base.join("muse").join("settings.json")).ok()?;
    let settings: serde_json::Value = serde_json::from_str(&text).ok()?;
    settings.get("model")?.as_str().map(str::to_owned)
}

/// `model/list`'s rows as the seam carries them. The default is the model a
/// session with no pick runs: the one the person's settings name, when the
/// list has it, over the catalog's own (F-180).
pub fn model_summaries(models: &[crate::client::schema::ModelCatalogEntry]) -> Vec<ModelSummary> {
    summaries(models, configured_model().as_deref())
}

fn summaries(models: &[crate::client::schema::ModelCatalogEntry], configured: Option<&str>) -> Vec<ModelSummary> {
    // A contributor account's setting names a twin the list leaves out; the
    // wire reports such a session under the plain name too.
    let configured = configured.map(|id| id.strip_suffix("-contributor").unwrap_or(id)).filter(|id| models.iter().any(|model| model.model_id == *id));
    models
        .iter()
        .map(|model| ModelSummary {
            // The host's own tiers (1.4.9); empty from an older host, which
            // offers the whole vocabulary.
            efforts: model
                .effort_tiers()
                .map(|tiers| tiers.into_iter().map(str::to_owned).collect())
                .unwrap_or_default(),
            id: model.model_id.clone(),
            label: model.display_label.clone(),
            active: model.is_active,
            is_default: configured.map_or(model.is_default, |id| model.model_id == id),
            description: model.description.clone(),
            default_effort: model.default_reasoning_effort.clone(),
            effort_notes: model
                .reasoning_effort_variants
                .iter()
                .flatten()
                .filter_map(|tier| Some((tier.tier.clone(), tier.description.clone()?)))
                .collect(),
            ..Default::default()
        })
        .collect()
}

/// Page direction for [`Command::PageTranscript`]: forward from the start
/// unless `backward` asks for the head end first.
pub fn page_direction(backward: bool) -> Option<ViewPageDirection> {
    backward.then_some(ViewPageDirection::Backward)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// F-180: the chip named the catalog's default while Muse ran the model
    /// the person's own settings name.
    #[test]
    fn the_default_model_is_the_one_a_session_with_no_pick_runs() {
        let rows: Vec<crate::client::schema::ModelCatalogEntry> = ["muse-wonder-1.0", "muse-spark-1.3"]
            .map(|id| serde_json::json!({"modelId": id, "displayLabel": id, "providerId": "meta", "isActive": false, "isDefault": id == "muse-wonder-1.0"}))
            .map(|row| serde_json::from_value(row).expect("a catalog row"))
            .into();
        let default = |configured| summaries(&rows, configured).into_iter().find(|row| row.is_default).map(|row| row.id);
        assert_eq!(default(None).as_deref(), Some("muse-wonder-1.0"));
        assert_eq!(default(Some("muse-spark-1.3-contributor")).as_deref(), Some("muse-spark-1.3"));
        assert_eq!(default(Some("muse-spark-1.3")).as_deref(), Some("muse-spark-1.3"));
        assert_eq!(default(Some("gone")).as_deref(), Some("muse-wonder-1.0"), "not listed");
    }

    /// docs/90 3.8: Baaz's set, pause, resume and stop reach Muse's own
    /// goal as its verbs.
    #[test]
    fn a_neutral_goal_command_is_one_of_muses_goal_verbs() {
        assert_eq!(goal_verb(None, Some("x"), false), GoalVerb::Set);
        assert_eq!(goal_verb(Some(("x", "active")), Some("x"), true), GoalVerb::Pause);
        assert_eq!(goal_verb(Some(("x", "paused")), Some("x"), false), GoalVerb::Resume, "Resume on the pill");
        assert_eq!(goal_verb(Some(("x", "paused")), Some("y"), false), GoalVerb::Set, "another goal");
        assert_eq!(goal_verb(Some(("x", "complete")), Some("x"), false), GoalVerb::Set);
        assert_eq!(goal_verb(Some(("x", "active")), None, false), GoalVerb::Clear);
    }

    #[test]
    fn a_listed_row_and_a_read_map_onto_the_seam() {
        let session: crate::client::schema::Session = serde_json::from_value(serde_json::json!({
            "sessionId": "s1", "createdAt": "c", "updatedAt": "u", "lastActivityAt": "a", "path": "",
            "status": "running", "turnCount": 3, "name": "n", "firstUserPrompt": "p", "branch": "b",
            "workspaceRoot": "/w", "attention": ["inputPending"],
            "activeTurnId": null, "forkedFrom": null, "modelId": null, "providerId": null,
        }))
        .expect("a wire row");
        let row = summary_of(session);
        assert!(row.running);
        assert_eq!((row.turns, row.name.as_deref(), row.first_prompt.as_deref()), (3, Some("n"), Some("p")));
        assert_eq!((row.workspace.as_deref(), row.branch.as_deref()), (Some("/w"), Some("b")));
        assert_eq!(row.attention, vec![provider::facts::Attention::InputPending]);
        let read: crate::client::schema::SessionReadResult = serde_json::from_value(serde_json::json!({
            "history": {"mode": "inline", "items": [
                {"itemId": "i1", "kind": "userShell", "revision": 1, "status": "completed", "commandText": "!  "},
                {"itemId": "i2", "kind": "userShell", "revision": 1, "status": "completed", "commandText": "!cargo test"},
            ]},
            "pendingRequests": [],
            "session": {"sessionId": "s1", "path": "", "createdAt": "c", "updatedAt": "u", "turnCount": 1, "status": "idle"},
            "viewCursor": "v",
        }))
        .expect("a read");
        assert_eq!(first_shell_command(&read).as_deref(), Some("!cargo test"), "the first non-blank command, verbatim");
    }
}

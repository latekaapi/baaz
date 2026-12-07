use std::io::BufRead;

use super::*;

/// Decode and fold one NDJSON line, then emit its provider events.
/// Blank lines and invalid JSON are skipped. The live child locks its
/// shared fold around this step, and [`pump_reader`] calls it per line.
pub fn step_line(fold: &mut ClaudeFold, line: &str, emit: &mut impl FnMut(ProviderEvent)) {
    provider::step::emit_line(line, crate::frame::decode_line, |frame| line_step(fold, frame), emit);
}

fn line_step(fold: &mut ClaudeFold, frame: Frame) -> Option<provider::step::LineStep> {
    // docs/90 11.8: pushes were allowed for this session, so this one is
    // answered here: no card, no tap.
    if let Frame::ControlRequest(request) = &frame {
        if fold.pushes_allowed && is_push(request) {
            fold.answers.push(crate::frame::encode_control_allow(&request.request_id));
            return None;
        }
    }
    let session_id =
        frame.session_id().map(str::to_owned).or_else(|| fold.session_id().map(str::to_owned));
    // A permission request the child waits on: the transcript card arrives
    // through the fold below, and this tap tells the app a human decision is
    // owed. Nothing here answers it — answering is an explicit
    // `DecideApproval` carrying one of the card's own choices.
    let tap = match &frame {
        Frame::ControlRequest(request) if request.tool_name == ASK_TOOL && !ask_questions(&request.input).is_empty() => {
            Some(ProviderEvent::QuestionRaised {
                session_id: session_id.clone().unwrap_or_default(),
                question_id: ask_block_id(&request.request_id, 0),
                headline: ask_questions(&request.input).first().map(|q| q.text.clone()).unwrap_or_default(),
            })
        }
        Frame::ControlRequest(request) => Some(ProviderEvent::ApprovalRequested {
            session_id: session_id.clone().unwrap_or_default(),
            approval_id: request.request_id.clone(),
            headline: approval_headline(request),
            options: provider::ApprovalOption::of_choices(&choices_for(request)),
        }),
        // An unknown subtype waits on a decision too: the row must say so,
        // not only the card.
        Frame::ControlUnknown { request_id, subtype, .. } => Some(ProviderEvent::ApprovalRequested {
            session_id: session_id.clone().unwrap_or_default(),
            approval_id: request_id.clone(),
            headline: format!("Waiting on a request Baaz does not know ({subtype})"),
            options: unknown_control_options(),
        }),
        _ => None,
    };
    // The mode the child reports (`init`, a `status` frame, a control
    // answer) is the chip's truth: announced only when it moved, and only
    // for a named session.
    let reported =
        frame.reported_permission_mode().and_then(crate::argv::permission_mode_from_claude);
    // Its own plan mode, entered by the toggle or left by the agent once its
    // plan is approved: announced only when it moved.
    let plan_moved = frame
        .reported_permission_mode()
        .map(|wire| wire == crate::PLAN_PERMISSION_MODE)
        .filter(|on| fold.note_plan_mode(*on));
    let mut step = provider::step::LineStep::new(session_id.clone());
    step.deltas = fold.apply(&frame);
    // An acknowledged turn found its streamed id: announced before the
    // deltas that carry it, so the app maps the ack's id first.
    if let Some(session_id) = session_id.as_ref() {
        for (accepted, turn_id) in fold.take_turn_aliases() {
            step.before.push(ProviderEvent::TurnIdentified { session_id: session_id.clone(), accepted, turn_id });
        }
    }
    let outcome = match &frame {
        Frame::TurnResult { .. } if std::mem::take(&mut fold.stopping) => {
            Some(provider::facts::TurnOutcome::Interrupted)
        }
        Frame::TurnResult { failure: Some(message), .. } => {
            Some(provider::facts::TurnOutcome::Failed { message: Some(message.clone()), signed_out: false })
        }
        _ => None,
    };
    step.settled = outcome.and_then(|outcome| {
        let turn_id = step.deltas.iter().rev().find_map(|delta| match delta {
            Delta::TurnFinished { turn_id, .. } => Some(turn_id.clone()),
            _ => None,
        })?;
        Some((turn_id, outcome))
    });
    step.after.extend(tap);
    if let Frame::ControlRequest(request) = &frame {
        if fold.outlives_turn(request) {
            step.after.push(ProviderEvent::ApprovalOutlivesTurn {
                session_id: session_id.clone().unwrap_or_default(),
                approval_id: request.request_id.clone(),
            });
        }
    }
    if let Frame::Assistant { message_id, signed_out: true, .. } = &frame {
        step.signed_out(message_id.clone(), crate::registry::DESCRIPTOR.label);
    }
    if let Frame::TurnResult { context: Some((used, window)), .. } = &frame {
        step.context = Some(provider::facts::ContextReading::measured(*used, *window));
    }
    // Its own skills, named by `init`: the `/` menu lists these on this
    // provider, never another provider's.
    if let (Frame::Init(init), Some(session_id)) = (&frame, session_id.clone()) {
        let skills = init
            .skills
            .iter()
            .map(|name| provider::facts::ProviderSkill { name: name.clone(), description: None })
            .collect();
        step.after.push(ProviderEvent::SkillsListed { session_id, skills });
    }
    if let (Some(on), Some(session_id)) = (plan_moved, session_id.clone()) {
        step.after.push(ProviderEvent::PlanModeChanged { session_id, on });
    }
    step.reported_mode(reported, None, &mut fold.permission_mode);
    Some(step)
}

/// docs/90 7.5: a recording of Claude Code's stream-json stdout, folded with
/// no child the way the live pump folds it ([`step_line`], replay timing):
/// what `--replay` opens. `None` unless it is this wire's — its `init` line
/// and no other wire's envelope (`_dir`, `jsonrpc`). `#` lines are comments.
pub fn replay_recording(text: &str) -> Option<provider::Replay> {
    let lines: Vec<&str> = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#')).collect();
    let init = lines.iter().any(|line| {
        serde_json::from_str::<serde_json::Value>(line)
            .is_ok_and(|value| value["type"] == "system" && value["subtype"] == "init")
    });
    let foreign = lines.iter().any(|line| line.contains("\"_dir\"") || line.contains("\"jsonrpc\""));
    if !init || foreign {
        return None;
    }
    let mut fold = ClaudeFold::new();
    let mut events = Vec::new();
    for line in lines {
        step_line(&mut fold, line, &mut |event| events.push(event));
    }
    Some(provider::Replay { session_id: fold.session_id().map(str::to_owned), sent: Vec::new(), events })
}

/// Read NDJSON frames from `reader` and emit every [`ProviderEvent`].
/// Each line goes through [`step_line`]. Reading stops at EOF or a read error.
pub fn pump_reader<R: BufRead>(reader: R, fold: &mut ClaudeFold, mut emit: impl FnMut(ProviderEvent)) {
    for line in reader.lines() {
        let Ok(line) = line else { break };
        step_line(fold, &line, &mut emit);
    }
}

//! The events produced by folding one decoded child-output line.

use aui_protocol::{Delta, PermissionMode};

use crate::{facts::{ContextReading, SessionSide, TurnOutcome}, ProviderEvent};

/// The transcript movement and side events for one line, in delivery order.
#[derive(Default)]
pub struct LineStep {
    /// Session the frame belongs to, if known.
    pub session: Option<String>,
    /// Events that establish the turn or goal before its transcript moves.
    pub before: Vec<ProviderEvent>,
    /// Updates to the transcript.
    pub deltas: Vec<Delta>,
    /// Wire-specific notifications after the transcript moved.
    pub after: Vec<ProviderEvent>,
    /// How the turn ended, when the frame reported an outcome.
    pub settled: Option<(String, TurnOutcome)>,
    /// The token window reported by this frame.
    pub context: Option<ContextReading>,
    /// A changed approval mode and the session whose policy moved.
    mode: Option<(String, PermissionMode)>,
}

impl LineStep {
    /// An empty step addressed to the frame's session.
    pub fn new(session: Option<String>) -> Self {
        Self { session, ..Self::default() }
    }

    /// Record a refused credential with the descriptor's human label.
    pub fn signed_out(&mut self, turn: String, label: &str) {
        self.settled = Some((turn, TurnOutcome::Failed { message: Some(format!("{label} is signed out.")), signed_out: true }));
    }

    /// A wire mode is announced only for a known session and only on change.
    pub fn reported_mode(&mut self, mode: Option<PermissionMode>, fallback: Option<String>, last: &mut Option<PermissionMode>) {
        if let (Some(mode), Some(session)) = (mode, self.session.as_ref().or(fallback.as_ref())) {
            if last.replace(mode) != Some(mode) {
                self.mode = Some((session.clone(), mode));
            }
        }
    }
}

/// Decode and fold one line. An empty or torn line leaves the last good
/// step intact. The transcript always lands before its taps and outcome.
pub fn emit_line<F, E>(
    line: &str,
    decode: impl FnOnce(&str) -> Result<F, E>,
    fold: impl FnOnce(F) -> Option<LineStep>,
    emit: &mut impl FnMut(ProviderEvent),
) {
    if line.trim().is_empty() { return }
    let Some(step) = decode(line).ok().and_then(fold) else { return };
    step.before.into_iter().for_each(&mut *emit);
    if !step.deltas.is_empty() {
        emit(ProviderEvent::Deltas { session_id: step.session.clone(), deltas: step.deltas });
    }
    step.after.into_iter().for_each(&mut *emit);
    if let (Some((turn_id, outcome)), Some(session_id)) = (step.settled, &step.session) {
        emit(ProviderEvent::TurnSettled { session_id: session_id.clone(), turn_id, outcome });
    }
    if let (Some(context), Some(session_id)) = (step.context, step.session) {
        emit(ProviderEvent::SessionFacts { session_id, side: SessionSide { context: Some(context), ..Default::default() } });
    }
    if let Some((session_id, mode)) = step.mode {
        emit(ProviderEvent::ApprovalModeChanged { session_id, mode });
    }
}

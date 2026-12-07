#[derive(Default)]
pub(super) struct Probe {
    /// The scripted Enter's reply, moved into its own provider call.
    pub(super) submit_reply: Option<(futures::channel::oneshot::Sender<crate::steps::StepResult>, bool)>,
    pub(super) submit_completion: Option<crate::steps::StepCompletion>,
    /// `fixture-models` filled the model menu: no catalog request may
    /// replace it (captures only).
    pub(super) models_fixture: bool,
    /// A synthetic `session/contextUsage`, for a scripted capture of a pressure
    /// state the echo provider cannot reach.
    pub(super) fake_context: Option<provider::facts::ContextReading>,
    /// `BAAZ_TRACE` send trace: the turn count when the traced send left, so
    /// `first-reply-painted` waits for its user turn and a reply after it.
    pub(super) send_trace_turns: Option<usize>,
}

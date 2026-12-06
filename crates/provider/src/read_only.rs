use crossbeam_channel::{unbounded, Receiver, Sender};

use crate::{Ack, Capability, CapabilitySet, CapabilityState, Command, ConnectInfo, Handshake, ProviderAdapter, ProviderError, ProviderEvent, ProviderId};

/// The lane a replayed capture or an offline view rides: nothing behind it.
/// The catalog and the pending pulls answer empty; anything that would act
/// is refused with `reason`.
pub struct ReadOnly {
    id: ProviderId,
    reason: String,
    tx: Sender<ProviderEvent>,
    rx: Receiver<ProviderEvent>,
}

impl ReadOnly {
    /// A read-only lane refusing with `reason`.
    pub fn new(id: ProviderId, reason: impl Into<String>) -> Self {
        let (tx, rx) = unbounded();
        Self { id, reason: reason.into(), tx, rx }
    }
}

impl ProviderAdapter for ReadOnly {
    fn id(&self) -> ProviderId {
        self.id
    }

    fn connect(&mut self, _client: &ConnectInfo) -> Result<Handshake, ProviderError> {
        Ok(Handshake { provider: self.id, agent_name: "replay".into(), agent_version: "replay".into() })
    }

    fn capabilities(&self) -> CapabilitySet {
        let quiet = [Capability::ModelCatalog, Capability::Approvals];
        CapabilitySet::new(Capability::all().map(|capability| {
            let state = if quiet.contains(&capability) {
                CapabilityState::Native
            } else {
                CapabilityState::Unavailable { reason: self.reason.clone() }
            };
            (capability, state)
        }))
    }

    fn dispatch(&self, command: Command) -> Result<Ack, ProviderError> {
        match command {
            Command::ListModels { .. } => Ok(Ack::ModelCatalog { models: Vec::new(), provider: String::new() }),
            Command::ListPending { .. } => Ok(Ack::PendingWork { approvals: Vec::new(), questions: Vec::new() }),
            other => Err(ProviderError::unsupported(other.capability(), self.reason.clone())),
        }
    }

    fn events(&self) -> Receiver<ProviderEvent> {
        // Never sends: the replayed events are folded by the caller.
        let _ = &self.tx;
        self.rx.clone()
    }

    fn shutdown(&self) {}
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_read_only_lane_answers_pulls_and_refuses_acts() {
        let lane = crate::Provider::new(ReadOnly::new(ProviderId::Acp, "a replayed capture is read-only"));
        assert_eq!(lane.id(), ProviderId::Acp);
        assert!(lane.send(Command::ListModels { session: None }).is_ok());
        let refused = lane.send(Command::CompactSession { request_id: "r".into(), session_id: "s".into(), through_turn: None, focus: None });
        assert!(matches!(refused, Err(ProviderError::Unsupported { ref reason, .. }) if reason.contains("read-only")));
    }
}

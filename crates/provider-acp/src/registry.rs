//! The ACP declaration and factory. Baaz supplies the command for each lane.

use aui_protocol::PermissionMode;
use provider::{ModeDescriptor, Provider, ProviderDescriptor, ProviderError, ProviderFactory, ProviderTrait, SessionSpawn};

use crate::AcpAdapter;

/// ACP's declaration. Its label is the one place an "ACP" word lives
/// (rule 14: a provider's own row reads it from here).
pub static DESCRIPTOR: ProviderDescriptor = ProviderDescriptor {
    key: "acp",
    label: "ACP agent",
    icon: crate::fold::MARK,
    // Configured, not found: no binary is searched for.
    binaries: &[],
    env_overrides: &[],
    install_command: None,
    update_command: None,
    docs_url: "https://agentclientprotocol.com",
    // ACP versions the protocol, not the agent: any agent that answers
    // `initialize` with version 1 is supported.
    version_floor: "0.0.0",
    account_label: "the agent's own sign-in",
    auth_status_args: None,
    usage_hint: "The agent reports no usage",
    sign_out_note: "The agent signs in and out on its own; Baaz cannot sign it out.",
    sign_out_args: None,
    own_mcp_note: None,
    // Settings reads the configured agent’s negotiated servers from its row state.
    mcp_listing: None,
    utility_models: &[],
    modes: &MODES,
    plan: provider::PlanMode::None,
    routes: &[],
    traits: &[ProviderTrait::ResumesInNamedFolder],
    capabilities: |_| crate::caps::capabilities(None),
    model_menu: provider::registry::ModelMenu::EXACT,
    command_env: None,
};

/// The one mode an ACP agent runs in as far as Baaz can tell: its own
/// policy decides, and whatever it asks about raises a card. (Its own
/// modes, `session/set_mode`, do not map onto Baaz's four.)
static MODES: [ModeDescriptor; 1] = [ModeDescriptor {
    id: PermissionMode::OnRequest,
    label: "Auto",
    description: "The agent's own policy decides; whatever it asks about raises an approval card.",
    asks: true,
    sandbox: None,
    // Whether a push asks is the agent's own policy, which Baaz cannot see.
    guards_push: false,
}];

/// The app's registry line for this provider.
pub static REGISTRATION: provider::Registration =
    provider::Registration { descriptor: &DESCRIPTOR, factory: |_client| std::sync::Arc::new(AcpFactory) };

/// How an ACP lane opens: the configured agent, one child per session.
pub struct AcpFactory;

impl ProviderFactory for AcpFactory {
    fn descriptor(&self) -> &'static ProviderDescriptor {
        &DESCRIPTOR
    }

    fn open(&self, spawn: &SessionSpawn) -> Result<Provider, ProviderError> {
        let Some(configured) = &spawn.configured_agent else {
            return Err(ProviderError::launch_refusal(provider::RefusalHint::NotInstalled, "Set up an agent first", "No agent was selected."));
        };
        let program = spawn.program.as_ref().ok_or_else(|| ProviderError::Unavailable { reason: "The agent's command could not be found.".into() })?;
        let adapter = AcpAdapter::new(&program.to_string_lossy(), &configured.args)
            .configured(configured.id.clone(), configured.env.clone())
            .with_configured_state(configured.command.clone(), configured.state.clone());
        if let Some(relay) = spawn.mcp_servers.first() {
            adapter.set_terminal_relay(relay.clone());
        }
        let mut provider = Provider::new(adapter);
        provider.connect(&spawn.client)?;
        Ok(provider)
    }

    fn replay(&self, recording: &str) -> Option<provider::Replay> {
        crate::replay::fold_recording(recording)
    }
}

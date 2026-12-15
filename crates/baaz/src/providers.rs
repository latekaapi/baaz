//! The provider registry's marks: which of the aui icon set's provider
//! badges each [`ProviderId`] wears — the badge its adapter declares
//! ([`provider::ProviderDescriptor::icon`]). The registry itself (ids,
//! labels, capabilities, lane factories) is [`baaz_core::providers`],
//! re-exported here so `crate::providers::…` names both.

pub use baaz_core::providers::*;

/// A [`ProviderId`]'s badge in the library's icon set.
pub trait ProviderMark {
    /// The provider mark a session row's data carries: every row, on
    /// every provider. The flat sidebar row does not draw it; the library's compact row does, in its meta line.
    fn row_mark(self) -> aui_icons::Provider;
    /// The mark beside the composer model chip.
    fn icon(self) -> aui_icons::Provider;
}

impl ProviderMark for ProviderId {
    /// Its own badge, on every provider.
    fn row_mark(self) -> aui_icons::Provider {
        self.icon()
    }

    /// The mark beside the composer model chip: each provider's own badge,
    /// so a session never wears another provider's mark. Every mark is named
    /// first ([`name_marks`]): whatever the library prints beside it is the
    /// provider's own label, never the icon's.
    fn icon(self) -> aui_icons::Provider {
        name_marks();
        aui::transcript::provider_icon(self.descriptor().icon)
    }
}

/// Give every registered provider's mark its provider's label, once per
/// process, for every chip, row and card the library draws a provider's
/// name on ([`aui::composer::name_provider`]). A mark is the icon set's,
/// not the provider's: the ACP agent wears the neutral block the library
/// calls "Cursor", and the composer's provider chip printed "Cursor"
/// beside "ACP agent". Run at boot, after `aui::init`, and
/// before any mark is handed out.
pub fn name_marks() {
    static NAMED: std::sync::Once = std::sync::Once::new();
    NAMED.call_once(|| {
        for id in ProviderId::registered() {
            aui::composer::name_provider(aui::transcript::provider_icon(id.descriptor().icon), id.label());
        }
    });
}

/// Render a library component that reads its mark's label during render.
pub(crate) fn with_agent_name<T>(name: String, render: impl FnOnce() -> T) -> T {
    with_provider_name(ProviderId::Acp.icon(), name, render)
}

/// [`with_agent_name`] for any mark: Claude Code's chip names the account
/// a session runs on once the owner has added one (docs/93 4.4).
pub(crate) fn with_provider_name<T>(mark: aui_icons::Provider, name: String, render: impl FnOnce() -> T) -> T {
    struct Restore(aui_icons::Provider, gpui::SharedString);
    impl Drop for Restore {
        fn drop(&mut self) {
            aui::composer::name_provider(self.0, self.1.clone());
        }
    }
    let _restore = Restore(mark, aui::composer::provider_display_name(mark));
    aui::composer::name_provider(mark, name);
    render()
}

/// The registered provider wearing a library mark; `None` for a mark no
/// registered provider wears (Baaz only draws its own).
pub fn provider_from_icon(provider: aui_icons::Provider) -> Option<ProviderId> {
    ProviderId::all().into_iter().find(|id| id.icon() == provider)
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_chrome_names_the_session_provider() {
        // The composer placeholder (also the empty session's hint), chip badge and
        // needs-you headline all derive from the session's provider: a
        // future hardcode of any one of them fails here, on every provider.
        for id in ProviderId::all() {
            let label = id.label();
            assert_eq!(
                id.composer_placeholder(),
                format!("Ask {label}, or type / for commands")
            );
            assert_eq!(id.waiting_headline(), format!("{label} is waiting for you."));
        }
        assert_eq!(ProviderId::Muse.icon(), aui_icons::Provider::Muse);
        assert_eq!(ProviderId::ClaudeCode.icon(), aui_icons::Provider::Claude);
        assert_eq!(ProviderId::Codex.icon(), aui_icons::Provider::Codex);
        // No two providers share a badge: the chip mark always identifies
        // the session's lane.
        let icons: Vec<_> = ProviderId::all().iter().map(|p| p.icon()).collect();
        assert_ne!(icons[0], icons[1]);
        assert_ne!(icons[0], icons[2]);
        assert_ne!(icons[1], icons[2]);
    }

    /// A borrowed mark never supplies text: every registered
    /// provider's mark prints that provider's own label wherever the
    /// library names a provider — the composer's provider chip, the connect
    /// rows, the default picker, the hand-off cards — the ACP agent's
    /// borrowed block included. And no two registered providers wear one
    /// mark, so no mark can carry two names.
    #[test]
    fn every_mark_prints_its_own_providers_label() {
        let ids: Vec<ProviderId> = ProviderId::registered().collect();
        for id in &ids {
            assert_eq!(
                aui::composer::provider_display_name(id.icon()).to_string(),
                id.label(),
                "{}: the library prints the provider's label, not its mark's",
                id.as_str()
            );
        }
        for (ix, a) in ids.iter().enumerate() {
            for b in &ids[ix + 1..] {
                assert_ne!(a.icon(), b.icon(), "{} and {} wear one mark", a.as_str(), b.as_str());
            }
        }
    }

    /// Slash commands follow the same truth: `/compact` and `/fork` appear
    /// only where they work.
    #[test]
    fn slash_commands_are_offered_per_provider() {
        use crate::overlays::Command;
        assert!(Command::Compact.offered_on(ProviderId::ClaudeCode), "Claude Code offers /compact");
        assert!(Command::Compact.offered_on(ProviderId::Codex), "Codex offers /compact");
        for provider in [ProviderId::ClaudeCode, ProviderId::Codex, ProviderId::Muse] {
            assert!(Command::Fork.offered_on(provider), "{provider:?} offers /fork");
            assert!(crate::providers::fork_works(provider));
        }
        assert!(Command::Compact.offered_on(ProviderId::Muse));
        assert!(Command::Model.offered_on(ProviderId::Codex), "the model catalog backs /model");
    }

    #[test]
    fn model_and_effort_commands_require_provider_support() {
        use crate::overlays::Command;
        use provider::Capability;

        let offered = |id| (Command::Model.offered_on(id), Command::Effort.offered_on(id));
        assert_eq!(offered(ProviderId::Acp), (false, false), "no model or effort mapping for configured agents");
        for id in ProviderId::registered() {
            let supports = |cap| crate::providers::capability_state(id, cap).allows_attempt();
            assert_eq!(offered(id), (supports(Capability::ModelCatalog), supports(Capability::SessionConfig)), "{id:?}");
        }
        assert_eq!(Command::Model.needs(), Some(Capability::ModelCatalog));
        assert_eq!(Command::Effort.needs(), Some(Capability::SessionConfig));
    }

    /// The registry's properties are where a provider's own features are
    /// named: Muse's billing tier, live context, reminder tail and shared
    /// catalog; the CLI lanes' models that can rule a mode out.
    #[test]
    fn the_registry_names_what_each_provider_offers() {
        for id in ProviderId::all() {
            let muse = id == ProviderId::Muse;
            assert_eq!(id.has(provider::ProviderTrait::NativeSessionList), muse);
            assert_eq!(id.has(provider::ProviderTrait::BillingTier), muse);
            assert_eq!(id.has(provider::ProviderTrait::LiveContextMeter), muse);
            assert_eq!(id.has(provider::ProviderTrait::ReminderTail), muse);
            assert_eq!(id.has(provider::ProviderTrait::CatalogFlagsSessionModel), muse);
            assert_eq!(id.has(provider::ProviderTrait::ModelsLimitModes), !muse);
            assert_eq!(id.has(provider::ProviderTrait::TurnLifecycleEvents), muse);
            assert_eq!(id.row_mark(), id.icon(), "every row wears its provider's badge, Muse's too");
        }
    }
}

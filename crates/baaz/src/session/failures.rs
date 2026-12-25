//! What the person is told when a command did not go through.
//!
//! Part of [`SessionRuntime`]; see [`crate::session`] for what the entity
//! owns and why these are its own files.

use super::*;

/// A banner's words for a typed refusal: its title, then its reason.
pub(super) fn refusal_banner(refusal: &provider::Refusal) -> String {
    if refusal.title.is_empty() {
        refusal.reason.clone()
    } else {
        format!("{}. {}", refusal.title, refusal.reason)
    }
}

/// What `command` was for, after "couldn't" in a failure's banner.
pub(super) fn acting_words(command: &provider::Command) -> &'static str {
    use provider::Command as C;
    match command {
        C::OpenSession { .. } => "start this session",
        C::ResumeSession { .. } | C::FollowSession { .. } => "reopen this session",
        C::ForkSession { .. } => "branch this session",
        C::ListSessions { .. } => "list its sessions",
        C::ReadSession { .. } | C::PageTranscript { .. } => "read this conversation",
        C::CompactSession { .. } => "compact this conversation",
        C::SelectModel { .. } => "change the model",
        C::SelectApprovalMode { .. } => "change the mode",
        C::SetPlanMode { .. } => "change plan mode",
        C::SetGoal { .. } => "change the goal",
        C::RunShell { .. } => "run that command",
        C::SubmitInput { .. } | C::SteerInput { .. } => "take your message",
        C::InterruptTurn { .. } => "stop this turn",
        C::ReclaimQueued { .. } => "take back that queued message",
        C::ListModels { .. } => "list its models",
        C::DecideApproval { .. } => "take your decision",
        C::ListPending { .. } => "list what waits for you",
        C::AnswerQuestion { .. } | C::DismissQuestion { .. } | C::ClarifyQuestion { .. } => "take your answer",
        C::ReadStoredOutput { .. } => "read that output",
        C::ReadAccount | C::ReadUsage => "read your account",
        C::BeginLogin { .. } | C::CancelLogin => "sign in",
        C::LogOut => "sign out",
    }
}

/// The banner for a command that did not go through: what Baaz asked for,
/// and `why` where there are words for a person.
fn failure_words(provider: &str, acting: Option<&str>, why: Option<&str>) -> String {
    let mut words = format!("{provider} couldn't {}", acting.unwrap_or("do what Baaz asked"));
    match why.map(str::trim).filter(|why| !why.is_empty()) {
        Some(why) => {
            words.push_str(": ");
            words.push_str(why);
            if !why.ends_with(['.', '!', '?', '…']) {
                words.push('.');
            }
        }
        None => words.push_str(". Baaz's log has the details."),
    }
    words
}

impl SessionRuntime {
    /// One place that surfaces a provider refusal: an `Unsupported` shows
    /// its reason in the session banner — never swallowed — and anything
    /// else banners its own text, the same surface muse errors use.
    pub(super) fn report_provider_error(
        &mut self,
        error: &provider::ProviderError,
        cx: &mut Context<Self>,
    ) {
        match error {
            // The seam refused before the adapter ran: the control should
            // not have been offered, so say only that it is not available.
            provider::ProviderError::Unsupported { reason, .. } => {
                crate::baaz_log!("{} does not offer that: {reason}", self.provider_kind().label());
                self.set_banner(Some(Banner::plain(crate::providers::not_available(self.provider_kind()))), cx);
            }
            // A typed refusal says how loudly: a dialog for what concerns
            // the connection, a banner titled by the provider otherwise.
            provider::ProviderError::Refused(refusal) => match refusal.severity {
                provider::Severity::Dialog => {
                    cx.emit(super::SessionEvent::Dialog { title: refusal.title.clone(), detail: refusal.reason.clone() });
                }
                provider::Severity::Banner if refusal.title.is_empty() => {
                    let text = failure_words(self.provider_kind().label(), self.notices.acting, Some(&refusal.reason));
                    self.set_banner(Some(Banner::plain(text)), cx);
                }
                provider::Severity::Banner => self.set_banner(Some(Banner::plain(refusal_banner(refusal))), cx),
            },
            // A command the provider turned down at run time: the banner
            // says what Baaz asked for, and the log why (the raw "provider
            // refused the command" never reaches the window).
            provider::ProviderError::Rejected { reason } => {
                crate::baaz_log!("{} rejected a command: {reason}", self.provider_kind().label());
                let text = failure_words(self.provider_kind().label(), self.notices.acting, None);
                self.set_banner(Some(Banner::plain(text)), cx);
            }
            provider::ProviderError::Unavailable { reason } => {
                crate::baaz_log!("{} is unavailable: {reason}", self.provider_kind().label());
                let text = failure_words(self.provider_kind().label(), self.notices.acting, Some("it isn't answering"));
                self.set_banner(Some(Banner::plain(text)), cx);
            }
        }
    }

    /// A refusal the person can try again, with the button that would do
    /// it. "Not now" ([`provider::RefusalHint::RetryLater`]) also retries
    /// itself once after the backoff, before it deserves a person's
    /// attention.
    pub(super) fn report_provider_retryable(
        &mut self,
        error: &provider::ProviderError,
        action: super::BannerAction,
        cx: &mut Context<Self>,
    ) {
        if let provider::ProviderError::Refused(refusal) = error {
            if refusal.severity == provider::Severity::Banner || refusal.hint == provider::RefusalHint::RetryLater {
                let auto = refusal.hint == provider::RefusalHint::RetryLater;
                self.offer_retry(&refusal_banner(refusal), action, auto, cx);
                return;
            }
        }
        self.report_provider_error(error, cx);
    }
}

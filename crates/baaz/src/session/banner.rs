//! The message and the controls above the composer belong to one slot.

use super::{BannerAction, ChildFailure, ModeNotice, RuntimeEvent, SessionRuntime};
use gpui::Context;

pub(super) struct Banner {
    text: String,
    kind: Kind,
}

enum Kind {
    Plain,
    Action(BannerAction),
    Mode(ModeNotice),
    ChildFailure(ChildFailure),
}

#[derive(Default)]
pub(super) struct BannerSlot {
    current: Option<Banner>,
}

impl Banner {
    pub(super) fn plain(text: impl Into<String>) -> Self {
        Self::new(text, None)
    }

    pub(super) fn new(text: impl Into<String>, action: Option<BannerAction>) -> Self {
        Self { text: text.into(), kind: action.map_or(Kind::Plain, Kind::Action) }
    }

    pub(super) fn mode(text: &str, notice: ModeNotice) -> Self {
        Self { text: text.to_owned(), kind: Kind::Mode(notice) }
    }

    pub(super) fn child_failure(text: String, failure: ChildFailure) -> Self {
        Self { text, kind: Kind::ChildFailure(failure) }
    }
}

impl SessionRuntime {
    /// Replace the entire banner so its message, action and presentation
    /// always change together.
    pub(super) fn set_banner(&mut self, banner: Option<Banner>, cx: &mut Context<Self>) {
        self.notices.banner_slot.current = banner;
        cx.emit(RuntimeEvent::Changed);
    }

    /// Publish a plain banner at the application boundary.
    pub(crate) fn show_banner(&mut self, message: &str, cx: &mut Context<Self>) {
        self.set_banner(Some(Banner::plain(message)), cx);
    }




}

impl super::runtime_parts::Notices {
    pub(crate) fn banner_text(&self) -> Option<&str> {
        self.banner_slot.current.as_ref().map(|banner| banner.text.as_str())
    }

    pub(super) fn banner_action(&self) -> Option<&BannerAction> {
        static RETRY_NOW: BannerAction = BannerAction::RetryNow;
        match &self.banner_slot.current.as_ref()?.kind {
            Kind::Action(action) => Some(action),
            Kind::ChildFailure(_) => Some(&RETRY_NOW),
            Kind::Plain | Kind::Mode(_) => None,
        }
    }

    pub(super) fn mode_notice(&self) -> Option<ModeNotice> {
        match self.banner_slot.current.as_ref()?.kind {
            Kind::Mode(notice) => Some(notice),
            _ => None,
        }
    }

    pub(crate) fn child_failure(&self) -> Option<&ChildFailure> {
        match &self.banner_slot.current.as_ref()?.kind {
            Kind::ChildFailure(failure) => Some(failure),
            _ => None,
        }
    }
}

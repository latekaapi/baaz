//! The right pane's Desktop screen: the other Mac app the open session's
//! agent reads and drives through Baaz's desktop tools. The window as it was
//! after the last act, with the agent's pointer where its last step landed;
//! a line per step (`12:04:31 click "Increment" · background`); Stop while
//! the agent uses the app; "No app in use" before it ever has.
//!
//! The rows come from the service's activity book
//! ([`crate::terminal::service::TerminalService::desktop_activity`]); the
//! root pushes the open session's copy into the pane's facts, and this
//! module only draws it. The image is the one the driver kept beside the
//! session's step log; nothing of it goes to the model.

use aui::interact::LIST_INSET;
use aui::util::ScrollAxisLock as _;
use aui::util::{h_flex, v_flex};
use aui_icons::IconName;
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use gpui::{div, img, prelude::*, px, AnyElement, Context, SharedString};

use crate::right_pane::{RightPane, RightPaneEvent};
use crate::terminal::service::Activity;

/// The empty screen's line.
pub(crate) const EMPTY_LINE: &str = "When the agent uses another app on this Mac, its window and each step show here.";

/// The note over the log after the person stopped an act.
pub(crate) const STOPPED_LINE: &str = "Stopped. The steps after this were not done.";

/// How many log lines the screen draws, newest last.
const SHOWN_LINES: usize = 60;

/// `HH:MM:SS` in local time.
fn clock(at_ms: u64) -> String {
    use chrono::TimeZone as _;
    chrono::Local.timestamp_millis_opt(at_ms as i64).single().map(|at| at.format("%H:%M:%S").to_string()).unwrap_or_default()
}

/// One log line as the screen shows it.
pub(crate) fn log_line(line: &crate::terminal::service::ActivityLine) -> String {
    format!("{} {} · {}", clock(line.at_ms), line.line, if line.foreground { "foreground" } else { "background" })
}

/// The Desktop screen's body for the open session's `activity`, `width`
/// wide.
pub(crate) fn desktop_body(activity: Option<&Activity>, width: f32, cx: &mut Context<RightPane>) -> AnyElement {
    let p = cx.aui().colors;
    let Some(activity) = activity.filter(|a| !a.lines.is_empty()) else {
        return div()
            .id("right-desktop-empty")
            .size_full()
            .bg(p.surface_1)
            .child(aui::workbench::state_block("right-desktop-empty-block", IconName::Cursor, "No app in use").line(EMPTY_LINE))
            .into_any_element();
    };
    let app = activity.app.clone().unwrap_or_default();
    let mut head = h_flex()
        .w_full()
        .px(px(scale::SP_3))
        .py(px(scale::SP_2))
        .gap(px(scale::SP_2))
        .items_center()
        .child(
            div()
                .flex_1()
                .min_w(px(0.0))
                .truncate()
                .text_role(TextRole::Body, cx)
                .text_color(p.fg)
                .child(if activity.using.is_some() { format!("Using {app}") } else { app.clone() }),
        );
    if activity.using.is_some() {
        let stop = cx.listener(|_: &mut RightPane, _: &gpui::ClickEvent, _, cx| cx.emit(RightPaneEvent::StopDesktop));
        head = head.child(
            aui::data::button("right-desktop-stop", "Stop")
                .ghost()
                .xs()
                .accessibility_label(format!("Stop the agent using {app}"))
                .on_click(stop),
        );
    }
    let picture = activity.image.as_ref().map(|path| {
        let inner = (width - 2.0 * scale::SP_3).max(80.0);
        let (w, h) = activity.size.map_or((16.0, 10.0), |[w, h]| (w.max(1) as f32, h.max(1) as f32));
        let tall = inner * h / w;
        let mut frame = div()
            .id("right-desktop-image")
            .relative()
            .mx(px(scale::SP_3))
            .w(px(inner))
            .h(px(tall))
            .flex_none()
            .rounded(px(scale::R_SM))
            .overflow_hidden()
            .border_1()
            .border_color(p.line)
            .role(gpui::Role::Image)
            .aria_label(SharedString::from(format!("{app}'s window after the last step")))
            .child(img(path.clone()).size_full());
        if let Some([x, y]) = activity.point {
            // The agent's pointer, drawn as the browser draws it on a page
            // (aui's agent cursor: a halo and a dot ringed in the
            // background, seen on light and dark windows alike), kept whole
            // inside the image.
            let (ring, dot) = (scale::SP_6, scale::SP_4);
            let mut halo = p.accent_ring;
            halo.a *= 0.22;
            let left = (inner * x as f32 - ring / 2.0).clamp(0.0, (inner - ring).max(0.0));
            let top = (tall * y as f32 - ring / 2.0).clamp(0.0, (tall - ring).max(0.0));
            frame = frame.child(
                div()
                    .absolute()
                    .left(px(left))
                    .top(px(top))
                    .size(px(ring))
                    .rounded_full()
                    .bg(halo)
                    .border_1()
                    .border_color(p.accent_ring)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(div().size(px(dot)).rounded_full().bg(p.accent_ring).border_2().border_color(p.bg)),
            );
        }
        frame
    });
    let lines = activity.lines.iter().rev().take(SHOWN_LINES).rev();
    let log = v_flex()
        .id("right-desktop-log")
        .w_full()
        .px(px(LIST_INSET))
        .role(gpui::Role::List)
        .aria_label("Steps")
        .children(lines.enumerate().map(|(i, line)| {
            let text = log_line(line);
            div()
                .id(SharedString::from(format!("right-desktop-line-{i}")))
                .w_full()
                .px(px(scale::SP_2))
                .py(px(2.0))
                .truncate()
                .role(gpui::Role::ListItem)
                .aria_label(SharedString::from(text.clone()))
                .mono(TextRole::Caption, cx)
                .text_color(p.fg_muted)
                .child(text)
        }));
    let stopped = activity.stopped.then(|| {
        div()
            .id("right-desktop-stopped")
            .px(px(scale::SP_3))
            .role(gpui::Role::Status)
            .aria_label(STOPPED_LINE)
            .text_role(TextRole::Caption, cx)
            .text_color(p.fg_muted)
            .child(STOPPED_LINE)
    });
    div()
        .id("right-desktop-scroll")
        .size_full()
        .bg(p.surface_1)
        .overflow_y_scroll()
        .scroll_axis_locked()
        .child(v_flex().w_full().gap(px(scale::SP_2)).pb(px(scale::SP_3)).child(head).children(picture).children(stopped).child(log))
        .into_any_element()
}

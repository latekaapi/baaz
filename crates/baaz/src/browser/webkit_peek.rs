//! AppKit sends keys to a focused WKWebView before the host's gpui bindings.
//! Monitor the two Peek shortcuts only for the lifetime of that Peek.

use std::ptr::NonNull;

use block2::RcBlock;
use gpui::{Context, Window};
use objc2::{rc::Retained, runtime::AnyObject};
use objc2_app_kit::{NSEvent, NSEventMask, NSEventModifierFlags as Flags, NSView};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::app::Harness;

pub(super) struct KeyMonitor(Retained<AnyObject>);

impl KeyMonitor {
    pub(super) fn install(window: &Window, cx: &Context<Harness>) -> Option<Self> {
        let handle = HasWindowHandle::window_handle(window).ok()?;
        let RawWindowHandle::AppKit(handle) = handle.as_raw() else { return None };
        // SAFETY: GPUI lends its live NSView on the main thread. Only the
        // window number is captured by the monitor.
        let view = unsafe { handle.ns_view.cast::<NSView>().as_ref() };
        let number = view.window()?.windowNumber();
        let owner = cx.weak_entity();
        let context = window.to_async(cx);
        let handler = RcBlock::new(move |ptr: NonNull<NSEvent>| {
            // SAFETY: AppKit lends this key-down event for this invocation.
            let event = unsafe { ptr.as_ref() };
            if event.windowNumber() != number {
                return ptr.as_ptr();
            }
            let Some(key) = shortcut(event.keyCode(), event.modifierFlags()) else { return ptr.as_ptr() };
            let handled = context.clone().update(|_, cx| {
                owner.update(cx, |h, cx| h.focused_webkit_peek_key(key, cx)).unwrap_or(false)
            }).unwrap_or(false);
            if handled { std::ptr::null_mut() } else { ptr.as_ptr() }
        });
        // SAFETY: the block returns either the supplied event or nil.
        unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(NSEventMask::KeyDown, &handler) }.map(Self)
    }
}

impl Drop for KeyMonitor {
    fn drop(&mut self) {
        // SAFETY: this is the token returned by addLocalMonitor, removed once.
        unsafe { NSEvent::removeMonitor(&self.0) };
    }
}

fn shortcut(code: u16, flags: Flags) -> Option<&'static str> {
    let modifiers = flags & (Flags::Command | Flags::Control | Flags::Option | Flags::Shift | Flags::Function);
    match code {
        53 if modifiers.is_empty() => Some("escape"),
        36 | 76 if modifiers == Flags::Command => Some("cmd-enter"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_escape_and_command_return_are_peek_shortcuts() {
        assert_eq!(shortcut(53, Flags::empty()), Some("escape"));
        assert_eq!(shortcut(36, Flags::Command), Some("cmd-enter"));
        assert_eq!(shortcut(76, Flags::Command | Flags::NumericPad), Some("cmd-enter"));
        assert_eq!(shortcut(53, Flags::Shift), None);
        assert_eq!(shortcut(36, Flags::empty()), None);
        assert_eq!(shortcut(36, Flags::Command | Flags::Option), None);
        assert_eq!(shortcut(0, Flags::Command), None);
    }
}

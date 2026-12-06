//! The bookmark popover (R4 board R4Daily 1a): ⌘D, or the address line's
//! filled ★, opens it under the address line, over the live page. Name,
//! folder, Remove, Done. ↩ or a click away keeps what is typed; Remove
//! deletes the bookmark. It types, so like the Field its float takes the
//! keyboard and holds its name input focused.

use aui_icons::{icon, IconName};
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use gpui::{div, prelude::*, px, Context, Entity, SharedString, Window};
use gpui_kit::base::input::InputState;
use gpui_kit::base::{h_flex, v_flex, Button};

use super::{menu_panel, SHADOW_PAD};
use crate::app::Harness;
use crate::browser::bookmarks;

/// The popover's width (the board's 300).
pub(crate) const BOOKMARK_W: f32 = 300.0;
/// The most vertical room the popover reserves for its contents.
pub(crate) const BOOKMARK_MAX_H: f32 = 460.0;

/// The bookmark popover as its own view (plan 4.6): it owns what is being
/// edited — the name field, the folder, whether the folder list stands
/// open — and draws it; the folders come from the root each frame. ↩, Done,
/// a click away and the panel losing the keyboard dismiss it through the
/// overlay stack (`DismissEvent`), whose close hook keeps what is typed;
/// Remove asks the root to delete the bookmark ([`BookmarkEvent`]). The
/// stack's `Bookmark` entry holds this view.
pub(crate) struct BookmarkView {
    /// The bookmark's id.
    pub(crate) id: i64,
    /// The name field.
    pub(crate) name: Entity<InputState>,
    /// The folder it goes into.
    pub(crate) folder: i64,
    /// The folder list stands open under the folder row.
    folders_open: bool,
    /// Every folder, pushed by the root.
    pub(crate) folders: Vec<bookmarks::Folder>,
    /// ↩ in the name field: Done.
    _enter: gpui::Subscription,
}

/// What the bookmark popover asks the root for.
#[derive(Clone, Copy, Debug)]
pub(crate) enum BookmarkEvent {
    /// Remove: the bookmark goes and the popover closes.
    Remove,
}

impl gpui::EventEmitter<BookmarkEvent> for BookmarkView {}
impl gpui::EventEmitter<gpui::DismissEvent> for BookmarkView {}

impl gpui::Focusable for BookmarkView {
    /// The name field: the popover types.
    fn focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
        gpui::Focusable::focus_handle(self.name.read(cx), cx)
    }
}

impl Harness {
    /// ⌘D: bookmark the shown page into the Bookmarks bar (if it is not
    /// yet) and open the popover on it. Again while open: Done.
    pub(crate) fn bookmark_shown_page(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.overlays.read(cx).stack.bookmark().is_some() {
            self.close_bookmark_popover(cx);
            return;
        }
        let Some(id) = self.browser.read(cx).browse_centre_shown(cx) else { return };
        let Some(tab) = self.browser.read(cx).tabs.get(id).cloned() else { return };
        if !crate::browser::history::recordable(&tab.url) {
            return;
        }
        let title = crate::browser::tabs::tab_label(&tab.title, &tab.url);
        let now = crate::browser::tabs::now_ms();
        let mark = self.browser.read(cx).data.clone().update(cx, |data, cx| data.add_bookmark(&tab.url, &title, bookmarks::BAR, now, cx));
        self.open_bookmark_popover(mark, window, cx);
    }

    /// The ★ in the address line: the popover on the page's bookmark.
    pub(crate) fn edit_shown_bookmark(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(id) = self.browser.read(cx).browse_centre_shown(cx) else { return };
        let Some(url) = self.browser.read(cx).tabs.get(id).map(|tab| tab.url.clone()) else { return };
        if let Some(mark) = self.browser.read(cx).data.read(cx).bookmark(&url) {
            self.open_bookmark_popover(mark, window, cx);
        }
    }

    fn open_bookmark_popover(&mut self, mark: bookmarks::Bookmark, window: &mut Window, cx: &mut Context<Self>) {
        let view = cx.new(|cx| {
            let name = cx.new(|cx| InputState::new(window, cx));
            name.update(cx, |input, cx| {
                input.set_value(mark.title.clone(), window, cx);
                input.select_all(window, cx);
            });
            let enter = cx.subscribe(&name, |_: &mut BookmarkView, _, event: &gpui_kit::base::input::InputEvent, cx| {
                if matches!(event, gpui_kit::base::input::InputEvent::PressEnter { .. }) {
                    cx.emit(gpui::DismissEvent);
                }
            });
            BookmarkView { id: mark.id, name, folder: mark.folder, folders_open: false, folders: Vec::new(), _enter: enter }
        });
        let asked = cx.subscribe(&view, |this: &mut Self, _, event: &BookmarkEvent, cx| match event {
            BookmarkEvent::Remove => this.remove_bookmark_from_popover(cx),
        });
        // Dismissing it — Escape (wherever the keyboard is), ↩, Done, a
        // click away — keeps what is typed.
        let entry = crate::overlay_stack::Entry::new(crate::overlay_stack::Layer::Bookmark(view.clone()))
            .on_close(|layer, baaz, cx| {
                if let crate::overlay_stack::Layer::Bookmark(edit) = layer {
                    baaz.keep_bookmark_edit(edit, cx);
                }
            })
            .keep(asked);
        self.push_overlay_view(entry, &view, cx);
    }

    /// Keep what is typed and close (Done, ↩, Escape, a click away).
    pub(crate) fn close_bookmark_popover(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.take_bookmark_edit(cx) else { return };
        self.keep_bookmark_edit(edit, cx);
    }

    /// The open popover's bookmark, closing its entry.
    fn take_bookmark_edit(&mut self, cx: &mut Context<Self>) -> Option<Entity<BookmarkView>> {
        let entry = self.overlays.update(cx, |o, cx| o.close(crate::overlay_stack::LayerKind::Bookmark, cx))?;
        match entry.layer {
            crate::overlay_stack::Layer::Bookmark(edit) => Some(edit),
            _ => None,
        }
    }

    /// Save what the closed popover holds: its name and folder.
    fn keep_bookmark_edit(&mut self, edit: Entity<BookmarkView>, cx: &mut Context<Self>) {
        let (id, folder, name) = {
            let edit = edit.read(cx);
            (edit.id, edit.folder, edit.name.read(cx).value().trim().to_owned())
        };
        self.browser.read(cx).data.clone().update(cx, |data, cx| {
            // An emptied name keeps the old one (the folder still moves).
            let title = if name.is_empty() { data.bookmark_by_id(id).map(|mark| mark.title) } else { Some(name) };
            if let Some(title) = title {
                data.update_bookmark(id, &title, folder, cx);
            }
        });
    }

    /// Remove: the bookmark goes and the popover closes.
    pub(crate) fn remove_bookmark_from_popover(&mut self, cx: &mut Context<Self>) {
        let Some(edit) = self.take_bookmark_edit(cx) else { return };
        let id = edit.read(cx).id;
        self.browser.read(cx).data.clone().update(cx, |data, cx| data.remove_bookmark(id, cx));
    }

    /// The popover inside its float, its folders pushed first (it draws
    /// right after, in this same frame), or `None` while it is shut.
    pub(crate) fn render_bookmark_popover(&mut self, cx: &mut Context<Self>) -> Option<gpui::AnyElement> {
        let view = self.overlays.read(cx).stack.bookmark()?.clone();
        let folders = self.browser.read(cx).data.read(cx).folders();
        view.update(cx, |view, _| view.folders = folders);
        Some(view.into_any_element())
    }
}

impl Render for BookmarkView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = cx.aui().colors;
        let metrics = cx.aui().metrics;
        let name = self.name.clone();
        let folder = self.folder;
        let folders_open = self.folders_open;
        let all = self.folders.clone();
        let folder_name = bookmarks::folder_path(&all, folder);
        let label = |text: &'static str, cx: &gpui::App| {
            div().px(metrics.item_px).pt(px(scale::SP_2)).pb(px(scale::SP_1)).text_role(TextRole::Caption, cx).text_color(p.fg_muted).child(text)
        };
        let field_box = |id: &'static str, cx: &gpui::App| {
            aui::data::field(id, false, cx)
                .mx(metrics.item_px)
                .h(px(scale::FIELD_H))
                .px(px(scale::ROW_PAD_X))
                .gap(px(scale::SP_2))
                .py_0()
                .rounded(px(scale::R_SM))
                .bg(p.surface_1)
                .border_color(p.line)
        };
        let toggle = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
            this.folders_open = !this.folders_open;
            cx.notify();
        });
        let mut panel = v_flex()
            .id("bookmark-popover")
            .w_full()
            .pb(px(scale::SP_2))
            .role(gpui::Role::Dialog)
            .aria_label("Bookmark")
            .child(
                h_flex()
                    .px(metrics.item_px)
                    .pt(metrics.item_px)
                    .gap(px(scale::SP_2))
                    .items_center()
                    .child(icon(IconName::StarFill).size(metrics.icon).color(p.fg))
                    .child(div().flex_1().text_role(TextRole::Body, cx).semibold().text_color(p.fg).child("Bookmarked"))
                    .child(div().text_role(TextRole::Micro, cx).text_color(p.fg_muted).child("⌘D")),
            )
            .child(label("Name", cx))
            .child(field_box("bookmark-name-frame", cx).child(
                aui::a11y_text::a11y_text_input("bookmark-name", "Bookmark name", &name, cx)
                    .flex_1().min_w(px(0.0)).text_color(p.fg),
            ))
            .child(label("Folder", cx))
            .child(
                Button::new("bookmark-folder")
                    .debug_selector(|| "bookmark-folder-trigger".into())
                    .focusable(false)
                    .flex_col()
                    .items_stretch()
                    .cursor_pointer()
                    .accessibility_label(format!("Folder, {folder_name}"))
                    .on_click(toggle)
                    .child(
                        field_box("bookmark-folder-frame", cx)
                            .child(icon(IconName::Folder).size(px(13.0)).color(p.fg_muted))
                            .child(div().flex_1().truncate().text_role(TextRole::Body, cx).text_color(p.fg).child(folder_name))
                            .child(icon(IconName::ChevronDown).size(px(11.0)).color(p.fg_muted)),
                    ),
            );
        if folders_open {
            let mut list = v_flex().mx(metrics.item_px).mt(px(scale::SP_1)).rounded(px(scale::R_SM)).border_1().border_color(p.line).py(px(scale::SP_1));
            for f in all.iter() {
                let id = f.id;
                let path = bookmarks::folder_path(&all, id);
                let pick = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                    this.folder = id;
                    this.folders_open = false;
                    cx.notify();
                });
                list = list.child(
                    Button::new(SharedString::from(format!("bookmark-folder-{id}")))
                        .debug_selector(move || format!("bookmark-folder-{id}"))
                        .focusable(false)
                        .h(px(scale::MENU_ROW))
                        .px(px(scale::ROW_PAD_X))
                        .gap(px(scale::SP_2))
                        .justify_start()
                        .cursor_pointer()
                        .hover(|s| s.bg(p.surface_2))
                        .accessibility_label(format!("Move to {path}"))
                        .on_click(pick)
                        .child(div().flex_1().truncate().text_role(TextRole::Body, cx).text_color(p.fg).child(path))
                        .when(id == folder, |d| d.child(icon(IconName::Check).size(px(12.0)).color(p.fg))),
                );
            }
            panel = panel.child(list);
        }
        let remove = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(BookmarkEvent::Remove));
        let done = cx.listener(|_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(gpui::DismissEvent));
        panel = panel.child(
            h_flex()
                .px(metrics.item_px)
                .pt(px(scale::SP_3))
                .gap(px(scale::SP_2))
                .child(aui::data::button("bookmark-remove", "Remove").accessibility_label("Remove bookmark").on_click(move |e, w, cx| remove(e, w, cx)))
                .child(div().flex_1())
                .child(aui::data::button("bookmark-done", "Done").primary().accessibility_label("Done").on_click(move |e, w, cx| done(e, w, cx))),
        );
        let leave = cx.listener(|_: &mut Self, _: &gpui::MouseDownEvent, _, cx| cx.emit(gpui::DismissEvent));
        div()
            .size_full()
            .flex()
            .flex_col()
            .p(px(SHADOW_PAD))
            .on_mouse_down(gpui::MouseButton::Left, leave)
            .child(div().w_full().occlude().on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation()).child(menu_panel(panel, cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Focusable as _;

    #[gpui::test]
    fn choosing_a_bookmark_folder_keeps_the_name_focused(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
        let (view, vc) = cx.add_window_view(|window, cx| {
            let name = cx.new(|cx| InputState::new(window, cx));
            name.update(cx, |input, cx| input.focus(window, cx));
            BookmarkView {
                id: 1, name, folder: bookmarks::BAR, folders_open: false,
                folders: vec![
                    bookmarks::Folder { id: bookmarks::BAR, name: "Bar".into(), parent: None, count: 0 },
                    bookmarks::Folder { id: bookmarks::OTHER, name: "Other".into(), parent: None, count: 0 },
                ],
                _enter: gpui::Subscription::new(|| {}),
            }
        });
        vc.run_until_parked();
        let trigger = vc.debug_bounds("bookmark-folder-trigger").expect("folder picker drawn");
        assert_eq!(trigger.size.height, px(scale::FIELD_H));
        vc.simulate_click(trigger.center(), gpui::Modifiers::default());
        let other = vc.debug_bounds("bookmark-folder-2").expect("other folder offered");
        assert_eq!(other.size.height, px(scale::MENU_ROW));
        vc.simulate_click(other.center(), gpui::Modifiers::default());
        vc.update(|window, cx| {
            let edit = view.read(cx);
            assert_eq!(edit.folder, bookmarks::OTHER);
            assert!(!edit.folders_open);
            assert!(edit.name.read(cx).focus_handle(cx).is_focused(window));
        });
    }
}

//! Settings › Appearance, with its editor group.
use super::*;

impl SettingsPage {
    /// Appearance: the theme (task 2.9), text size and density (task 2.10,
    /// through `TextRole` and `Metrics`), and the sidebar's summary line
    /// (moved here from Sidebar: it changes how the list looks, not what
    /// it holds).
    pub(super) fn settings_appearance_page(&self, cx: &mut Context<Self>) -> AnyElement {
        use crate::layout::{DensityPref, TextSizePref, ThemePref};
        let active = ThemePref::ALL.iter().position(|pref| *pref == crate::layout::Layout::get(cx).theme).unwrap_or(0);
        let set = cx.listener(|_: &mut Self, index: &usize, _, cx| {
            if let Some(pref) = ThemePref::ALL.get(*index) {
                cx.emit(SettingsEvent::Theme(*pref));
            }
        });
        let theme = settings_row("Theme")
            .description("System follows macOS as it switches between light and dark.")
            .control(
                div().debug_selector(|| "settings-theme".into()).child(
                    segmented("settings-theme", ThemePref::ALL.iter().map(|pref| SharedString::from(pref.label())).collect(), active)
                        .accessibility_label("Theme")
                        .on_select(move |index, window, cx| set(&index, window, cx)),
                ),
            )
            .into_any_element();
        let size_active = TextSizePref::ALL.iter().position(|pref| *pref == crate::layout::Layout::get(cx).text_size).unwrap_or(0);
        let set_size = cx.listener(|_: &mut Self, index: &usize, _, cx| {
            if let Some(pref) = TextSizePref::ALL.get(*index) {
                cx.emit(SettingsEvent::TextSize(*pref));
            }
        });
        let text_size = settings_row("Text size")
            .description("Large sets every piece of text one step up.")
            .control(
                div().debug_selector(|| "settings-text-size".into()).child(
                    segmented("settings-text-size", TextSizePref::ALL.iter().map(|pref| SharedString::from(pref.label())).collect(), size_active)
                        .accessibility_label("Text size")
                        .on_select(move |index, window, cx| set_size(&index, window, cx)),
                ),
            )
            .into_any_element();
        let density_active = DensityPref::ALL.iter().position(|pref| *pref == crate::layout::Layout::get(cx).density).unwrap_or(0);
        let set_density = cx.listener(|_: &mut Self, index: &usize, _, cx| {
            if let Some(pref) = DensityPref::ALL.get(*index) {
                cx.emit(SettingsEvent::Density(*pref));
            }
        });
        let density = settings_row("Density")
            .description("Compact uses smaller text and shorter rows.")
            .control(
                div().debug_selector(|| "settings-density".into()).child(
                    segmented("settings-density", DensityPref::ALL.iter().map(|pref| SharedString::from(pref.label())).collect(), density_active)
                        .accessibility_label("Density")
                        .on_select(move |index, window, cx| set_density(&index, window, cx)),
                ),
            )
            .into_any_element();
        let summary = self.settings_switch_row(
            "summary_line",
            SUMMARY_LINE_LABEL,
            SUMMARY_LINE_DETAIL,
            crate::layout::Layout::get(cx).summary_line,
            cx,
        );
        settings_sections_stack()
            .child(self.settings_group("Window", vec![theme, text_size, density], cx))
            .child(self.settings_group("Sidebar", vec![summary], cx))
            .into_any_element()
    }

    /// General › Files: "Open files in" — Default app plus
    /// each editor found in `/Applications` and `~/Applications`, as a chip
    /// whose menu lists them. The file preview's open button, a Changes
    /// row's and the session ⋯ menu's "Open project in …" all follow it.
    pub(super) fn settings_editor_group(&self, cx: &mut Context<Self>) -> AnyElement {
        use aui::composer::{model_menu, PickerRow};
        let p = cx.aui().colors;
        let open = self.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::EditorMenu);
        let label = crate::open_in::choice_label(cx);
        let chip = button("settings-open-in", label.clone())
            .trailing(aui_icons::icon(IconName::ChevronDown).size(px(scale::ICON_SM)).color(p.fg_muted))
            .menu_open(open)
            .accessibility_label(format!("Open files in, {label}. Change"))
            .on_click(cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                let open = !this.overlays.read(cx).stack.is_open(crate::overlay_stack::LayerKind::EditorMenu);
                this.set_menu(crate::overlay_stack::Layer::EditorMenu, open, cx);
            }));
        let mut anchor = div().relative().flex_none().child(div().debug_selector(|| "settings-open-in".into()).child(chip));
        if open {
            let found = crate::open_in::detected();
            let mut rows = vec![PickerRow::new(baaz_core::editors::DEFAULT_APP, "Default app", "macOS picks by file type")];
            rows.extend(found.iter().map(|f| PickerRow::new(f.editor.id, f.editor.name, f.app.to_string_lossy().into_owned())));
            let selected = crate::open_in::chosen(cx)
                .and_then(|c| found.iter().position(|f| f.editor.id == c.editor.id))
                .map_or(0, |i| i + 1);
            let pick = cx.entity().downgrade();
            let close = pick.clone();
            anchor = anchor.child(
                model_menu("settings-open-in-menu", rows, selected, true)
                    .align_end(true)
                    .drop_down(true)
                    .title("Open files in")
                    .on_pick(move |row, _, cx| {
                        let id = row.to_string();
                        let _ = pick.update(cx, |this, cx| {
                            crate::layout::Layout::stage(cx, |layout| {
                                layout.open_in = (id != baaz_core::editors::DEFAULT_APP).then_some(id);
                            });
                            this.set_menu(crate::overlay_stack::Layer::EditorMenu, false, cx);
                            crate::layout::Layout::save(cx);
                        });
                    })
                    .on_close(move |_, cx| {
                        let _ = close.update(cx, |this, cx| {
                            this.set_menu(crate::overlay_stack::Layer::EditorMenu, false, cx);
                        });
                    }),
            );
        }
        let row = settings_row("Open files in")
            .description("Where a file preview, a Changes row and a session's folder open. An editor that takes a line opens at the selected line.")
            .control(anchor);
        self.settings_group("Files", vec![row.into_any_element()], cx)
    }
}

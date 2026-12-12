//! Settings › Shortcuts: the page, its rows and the keystroke helpers.
use super::*;

impl SettingsPage {
    /// Shortcuts: a search field pinned at the top (⌘F focuses it),
    /// groups by category, non-editable rows folded into one final
    /// Reserved row, and Restore defaults only when something differs.
    pub(super) fn settings_shortcuts_page(&mut self, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let p = cx.aui().colors;
        let query = self.search.read(cx).value().trim().to_lowercase();
        let bindings = &self.shortcuts;
        let differs = shortcuts_differ_from_defaults(bindings);
        let restore = cx.listener(|this: &mut Self, _: &(), _, cx| {
            match crate::keymap::restore_defaults() {
                Ok((_, warning)) => {
                    this.reinstall_keymap(cx);
                    if let Some(warning) = warning {
                        this.overlays.update(cx, |o, cx| o.keymap_warnings(vec![warning], cx));
                    }
                }
                Err(error) => this.overlays.update(cx, |overlays, cx| {
                    overlays.toast("Couldn’t restore shortcuts", error.to_string(), cx);
                }),
            }
        });
        let mut column = settings_sections_stack();
        let mut header_row = h_flex().w_full().flex_none().items_center().gap(px(scale::SP_3));
        header_row = header_row.child(
            aui::data::field_frame("settings-shortcut-search", &self.search, window, cx)
                .flex_none()
                .w(px(SHORTCUT_SEARCH_W))
                .role(gpui::Role::SearchInput)
                .aria_label("Search shortcuts")
                .child(
                    gpui_kit::component::input::Textarea::new(&self.search)
                        .appearance(false)
                        .bordered(false)
                        .role_size(TextRole::Body, cx)
                        .h_auto()
                        .whitespace_nowrap()
                        .into_any_element(),
                ),
        );
        header_row = header_row.child(div().flex_1());
        if differs {
            header_row = header_row.child(
                button("settings-shortcuts-restore", "Restore defaults")
                    .accessibility_label("Restore default shortcuts")
                    .on_click(move |_, window, cx| restore(&(), window, cx)),
            );
        }
        let open_keymap = cx.listener(|this: &mut Self, _: &gpui::ClickEvent, _, cx| this.open_keymap(cx));
        header_row = header_row.child(
            button("settings-shortcuts-open-keymap", "Open keymap")
                .accessibility_label("Open the keymap file in your editor")
                .on_click(open_keymap),
        );
        column = column.child(header_row);
        // Group live rows by relabelled category, filtered by the query.
        let mut groups: Vec<(String, Vec<AnyElement>)> = Vec::new();
        for binding in bindings.iter() {
            if !query.is_empty()
                && !binding.label.to_lowercase().contains(&query)
                && !binding.keystroke.to_lowercase().contains(&query)
            {
                continue;
            }
            let id = shortcut_row_id(&binding.action, binding.context.as_deref());
            let recording = self.recording.as_deref() == Some(id.as_str());
            let detail = if let Some(error) = self.shortcut_errors.get(&id) {
                Some(error.clone())
            } else if !binding.editable {
                binding.reserved_reason.clone()
            } else {
                binding.context.as_deref().and_then(context_label).map(str::to_owned)
            };
            let row_id = SharedString::from(id.clone());
            let arm = cx.listener(move |this: &mut Self, _: &gpui::ClickEvent, _, cx| {
                this.handle_shortcut(&row_id, &ShortcutEdit::Record, cx);
            });
            let editable = binding.editable;
            let keycap = keystroke_glyphs(&binding.keystroke);
            let keycap_button = button(SharedString::from(format!("settings-key-{id}")), if recording { "press a key…".to_owned() } else { keycap.clone() })
                .size(ButtonSize::Sm)
                .toggled(recording)
                .accessibility_label(format!(
                    "{}, currently {}. Activate to rebind.",
                    binding.label,
                    if recording { "recording, press a key" } else { keycap.as_str() }
                ))
                .on_click(arm);
            let row = settings_row(binding.label.clone());
            let row = match detail {
                Some(text) => row.description(text),
                None => row,
            }
            .control(keycap_button)
            .into_any_element();
            let _ = editable;
            let group = shortcut_group_label(&binding.category);
            match groups.iter_mut().find(|(name, _)| *name == group) {
                Some((_, rows)) => rows.push(row),
                None => groups.push((group.to_string(), vec![row])),
            }
        }
        for (name, rows) in groups {
            column = column.child(self.settings_group(&name, rows, cx));
        }
        // The Reserved group, listed ONCE: the terminal's keys in one row.
        let taken = terminal_taken_keys();
        if !taken.is_empty() {
            let shown: Vec<String> = taken.iter().map(|key| keystroke_glyphs(key)).collect();
            let reserved_row = settings_row("Terminal takes the key")
                .description("These keys reach the running program while the terminal is focused.")
                .control(
                    div()
                        .id("settings-reserved-keys")
                        .text_role(TextRole::Body, cx)
                        .text_color(p.ink)
                        .role(gpui::Role::Label)
                        .aria_label(format!("Reserved terminal keys, {}", shown.join(", ")))
                        .child(shown.join(" · ")),
                )
                .into_any_element();
            column = column.child(self.settings_group("Reserved", vec![reserved_row], cx));
        }
        let _ = window;
        column.into_any_element()
    }
}

/// The Shortcuts page's search field width.
pub(super) const SHORTCUT_SEARCH_W: f32 = 280.0;

/// The terminal's reserved keys, folded into ONE Reserved row: every
/// `NoAction` ("Terminal takes the key") keystroke in table order.
/// Pure, so tests pin the count.
pub(crate) fn terminal_taken_keys() -> Vec<&'static str> {
    let mut keys = Vec::new();
    for row in crate::keymap::KEYMAP {
        if row.action == "NoAction" && !keys.contains(&row.keystroke) {
            keys.push(row.keystroke);
        }
    }
    keys
}

/// Whether the live bindings differ from the shipped defaults (a user
/// rebind, add or unbind): what shows Restore defaults. Pure over the
/// rows, so tests drive it without a window.
pub(crate) fn shortcuts_differ_from_defaults(bindings: &[crate::keymap::EffectiveBinding]) -> bool {
    let mut defaults: Vec<(String, String, Option<String>)> = crate::keymap::KEYMAP
        .iter()
        .filter(|row| row.action != "NoAction")
        .map(|row| (row.action.to_string(), row.keystroke.to_string(), row.context.map(str::to_string)))
        .collect();
    let mut live: Vec<(String, String, Option<String>)> = bindings
        .iter()
        .map(|binding| {
            (
                binding.action.clone(),
                binding.keystroke.clone(),
                binding.context.clone(),
            )
        })
        .collect();
    defaults.sort();
    live.sort();
    defaults != live
}

/// The keymap category, relabelled for people.
pub(crate) fn shortcut_group_label(category: &str) -> &str {
    match category {
        "session" => "Session",
        "composer" => "Composer",
        "pane" => "Panes",
        "terminal" => "Terminal",
        "palette" => "Palette",
        "skills" => "Skills",
        "window" => "Window",
        "turn" => "Turn",
        "picker" => "Picker",
        "search" => "Search",
        "sidebar" => "Sidebar",
        "transcript" => "Transcript",
        "settings" => "Settings",
        "project" => "Project",
        other => other,
    }
}

/// Format a captured keystroke the way the keymap stores it.
pub(super) fn format_keystroke(keystroke: &gpui::Keystroke) -> SharedString {
    let modifiers = &keystroke.modifiers;
    let mut out = String::new();
    if modifiers.function {
        out.push_str("fn-");
    }
    if modifiers.control {
        out.push_str("ctrl-");
    }
    if modifiers.alt {
        out.push_str("alt-");
    }
    if modifiers.platform {
        out.push_str("cmd-");
    }
    if modifiers.shift {
        out.push_str("shift-");
    }
    out.push_str(&keystroke.key.to_lowercase());
    SharedString::from(out)
}

/// Whether a key-down carries no key of its own — a bare modifier press,
/// which stays armed instead of binding.
pub(super) fn is_bare_modifier(keystroke: &gpui::Keystroke) -> bool {
    if keystroke.key.is_empty() {
        return true;
    }
    let modifiers = &keystroke.modifiers;
    if modifiers.control || modifiers.alt || modifiers.shift || modifiers.platform || modifiers.function {
        return false;
    }
    matches!(
        keystroke.key.as_str(),
        "shift" | "control" | "ctrl" | "alt" | "cmd" | "platform" | "super" | "win" | "fn" | "function"
    )
}

/// A Shortcuts row's stable id: the action and its context, joined on a
/// separator neither may contain, so [`parse_shortcut_row_id`] recovers both
/// for [`SettingsPage::handle_shortcut`].
pub(crate) fn shortcut_row_id(action: &str, context: Option<&str>) -> String {
    format!("{action}\u{1f}{}", context.unwrap_or(""))
}

/// The `(action, context)` a [`shortcut_row_id`] names. `None` is a corrupt
/// id, which the handler ignores rather than writing.
pub(crate) fn parse_shortcut_row_id(id: &str) -> Option<(String, Option<String>)> {
    let (action, context) = id.split_once('\u{1f}')?;
    if action.is_empty() {
        return None;
    }
    Some((
        action.to_string(),
        if context.is_empty() {
            None
        } else {
            Some(context.to_string())
        },
    ))
}

/// Whether the row may arm: it names a live binding that is not reserved.
/// The dialog never reports `Record` for a reserved row; this keeps a
/// scripted one honest too.
pub(super) fn shortcut_is_editable(id: &str) -> bool {
    parse_shortcut_row_id(id).is_some_and(|(action, context)| {
        crate::keymap::effective_binding(&action, context.as_deref()).is_some_and(|binding| binding.editable)
    })
}

/// The Settings Shortcuts section: one [`SettingsRow::Shortcut`] per live
/// binding, under a caps heading per keymap category, in table order — so a
/// rebound row stays beside its siblings instead of sinking to the end of
/// the effective list. The row label is the binding's label; the detail is
/// the last refusal on that row, else the reserved reason, else the context
/// when off-global. A final Reserved group lists "Terminal takes the key"
/// ONCE (the terminal's keys folded into one row), never once per key.
/// The row model the tests pin; the page draws its own Shortcuts rows
/// ([`SettingsPage::render_content`]).
#[cfg(feature = "probe")]
#[cfg(test)]
pub(crate) fn shortcuts_section(
    bindings: &[crate::keymap::EffectiveBinding],
    recording: Option<&str>,
    errors: &std::collections::HashMap<String, String>,
) -> SettingsSection {
    let mut ordered: Vec<&crate::keymap::EffectiveBinding> = bindings.iter().collect();
    ordered.sort_by_key(|binding| {
        let category_at = crate::keymap::KEYMAP
            .iter()
            .position(|row| row.category == binding.category)
            .unwrap_or(usize::MAX);
        let action_at = crate::keymap::KEYMAP
            .iter()
            .position(|row| row.action == binding.action)
            .unwrap_or(usize::MAX);
        (category_at, action_at)
    });
    let mut rows = Vec::new();
    let mut last_category: Option<&str> = None;
    for binding in ordered {
        if last_category != Some(binding.category.as_str()) {
            rows.push(SettingsRow::Heading {
                text: SharedString::from(binding.category.clone()),
            });
            last_category = Some(binding.category.as_str());
        }
        let id = shortcut_row_id(&binding.action, binding.context.as_deref());
        let detail = if let Some(error) = errors.get(&id) {
            Some(SharedString::from(error.clone()))
        } else if !binding.editable {
            binding.reserved_reason.clone().map(SharedString::from)
        } else {
            binding.context.as_deref().and_then(context_label).map(SharedString::from)
        };
        rows.push(SettingsRow::Shortcut {
            id: SharedString::from(id.clone()),
            label: SharedString::from(binding.label.clone()),
            detail,
            keystroke: Some(SharedString::from(keystroke_glyphs(&binding.keystroke))),
            recording: recording == Some(id.as_str()),
            editable: binding.editable,
        });
    }
    // The terminal's reserved keys, folded into ONE row: every `NoAction`
    // keystroke the keymap holds, as keycaps, in table order.
    let taken = terminal_taken_keys();
    if !taken.is_empty() {
        let shown: Vec<String> = taken.iter().map(|key| keystroke_glyphs(key)).collect();
        rows.push(SettingsRow::Heading {
            text: SharedString::from("Reserved"),
        });
        rows.push(SettingsRow::Note {
            text: SharedString::from(format!("Terminal takes the key — {}", shown.join(", "))),
        });
    }
    SettingsSection {
        id: SharedString::from("shortcuts"),
        label: SharedString::from("Shortcuts"),
        rows,
    }
}

/// Where a binding fires, in words — or nothing for the global context,
/// which is the default and needs no caption. Internal gpui context names
/// ("AuiRoot", "BaazComposer && menu") are never shown to the person.
pub(super) fn context_label(context: &str) -> Option<&'static str> {
    let context = context.trim();
    match context {
        "AuiRoot" | "" => None,
        c if c.starts_with("BaazComposer") && c.contains("histup") => Some("In the composer, on the first line"),
        c if c.starts_with("BaazComposer") && c.contains("histdown") => Some("In the composer, on the last line"),
        c if c.starts_with("BaazComposer") && c.contains("&& menu") => Some("In the composer, while a menu is open"),
        c if c.starts_with("BaazComposer") => Some("In the composer"),
        c if c.starts_with("BaazTerminal") => Some("In the terminal"),
        c if c.starts_with("BaazRename") => Some("While renaming"),
        c if c.starts_with("AuiMenu") => Some("In the palette"),
        _ => None,
    }
}

/// A keystroke as macOS writes it on a keycap: `cmd-shift-o` → `⌘⇧O`,
/// chords separated by a space. What is stored and matched stays gpui's
/// spelling; this is display only.
pub(crate) fn keystroke_glyphs(keystroke: &str) -> String {
    keystroke
        .split_whitespace()
        .map(|stroke| {
            let mut out = String::new();
            let parts: Vec<&str> = stroke.split('-').collect();
            let (mods, key) = match parts.split_last() {
                // `cmd--` (minus) splits into ["cmd", "", ""]
                Some((last, rest)) if last.is_empty() && !rest.is_empty() => (&rest[..rest.len() - 1], "-"),
                Some((last, rest)) => (rest, *last),
                None => (&parts[..0], ""),
            };
            for m in ["ctrl", "alt", "shift", "cmd"] {
                if mods.contains(&m) {
                    out.push_str(match m {
                        "ctrl" => "\u{2303}",
                        "alt" => "\u{2325}",
                        "shift" => "\u{21e7}",
                        _ => "\u{2318}",
                    });
                }
            }
            let key = match key {
                "enter" => "\u{21a9}".to_owned(),
                "escape" => "esc".to_owned(),
                "backspace" => "\u{232b}".to_owned(),
                "tab" => "\u{21e5}".to_owned(),
                "up" => "\u{2191}".to_owned(),
                "down" => "\u{2193}".to_owned(),
                "left" => "\u{2190}".to_owned(),
                "right" => "\u{2192}".to_owned(),
                "space" => "space".to_owned(),
                k if k.chars().count() == 1 => k.to_uppercase(),
                k => k.to_owned(),
            };
            out.push_str(&key);
            out
        })
        .collect::<Vec<_>>()
        .join(" ")
}

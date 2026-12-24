//! Screen-reader clickability ratchet: labelled clickables may only go up.
//!
//! VoiceOver's AXPress arrives as an a11y Click at the node's recorded
//! bounds, so an interactive element without an accessible name is silent to
//! assistive tech even while the mouse works. gpui has no element-tree query
//! in tests here, so this test works at the source level instead: it counts
//! `.on_click(` occurrences under `crates/baaz/src` whose builder chain (the
//! ~12 preceding lines) carries neither `accessibility_label` nor
//! `aria_label` nor a `button(`/`chip(`/`nav_item(` call
//! with a visible text label (nor an aui `list_row(`/`dismiss_layer(`, which
//! take their name as an argument, nor an `interactive(` with its
//! `.label(`), and pins the count.
//!
//! **When this test fails because the number went down, lower `CEILING`.**
//! When it fails because the number went up, name the new control instead:
//! `.accessibility_label(...)` on an aui `Button`/`Chip`, or
//! `.role(gpui::Role::Button).aria_label(...)` on a raw clickable div.
//!
//! The remaining hits at the time of writing: the Projects palette's folder
//! drop card (`dialogs.rs`, the library card names itself by its visible
//! title), `project_menu.rs`, `right_files.rs` and `browser/peek_split_render.rs`.
//! Shrinking that list is welcome — lowering `CEILING` along with it is
//! mandatory.

use std::fs;
use std::path::{Path, PathBuf};

/// The most `.on_click(` sites under `crates/baaz/src` that may lack an
/// accessible name. Measured after task 2.2 moved Settings, the
/// sheets and the Browse chrome onto aui primitives. It may only ever be
/// reduced.
const CEILING: usize = 4;

/// How many lines above an `.on_click(` still count as its builder chain.
const CHAIN_LINES: usize = 12;

fn source_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

fn rust_files(dir: &Path, found: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            rust_files(&path, found);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            found.push(path);
        }
    }
}

/// Builders that take a visible text label, which names the control for
/// assistive tech on its own: `button("id", "label")` and friends.
fn has_text_label(window: &str) -> bool {
    // The D6 workbench helpers take their accessible name as a required
    // argument and always set role + aria-label from it (agentic-ui
    // workbench/pane.rs, changes.rs, output_view.rs), like `button("…")`.
    [
        "button(\"",
        "chip(\"",
        "nav_item(\"",
        "pane_action(",
        "pane_toggle(",
        "primary_action(",
        "secondary_action(",
        "text_action(",
        "commit_message_view(",
        "draft_checkbox(",
        "base_picker(",
        "image_view(",
        // aui's flat list row and dismiss layer take their accessible name
        // as a required argument (agentic-ui interact/row.rs, surface.rs).
        "list_row(",
        "dismiss_layer(",
    ]
    .iter()
    .any(|needle| window.contains(needle))
        // aui's `interactive(…)` control names itself from `.label(…)`.
        || (window.contains("interactive(") && window.contains(".label("))
}

fn unlabeled_lines(text: &str) -> impl Iterator<Item = usize> + '_ {
    let lines: Vec<&str> = text.lines().collect();
    (0..lines.len()).filter_map(move |index| {
        if !lines[index].contains(".on_click(") {
            return None;
        }
        let start = index.saturating_sub(CHAIN_LINES);
        let window = lines[start..=index].join("\n");
        (!window.contains("accessibility_label") && !window.contains("aria_label") && !has_text_label(&window))
            .then_some(index + 1)
    })
}

#[test]
fn the_ratchet_detects_a_planted_unlabelled_click() {
    assert_eq!(unlabeled_lines("div()\n    .on_click(handler)").collect::<Vec<_>>(), [2]);
    assert!(unlabeled_lines("div()\n    .aria_label(\"Open\")\n    .on_click(handler)").next().is_none());
}

fn unlabeled_clickables() -> Vec<String> {
    let root = source_root();
    let mut files = Vec::new();
    rust_files(&root, &mut files);
    files.sort();
    let mut hits = Vec::new();
    for path in files {
        let Ok(text) = fs::read_to_string(&path) else { continue };
        let rel = path.strip_prefix(&root).unwrap_or(&path).display();
        hits.extend(unlabeled_lines(&text).map(|line| format!("{rel}:{line}")));
    }
    hits
}

#[test]
fn unlabeled_clickables_only_ever_go_down() {
    let hits = unlabeled_clickables();
    assert!(
        hits.len() <= CEILING,
        "{} `.on_click(` sites under crates/baaz/src lack an accessible name, above the ceiling of {}.\n\
         Name the new control (`.accessibility_label` on Button/Chip, `.role(Role::Button).aria_label` on a raw div).\n\
         Raising CEILING is not the fix.\nSites:\n  {}",
        hits.len(),
        CEILING,
        hits.join("\n  "),
    );
}

/// Plan 101 F6: the text fields a card carries (a question's own words, an
/// approval's reason) are built in one place and handed to it, so each says
/// its role and its name there.
#[test]
fn a_cards_text_fields_are_named() {
    let text = fs::read_to_string(source_root().join("session/questions.rs")).expect("questions.rs reads");
    let start = text.find("fn card_fields(").expect("the fields are built in questions.rs");
    let built = &text[start..start + text[start..].find("\n    }\n").expect("it ends")];
    assert!(built.contains("Role::MultilineTextInput") && built.contains(".with_label(Some(label"), "a field has no role or no name:\n{built}");
    for (field, name) in [("feedback", "\"Why not\")"), ("clarify", "\"Other, type your own answer\")")] {
        let call = built.lines().find(|line| line.contains(&format!("let {field} = field("))).unwrap_or_else(|| panic!("{field} is built there"));
        assert!(call.contains(name), "{field} has no name: {call}");
    }
}

use super::{build_bindings, KEYMAP};
use std::collections::HashSet;

/// "Open keymap" (8.8): a missing file is created from the template,
/// which loads with no warning and the defaults intact; an existing
/// file is never overwritten; the stamp tells an edit from the file
/// as it was.
#[test]
fn the_keymap_template_is_created_once_and_loads_clean() {
    use super::{ensure_file_at, load_from_path, stamp_of, TEMPLATE};
    let dir = std::env::temp_dir().join(format!("baaz-keymap-template-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("keymap.json");
    assert_eq!(stamp_of(&path), None, "no file, no stamp");
    ensure_file_at(&path).expect("created");
    assert_eq!(std::fs::read_to_string(&path).expect("read"), TEMPLATE);
    let loaded = load_from_path(&path, false);
    assert!(loaded.warnings.is_empty(), "the template loads clean: {:?}", loaded.warnings);
    assert_eq!(loaded.bindings.len(), build_bindings().len(), "the template changes nothing");
    let before = stamp_of(&path);
    assert!(before.is_some());
    std::fs::write(&path, "[{\"context\": null, \"bindings\": {\"cmd-shift-9\": \"NewSession\"}}]").expect("hand edit");
    assert_ne!(stamp_of(&path), before, "an edit moves the stamp");
    ensure_file_at(&path).expect("kept");
    assert!(std::fs::read_to_string(&path).expect("read").contains("cmd-shift-9"), "an existing file is never overwritten");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Every action named in the table builds a binding for that same
/// action, in table order — then the composer arrows' field-depth
/// twins, and nothing else. A new action without a keystroke fails
/// here (unknown name panics, or the table prefix disagrees), and a
/// dead keystroke cannot linger.
#[test]
fn every_table_action_has_a_binding_and_vice_versa() {
    let bindings = build_bindings();
    for (row, binding) in KEYMAP.iter().zip(bindings.iter()) {
        let built = binding.action().name().rsplit("::").next().unwrap_or("");
        assert_eq!(
            built, row.action,
            "row ({}, {}) built a binding for a different action",
            row.action, row.keystroke
        );
        assert_eq!(
            binding.keystrokes().len(),
            1,
            "row ({}, {}) should be a single keystroke",
            row.action,
            row.keystroke
        );
        assert_eq!(
            binding.predicate().is_some(),
            row.context.is_some(),
            "row ({}, {}) lost or gained its context",
            row.action,
            row.keystroke
        );
    }
    // Then the composer arrows' field-depth twins (`field_twin`), one
    // per composer arrow row, each matching inside the text field.
    let twins: Vec<_> = KEYMAP.iter().filter_map(|row| super::field_twin(row.context, row.keystroke)).collect();
    assert_eq!(twins.len(), 7, "menu up/down/left/right, history prev/next and paste");
    for (binding, twin) in bindings[KEYMAP.len()..KEYMAP.len() + twins.len()].iter().zip(twins.iter()) {
        assert!(twin.ends_with("> Input"), "{twin} matches at the field's depth");
        assert!(binding.predicate().is_some(), "a twin carries its predicate");
    }
    assert_eq!(bindings.len(), KEYMAP.len() + twins.len(), "the twins are the whole tail");
}

/// No two rows claim the same keystroke in the same context: that is
/// the conflict check, and the reason a table beats 36 loose calls.
#[test]
fn no_duplicate_keystroke_context_pairs() {
    let mut seen = HashSet::new();
    for row in KEYMAP {
        let pair = (row.keystroke, row.context.unwrap_or(""));
        assert!(
            seen.insert(pair),
            "duplicate keymap row: keystroke {:?} in context {:?}",
            row.keystroke,
            row.context
        );
    }
}

/// B8: the three right-pane shortcuts are registered — ⌘⇧D Changes,
/// ⌘⌥E Files (⌘⇧E docks the agent column in Browse, owner 8 Nov), ⌘⇧B Browser — each on
/// its own free chord in the root context, so they list in Settings →
/// Shortcuts and none of them collides with an existing row.
#[test]
fn right_pane_shortcuts_are_registered_without_conflicts() {
    for (action, keystroke) in [
        ("ShowRightChanges", "cmd-shift-d"),
        ("ShowRightFiles", "cmd-alt-e"),
        ("ShowRightBrowser", "cmd-shift-b"),
    ] {
        let row = KEYMAP
            .iter()
            .find(|row| row.action == action)
            .unwrap_or_else(|| panic!("keymap has no {action} row"));
        assert_eq!(row.keystroke, keystroke, "{action} rides the wrong chord");
        assert_eq!(row.category, "pane", "{action} lists outside the pane group");
        assert!(!row.label.is_empty(), "{action} has no Settings label");
        // Free chords: no other row claims the same keystroke anywhere.
        let claims = KEYMAP.iter().filter(|row| row.keystroke == keystroke).count();
        assert_eq!(claims, 1, "{keystroke:?} is claimed {claims} times");
    }
    // The effort picker moved to ⌃⌘E (owner 8 Nov) so ⌘⇧E docks the
    // agent column.
    let effort = KEYMAP.iter().find(|row| row.action == "OpenEffortMenu").expect("effort row");
    assert_eq!(effort.keystroke, "ctrl-cmd-e");
}

/// The Settings-stage metadata is filled in for every row, so no
/// shortcut arrives there without a grouping and a label.
#[test]
fn every_row_has_a_category_and_label() {
    let categories: HashSet<&str> = [
        "composer", "turn", "session", "project", "picker", "palette", "search", "window", "settings",
        "sidebar", "transcript", "terminal", "pane", "skills",
    ]
    .into_iter()
    .collect();
    for row in KEYMAP {
        assert!(
            categories.contains(row.category),
            "row ({}, {}) names an unknown category {:?}",
            row.action,
            row.keystroke,
            row.category
        );
        assert!(
            !row.label.is_empty(),
            "row ({}, {}) has an empty human label",
            row.action,
            row.keystroke
        );
    }
}

// ── the user file over the defaults ──

use gpui::TestAppContext;

/// The action's bare name: `NewSession`, not the path gpui reports.
fn action_name(binding: &gpui::KeyBinding) -> &str {
    binding.action().name().rsplit("::").next().unwrap_or("")
}

/// One installed keystroke in `keymap.json` spelling: `cmd-t`, `enter`.
/// gpui's `Display` is platform glyphs, so the tests read the parsed
/// modifiers and key instead — the same keystroke, in stable text.
fn key_id(binding: &gpui::KeyBinding) -> String {
    binding
        .keystrokes()
        .iter()
        .map(|stroke| {
            let modifiers = stroke.modifiers();
            format!(
                "{}{}{}{}{}",
                if modifiers.control { "ctrl-" } else { "" },
                if modifiers.alt { "alt-" } else { "" },
                if modifiers.platform { "cmd-" } else { "" },
                if modifiers.shift { "shift-" } else { "" },
                stroke.key(),
            )
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// The installed context in source spelling: `AuiRoot`, or `None` global.
fn context_text(binding: &gpui::KeyBinding) -> Option<String> {
    binding.predicate().map(|predicate| predicate.to_string())
}

/// `(action, keystroke, context)` per installed binding, in order.
fn binding_rows(bindings: &[gpui::KeyBinding]) -> Vec<(String, String, Option<String>)> {
    bindings
        .iter()
        .map(|binding| (action_name(binding).to_string(), key_id(binding), context_text(binding)))
        .collect()
}

/// `(keystroke, context)` for one action, in install order: the last row
/// wins a tie, so the tail is what the keystroke fires.
fn rows_for<'a>(
    bindings: impl Iterator<Item = &'a gpui::KeyBinding>,
    action: &str,
) -> Vec<(String, Option<String>)> {
    bindings
        .filter(|binding| action_name(binding) == action)
        .map(|binding| (key_id(binding), context_text(binding)))
        .collect()
}

/// A user file that touches nothing real: the caller picks the name, the
/// helper picks a fresh temp path.
fn user_file(name: &str, text: &str) -> std::path::PathBuf {
    let pid = std::process::id();
    let dir = std::env::temp_dir().join(format!("baaz-keymap-{name}-{pid}"));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("keymap test dir");
    let path = dir.join("keymap.json");
    std::fs::write(&path, text).expect("keymap test file");
    path
}

/// Holds [`crate::store::test_env_lock`] while a test moves
/// `BAAZ_STATE_DIR` or `BAAZ_DETERMINISTIC`, and restores both after:
/// the variables are process-global, so two such tests at once would
/// read each other's state. `BAAZ_DETERMINISTIC` starts removed, so a
/// capture-mode outer environment cannot silently switch the user file
/// off under a test that needs it read.
struct EnvLock {
    _guard: std::sync::MutexGuard<'static, ()>,
    state_dir: Option<std::ffi::OsString>,
    deterministic: Option<std::ffi::OsString>,
}

impl EnvLock {
    fn hold() -> Self {
        let locked = Self {
            _guard: crate::store::test_env_lock(),
            state_dir: std::env::var_os("BAAZ_STATE_DIR"),
            deterministic: std::env::var_os("BAAZ_DETERMINISTIC"),
        };
        std::env::remove_var("BAAZ_DETERMINISTIC");
        locked
    }

    fn point_state_at(&self, name: &str) -> std::path::PathBuf {
        let pid = std::process::id();
        let dir = std::env::temp_dir().join(format!("baaz-keymap-state-{name}-{pid}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("keymap test state dir");
        std::env::set_var("BAAZ_STATE_DIR", &dir);
        dir
    }
}

impl Drop for EnvLock {
    fn drop(&mut self) {
        match &self.state_dir {
            Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
            None => std::env::remove_var("BAAZ_STATE_DIR"),
        }
        match &self.deterministic {
            Some(value) => std::env::set_var("BAAZ_DETERMINISTIC", value),
            None => std::env::remove_var("BAAZ_DETERMINISTIC"),
        }
    }
}

/// The reachability test: a binding written in `keymap.json` must be
/// installed by the real [`crate::app::bind_keys`], after the default,
/// so it wins the tie. Reverting `bind_keys` to `build_bindings()`
/// leaves only `cmd-n` and fails this.
#[gpui::test]
fn user_binding_overrides_the_default_through_bind_keys(cx: &mut TestAppContext) {
    let _env = EnvLock::hold();
    let dir = _env.point_state_at("override");
    std::fs::write(
        dir.join("keymap.json"),
        r#"[{ "context": "AuiRoot", "bindings": { "cmd-t": "NewSession" } }]"#,
    )
    .expect("keymap test file");
    cx.update(crate::app::bind_keys);
    let installed = cx.update(|cx| {
        let map = cx.key_bindings();
        let borrowed = map.borrow();
        rows_for(borrowed.bindings(), "NewSession")
    });
    assert_eq!(
        installed,
        vec![
            ("cmd-n".to_string(), Some("AuiRoot".to_string())),
            ("cmd-t".to_string(), Some("AuiRoot".to_string())),
        ],
        "the user binding installs after the default, so it wins the tie"
    );
}

/// `null` unbinds: the loader appends a `NoAction` binding that loads
/// after the default for the same keystroke and context and consumes
/// it — the same mechanism the terminal rows use to hand keys to the
/// grid. gpui's own `bindings_for_action` then lists no live binding,
/// which is what "fires nothing" means here.
#[gpui::test]
fn null_unbinds_so_the_keystroke_fires_nothing(cx: &mut TestAppContext) {
    let path = user_file("unbind", r#"[{ "context": "AuiRoot", "bindings": { "cmd-n": null } }]"#);
    let loaded = super::load_from_path(&path, false);
    assert!(loaded.warnings.is_empty(), "unbinding warns nothing: {:?}", loaded.warnings);
    cx.update(|cx| {
        cx.bind_keys(loaded.bindings);
    });
    let (last_action, live) = cx.update(|cx| {
        let map = cx.key_bindings();
        let borrowed = map.borrow();
        let last = borrowed
            .bindings()
            .rfind(|binding| key_id(binding) == "cmd-n" && context_text(binding).as_deref() == Some("AuiRoot"))
            .map(action_name)
            .unwrap_or("<missing>")
            .to_string();
        let live = borrowed.bindings_for_action(&crate::app::NewSession).count();
        (last, live)
    });
    assert_eq!(last_action, "NoAction", "the unbind loads after the default and consumes cmd-n");
    assert_eq!(live, 0, "gpui lists no live NewSession binding: cmd-n fires nothing");
}

/// An unknown action warns and installs nothing: the default stands
/// alone. The assertion is the default, not the warning.
#[test]
fn unknown_action_warns_and_leaves_the_default_installed() {
    let path = user_file(
        "unknown-action",
        r#"[{ "context": "AuiRoot", "bindings": { "cmd-n": "NoSuchAction" } }]"#,
    );
    let loaded = super::load_from_path(&path, false);
    assert!(
        loaded.warnings.iter().any(|warning| warning.contains("NoSuchAction")),
        "an unknown action warns, naming it: {:?}",
        loaded.warnings
    );
    assert_eq!(
        rows_for(loaded.bindings.iter(), "NewSession"),
        vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))],
        "the refused entry installs nothing: the default stands alone"
    );
}

/// An invalid context warns and the whole block is skipped, so the
/// default is all that remains — and the would-be keystroke is bound
/// nowhere.
#[test]
fn invalid_context_warns_and_keeps_the_default() {
    let path = user_file(
        "invalid-context",
        r#"[{ "context": "NoSuchContext", "bindings": { "cmd-alt-y": "NewSession" } }]"#,
    );
    let loaded = super::load_from_path(&path, false);
    assert!(
        loaded.warnings.iter().any(|warning| warning.contains("NoSuchContext")),
        "an invalid context warns, naming it: {:?}",
        loaded.warnings
    );
    assert_eq!(
        rows_for(loaded.bindings.iter(), "NewSession"),
        vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))],
        "the skipped block installs nothing: the default stands alone"
    );
    assert!(
        binding_rows(&loaded.bindings).iter().all(|(_, key, _)| key != "cmd-alt-y"),
        "the would-be keystroke is bound nowhere"
    );
}

/// A duplicate `(keystroke, context)` in the user file warns and the
/// first entry wins: exactly one `cmd-alt-y` survives, for the first
/// action. (The fixture used to be `cmd-t`; B2a-H3 binds that to
/// `NewBrowserTab`, so the free chord moved.)
#[test]
fn duplicate_keystroke_context_warns_and_keeps_the_first() {
    let path = user_file(
        "duplicate",
        r#"[{ "context": "AuiRoot", "bindings": { "cmd-alt-y": "NewSession" } },
                { "context": "AuiRoot", "bindings": { "cmd-alt-y": "OpenModelMenu" } }]"#,
    );
    let loaded = super::load_from_path(&path, false);
    assert!(
        loaded.warnings.iter().any(|warning| warning.contains("twice")),
        "a duplicate warns: {:?}",
        loaded.warnings
    );
    let rows = binding_rows(&loaded.bindings);
    let kept: Vec<_> = rows
        .iter()
        .filter(|(_, key, context)| (key == "cmd-alt-y" || key == "alt-cmd-y") && context.as_deref() == Some("AuiRoot"))
        .collect();
    assert_eq!(kept.len(), 1, "exactly one cmd-alt-y survives: {kept:?}");
    assert_eq!(kept[0].0, "NewSession", "the first entry wins");
}

/// The guarantee the reserved list exists for: a hand-written
/// `keymap.json` that steals ⌘Q is refused at load — not only in a
/// Settings UI that does not exist yet — and ⌘Q still quits. Deleting
/// the reserved check from the load path appends the user binding after
/// the default and fails this.
#[test]
fn reserved_cmd_q_is_refused_at_load_and_still_quits() {
    let path = user_file(
        "reserved",
        r#"[{ "context": "AuiRoot", "bindings": { "Cmd-Q": "NewSession" } }]"#,
    );
    let loaded = super::load_from_path(&path, false);
    assert!(
        loaded.warnings.iter().any(|warning| warning.contains("reserved")),
        "refusing ⌘Q warns: {:?}",
        loaded.warnings
    );
    let rows = binding_rows(&loaded.bindings);
    let cmd_q: Vec<_> = rows
        .iter()
        .filter(|(_, key, context)| key == "cmd-q" && context.as_deref() == Some("AuiRoot"))
        .collect();
    assert_eq!(cmd_q.len(), 1, "the refused entry installs nothing beside the default: {cmd_q:?}");
    assert_eq!(cmd_q[0].0, "QuitApp", "⌘Q still quits");
    assert!(
        rows.iter().all(|(action, key, _)| action != "NewSession" || key != "cmd-q"),
        "no user binding steals ⌘Q: {rows:?}"
    );
}

/// Under `BAAZ_DETERMINISTIC=1` a present `keymap.json` changes nothing:
/// the load is exactly the defaults, with nothing to warn about.
#[test]
fn deterministic_mode_ignores_a_present_keymap() {
    let _env = EnvLock::hold();
    let dir = _env.point_state_at("deterministic");
    std::fs::write(
        dir.join("keymap.json"),
        r#"[{ "context": "AuiRoot", "bindings": { "cmd-t": "NewSession" } }]"#,
    )
    .expect("keymap test file");
    std::env::set_var("BAAZ_DETERMINISTIC", "1");
    let loaded = super::load();
    let defaults = vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))];
    assert!(loaded.warnings.is_empty(), "ignored, so nothing to warn about: {:?}", loaded.warnings);
    assert_eq!(
        rows_for(loaded.bindings.iter(), "NewSession"),
        defaults,
        "the present file changes nothing"
    );
    let direct = super::load_from_path(&dir.join("keymap.json"), true);
    assert_eq!(
        rows_for(direct.bindings.iter(), "NewSession"),
        defaults,
        "the explicit flag ignores the file too"
    );
}

/// ⌘L focuses the address bar from anywhere at root level: the table
/// carries the row with the pane grouping and label (removing it
/// leaves only the webview's own context binding, which never fires
/// while the native page holds the keyboard), and it builds a binding
/// for that same action.
#[test]
fn cmd_l_focuses_the_address_bar_from_the_root() {
    let row = KEYMAP
        .iter()
        .find(|row| row.action == "FocusAddress")
        .expect("the keymap carries a FocusAddress row");
    assert_eq!(row.keystroke, "cmd-l");
    assert_eq!(row.context, Some(aui::keys::ROOT_CONTEXT));
    assert_eq!(row.category, "pane");
    assert_eq!(row.label, "Focus address bar");
    let bindings = build_bindings();
    let built = bindings
        .iter()
        .find(|binding| action_name(binding) == "FocusAddress")
        .expect("FocusAddress builds a binding");
    assert_eq!(key_id(built), "cmd-l");
    assert_eq!(context_text(built), Some(aui::keys::ROOT_CONTEXT.to_string()));
}

#[test]
fn recovery_does_not_move_an_editors_corrected_keymap_aside() {
    let env = EnvLock::hold();
    let dir = env.point_state_at("corrected-during-recovery");
    let path = dir.join("keymap.json");
    let valid = r#"[{"bindings":{"cmd-alt-y":"NewSession"}}]"#;
    std::fs::write(&path, "{truncated").unwrap();
    super::BEFORE_KEYMAP_RECOVERY.with(|hook| hook.set(Some(|path| {
        let corrected = path.with_extension("tmp");
        std::fs::write(&corrected, r#"[{"bindings":{"cmd-alt-y":"NewSession"}}]"#).unwrap();
        std::fs::rename(corrected, path).unwrap();
    })));
    let _ = super::set_binding("OpenModelMenu", "ctrl-alt-y", Some("AuiRoot"));
    assert!(super::read_blocks(&path).unwrap().iter().any(|b| b.bindings.contains_key("cmd-alt-y")));
    assert!(!std::fs::read_dir(&dir).unwrap().flatten().any(|entry|
        entry.file_name().to_string_lossy().starts_with("keymap.json.corrupt-") &&
        std::fs::read_to_string(entry.path()).ok().as_deref() == Some(valid)));
}

/// A truncated file boots with exactly the defaults and warns once for
/// the whole file, including where the original can be found.
#[test]
fn malformed_file_boots_with_defaults_and_warns_once() {
    let path = user_file("malformed", "{ truncated");
    let first = super::load_from_path(&path, false);
    assert_eq!(first.warnings.len(), 1);
    assert_eq!(std::fs::read_to_string(&path).as_deref().ok(), Some("{ truncated"));
    let loaded = super::load_from_path(&path, false);
    assert_eq!(loaded.warnings.len(), 1, "one warning for the whole file: {:?}", loaded.warnings);
    assert_eq!(
        binding_rows(&loaded.bindings),
        binding_rows(&super::build_bindings()),
        "a malformed file is exactly the defaults"
    );
}

/// The write path round-trips through the file the loader reads: set a
/// rebind, see it load after the default; clear it, see the default
/// stand alone; unbind it, see `null` consume the keystroke; clear
/// again, see the default back. Reserved keystrokes refuse on the way
/// in, so the UI and a hand-edited file cannot disagree.
#[test]
fn set_clear_and_unbind_round_trip_through_the_file() {
    let _env = EnvLock::hold();
    let dir = _env.point_state_at("round-trip");
    let path = dir.join("keymap.json");
    let defaults = vec![("cmd-n".to_string(), Some("AuiRoot".to_string()))];

    super::set_binding("NewSession", "ctrl-alt-t", Some("AuiRoot")).expect("set a binding");
    let file = std::fs::read_to_string(&path).expect("the write lands in the file");
    assert!(file.contains("ctrl-alt-t") && file.contains("NewSession"), "the file holds the rebind: {file}");
    let loaded = super::load_from_path(&path, false);
    assert_eq!(
        rows_for(loaded.bindings.iter(), "NewSession").last(),
        Some(&("ctrl-alt-t".to_string(), Some("AuiRoot".to_string()))),
        "the rebind loads after the default, so it wins"
    );

    super::clear_binding("NewSession", Some("AuiRoot")).expect("clear restores the default");
    let loaded = super::load_from_path(&path, false);
    assert_eq!(
        rows_for(loaded.bindings.iter(), "NewSession"),
        defaults,
        "clearing restores the default"
    );

    super::unbind_binding("NewSession", Some("AuiRoot")).expect("unbind writes null");
    let loaded = super::load_from_path(&path, false);
    let last = binding_rows(&loaded.bindings)
        .into_iter()
        .rfind(|(_, key, context)| key == "cmd-n" && context == &Some("AuiRoot".to_string()))
        .map(|(action, _, _)| action);
    assert_eq!(last.as_deref(), Some("NoAction"), "unbinding writes null at the default keystroke");

    super::clear_binding("NewSession", Some("AuiRoot")).expect("clear removes the null");
    let loaded = super::load_from_path(&path, false);
    assert_eq!(
        rows_for(loaded.bindings.iter(), "NewSession"),
        defaults,
        "clearing the null brings the default back"
    );

    assert!(
        matches!(
            super::set_binding("NewSession", "cmd-q", Some("AuiRoot")),
            Err(super::KeymapError::Reserved { .. })
        ),
        "⌘Q refuses through the write path too"
    );
    assert!(
        matches!(
            super::unbind_binding("QuitApp", Some("AuiRoot")),
            Err(super::KeymapError::Reserved { .. })
        ),
        "⌘Q stays bound"
    );
}

/// Every write leaves a complete file and no temporary beside it: the
/// seed block survives the write intact, and the directory holds only
/// `keymap.json`. Crash-atomicity itself is [`crate::store::write_atomic`]'s
/// contract — write beside, then rename — covered by its own test; this
/// pins that the keymap's writers go through it.
#[test]
fn a_write_leaves_a_complete_file_and_no_temporary() {
    let _env = EnvLock::hold();
    let dir = _env.point_state_at("atomic");
    std::fs::write(
        dir.join("keymap.json"),
        r#"[{ "context": null, "bindings": { "cmd-o": "OpenSettings" } }]"#,
    )
    .expect("seed file");
    super::set_binding("NewSession", "ctrl-alt-t", Some("AuiRoot")).expect("a second write");
    let entries: Vec<String> = std::fs::read_dir(&dir)
        .expect("state dir")
        .map(|entry| entry.expect("dir entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(entries, vec!["keymap.json".to_string()], "no temporary beside the file: {entries:?}");
    let text = std::fs::read_to_string(dir.join("keymap.json")).expect("the file");
    let blocks: Vec<serde_json::Value> = serde_json::from_str(&text).expect("complete JSON, never half a write");
    assert_eq!(blocks.len(), 2, "the seed block and the write are both there: {text}");
    assert!(text.contains("cmd-o") && text.contains("ctrl-alt-t"), "both bindings survive: {text}");
}

/// Whether the claimed set holds `keystroke`, parsed structurally.
fn claimed_has(claimed: &[gpui::Keystroke], keystroke: &str) -> bool {
    let parsed = crate::keymap::parse_keystroke(keystroke).expect("the test's own keystroke parses");
    claimed.contains(&parsed)
}

/// The claimed set carries the app shortcuts a focused page must hand
/// back: Baaz rows at the root (`cmd-l`, `cmd-n`, `cmd-,`,
/// `cmd-shift-b`, `cmd-alt-b`) and the library's own (`cmd-k`,
/// `cmd-\`), in one set.
#[test]
fn claimed_set_contains_app_shortcuts() {
    let claimed = super::claimed_shortcuts(&super::build_bindings());
    for keystroke in ["cmd-k", "cmd-l", "cmd-n", "cmd-,", "cmd-shift-b", "cmd-\\", "cmd-alt-b"] {
        assert!(claimed_has(&claimed, keystroke), "{keystroke:?} must be claimed");
    }
}

/// The mode switch's own row: ⌥⌘B binds `ToggleBrowseMode` at the
/// root, so a focused page hands it back — the AuiRoot context is
/// what puts it in the claimed set.
#[test]
fn browse_toggle_is_bound_and_claimed_at_the_root() {
    let row = super::KEYMAP
        .iter()
        .find(|row| row.action == "ToggleBrowseMode")
        .expect("a ToggleBrowseMode row");
    assert_eq!(row.keystroke, "cmd-alt-b");
    assert_eq!(row.context, Some(aui::keys::ROOT_CONTEXT));
    assert_eq!(row.category, "pane");
    assert_eq!(row.label, "Switch between Sessions and Browse");
    let claimed = super::claimed_shortcuts(&super::build_bindings());
    assert!(claimed_has(&claimed, "cmd-alt-b"), "⌥⌘B must be claimed");
}

/// B2a-H3: every Browse tab shortcut is a table row in the right
/// context — ⌘T at the root (so it fires from Sessions too, where
/// the handler switches to Browse first), the rest in `BaazBrowse`
/// (so Sessions keeps ⌘W closing the window — its row binds Sessions-only —
/// and ⌘N untouched).
#[test]
fn browse_tab_shortcuts_are_bound_in_their_contexts() {
    let browse = Some(crate::app::BROWSE_CONTEXT);
    let root = Some(aui::keys::ROOT_CONTEXT);
    for (action, keystroke, context) in [
        ("NewBrowserTab", "cmd-t", root),
        ("CloseBrowseTab", "cmd-w", browse),
        ("ReopenBrowseTab", "cmd-shift-t", browse),
        ("BrowseTab1", "cmd-1", browse),
        ("BrowseTab2", "cmd-2", browse),
        ("BrowseTab3", "cmd-3", browse),
        ("BrowseTab4", "cmd-4", browse),
        ("BrowseTab5", "cmd-5", browse),
        ("BrowseTab6", "cmd-6", browse),
        ("BrowseTab7", "cmd-7", browse),
        ("BrowseTab8", "cmd-8", browse),
        ("BrowseTabLast", "cmd-9", browse),
        ("MoveBrowseTabUp", "cmd-alt-up", browse),
        ("MoveBrowseTabDown", "cmd-alt-down", browse),
        ("FindInPage", "cmd-f", browse),
        ("CopyLink", "cmd-shift-c", browse),
        ("DevTools", "alt-cmd-i", browse),
    ] {
        let row = super::KEYMAP
            .iter()
            .find(|row| row.action == action)
            .unwrap_or_else(|| panic!("keymap has no {action} row"));
        assert_eq!(row.keystroke, keystroke, "{action} rides the wrong chord");
        assert_eq!(row.context, context, "{action} binds in the wrong context");
        assert_eq!(row.category, "pane", "{action} lists outside the pane group");
        assert!(!row.label.is_empty(), "{action} has no Settings label");
    }
    // Sessions' own chords stand exactly where they were.
    let new = super::KEYMAP
        .iter()
        .find(|row| row.action == "NewSession")
        .expect("a NewSession row");
    assert_eq!((new.keystroke, new.context), ("cmd-n", root));
    let close = super::KEYMAP
        .iter()
        .find(|row| row.action == "CloseWindow")
        .expect("a CloseWindow row");
    // Sessions only (docs/95 6.4): Browse's root wears `AuiRoot` too, and
    // ⌘W there is the tab's, not decided by install order.
    assert_eq!((close.keystroke, close.context), ("cmd-w", Some(crate::app::SESSIONS_ROOT_CONTEXT)));
}

/// B2a-H3: every Browse chord is claimed while a page holds the
/// keyboard — the `BaazBrowse` rows through the extended claimed
/// set — while the page keeps its editing keys.
#[test]
fn browse_tab_shortcuts_are_all_claimed() {
    let claimed = super::claimed_shortcuts(&super::build_bindings());
    for keystroke in [
        "cmd-t",
        "cmd-w",
        "cmd-shift-t",
        "cmd-1",
        "cmd-8",
        "cmd-9",
        "cmd-alt-up",
        "cmd-alt-down",
    ] {
        assert!(claimed_has(&claimed, keystroke), "{keystroke:?} must be claimed");
    }
    super::refresh_claimed_keys(&super::build_bindings());
    // The thread-local starts in Sessions: Browse-only chords claim
    // only once the live mode says Browse (see
    // `claims_filter_browse_chords_by_live_mode` for both halves).
    super::set_claim_live_browse(true);
    assert!(super::claims_keystroke("cmd-alt-down"), "⌥⌘↓ is claimed");
    assert!(!super::claims_keystroke("cmd-c"), "the page keeps ⌘C");
    super::set_claim_live_browse(false);
}

/// The claimed set never takes what belongs to the page or the typing:
/// editing keys (`cmd-c`, `cmd-v`, `cmd-a`, `cmd-z`), ⌃C (terminals and
/// editors in web pages), bare keys (`enter`, `a`) and shift-only keys
/// (`shift-a`).
#[test]
fn claimed_set_excludes_page_and_typing_keys() {
    let claimed = super::claimed_shortcuts(&super::build_bindings());
    for keystroke in ["cmd-c", "cmd-v", "cmd-a", "cmd-z", "ctrl-c", "enter", "a", "shift-a"] {
        assert!(!claimed_has(&claimed, keystroke), "{keystroke:?} must not be claimed");
    }
}

/// A user rebinding moves the key in the set: unbinding ⌘N and binding
/// ⌘T to NewSession swaps one for the other, through the same loader
/// the app installs.
#[test]
fn user_rebinding_moves_the_key_in_the_claimed_set() {
    let path = user_file(
        "reclaim",
        r#"[{ "context": "AuiRoot", "bindings": { "cmd-n": null } },
                { "context": "AuiRoot", "bindings": { "cmd-t": "NewSession" } }]"#,
    );
    let loaded = super::load_from_path(&path, false);
    assert!(loaded.warnings.is_empty(), "the rebind warns nothing: {:?}", loaded.warnings);
    let claimed = super::claimed_shortcuts(&loaded.bindings);
    assert!(!claimed_has(&claimed, "cmd-n"), "the unbound ⌘N leaves the set");
    assert!(claimed_has(&claimed, "cmd-t"), "the rebound ⌘T joins the set");
}

/// Unbinding a library key hands it back too: the library keys seed the
/// claimed set before the bindings run, so a user `null` evicts ⌘K
/// instead of the seed re-adding it afterwards — while the rest of the
/// set stands untouched.
#[test]
fn user_unbind_of_a_library_key_leaves_it_with_the_page() {
    let path = user_file("unbind-library", r#"[{ "context": "AuiRoot", "bindings": { "cmd-k": null } }]"#);
    let loaded = super::load_from_path(&path, false);
    assert!(loaded.warnings.is_empty(), "unbinding warns nothing: {:?}", loaded.warnings);
    let claimed = super::claimed_shortcuts(&loaded.bindings);
    assert!(!claimed_has(&claimed, "cmd-k"), "the unbound library ⌘K stays with the page");
    assert!(claimed_has(&claimed, "cmd-l"), "the rest of the set is untouched");
}

/// docs/90 7.4: ⌘V with the composer's text field focused
/// resolves to `PasteMaybeImage`, not the field's own text-only `Paste`
/// — the library binds `cmd-v` on `Input`, which matches deeper than
/// `BaazComposer`, so without the field-depth twin an image on the
/// clipboard pasted nothing. Outside the composer the field's paste
/// stays the field's.
#[test]
fn cmd_v_in_the_composer_field_is_paste_maybe_image() {
    // Libraries bind first (gpui-base's `Input` paste), Baaz after.
    let mut bindings = vec![gpui::KeyBinding::new("cmd-v", gpui_kit::base::input::Paste, Some("Input"))];
    bindings.extend(super::build_bindings());
    let keymap = gpui::Keymap::new(bindings);
    let ctx = |source: &str| gpui::KeyContext::parse(source).expect("a context");
    let winner = |stack: &[gpui::KeyContext]| -> Option<String> {
        let keystroke = gpui::Keystroke::parse("cmd-v").expect("a keystroke");
        let (found, _) = keymap.bindings_for_input(&[keystroke], stack);
        found.first().map(|binding| binding.action().name().rsplit("::").next().unwrap_or_default().to_owned())
    };
    let root = ctx(aui::keys::ROOT_CONTEXT);
    let composer = ctx(crate::app::COMPOSER_CONTEXT);
    let field = ctx("Input");
    assert_eq!(winner(&[root.clone(), composer.clone(), field.clone()]).as_deref(), Some("PasteMaybeImage"));
    assert_eq!(winner(&[root.clone(), composer]).as_deref(), Some("PasteMaybeImage"), "a chip focused");
    assert_eq!(winner(&[root, field]).as_deref(), Some("Paste"), "another field keeps its own paste");
}

/// ⌘F opens the transcript's find at the Sessions root, and
/// never takes ⌘F from Browse (whose root wears `BaazBrowse`), Settings
/// or Skills (deeper nodes), nor ⌘G from anything; the find keys stay out
/// of the set a focused web page yields to the app.
#[test]
fn transcript_find_keys_never_take_cmd_f_from_browse_settings_or_skills() {
    let keymap = gpui::Keymap::new(super::build_bindings());
    let ctx = |source: &str| gpui::KeyContext::parse(source).expect("a context");
    let winner = |key: &'static str, stack: &[gpui::KeyContext]| -> Option<String> {
        let keystroke = gpui::Keystroke::parse(key).expect("a keystroke");
        let (found, _) = keymap.bindings_for_input(&[keystroke], stack);
        found.first().map(|binding| binding.action().name().rsplit("::").next().unwrap_or_default().to_owned())
    };
    let sessions_root = ctx(aui::keys::ROOT_CONTEXT);
    let browse_root = ctx(crate::app::BROWSE_ROOT_CONTEXT);
    // Sessions, focus anywhere under the root (the composer included).
    assert_eq!(winner("cmd-f", std::slice::from_ref(&sessions_root)).as_deref(), Some("FindInTranscript"));
    assert_eq!(winner("cmd-f", &[sessions_root.clone(), ctx(crate::app::COMPOSER_CONTEXT)]).as_deref(), Some("FindInTranscript"));
    assert_eq!(winner("cmd-g", std::slice::from_ref(&sessions_root)).as_deref(), Some("FindNextInTranscript"));
    assert_eq!(winner("cmd-shift-g", std::slice::from_ref(&sessions_root)).as_deref(), Some("FindPrevInTranscript"));
    // Browse keeps its own find.
    assert_eq!(winner("cmd-f", std::slice::from_ref(&browse_root)).as_deref(), Some("FindInPage"));
    assert_eq!(winner("cmd-g", std::slice::from_ref(&browse_root)), None);
    // Settings and Skills keep their search fields.
    assert_eq!(winner("cmd-f", &[sessions_root.clone(), ctx(crate::app::SETTINGS_CONTEXT)]).as_deref(), Some("SettingsFind"));
    assert_eq!(winner("cmd-f", &[sessions_root.clone(), ctx(crate::skills_page::SKILLS_CONTEXT)]).as_deref(), Some("SkillsFind"));
    // A focused page keeps ⌘F and ⌘G in Sessions: the find rows are not
    // app-level claims, so ⌘F stays Browse-only and ⌘G unclaimed.
    let bindings = super::build_bindings();
    assert!(claimed_has(&super::browse_only_shortcuts(&bindings), "cmd-f"));
    assert!(!claimed_has(&super::claimed_shortcuts(&bindings), "cmd-g"));
    // The rows list under the transcript in Settings › Shortcuts.
    for action in ["FindInTranscript", "FindNextInTranscript", "FindPrevInTranscript"] {
        let row = super::KEYMAP.iter().find(|row| row.action == action).expect("a row");
        assert_eq!(row.category, "transcript");
        assert_eq!(row.context, Some(crate::app::SESSIONS_ROOT_CONTEXT));
    }
}

/// B2a-H3b: the `BaazBrowse`-only subset is exactly the chords that
/// bind in `BaazBrowse` and nowhere app-level — ⌘⇧T, ⌘1–⌘9, ⌥⌘↑/↓ —
/// while the dual-bound chords (⌘W, ⌘T) stay out of it.
#[test]
fn browse_only_subset_holds_exactly_the_browse_only_chords() {
    let only = super::browse_only_shortcuts(&super::build_bindings());
    for keystroke in [
        "cmd-shift-t",
        "cmd-1",
        "cmd-8",
        "cmd-9",
        "cmd-alt-up",
        "cmd-alt-down",
        "cmd-f",
        "cmd-shift-c",
        "alt-cmd-i",
    ] {
        assert!(claimed_has(&only, keystroke), "{keystroke:?} is Browse-only");
    }
    for keystroke in ["cmd-w", "cmd-t", "cmd-k", "cmd-c"] {
        assert!(!claimed_has(&only, keystroke), "{keystroke:?} is not Browse-only");
    }
}

/// B2a-H3b: the claim check filters that subset by the live mode. In
/// Sessions a page keeps ⌘1–⌘9, ⌘⇧T and ⌥⌘↑/↓ while ⌘W and ⌘T still
/// claim (their Sessions handlers need them); in Browse everything
/// claims. The snapshot itself never changes on a switch.
#[test]
fn claims_filter_browse_chords_by_live_mode() {
    super::refresh_claimed_keys(&super::build_bindings());
    super::set_claim_live_browse(false);
    for keystroke in ["cmd-1", "cmd-9", "cmd-shift-t", "cmd-alt-up", "cmd-alt-down"] {
        assert!(!super::claims_keystroke(keystroke), "Sessions keeps {keystroke:?}");
    }
    assert!(super::claims_keystroke("cmd-w"), "Sessions still claims ⌘W for CloseWindow");
    assert!(super::claims_keystroke("cmd-t"), "Sessions still claims ⌘T for NewBrowserTab");
    super::set_claim_live_browse(true);
    for keystroke in ["cmd-1", "cmd-9", "cmd-shift-t", "cmd-alt-up", "cmd-alt-down", "cmd-w", "cmd-t"] {
        assert!(super::claims_keystroke(keystroke), "Browse claims {keystroke:?}");
    }
    super::set_claim_live_browse(false);
}

/// The thread-local snapshot the CEF router reads: refreshed from the
/// defaults it claims ⌘K structurally (`shift-cmd-d` matches the
/// `cmd-shift-d` row) and refuses the page's keys and garbage.
#[test]
fn claims_snapshot_matches_structurally_not_as_strings() {
    super::refresh_claimed_keys(&super::build_bindings());
    assert!(super::claims_keystroke("cmd-k"), "⌘K is claimed");
    assert!(
        super::claims_keystroke("shift-cmd-d"),
        "modifier order never matters: the ⌘⇧D row matches"
    );
    assert!(!super::claims_keystroke("cmd-c"), "the page keeps ⌘C");
    assert!(!super::claims_keystroke("a"), "typing reaches the page");
    assert!(super::claims_keystroke("cmd-alt-b"), "⌥⌘B switches modes");
    assert!(!super::claims_keystroke("not-a-keystroke-["), "garbage claims nothing");
}

/// Regression run 8 Dec: text dragged out in the transcript and ⌘C put
/// nothing on the clipboard. Pressing in the transcript leaves the
/// keyboard with the window root (the transcript holds no focus of its
/// own), so a binding that needs `BaazTranscript` on the focused path
/// never matched. ⌘C copies the held span from the root, and still
/// leaves the composer and the rename field their own copy.
#[test]
fn transcript_copy_fires_with_the_root_holding_the_keyboard() {
    let bindings = build_bindings();
    let copy = bindings
        .iter()
        .find(|binding| action_name(binding) == "CopySelection")
        .expect("CopySelection builds a binding");
    assert_eq!(key_id(copy), "cmd-c");
    let predicate = copy.predicate().expect("CopySelection has a context");
    let stack = |contexts: &[&str]| {
        contexts
            .iter()
            .map(|c| gpui::KeyContext::parse(c).expect("context parses"))
            .collect::<Vec<_>>()
    };
    assert!(predicate.eval(&stack(&[aui::keys::ROOT_CONTEXT])), "the root holds the keyboard after a press in the transcript");
    assert!(predicate.eval(&stack(&[crate::app::BROWSE_ROOT_CONTEXT])), "Browse's chat column copies too");
    assert!(!predicate.eval(&stack(&[aui::keys::ROOT_CONTEXT, "BaazComposer"])), "the composer keeps its own copy");
    assert!(!predicate.eval(&stack(&[aui::keys::ROOT_CONTEXT, "BaazComposer field"])), "a card field keeps its own copy");
    assert!(!predicate.eval(&stack(&[aui::keys::ROOT_CONTEXT, "BaazRename"])), "the rename field keeps its own copy");
}

/// A-059: a rebind replaces the default instead of adding beside it — the
/// old chord is inert (a `null` at it), and the Shortcuts list holds one
/// row for the action, on the new keycap — and a chord another action
/// holds in the same context is refused with that action's name.
#[test]
fn a_rebind_replaces_the_default_and_a_taken_chord_says_why() {
    let _env = EnvLock::hold();
    let dir = _env.point_state_at("replace");
    let path = dir.join("keymap.json");
    super::set_binding("ShowRightFiles", "ctrl-alt-f", Some("AuiRoot")).expect("rebind");
    let loaded = super::load_from_path(&path, false);
    let old = binding_rows(&loaded.bindings)
        .into_iter()
        .rfind(|(_, key, context)| key == "alt-cmd-e" && context.as_deref() == Some("AuiRoot"))
        .map(|(action, _, _)| action);
    assert_eq!(old.as_deref(), Some("NoAction"), "the old chord no longer opens Files");
    let rows: Vec<String> = super::effective_bindings().into_iter().filter(|row| row.action == "ShowRightFiles").map(|row| row.keystroke).collect();
    assert_eq!(rows, ["ctrl-alt-f"], "one row, on the new keycap");
    // Back to the default: no null is left on the chord it now uses.
    super::set_binding("ShowRightFiles", "cmd-alt-e", Some("AuiRoot")).expect("rebind to the default");
    let rows: Vec<String> = super::effective_bindings().into_iter().filter(|row| row.action == "ShowRightFiles").map(|row| row.keystroke).collect();
    assert_eq!(rows, ["cmd-alt-e"]);
    match super::set_binding("ShowRightFiles", "cmd-shift-d", Some("AuiRoot")) {
        Err(error @ super::KeymapError::Taken { .. }) => {
            assert!(error.to_string().contains("Show Changes in the right pane"), "{error}");
        }
        other => panic!("a chord Changes holds is refused, saying so: {other:?}"),
    }
}

/// docs/95 6.4: no two actions share a chord in overlapping contexts.
///
/// Every installed binding (the libraries' and Baaz's, through the real
/// `aui::init` and the table) is matched against the focus paths Baaz
/// actually renders, each node wearing the contexts its element sets. For
/// each path and chord, the bindings that match at the deepest depth are
/// the contenders gpui orders by registration alone; two different actions
/// there are a collision — which one fires is an accident of install order.
///
/// `DELIBERATE` lists the ties that are designed, each with why: a
/// fall-through (the first handler `propagate`s when it has nothing to do,
/// and gpui tries the next binding), or a field twin that overrides the
/// text field's own caret key on purpose ([`super::field_twin`]).
#[gpui::test]
fn no_two_actions_share_a_chord_in_overlapping_contexts(cx: &mut TestAppContext) {
    cx.update(|cx| {
        aui::init(aui_tokens::ThemeKind::Dark, cx);
        cx.bind_keys(super::build_bindings());
    });
    let bindings: Vec<gpui::KeyBinding> = cx.update(|cx| cx.key_bindings().borrow().bindings().cloned().collect());
    let ctx = |source: &str| gpui::KeyContext::parse(source).expect("a context");
    let root = aui::keys::ROOT_CONTEXT;
    let browse = crate::app::BROWSE_ROOT_CONTEXT;
    let composer = crate::app::COMPOSER_CONTEXT;
    let mut paths: Vec<(String, Vec<gpui::KeyContext>)> = Vec::new();
    for top in [root, browse] {
        let mut add = |name: &str, nodes: &[&str]| {
            let mut stack = vec![ctx(top)];
            stack.extend(nodes.iter().map(|node| ctx(node)));
            paths.push((format!("{top} › {name}"), stack));
        };
        add("root", &[]);
        for flags in ["", " menu", " field", " histup", " histdown", " histup histdown", " AuiApproval", " menu histup"] {
            let node = format!("{composer}{flags}");
            add(&format!("composer[{}]", flags.trim()), &[&node]);
            add(&format!("composer[{}] › field", flags.trim()), &[&node, "Input"]);
        }
        add("palette", &[aui::keys::MENU_CONTEXT]);
        add("palette › query", &[aui::keys::MENU_CONTEXT, "Input"]);
        add("approval", &[aui::keys::APPROVAL_CONTEXT]);
        add("right pane", &["RightPane"]);
        add("files", &["RightPane", "RightFiles"]);
        add("commit message", &["RightPane", "CommitMessage"]);
        add("commit message › field", &["RightPane", "CommitMessage", "Input"]);
        add("settings", &[crate::app::SETTINGS_CONTEXT]);
        add("settings › field", &[crate::app::SETTINGS_CONTEXT, "Input"]);
        add("skills", &[crate::skills_page::SKILLS_CONTEXT]);
        add("skills › field", &[crate::skills_page::SKILLS_CONTEXT, "Input"]);
        add("rename", &[crate::app::RENAME_CONTEXT, "Input"]);
        add("terminal", &[crate::app::TERMINAL_CONTEXT]);
        add("terminal menu", &["BaazTerminal menu"]);
        add("field", &["Input"]);
    }
    // (chord, actions in the tie, why it is designed).
    const DELIBERATE: &[(&str, &[&str], &str)] = &[
        ("escape", &["Cancel", "ClosePeek"], "ClosePeek closes an open Peek, else propagates to the root's Cancel"),
    ];
    let name = |binding: &gpui::KeyBinding| action_name(binding).to_string();
    let mut chords: Vec<String> = bindings.iter().map(key_id).collect();
    chords.sort();
    chords.dedup();
    let mut found = Vec::new();
    for (path, stack) in &paths {
        for chord in &chords {
            let matching: Vec<(usize, &gpui::KeyBinding)> = bindings
                .iter()
                .filter(|binding| key_id(binding) == *chord)
                .filter_map(|binding| match binding.predicate() {
                    Some(predicate) => predicate.depth_of(stack).map(|depth| (depth, binding)),
                    None => Some((0, binding)),
                })
                .collect();
            let Some(deepest) = matching.iter().map(|(depth, _)| *depth).max() else { continue };
            let mut actions: Vec<String> =
                matching.iter().filter(|(depth, _)| *depth == deepest).map(|(_, binding)| name(binding)).collect();
            actions.sort();
            actions.dedup();
            if actions.len() < 2 {
                continue;
            }
            let designed = DELIBERATE.iter().any(|(key, tie, _)| {
                key == chord && actions.iter().all(|action| tie.contains(&action.as_str()))
            });
            // A field twin ties the text field's own binding at its depth on
            // purpose and wins by registration order (`field_twin`).
            let tied: Vec<&gpui::KeyBinding> =
                matching.iter().filter(|(depth, _)| *depth == deepest).map(|(_, binding)| *binding).collect();
            let is_twin = |binding: &gpui::KeyBinding| context_text(binding).is_some_and(|text| text.contains("> Input"));
            let mut twin_actions: Vec<String> =
                tied.iter().filter(|binding| is_twin(binding)).map(|binding| name(binding)).collect();
            twin_actions.dedup();
            let twin = twin_actions.len() == 1
                && tied.iter().filter(|binding| !is_twin(binding)).all(|binding| context_text(binding).as_deref() == Some("Input"));
            if !designed && !twin {
                found.push(format!("{path}: `{chord}` → {}", actions.join(" / ")));
            }
        }
    }
    found.sort();
    found.dedup();
    assert!(found.is_empty(), "chords decided by install order alone:\n{}", found.join("\n"));
}

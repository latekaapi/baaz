use super::*;
use super::memory::*;
use super::shortcuts::*;

fn sections() -> Vec<SettingsSection> {
    vec![
        SettingsSection {
            id: SharedString::from("sidebar"),
            label: SharedString::from("Sidebar"),
            rows: Vec::new(),
        },
        SettingsSection {
            id: SharedString::from("appearance"),
            label: SharedString::from("Appearance"),
            rows: Vec::new(),
        },
    ]
}

/// a site's page is a Browser sub-page, titled and
/// crumbed by its host, and only a real web origin names one.
#[test]
fn site_pages_nest_under_browser() {
    let page = site_subpage("https://cam.example");
    assert_eq!(normalize_settings_target(&page, ""), page, "the target survives");
    assert_eq!(settings_parent(&page), "browser");
    assert_eq!(settings_breadcrumb(&page), ["Settings", "Browser", "cam.example"]);
    assert_eq!(settings_crumb_target(&page, 1), Some("browser"));
    assert_eq!(site_subpage_origin("browser/site:about:blank"), None, "no site, no page");
    assert_eq!(normalize_settings_target("browser/site:nonsense", ""), "general");
    let sites = baaz_browser_core::sites::SiteSettings::from_rows([
        ("https://cam.example".to_owned(), "camera".to_owned(), "allow".to_owned()),
        ("https://cam.example".to_owned(), "microphone".to_owned(), "block".to_owned()),
        ("https://cam.example".to_owned(), "zoom".to_owned(), "125".to_owned()),
    ]);
    assert_eq!(site_summary(&sites, "https://cam.example"), "Camera allowed · Microphone blocked · Zoom 125%");
}

#[test]
fn an_empty_or_unknown_section_id_opens_the_first_section() {
    let sections = sections();
    assert_eq!(settings_section_index(&sections, ""), 0);
    assert_eq!(settings_section_index(&sections, "nope"), 0);
}

#[test]
fn a_section_id_selects_its_section() {
    let sections = sections();
    assert_eq!(settings_section_index(&sections, "sidebar"), 0);
    assert_eq!(settings_section_index(&sections, "appearance"), 1);
}

/// Every Sidebar switch flips by row id, including the two auto
/// switches — and an unknown id is ignored, never a new field by
/// accident.
#[test]
fn every_sidebar_switch_flips_by_id() {
    let mut layout = Layout::default();
    // The retired chevron switch (16 Nov) is an unknown id.
    assert!(!apply_setting(&mut layout, "group_chevron", true));
    assert!(apply_setting(&mut layout, "summary_line", true));
    assert!(layout.summary_line);
    assert!(apply_setting(&mut layout, "summary_line", false));
    assert!(!layout.summary_line);
    assert!(apply_setting(&mut layout, "group_branch", true));
    assert!(layout.group_branch);
    assert!(apply_setting(&mut layout, "auto_title", false));
    assert!(!layout.auto_title);
    assert!(apply_setting(&mut layout, "auto_summary", false));
    assert!(!layout.auto_summary);
    assert!(apply_setting(&mut layout, "handoff_model_summary", false));
    assert!(!layout.handoff_model_summary);
    assert!(!apply_setting(&mut layout, "feedback_mode", true), "the retired feedback switch is no setting");
    assert!(!apply_setting(&mut layout, "nope", true));
}

/// B2a-H6: the Browser section is registered — listed after
/// Sidebar (and Notifications, task 3.5), normalised, crumbed, blurbed,
/// and home to its rows.
#[test]
fn browser_section_is_registered() {
    let ids: Vec<&str> = SETTINGS_SECTIONS.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids, ["general", "appearance", "sidebar", "notifications", "devices", "git", "browser", "desktop", "providers", "usage", "mcp", "shortcuts", "memory", "data", "archived"]);
    assert_eq!(normalize_settings_target("browser", ""), "browser");
    assert_eq!(normalize_settings_target("BROWSER", ""), "browser");
    assert_eq!(normalize_settings_target("search-engine", ""), "browser");
    assert_eq!(
        settings_breadcrumb("browser"),
        vec!["Settings".to_owned(), "Browser".to_owned()]
    );
    assert_eq!(settings_blurb("browser"), "How Baaz browses: the assistant, tabs, search, downloads.");
    assert_eq!(setting_home("search-engine"), Some("browser"));
    assert_eq!(setting_home("download-dir"), Some("browser"));
}

/// Task 8.8: Git & worktrees is a section holding the branch prefix and
/// the pull-request switch; General keeps neither (it fits the window
/// unscrolled).
#[test]
fn git_section_holds_worktrees_and_pull_requests() {
    assert_eq!(normalize_settings_target("git", ""), "git");
    assert_eq!(normalize_settings_target("archive_on_merge", ""), "git");
    assert_eq!(normalize_settings_target("branch_prefix", ""), "git");
    assert!(settings_target_known("git"));
    assert_eq!(settings_breadcrumb("git"), vec!["Settings".to_owned(), "Git & worktrees".to_owned()]);
    assert_eq!(page_title("git"), "Git & worktrees");
    let layout = Layout::default();
    let general: Vec<String> = general_settings_rows(&layout)
        .iter()
        .filter_map(|row| match row {
            SettingsRow::Switch { id, .. } => Some(id.to_string()),
            _ => None,
        })
        .collect();
    assert!(!general.contains(&"archive_on_merge".to_owned()), "the pull-request switch lives on Git & worktrees only");
}

/// Memory is a section, one group per project memory
/// folder (worktrees share their repo's), then the personal notes.
#[test]
fn memory_section_is_registered_and_lists_each_projects_notes() {
    assert_eq!(normalize_settings_target("memory", ""), "memory");
    assert_eq!(settings_breadcrumb("memory"), vec!["Settings".to_owned(), "Memory".to_owned()]);
    assert!(settings_target_known("memory"));
    // A throwaway repo's notes (the test build's redirected folder),
    // then the personal group.
    let repo = std::env::temp_dir().join(format!("baaz-settings-memory-{}", std::process::id()));
    std::fs::create_dir_all(repo.join(".git")).unwrap();
    let dir = baaz_core::memory::project_dir(&repo);
    let note = baaz_core::memory::Note { title: "Release day".into(), description: "When".into(), kind: "project".into(), body: "Thursdays.".into() };
    baaz_core::memory::save(&dir, &note).unwrap();
    let groups = memory_groups([("shop".to_owned(), repo.clone()), ("shop again".to_owned(), repo.clone())].into_iter(), &[]);
    assert_eq!(groups.len(), 2, "one group per memory folder, then Personal: {groups:?}");
    assert_eq!(groups[0].name, "shop");
    assert_eq!(groups[0].notes.len(), 1);
    assert_eq!(groups[0].notes[0].title, "Release day");
    assert_eq!(groups[0].notes[0].kind, "project");
    assert!(!groups[0].notes[0].date.is_empty());
    assert_eq!(groups[1].name, "Personal");
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_dir_all(&repo);
}

/// Task 8.8: Data is a section — the folder, Export and both
/// histories' Clear… — reached by its row ids too.
#[test]
fn data_section_is_registered() {
    assert_eq!(normalize_settings_target("data", ""), "data");
    for id in ["data-folder", "export-data", "clear-browsing-history", "clear-prompt-history"] {
        assert_eq!(normalize_settings_target(id, ""), "data", "{id}");
    }
    assert_eq!(settings_breadcrumb("data"), vec!["Settings".to_owned(), "Data".to_owned()]);
    assert!(settings_target_known("data"));
}

/// Task 3.5: Notifications is a section (after Sidebar), its switches
/// open it, each changes only its own preference, and an old layout
/// reads every event on, the badge on, no sound.
#[test]
fn notifications_section_and_switches() {
    assert_eq!(normalize_settings_target("notifications", ""), "notifications");
    assert_eq!(normalize_settings_target("notify_sound", ""), "notifications");
    assert!(settings_target_known("notifications"));
    assert_eq!(settings_breadcrumb("notifications"), vec!["Settings".to_owned(), "Notifications".to_owned()]);
    let mut layout = Layout::default();
    assert_eq!(layout.notify_prefs(), crate::attention::NotifyPrefs::default());
    let old: Layout = serde_json::from_str("{}").unwrap();
    assert_eq!(old.notify_prefs(), crate::attention::NotifyPrefs::default());
    assert!(apply_setting(&mut layout, "notify_sound", true));
    assert!(apply_setting(&mut layout, "notify_done", false));
    let prefs = layout.notify_prefs();
    assert!(prefs.sound && !prefs.done && prefs.needs_you && prefs.failed && prefs.badge);
    let text = serde_json::to_string(&layout).unwrap();
    let back: Layout = serde_json::from_str(&text).unwrap();
    assert_eq!(back.notify_prefs(), prefs, "the switches persist");
}

/// Task 2.9: Appearance is registered after General — normalised,
/// crumbed, blurbed, and home to the theme and the summary line, which
/// left Sidebar (one control, one place).
#[test]
fn appearance_section_is_registered() {
    assert_eq!(normalize_settings_target("appearance", ""), "appearance");
    assert_eq!(normalize_settings_target("theme", ""), "appearance");
    assert_eq!(normalize_settings_target("summary_line", ""), "appearance");
    assert!(settings_target_known("appearance"));
    assert_eq!(settings_breadcrumb("appearance"), vec!["Settings".to_owned(), "Appearance".to_owned()]);
    assert_eq!(settings_blurb("appearance"), "How Baaz looks. Changes apply live.");
    let layout = Layout::default();
    let sidebar: Vec<String> = sidebar_settings_rows(&layout)
        .iter()
        .filter_map(|row| match row {
            SettingsRow::Switch { id, .. } => Some(id.to_string()),
            _ => None,
        })
        .collect();
    assert!(!sidebar.contains(&"summary_line".to_owned()), "the summary line lives on Appearance only");
}

/// A row id round-trips to the action and context the handler writes
/// with — and a corrupt id parses to nothing, which the handler ignores.
#[test]
fn a_shortcut_row_id_round_trips_action_and_context() {
    assert_eq!(
        parse_shortcut_row_id(&shortcut_row_id("NewSession", Some("AuiRoot"))),
        Some(("NewSession".to_string(), Some("AuiRoot".to_string())))
    );
    assert_eq!(
        parse_shortcut_row_id(&shortcut_row_id("OpenSettings", None)),
        Some(("OpenSettings".to_string(), None))
    );
    assert_eq!(parse_shortcut_row_id("no-separator"), None);
    assert_eq!(parse_shortcut_row_id("\u{1f}AuiRoot"), None);
}

/// Holds [`crate::store::test_env_lock`] while a test points
/// `BAAZ_STATE_DIR` at a fresh temp dir, restoring both after: the
/// variables are process-global, so two such tests at once would read
/// each other's state.
struct ShortcutEnv {
    _guard: std::sync::MutexGuard<'static, ()>,
    state_dir: Option<std::ffi::OsString>,
    deterministic: Option<std::ffi::OsString>,
}

impl ShortcutEnv {
    fn hold(name: &str) -> (Self, std::path::PathBuf) {
        let env = Self {
            _guard: crate::store::test_env_lock(),
            state_dir: std::env::var_os("BAAZ_STATE_DIR"),
            deterministic: std::env::var_os("BAAZ_DETERMINISTIC"),
        };
        std::env::remove_var("BAAZ_DETERMINISTIC");
        let dir = std::env::temp_dir().join(format!("baaz-shortcuts-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("shortcuts test state dir");
        std::env::set_var("BAAZ_STATE_DIR", &dir);
        (env, dir)
    }
}

impl Drop for ShortcutEnv {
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

/// One [`SettingsRow::Shortcut`] per live binding, carrying its label:
/// the section lists every default binding, under a heading per
/// category, plus one final Reserved group folding the terminal's
/// taken keys into a single note row.
#[test]
fn the_shortcuts_section_lists_every_default_binding_with_its_label() {
    let (_env, _dir) = ShortcutEnv::hold("section");
    let bindings = crate::keymap::effective_bindings();
    assert!(!bindings.is_empty(), "the defaults list something");
    let section = shortcuts_section(&bindings, None, &std::collections::HashMap::new());
    assert_eq!(section.id.as_ref(), "shortcuts");
    let mut shortcuts = Vec::new();
    let mut headings = Vec::new();
    let mut notes = Vec::new();
    for row in &section.rows {
        match row {
            SettingsRow::Shortcut { id, label, keystroke, .. } => {
                shortcuts.push((id.to_string(), label.to_string(), keystroke.clone()));
            }
            SettingsRow::Heading { text } => headings.push(text.to_string()),
            SettingsRow::Note { text } => notes.push(text.to_string()),
            SettingsRow::Switch { .. } => {
                panic!("the Shortcuts section holds no switches");
            }
        }
    }
    assert_eq!(
        shortcuts.len(),
        bindings.len(),
        "one row per live binding, no more and no fewer"
    );
    for binding in &bindings {
        let id = shortcut_row_id(&binding.action, binding.context.as_deref());
        let (_, label, keystroke) = shortcuts
            .iter()
            .find(|(row_id, _, _)| row_id == &id)
            .unwrap_or_else(|| panic!("no row for {} in {:?}", binding.action, shortcuts));
        assert_eq!(label, &binding.label, "the row carries the binding's label");
        assert_eq!(
            keystroke.as_deref(),
            Some(keystroke_glyphs(&binding.keystroke).as_str()),
            "the row shows the live keystroke as keycaps"
        );
    }
    let mut categories: Vec<&str> = Vec::new();
    for binding in &bindings {
        if !categories.contains(&binding.category.as_str()) {
            categories.push(binding.category.as_str());
        }
    }
    let mut expected: Vec<String> = categories.iter().map(|item| item.to_string()).collect();
    expected.push("Reserved".to_owned());
    assert_eq!(headings, expected, "one heading per category, then the Reserved group, last");
    // The Reserved group is exactly one note row naming every taken key.
    assert_eq!(notes.len(), 1, "the terminal's keys fold into a single row");
    let taken = terminal_taken_keys();
    assert!(!taken.is_empty(), "the keymap holds terminal-taken keys");
    for key in &taken {
        assert!(
            notes[0].contains(&keystroke_glyphs(key)),
            "the Reserved row names {key}"
        );
    }
    assert_eq!(
        notes[0].match_indices("Terminal takes the key").count(),
        1,
        "listed ONCE, never once per key"
    );
}

/// Reserved rows are read-only with their reason as detail; an
/// off-global row names its context; a global row has no detail; exactly
/// one recording row arms.
#[test]
fn shortcut_rows_mark_recording_reserved_and_context() {
    let (_env, _dir) = ShortcutEnv::hold("rows");
    let bindings = crate::keymap::effective_bindings();
    let recording = shortcut_row_id("NewSession", Some("AuiRoot"));
    let section = shortcuts_section(&bindings, Some(&recording), &std::collections::HashMap::new());
    let mut saw_recording = 0;
    for row in &section.rows {
        if let SettingsRow::Shortcut { id, detail, recording: armed, editable, .. } = row {
            if *armed {
                saw_recording += 1;
                assert_eq!(id.as_ref(), recording, "only the named row arms");
            }
            let parsed = parse_shortcut_row_id(id).expect("every row id parses");
            let binding = bindings
                .iter()
                .find(|binding| {
                    binding.action == parsed.0 && binding.context == parsed.1
                })
                .expect("every row names a live binding");
            assert_eq!(*editable, binding.editable);
            if !binding.editable {
                let reason = binding.reserved_reason.clone().expect("a reserved row says why");
                assert_eq!(detail.as_deref(), Some(reason.as_str()), "reserved detail is the reason");
            } else if binding.action == "OpenSettings" {
                assert_eq!(detail, &None, "a global row has no detail");
            } else if binding.action == "NewSession" {
                assert_eq!(detail, &None, "the root context is global and says nothing");
            } else if let Some(context) = binding.context.as_deref() {
                assert_eq!(detail.as_deref(), context_label(context), "contexts read as words");
            }
        }
    }
    assert_eq!(saw_recording, 1, "exactly one row arms at a time");
    let reserved = bindings.iter().find(|binding| !binding.editable).expect("a default is reserved");
    assert!(!reserved.reserved_reason.clone().unwrap_or_default().is_empty());
}

/// A refusal hangs on the row's detail, over whatever it showed before.
#[test]
fn a_shortcut_error_becomes_the_row_detail() {
    let (_env, _dir) = ShortcutEnv::hold("error");
    let bindings = crate::keymap::effective_bindings();
    let id = shortcut_row_id("NewSession", Some("AuiRoot"));
    let mut errors = std::collections::HashMap::new();
    errors.insert(id.clone(), "cmd-q is reserved".to_string());
    let section = shortcuts_section(&bindings, None, &errors);
    let detail = section.rows.iter().find_map(|row| match row {
        SettingsRow::Shortcut { id: row_id, detail, .. } if row_id.as_ref() == id => detail.clone(),
        _ => None,
    });
    assert_eq!(detail.as_deref(), Some("cmd-q is reserved"));
}

/// Off means no model call ever for that feature: the flipped layout
/// straight into both pure decisions.
#[test]
fn a_switch_off_blocks_its_model_call() {
    let mut layout = Layout::default();
    apply_setting(&mut layout, "auto_title", false);
    assert!(!crate::titles::should_title(layout.auto_title, true, None, 0, false));
    apply_setting(&mut layout, "auto_summary", false);
    assert!(!crate::byline::should_rewrite(
        layout.auto_summary,
        false,
        true,
        (None, None),
        (Some("fix it"), None),
        None,
        std::time::Instant::now(),
    ));
}

#[test]
fn keystrokes_read_as_keycaps() {
    // macOS order: control, option, shift, command.
    assert_eq!(keystroke_glyphs("cmd-shift-o"), "\u{21e7}\u{2318}O");
    assert_eq!(keystroke_glyphs("ctrl-c"), "\u{2303}C");
    assert_eq!(keystroke_glyphs("cmd-,"), "\u{2318},");
    assert_eq!(keystroke_glyphs("cmd--"), "\u{2318}-");
    assert_eq!(keystroke_glyphs("enter"), "\u{21a9}");
    assert_eq!(keystroke_glyphs("cmd-k cmd-s"), "\u{2318}K \u{2318}S");
}

#[test]
fn contexts_read_as_words_and_the_global_one_is_silent() {
    assert_eq!(context_label("AuiRoot"), None);
    assert_eq!(context_label("AuiMenu > Input"), Some("In the palette"));
    assert_eq!(context_label("BaazComposer && menu"), Some("In the composer, while a menu is open"));
    assert_eq!(context_label("BaazRename"), Some("While renaming"));
    assert_eq!(context_label("SomethingNew"), None);
}

/// Deep links land on the right page: bare sections, `providers/<wire>`
/// sub-pages, empty (last-visited, else General) and unknown (General).
/// Step verbs stay idempotent — open, never toggle — so parsing twice
/// agrees with parsing once.
#[test]
fn settings_targets_normalize_to_pages() {
    assert_eq!(normalize_settings_target("general", ""), "general");
    assert_eq!(normalize_settings_target("sidebar", ""), "sidebar");
    assert_eq!(normalize_settings_target("providers", ""), "providers");
    assert_eq!(normalize_settings_target("shortcuts", ""), "shortcuts");
    assert_eq!(normalize_settings_target("archived", ""), "archived");
    assert_eq!(normalize_settings_target("providers/codex", ""), "providers/codex");
    assert_eq!(normalize_settings_target("providers/claude-code", ""), "providers/claude-code");
    assert_eq!(normalize_settings_target("providers/muse", ""), "providers/muse");
    assert_eq!(normalize_settings_target("", ""), "general");
    assert_eq!(normalize_settings_target("", "shortcuts"), "shortcuts");
    assert_eq!(normalize_settings_target("nope", ""), "general");
    assert_eq!(normalize_settings_target("providers/nope", ""), "general");
    // A row id opens its home page.
    assert_eq!(normalize_settings_target("auto_title", ""), "general");
    assert_eq!(normalize_settings_target("summary_line", ""), "appearance");
    assert_eq!(normalize_settings_target("fold_finished_turns", ""), "general");
    assert_eq!(normalize_settings_target("provider-enabled:codex", ""), "providers");
    assert_eq!(normalize_settings_target("use-own-mcp:codex", ""), "mcp");
    assert_eq!(normalize_settings_target("shortcut:NewSession", ""), "shortcuts");
    assert_eq!(normalize_settings_target("archived:s-1", ""), "archived");
    // Idempotent: normalizing the normalized target is a fixed point.
    for target in ["general", "providers/codex", "archived"] {
        assert_eq!(normalize_settings_target(target, ""), target);
    }
}

/// Sub-pages select Providers in the section list and extend the
/// breadcrumb; top-level pages crumb themselves.
#[test]
fn sub_pages_nest_under_providers() {
    assert_eq!(settings_parent("providers/codex"), "providers");
    assert_eq!(settings_parent("providers"), "providers");
    assert_eq!(settings_parent("general"), "general");
    assert_eq!(
        settings_breadcrumb("providers/codex"),
        vec!["Settings".to_owned(), "Providers".to_owned(), "Codex".to_owned()]
    );
    assert_eq!(
        settings_breadcrumb("general"),
        vec!["Settings".to_owned(), "General".to_owned()]
    );
    assert!(is_provider_subpage("providers/muse"));
    assert!(!is_provider_subpage("providers"));
}
/// Every crumb but the page's own opens its page (owner, 2026-10-29).
#[test]
fn breadcrumbs_link_to_their_pages() {
    assert_eq!(settings_crumb_target("providers/codex", 0), Some("general"));
    assert_eq!(settings_crumb_target("providers/codex", 1), Some("providers"));
    assert_eq!(settings_crumb_target("providers/codex", 2), None, "the page itself is no link");
    assert_eq!(settings_crumb_target("browser", 0), Some("general"));
    assert_eq!(settings_crumb_target("browser", 1), None);
}


/// Every setting id the pages render lives on exactly one page: the
/// row models themselves are enumerated — General and Sidebar from
/// the switch builders the sections render, Providers from the
/// section's own rows, each provider sub-page from its card, MCP from
/// each opt-in switch, Shortcuts from the live keymap rows, Archived from
/// its link spelling — and each id must both sit on exactly one page
/// and agree with [`setting_home`]. Unknown ids name no page.
#[test]
fn every_rendered_setting_id_has_exactly_one_page() {
    use crate::providers::ProviderId;
    let (_env, _dir) = ShortcutEnv::hold("coverage");
    let layout = Layout::default();
    let switch_ids = |rows: &[SettingsRow]| {
        rows.iter()
            .filter_map(|row| match row {
                SettingsRow::Switch { id, .. } => Some(id.to_string()),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    // Page id → the setting ids that page renders.
    let mut pages: Vec<(String, Vec<String>)> = vec![
        ("general".to_owned(), switch_ids(&general_settings_rows(&layout))),
        ("appearance".to_owned(), switch_ids(&appearance_settings_rows(&layout))),
        ("sidebar".to_owned(), switch_ids(&sidebar_settings_rows(&layout))),
        ("git".to_owned(), switch_ids(&git_settings_rows(&layout))),
        ("providers".to_owned(), switch_ids(&crate::settings_providers::providers_section().rows)),
        (
            "mcp".to_owned(),
            crate::settings_providers::own_mcp_providers().iter().map(|id| format!("use-own-mcp:{}", id.as_str())).collect(),
        ),
        ("archived".to_owned(), vec!["archived:s-1".to_owned()]),
    ];
    for provider in ProviderId::all() {
        let wire = provider.as_str();
        pages.push((format!("providers/{wire}"), vec![format!("provider-card:{wire}")]));
    }
    let bindings = crate::keymap::effective_bindings();
    assert!(!bindings.is_empty(), "the defaults list something");
    let shortcuts = shortcuts_section(&bindings, None, &std::collections::HashMap::new());
    let mut shortcut_ids = Vec::new();
    for row in &shortcuts.rows {
        if let SettingsRow::Shortcut { id, .. } = row {
            shortcut_ids.push(id.to_string());
        }
    }
    assert_eq!(
        shortcut_ids.len(),
        bindings.len(),
        "one rendered row per live binding"
    );
    pages.push(("shortcuts".to_owned(), shortcut_ids));
    // The deep-link spellings open their home page too.
    let links = [
        ("shortcut:NewSession", "shortcuts"),
        ("provider-enabled:codex", "providers"),
        ("use-own-mcp:codex", "mcp"),
        ("auto_title", "general"),
        ("theme", "appearance"),
    ];
    for (id, home) in links {
        assert_eq!(setting_home(id), Some(home), "the link home of {id}");
    }
    // Every rendered id sits on exactly one page and agrees with
    // `setting_home` (sub-pages report the `providers/*` family).
    let mut seen: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
    for (page, ids) in &pages {
        assert!(!ids.is_empty(), "{page} renders no setting ids");
        for id in ids {
            seen.entry(id.clone()).or_default().push(page.clone());
        }
    }
    for (id, homes) in &seen {
        assert_eq!(homes.len(), 1, "{id} renders on {homes:?}, want exactly one page");
        let page = &homes[0];
        let expected = if page.starts_with("providers/") { "providers/*" } else { page.as_str() };
        assert_eq!(setting_home(id), Some(expected), "the home of {id}");
    }
    // The layout switches are all covered, and unknown ids name no
    // page.
    for id in [
        "check_updates",
        "auto_title",
        "auto_summary",
        "handoff_model_summary",
        "fold_finished_turns",
        "archive_on_merge",
        "summary_line",
        "group_branch",
    ] {
        assert!(seen.contains_key(id), "{id} renders somewhere");
    }
    assert_eq!(setting_home("nope"), None);
}

/// Escape order: recording → search → sub-page up → close+restore.
#[test]
fn settings_escape_cancels_search_and_climbs_before_closing() {
    assert_eq!(settings_escape(true, true, "providers/codex"), SettingsEscape::CancelRecording);
    assert_eq!(settings_escape(false, true, "providers/codex"), SettingsEscape::ClearSearch);
    assert_eq!(settings_escape(false, true, "shortcuts"), SettingsEscape::ClearSearch);
    assert_eq!(
        settings_escape(false, false, "providers/codex"),
        SettingsEscape::UpToProviders
    );
    assert_eq!(settings_escape(false, false, "providers"), SettingsEscape::Close);
    assert_eq!(settings_escape(false, false, "general"), SettingsEscape::Close);
}

/// Opening saves the session and closing restores it; reopening an
/// open page never toggles it shut; ⌘, reopens the last-visited
/// section. Navigation exits own nothing to restore.
#[test]
fn opening_settings_then_closing_restores_the_session() {
    let mut page = SettingsPageState::default();
    page.open("", Some("s-1".to_owned()));
    assert!(page.open);
    assert_eq!(page.section, "general");
    assert_eq!(page.saved_active.as_deref(), Some("s-1"));
    // Idempotent: a second open retargets without toggling or
    // dropping the saved session.
    page.open("providers/codex", Some("s-2".to_owned()));
    assert!(page.open);
    assert_eq!(page.section, "providers/codex");
    assert_eq!(page.saved_active.as_deref(), Some("s-1"));
    // Sub-page up, then close restores.
    page.section = "providers".to_owned();
    assert_eq!(page.close().as_deref(), Some("s-1"));
    assert!(!page.open);
    // ⌘, reopens the last-visited section.
    page.open("", None);
    assert_eq!(page.section, "providers");
    // Navigation exits without a restore.
    page.open("general", Some("s-9".to_owned()));
    page.exit_for_navigation();
    assert!(!page.open);
    assert_eq!(page.saved_active, None);
}

/// Restore defaults shows only when the live rows differ from the
/// shipped table.
#[test]
fn restore_defaults_shows_only_when_something_differs() {
    let (_env, _dir) = ShortcutEnv::hold("differ");
    let bindings = crate::keymap::effective_bindings();
    assert!(!shortcuts_differ_from_defaults(&bindings));
    let mut changed = bindings.clone();
    changed.pop();
    assert!(shortcuts_differ_from_defaults(&changed));
}


#[test]
fn automatic_naming_discloses_the_limit_and_each_provider_model() {
    let detail = general_settings_rows(&Layout::default()).into_iter().find_map(|row| match row {
        SettingsRow::Switch { id, detail, .. } if id.as_ref() == "auto_title" => detail,
        _ => None,
    }).expect("automatic naming description");
    assert!(detail.to_lowercase().contains("up to two short calls"), "wrong call limit: {detail}");
    assert!(!detail.contains("cheapest"), "prices are not available for every model");
    assert_eq!(crate::utility::CLAUDE_UTILITY_MODEL, "haiku");
    assert_eq!(provider_muse::oneshot::UTILITY_MODEL_ID, "muse-spark-1.3");
    // Each on its own page only (rule 14).
    for (provider, words) in [
        (ProviderId::ClaudeCode, "Haiku"),
        (ProviderId::Codex, "at low effort"),
        (ProviderId::Muse, "Spark 1.3"),
        (ProviderId::Acp, "Not written"),
    ] {
        assert!(!detail.contains(provider.label()), "General names {}: {detail}", provider.label());
        assert!(general::naming_model(provider).contains(words), "{}", general::naming_model(provider));
    }
}

/// docs/99 cu: Desktop is a section after Browser, listed only from
/// macOS 15 (its tools need it).
#[test]
fn desktop_section_is_registered_from_macos_15_only() {
    assert!(SETTINGS_SECTIONS.iter().any(|(id, label)| *id == "desktop" && *label == "Desktop"));
    assert_eq!(settings_breadcrumb("desktop"), vec!["Settings".to_owned(), "Desktop".to_owned()]);
    assert!(settings_blurb("desktop").contains("macOS must allow"));
    assert!(!section_shown_on("desktop", Some(14)));
    assert!(section_shown_on("desktop", Some(15)) && section_shown_on("desktop", Some(26)));
    assert!(!section_shown_on("desktop", None));
    assert!(section_shown_on("browser", Some(14)), "only Desktop is gated");
}

/// The scripted Take a test capture presses only what the page offers:
/// the button while the capture row asks for it, never while one runs,
/// after it is done, or before the first check answered.
#[test]
fn a_test_capture_is_offered_only_while_its_button_shows() {
    use crate::terminal::service::{Checked, Setup, SetupView};
    use desktop::test_capture_offered;
    let checked = |capture_consented, test_captured| Some(Ok(Checked {
        setup: Setup { accessibility: true, screen_recording: true, capture_consented },
        own_screen_recording: true,
        test_captured,
    }));
    assert!(!test_capture_offered(&SetupView::default()), "not checked yet");
    assert!(test_capture_offered(&SetupView { checked: checked(false, false), ..SetupView::default() }));
    assert!(!test_capture_offered(&SetupView { checked: checked(false, false), capturing: true, ..SetupView::default() }), "one is running");
    assert!(!test_capture_offered(&SetupView { checked: checked(false, true), ..SetupView::default() }), "done by an earlier capture");
    assert!(!test_capture_offered(&SetupView { checked: checked(true, false), ..SetupView::default() }), "done by macOS's record");
}

/// docs/99 cu: the three checks read from scripted statuses: a missing
/// grant opens System Settings, a grant that needs a relaunch offers it,
/// and only the capture row raises macOS's alert, from its own button.
#[test]
fn the_desktop_page_shows_three_checks() {
    use crate::terminal::service::{Checked, Setup, SetupView};
    use desktop::{desktop_rows, DesktopButton};
    let view = |accessibility, screen_recording, capture_consented, own| SetupView {
        checked: Some(Ok(Checked { setup: Setup { accessibility, screen_recording, capture_consented }, own_screen_recording: own, test_captured: false })),
        ..SetupView::default()
    };
    let shown = |view: &SetupView| desktop_rows(view).into_iter().map(|row| (row.title, row.status, row.button)).collect::<Vec<_>>();

    let checking = shown(&SetupView::default());
    assert!(checking.iter().all(|(_, status, button)| status == "Checking…" && button.is_none()), "{checking:?}");

    assert_eq!(
        shown(&view(false, false, false, false)),
        [
            ("Accessibility", "Not allowed".to_owned(), Some(DesktopButton::OpenPrivacy("Privacy_Accessibility"))),
            ("Screen Recording", "Not allowed".to_owned(), Some(DesktopButton::OpenPrivacy("Privacy_ScreenCapture"))),
            ("Test capture", "Not taken yet".to_owned(), Some(DesktopButton::TestCapture { busy: false })),
        ]
    );
    let relaunch = shown(&view(true, true, false, false));
    assert_eq!(relaunch[1], ("Screen Recording", "Needs a relaunch".to_owned(), Some(DesktopButton::Relaunch)));
    assert_eq!(
        shown(&view(true, true, true, true)),
        [
            ("Accessibility", "Allowed".to_owned(), None),
            ("Screen Recording", "Allowed".to_owned(), None),
            ("Test capture", "Done".to_owned(), None),
        ]
    );
    let failed = SetupView { capture: Some(Err("Baaz has no window to capture".into())), capturing: false, ..view(true, true, false, true) };
    assert_eq!(shown(&failed)[2].1, "Didn't work: Baaz has no window to capture");
    let busy = SetupView { capturing: true, ..view(true, true, false, true) };
    assert_eq!(shown(&busy)[2].2, Some(DesktopButton::TestCapture { busy: true }));
    let broken = SetupView { checked: Some(Err("the desktop driver gave no answer".into())), ..SetupView::default() };
    assert!(shown(&broken).iter().all(|(_, status, _)| status == "Couldn't check: the desktop driver gave no answer"));
}

/// When computer use is off this run, the page says why and gives the
/// one command that fixes it, in place of the three checks; with no fix,
/// only why.
#[test]
fn an_app_agents_could_change_turns_the_desktop_page_into_its_fix() {
    use crate::terminal::service::{DesktopOffView, SetupView};
    use desktop::{desktop_rows, DesktopButton};
    let shown = |view: &SetupView| desktop_rows(view).into_iter().map(|row| (row.id, row.status, row.button)).collect::<Vec<_>>();
    let app = std::path::PathBuf::from("/Users/Shared/Baaz.app");
    let off: DesktopOffView = provider_runtime::helper_seal::DesktopOff::Changeable { path: app.clone(), app }.into();
    let view = SetupView { off: Some(off), checked: Some(Err("unused".into())), ..SetupView::default() };
    assert_eq!(
        shown(&view),
        vec![(
            "desktop-off",
            "Computer use needs Baaz installed where agents can't change it. Run this in Terminal, then open Baaz from /Applications: sudo ditto \"/Users/Shared/Baaz.app\" /Applications/Baaz.app && sudo chown -R root:wheel /Applications/Baaz.app".to_owned(),
            Some(DesktopButton::CopyFix)
        )]
    );
    let altered: DesktopOffView = provider_runtime::helper_seal::DesktopOff::Altered("Baaz Helper (GPU).app".into()).into();
    let view = SetupView { off: Some(altered), ..SetupView::default() };
    assert_eq!(shown(&view), vec![("desktop-off", "Computer use is off: part of Baaz's app (Baaz Helper (GPU).app) is not the one Baaz was signed with. Reinstall Baaz.".to_owned(), None)]);
}

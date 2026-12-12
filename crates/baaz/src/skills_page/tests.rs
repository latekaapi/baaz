
/// The CLI's own row and the folder's row are one skill when they
/// are one file.
#[test]
fn the_clis_listed_paths_are_the_folders() {
    use std::path::Path;
    assert_eq!(super::listed_path("$HOME/.agents/skills/a/SKILL.md", "/h", "/r"), Path::new("/h/.agents/skills/a/SKILL.md"));
    assert_eq!(super::listed_path(".claude/skills/b/SKILL.md", "/h", "/r"), Path::new("/r/.claude/skills/b/SKILL.md"));
    assert_eq!(super::listed_path("/x/SKILL.md", "/h", "/r"), Path::new("/x/SKILL.md"));
}

/// ,.
#[test]
fn skills_are_offered_with_any_provider_and_the_managed_part_with_its_own() {
    use crate::provider_status::{Installed, ProviderStatus};
    use crate::providers::ProviderId;
    let with = |id: ProviderId, installed: Installed, enabled: bool| {
        let mut status = ProviderStatus::checking(id);
        status.installed = installed;
        status.enabled = enabled;
        status
    };
    let yes = || Installed::Yes { version: "1".into(), path: "/x".into() };
    assert!(super::skills_set_up(&[with(ProviderId::Muse, yes(), true)]));
    assert!(!super::skills_set_up(&[with(ProviderId::Muse, yes(), false)]), "switched off");
    assert!(!super::skills_set_up(&[with(ProviderId::Muse, Installed::No, true)]), "not installed");
    assert!(!super::skills_set_up(&[with(ProviderId::Muse, Installed::Unknown, true)]), "not probed yet");
    // Skill folders reach every agent, so any provider offers the
    // page; the managed provider's part stands only where it is.
    let without = [with(ProviderId::Codex, yes(), true), with(ProviderId::Muse, Installed::No, true)];
    assert!(super::skills_set_up(&without) && super::managed_is_missing(&without));
    assert!(super::managed_is_missing(&[with(ProviderId::Muse, yes(), false)]), "switched off");
    assert!(!super::managed_is_missing(&[with(ProviderId::Muse, Installed::Unknown, true)]), "not probed yet");
    assert!(!super::managed_is_missing(&[with(ProviderId::Muse, yes(), true)]));
}
use super::*;

/// Drawing the page reads no skill folder and no switch file: what it
/// shows is the state its last re-list (opening, a project switch, the
/// window's focus, a change Baaz made) loaded off the UI thread.
/// Settings draws over the Skills page, so opening Skills from there
/// (`/skills`, an agent's skill link, the `skills:` step) leaves Settings:
/// J10, 13 Dec — the step opened the page behind it in every run since
/// stage 0 and the shot showed Data.
#[gpui::test]
fn opening_skills_from_settings_leaves_settings(cx: &mut gpui::TestAppContext) {
    let state = crate::test_support::hermetic_state("skills-from-settings");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = crate::test_support::boot_harness(vc, &state.2);
    vc.update(|_, cx| cx.set_global(SkillsOffered { offered: true, managed_missing: true }));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("data", cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).settings_open(cx)), "Settings is up");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_skills(cx)));
    vc.run_until_parked();
    vc.update(|_, cx| {
        assert!(!baaz.read(cx).settings_open(cx), "Settings gave way");
        assert!(baaz.read(cx).skills_open(cx), "the Skills page shows");
    });
}

#[gpui::test]
fn drawing_the_page_reads_no_skill_folder(cx: &mut gpui::TestAppContext) {
    let state = crate::test_support::hermetic_state("skills-draw-no-scan");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = crate::test_support::boot_harness(vc, &state.2);
    vc.update(|_, cx| cx.set_global(SkillsOffered { offered: true, managed_missing: true }));
    let before = crate::skill_folders::disk_reads_here();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_skills(cx)));
    assert_eq!(crate::skill_folders::disk_reads_here(), before, "open only scheduled discovery");
    let executor = vc.executor().clone();
    while executor.dispatcher().as_test().unwrap().tick(true) {}
    assert!(crate::skill_folders::disk_reads_here() >= before + 2, "background tasks read the folders and switches before the foreground ran");
    vc.run_until_parked();
    let page = vc.update(|_, cx| baaz.read(cx).skills_page.clone());
    // Exercise both a switch with a filesystem key and the managed Project
    // heading. Keep the focus steady so this frame never starts a CLI.
    vc.update(|window, cx| {
        cx.set_global(SkillsOffered { offered: true, managed_missing: false });
        page.update(cx, |page, _| {
            page.program = "/fixture/unavailable-managed-cli".into();
            page.catalog = catalog();
            page.window_focused = window.is_window_active();
            page.folders.0.push(test_folder_skill());
        });
    });
    for _ in 0..2 {
        let reads = vc.update(|window, cx| {
            page.update(cx, |page, cx| {
                let before = crate::skill_folders::disk_reads_here();
                let _ = page.render_page(window, cx);
                crate::skill_folders::disk_reads_here() - before
            })
        });
        assert_eq!(reads, 0, "a frame of the page read nothing from disk");
        vc.run_until_parked();
    }
    crate::test_support::restore_state(state);
}

#[gpui::test]
fn skills_step_keeps_its_catalog_and_detail_on_first_render(cx: &mut gpui::TestAppContext) {
    let state = crate::test_support::hermetic_state("skills-step-render");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = crate::test_support::boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        cx.set_global(SkillsOffered { offered: true, managed_missing: true });
        let page = baaz.read(cx).skills_page.clone();
        page.update(cx, |page, cx| {
            page.facts.root = "/fixture/another-project".into();
            page.step_skills("page", window, cx).unwrap();
            assert!(page.detail_body.is_some(), "the fixture loaded its preview");
            let rows = page.catalog.rows.len();
            let _ = page.render_page(window, cx);
            assert_eq!(page.catalog.rows.len(), rows, "the first frame wiped the fixture");
            assert!(page.selected.is_some() && page.detail_body.is_some());
        });
    });
    crate::test_support::restore_state(state);
}

fn test_folder_skill() -> baaz_core::skill_catalog::CatalogSkill {
    baaz_core::skill_catalog::CatalogSkill {
        name: "review".into(), description: None,
        path: "/fixture/project-a/.agents/skills/review/SKILL.md".into(),
        source: baaz_core::skill_catalog::Source::RepoAgents,
    }
}

#[gpui::test]
fn changing_project_removes_old_folder_switches_before_scanning(cx: &mut gpui::TestAppContext) {
    let state = crate::test_support::hermetic_state("skills-project-change");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = crate::test_support::boot_harness(vc, &state.2);
    vc.update(|_, cx| {
        cx.set_global(SkillsOffered { offered: true, managed_missing: true });
        let page = baaz.read(cx).skills_page.clone();
        page.update(cx, |page, cx| {
            page.folders.0.push(test_folder_skill());
            page.facts.root = "/fixture/project-b".into();
            page.open_skills(cx);
            assert!(page.folders.0.is_empty(), "the previous project's switches still have active paths");
        });
    });
    vc.run_until_parked();
    crate::test_support::restore_state(state);
}

fn catalog() -> SkillsCatalog {
    skills::build_catalog(
        "/root",
        serde_json::json!({
            "skills": [
                {"id": "git", "name": "git", "scope": "project", "activation": "on",
                 "context_cost": {"startup_estimated_tokens": 100}},
                {"id": "decoction", "name": "decoction", "scope": "project", "activation": "on",
                 "context_cost": {"startup_estimated_tokens": 50}},
                {"id": "mine", "name": "mine", "scope": "user", "activation": "off",
                 "context_cost": {"startup_estimated_tokens": 200}},
                {"id": "bundled:plan", "name": "plan", "scope": "bundled", "activation": "on",
                 "context_cost": {"startup_estimated_tokens": 300}}
            ],
            "diagnostics": [
                {"code": "skill-shadowed",
                 "message": "skill `decoction` skipped because a higher-priority source defines the same id",
                 "scope": "user", "path": "$HOME/.claude/skills/decoction/SKILL.md"}
            ]
        }),
    )
}

#[test]
fn filters_count_every_section() {
    let counts = filter_counts(&catalog());
    assert_eq!(counts, [4, 2, 1, 0, 1]);
}

#[test]
fn visible_rows_group_losers_with_their_section() {
    let rows = visible_rows(&catalog(), SkillsFilter::All, false, "");
    // Project's two live rows, then Personal's off row and its loser,
    // then Built-in's row.
    assert_eq!(rows.len(), 5);
    assert!(matches!(rows[3], VisibleRow::Overridden(_)));
    let personal = visible_rows(&catalog(), SkillsFilter::Personal, false, "");
    assert_eq!(personal.len(), 2);
}

#[test]
fn hide_off_drops_off_rows_and_losers() {
    let rows = visible_rows(&catalog(), SkillsFilter::All, true, "");
    assert_eq!(rows.len(), 3);
    assert!(rows.iter().all(|row| matches!(row, VisibleRow::Live(_))));
}

#[test]
fn search_reaches_descriptions_and_loser_names() {
    assert_eq!(visible_rows(&catalog(), SkillsFilter::All, false, "git").len(), 1);
    assert_eq!(visible_rows(&catalog(), SkillsFilter::All, false, "decoction").len(), 2);
    assert!(visible_rows(&catalog(), SkillsFilter::All, false, "zzz").is_empty());
}

#[test]
fn the_winner_names_its_loser() {
    let catalog = catalog();
    let loser = &catalog.overridden[0];
    assert_eq!(loser.by_scope, "project");
    assert_eq!(loser.chip(), "Overridden by this project's decoction");
}

#[test]
fn fixtures_load_without_a_cli() {
    let page = fixture_catalog("page");
    assert_eq!(page.rows.len(), 23);
    assert_eq!(page.overridden.len(), 1);
    assert!(page.errors.is_empty());
    let empty = fixture_catalog("empty");
    assert!(empty.section_rows(ScopeSection::Project).is_empty());
}

/// docs/90 4.5: skills already here are counted, not hidden
/// behind "none".
#[test]
fn the_import_trail_says_what_is_new_and_what_is_already_here() {
    assert_eq!(import_trail((0, 4)), "4 already here");
    assert_eq!(import_trail((2, 3)), "2 new · 3 already here");
    assert_eq!(import_trail((1, 0)), "1 new");
    assert_eq!(import_trail((0, 0)), "none found");
}

#[test]
fn plugin_paths_name_their_plugin() {
    assert_eq!(plugin_name("plugin://threejs/skills/threejs/SKILL.md"), Some("threejs"));
    assert_eq!(plugin_name("bundled://x/SKILL.md"), None);
}

#[test]
fn taken_names_follow_the_target_scope() {
    let catalog = catalog();
    assert_eq!(taken_names(&catalog, TargetScope::Project), vec!["git", "decoction"]);
    assert_eq!(taken_names(&catalog, TargetScope::Personal), vec!["mine"]);
}

#[test]
fn the_create_skill_draft_is_unsent() {
    assert_eq!(create_skill_draft(), "/create-skill ");
}

#[test]
fn import_rows_classify_and_summarise() {
    let rows = fixture_import_rows();
    assert_eq!(rows.len(), 3);
    assert!(rows[0].selectable());
    assert!(rows[1].selectable());
    assert!(!rows[2].selectable());
    let library: Vec<ImportRow> = rows.iter().map(ImportDialogRow::library_row).collect();
    assert_eq!(selected_rows(&library).len(), 2);
    assert_eq!(added_tokens(&library), 640 + 1120);
    assert_eq!(import_summary_text(&library), "Adds 1.8k tokens · 2 skills");
}

#[test]
fn target_scopes_label_themselves() {
    assert_eq!(TargetScope::ALL, [TargetScope::Project, TargetScope::Personal]);
    assert_eq!(TargetScope::Project.label(), "This project");
    assert_eq!(TargetScope::Personal.label(), "Personal");
}

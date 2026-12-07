//! Search finds sessions from anywhere and lands on the match (docs/90 8.5,
//! F-045, F-074): ⌘K lists sessions by title and hands its query to the
//! search palette; a search pick or a `session_search` citation's Open
//! opens the session with its find bar seeded; only a session that cannot
//! be opened shows its copy, as Markdown under its title.

use super::checkpoints::{cleanup, folder, session_with};
use super::*;
use crate::overlays::PaletteKind;

/// The open session's id and its find bar's query, if the bar is open.
fn open_find(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext) -> (String, Option<String>) {
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let view = h.active.clone().expect("a session is open");
        let id = view.read(cx).rt(cx).session_id.clone();
        let query = h.overlays.read(cx).transcript_find.as_ref().filter(|find| find.read(cx).session == id).map(|find| find.read(cx).query.clone());
        (id, query)
    })
}

/// ⌘K's "Search sessions for '<query>'" opens the search palette on the
/// query; a session row resumes it.
#[gpui::test]
fn the_command_palettes_search_row_opens_search_with_the_query(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("search-row");
    let root = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.open_palette(PaletteKind::Commands, cx);
            h.run_palette_row_for_test(PaletteKind::Commands, format!("{}notion", crate::palette::SEARCH_ROW).into(), window, cx);
        })
    });
    vc.run_until_parked();
    let (kind, query) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (h.overlays.read(cx).palette().map(|p| p.kind), h.search_field(cx).read(cx).value().to_string())
    });
    assert_eq!(kind, Some(PaletteKind::Search), "the search palette is up");
    assert_eq!(query, "notion", "with the query carried over");
    cleanup(&root, state);
}

/// F-045: a search pick of the session already open lands on the match in
/// place — the find bar seeded — and is never reopened (1.1).
#[gpui::test]
fn a_search_pick_of_the_open_session_seeds_its_find_bar(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("search-pick-open");
    let root = folder(&state.2, true);
    let (baaz, vc, id) = session_with(cx, &root, scripted_factory());
    let before = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").entity_id());
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_session_at(&id, "pantry", window, cx)));
    vc.run_until_parked();
    let after = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").entity_id());
    assert_eq!(before, after, "the same view: no reopen");
    assert_eq!(open_find(&baaz, vc), (id, Some("pantry".to_owned())), "its find bar carries the query");
    cleanup(&root, state);
}

/// F-074: a citation's Open selects the found session and seeds its find
/// bar; a session Baaz cannot open shows its copy as Markdown under the
/// session's title, never as a `$ <file>` output.
#[gpui::test]
fn a_citations_open_selects_the_session_at_the_hit(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("search-citation-open");
    let root = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_list.update(cx, |list, _| list.sessions.push(chain_muse_entry("s-old", "Git rebase vs merge", 2)))));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_found("s-old", "Pantry", None, window, cx)));
    vc.run_until_parked();
    assert_eq!(open_find(&baaz, vc), ("s-old".to_owned(), Some("Pantry".to_owned())), "the found session opened at the hit");
    let pending = vc.update(|_, cx| baaz.read(cx).overlays.read(cx).pending_find.clone());
    assert_eq!(pending, None, "the landing spent the seed");

    let copy = state.2.join("gone.md");
    std::fs::write(&copy, "# Open Source Notion Alternatives\n\nmuse · notes · 2026-11-29\n\n**1 Assistant** words\n").expect("copy");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_found("s-gone", "Notion", Some(copy.as_path()), window, cx)));
    vc.run_until_parked();
    let shown = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let kind = crate::layout::right_kind(crate::layout::Layout::get(cx));
            h.with_right_pane(cx, |pane, _| {
                match pane.cache.pushed.get(crate::right::screen_index(kind)) {
                    Some(crate::right_views::Pushed::Markdown { title, .. }) => Some(title.clone()),
                    _ => None,
                }
            })
        })
    });
    assert_eq!(shown.as_deref(), Some("Open Source Notion Alternatives"), "the copy renders as Markdown under its title");
    cleanup(&root, state);
}

/// 8.11 (F-149, Gate 8 Q6): a search pick of a session far down the
/// sidebar, opened while the list stands below its project (another
/// project's session in view), shows its project head above its row — on
/// the first frame and once the list settles. The activation re-lays the
/// sidebar out on the render that arms the reveal, so the list's top is
/// unmeasured there; the reveal fell back to gpui's measured steer, which
/// put the row on the top edge with "notes" hidden above it.
#[gpui::test]
fn a_far_search_pick_keeps_its_project_head_in_view(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("search-far-head");
    let root = folder(&state.2, false);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    // Twenty-five projects above "notes", fifteen below, four sessions each.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            for p in 0..41 {
                let name = match p {
                    25 => "notes".to_owned(),
                    p if p < 25 => format!("a{p:02}"),
                    p => format!("z{p:02}"),
                };
                let dir = state.2.join("projects").join(&name);
                std::fs::create_dir_all(&dir).expect("project folder");
                let id = h.session_list.update(cx, |list, _| list.projects.add(&dir).id.clone());
                for s in 0..4 {
                    let mut entry = chain_muse_entry(&format!("s-{name}-{s}"), &format!("{name} {s}"), 2);
                    entry.project = Some(id.clone());
                    entry.updated = crate::clock::now_local() - chrono::Duration::minutes(i64::from(p * 10 + s));
                    h.session_list.update(cx, |list, _| list.sessions.push(entry));
                }
            }
            h.session_list.update(cx, |list, _| {
                list.sessions_loaded = true;
                list.index_loaded = true;
            });
            h.invalidate_list(cx);
        })
    });
    let draw = |vc: &mut gpui::VisualTestContext| {
        vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(1440.), gpui::px(900.)), |_, _| baaz.clone().into_any_element());
        vc.run_until_parked();
    };
    for _ in 0..3 {
        draw(vc);
    }
    // The person stands further down, past "notes".
    vc.update(|_, cx| baaz.read(cx).sidebar_pane.read(cx).list_state.scroll_by(gpui::px(3000.)));
    for _ in 0..3 {
        draw(vc);
    }
    let shown = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).sidebar_pane.read(cx).row_and_head_on_screen("s-notes-2"));
    assert_eq!(shown(vc), Some((false, false)), "the list stands below notes: neither its row nor its head shows");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.open_session_at("s-notes-2", "notes", window, cx)));
    draw(vc);
    assert_eq!(shown(vc), Some((true, true)), "the first frame shows the row with its project head");
    for _ in 0..4 {
        draw(vc);
    }
    assert_eq!(shown(vc), Some((true, true)), "and the settled list still does");
    let armed = vc.update(|_, cx| baaz.read(cx).sidebar_pane.read(cx).reveal.clone());
    assert_eq!(armed, None, "the reveal settled");
    cleanup(&root, state);
}

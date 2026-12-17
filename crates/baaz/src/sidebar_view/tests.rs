use super::*;
use gpui::point;
use gpui_kit::base::v_flex;
use gpui::TestAppContext;
use crate::app::Harness;

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::path::Path;

use aui::data::{arm_ax_probe, take_ax_labels};
use aui::nav::{ensure_row_visible, row_index_for_session, sidebar_list_state};

use crate::layout::Layout;
use crate::projects::Projects;
use crate::sidebar::{grouping_by_project, GroupView, SessionEntry};

fn caption(x: f32, y: f32, w: f32, h: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), gpui::size(px(w), px(h)))
}

/// The hover card's seated anchor: the sidebar pane's right edge plus the
/// card gap, top-aligned with the hovered row — regardless of where in
/// the row the pointer is, so the card never overlaps the sidebar.
#[test]
fn row_detail_seat_sits_at_the_sidebar_edge_aligned_to_its_row() {
    let sidebar = caption(0.0, 0.0, 252.0, 800.0);
    let row = caption(8.0, 140.0, 236.0, 62.0);
    assert_eq!(row_detail_seat(&Some(sidebar), &row), Some(gpui::point(px(256.0), px(140.0))));
}

/// A narrow and a wide sidebar seat the card at their own right edge.
#[test]
fn row_detail_seat_follows_narrow_and_wide_sidebars() {
    let row = caption(8.0, 140.0, 164.0, 62.0);
    assert_eq!(
        row_detail_seat(&Some(caption(0.0, 0.0, 180.0, 800.0)), &row),
        Some(gpui::point(px(184.0), px(140.0)))
    );
    assert_eq!(
        row_detail_seat(&Some(caption(0.0, 0.0, 400.0, 800.0)), &row),
        Some(gpui::point(px(404.0), px(140.0)))
    );
}

/// Before the pane's first prepaint there is no edge, so there is no
/// seat — and no card.
#[test]
fn row_detail_seat_needs_the_pane_edge() {
    assert_eq!(row_detail_seat(&None, &caption(8.0, 140.0, 236.0, 62.0)), None);
}

/// The probes' column width, the pane's default.
const PROBE_W: f32 = 300.0;

/// The column the pane mounts: the real [`sidebar_screen`] over a model
/// whose only list rows are the grouping's (no search text, nav items,
/// pinned rows or Browse), drawn through `state` in a [`PROBE_W`]
/// column `height` tall.
struct ScreenProbe {
    model: SidebarModel,
    state: gpui::ListState,
    height: f32,
}

impl Render for ScreenProbe {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        v_flex().w(px(PROBE_W)).h(px(self.height)).child(
            sidebar_screen("probe", self.model.clone(), self.state.clone()).width(px(PROBE_W)),
        )
    }
}

/// A Sessions-mode model holding `grouping` and nothing else.
fn probe_model(grouping: &Grouping) -> SidebarModel {
    SidebarModel {
        mode: Mode::Sessions,
        search: None,
        nav: Vec::new(),
        pinned: Vec::new(),
        pinned_open: true,
        grouping: Rc::new(grouping.clone()),
        selected: None,
        hovered: None,
        hovered_group: None,
        hovered_projects_header: false,
        highlighted: None,
        editing: None,
        row_menu: None,
        row_menu_offers: RowMenuOffers::default(),
        row_menu_at: None,
        loading: false,
        view_menu_open: false,
        view_options: ViewOptions::default(),
        bylines: Bylines::Off,
        account: SidebarFacts::default().account,
        browse: None,
    }
}

/// Draws the screen once and returns how many list rows it built: every
/// session, project and fold row records its accessible name while it
/// is built ("Open session …", "Project …", "Show …"), and nothing
/// outside the list does.
fn draw_screen(vc: &mut gpui::VisualTestContext, grouping: &Grouping, state: &gpui::ListState, height: f32) -> usize {
    let host = ScreenProbe { model: probe_model(grouping), state: state.clone(), height };
    arm_ax_probe(true);
    take_ax_labels();
    vc.draw(point(px(0.), px(0.)), gpui::size(px(PROBE_W), px(height)), |_, cx| {
        cx.new(|_| host).into_any_element()
    });
    let labels = take_ax_labels();
    arm_ax_probe(false);
    labels
        .iter()
        .filter(|label| ["Open session ", "Project ", "Show "].iter().any(|row| label.starts_with(row)))
        .count()
}

/// One frame of the stress probe: the column at 700 px.
fn draw_probe(vc: &mut gpui::VisualTestContext, grouping: &Grouping, state: &gpui::ListState) -> usize {
    draw_screen(vc, grouping, state, 700.0)
}

/// The sidebar builds only visible rows for a stress sidebar: 200
/// sessions across 8 projects through baaz's own grouping (flags,
/// folds, rescue) into the screen the pane draws — the per-frame build
/// budget the div-scroll path could never keep. Reverting the sessions
/// area to div-scroll builds all 100+ rows and fails this test.
#[gpui::test]
fn the_sidebar_builds_only_visible_rows_for_a_stress_sidebar(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    // On disk, or availability hides every group and the model shrinks
    // to one closed row.
    for i in 0..8 {
        std::fs::create_dir_all(format!("/tmp/r6c-probe-{i}")).expect("temp root");
    }
    let mut projects = Projects::default();
    let ids: Vec<String> =
        (0..8).map(|i| projects.add(Path::new(&format!("/tmp/r6c-probe-{i}"))).id.clone()).collect();
    let now = chrono::Local::now();
    let entries: Vec<SessionEntry> = ids
        .iter()
        .enumerate()
        .flat_map(|(p, id)| {
            (0..25).map(move |s| SessionEntry {
                id: format!("p{p}-s{s}"),
                label: "x".into(),
                updated: now,
                created: now,
                running: false,
                turns: 0,
                hidden: false,
                pinned: false,
                archived: false,
                description: String::new(),
                replayed: false,
                provider: crate::providers::ProviderId::Muse,
                named: false,
                needs_title: false,
                side_marker: false,
                title_pending: false,
                last_ask: None,
                local: false,
                provisional: false,
                turns_unknown: false,
                workspace: None,
                project: Some(id.clone()),
                project_name: None,
                attention: Vec::new(),
                approval_command: None,
                pending_question: None,
                turn_started: None,
                last_error: None,
                unread: false,
                branch: None,
                tasks_running: 0,
                using_app: None,
                pages: 0,
                pull_request: None,
                message: None,
            })
        })
        .collect();
    let closed = HashSet::new();
    let expanded: HashSet<String> = [ids[7].clone()].into_iter().collect();
    let view = GroupView { closed: &closed, expanded: &expanded, active: Some("p6-s12"), active_project: None, pending: None };
    let grouping = grouping_by_project(&entries, &projects, &HashMap::new(), &view, &Layout::default(), now);
    let rows = flatten_sidebar(&grouping, false);
    let total = rows.len();
    assert!(total > 48, "the stress model must stay large enough to prove virtualisation: {total}");
    let deep = row_index_for_session(&rows, &grouping, &"p6-s12".into());
    assert!(deep.is_some_and(|ix| ix > total / 2), "a deep row exists: {deep:?}");

    let state = sidebar_list_state(total);
    assert_eq!(screen_item_count(&probe_model(&grouping)), total, "the screen lists every flattened row");
    let vc = cx.add_empty_window();

    // ~20 rows visible under the column's own rows, the overdraw
    // runway, one boundary row — under a quarter of what a
    // non-virtualised frame builds.
    let cold = draw_probe(vc, &grouping, &state);
    assert!(cold <= 48, "cold frame built {cold} rows of {total}");
    assert!(cold > 10, "cold frame built suspiciously few rows: {cold}");

    let warm = draw_probe(vc, &grouping, &state);
    assert!(warm <= 48, "warm frame built {warm} rows of {total}");

    state.scroll_by(px(2000.));
    let scrolled = draw_probe(vc, &grouping, &state);
    assert!(scrolled <= 48, "scrolled frame built {scrolled} rows of {total}");
    assert!(state.logical_scroll_top().item_ix > 0, "scroll_by moved the list");

    let last = row_index_for_session(&rows, &grouping, &"p7-s24".into()).expect("last session has a row");
    ensure_row_visible(&state, last);
    draw_probe(vc, &grouping, &state);
    draw_probe(vc, &grouping, &state);
    assert!(state.bounds_for_item(last).is_some(), "revealed row has bounds");
    assert_eq!(state.item_is_below_viewport(last), Some(false), "revealed row is on screen");
}

#[test]
fn render_counters_drain_what_they_counted() {
    // The idle instrument's contract: `take_*` zeroes,
    // so the take after a window holds only that window's renders. The
    // counters are process-global and only the render paths note them,
    // which unit tests never reach — drain first to stay hermetic.
    take_baaz_root_renders();
    take_sidebar_pane_renders();
    note_baaz_render();
    note_baaz_render();
    assert_eq!(take_baaz_root_renders(), 2);
    assert_eq!(take_baaz_root_renders(), 0);
    assert_eq!(take_sidebar_pane_renders(), 0);
}

/// An id with no row yet keeps its reveal armed across misses instead
/// of dropping it on the first one:
/// a draft before its first send, a fork before `load_sessions`'s
/// reply lands. The streak counts up for the same id and past
/// `REVEAL_UNKNOWN_FRAMES` the caller gives up.
#[test]
fn an_unknown_reveal_id_streaks_instead_of_dropping_on_the_first_miss() {
    let mut state = None;
    for _ in 0..5 {
        state = Some(next_reveal_unknown_streak(state, "s-draft"));
    }
    assert_eq!(state, Some(("s-draft".to_owned(), 5)));
}

#[test]
fn a_fresh_id_resets_the_streak_instead_of_extending_the_old_one() {
    let after_old = next_reveal_unknown_streak(Some(("s-old".to_owned(), 40)), "s-new");
    assert_eq!(after_old, ("s-new".to_owned(), 1));
}

#[test]
fn the_streak_eventually_passes_the_bound() {
    let mut state = None;
    for _ in 0..=REVEAL_UNKNOWN_FRAMES {
        state = Some(next_reveal_unknown_streak(state, "s-never-arrives"));
    }
    let (_, streak) = state.expect("streak recorded");
    assert!(streak > REVEAL_UNKNOWN_FRAMES, "streak {streak} did not pass the bound");
}

/// Only the rowless open session keeps a missed reveal armed: any
/// other miss disarms or streaks as before, so a quiet click (which
/// arms nothing) can never move the list.
#[test]
fn only_the_rowless_open_session_keeps_its_missed_reveal() {
    assert!(rowless_reveal_stays_armed(Some("s"), "s", false));
    assert!(!rowless_reveal_stays_armed(Some("s"), "s", true), "a known row resolves");
    assert!(!rowless_reveal_stays_armed(Some("other"), "s", false));
    assert!(!rowless_reveal_stays_armed(None, "s", false));
}

/// Two projects on disk for the scroll-target tests below.
fn scroll_projects(tag: &str) -> (Vec<String>, Projects) {
    let mut projects = Projects::default();
    let ids: Vec<String> = (0..2)
        .map(|i| {
            let dir =
                std::env::temp_dir().join(format!("baaz-scroll-{tag}-{i}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).expect("temp root");
            projects.add(&dir).id.clone()
        })
        .collect();
    (ids, projects)
}

/// One turned row in `project`, built the way the stress test builds
/// its entries.
fn scroll_entry(id: &str, project: &str) -> SessionEntry {
    SessionEntry {
        id: id.to_owned(),
        label: "x".into(),
        updated: crate::clock::now_local(),
        created: crate::clock::now_local(),
        running: false,
        turns: 1,
        hidden: false,
        pinned: false,
        archived: false,
        description: String::new(),
        replayed: false,
        provider: crate::providers::ProviderId::Muse,
        named: false,
        needs_title: false,
        side_marker: false,
        title_pending: false,
        last_ask: None,
        local: false,
        provisional: false,
        turns_unknown: false,
        workspace: None,
        project: Some(project.to_owned()),
        project_name: None,
        attention: Vec::new(),
        approval_command: None,
        pending_question: None,
        turn_started: None,
        last_error: None,
        unread: false,
        branch: None,
        tasks_running: 0,
        using_app: None,
        pages: 0,
        pull_request: None,
        message: None,
    }
}

/// The project grouping over `entries`, flattened for the target
/// lookups.
fn scroll_rows(entries: &[SessionEntry], projects: &Projects) -> (crate::sidebar::Grouping, Vec<SidebarRow>) {
    let closed = HashSet::new();
    let expanded = HashSet::new();
    let view = GroupView { closed: &closed, expanded: &expanded, active: None, active_project: None, pending: None };
    let grouping =
        grouping_by_project(entries, projects, &HashMap::new(), &view, &Layout::default(), crate::clock::now_local());
    let rows = flatten_sidebar(&grouping, false);
    (grouping, rows)
}

/// The head row index of `project` in a flattened model.
fn project_head_ix(grouping: &crate::sidebar::Grouping, rows: &[SidebarRow], project: &str) -> usize {
    let crate::sidebar::Grouping::Project(groups) = grouping else {
        panic!("project grouping must yield project groups");
    };
    let group = groups.iter().position(|g| g.id.as_ref() == project).expect("the group");
    rows.iter()
        .position(|row| matches!(row, SidebarRow::ProjectHead { group: g } if *g == group))
        .expect("the head row")
}

/// Opening (or switching to) a listed session steers to its own row.
#[test]
fn open_and_switch_scroll_to_the_existing_row() {
    let (ids, projects) = scroll_projects("open");
    let entries = vec![scroll_entry("s-row", &ids[0])];
    let (grouping, rows) = scroll_rows(&entries, &projects);
    let wanted: SharedString = "s-row".into();
    let ix = row_index_for_session(&rows, &grouping, &wanted).expect("the row lists");
    assert!(matches!(rows[ix], SidebarRow::Session { .. }), "open steers to the row, not a head");
}

/// A first send inserts the row, and the re-armed reveal lands on it.
#[test]
fn first_send_scrolls_to_the_just_born_row() {
    let (ids, projects) = scroll_projects("first");
    let entries = vec![scroll_entry("s-row", &ids[0]), scroll_entry("s-born", &ids[1])];
    let (grouping, rows) = scroll_rows(&entries, &projects);
    let wanted: SharedString = "s-born".into();
    let ix = row_index_for_session(&rows, &grouping, &wanted).expect("the born row lists");
    assert!(matches!(rows[ix], SidebarRow::Session { .. }), "first send steers to the new row");
}

/// A brand-new session has no row: the reveal falls back to its
/// project head — filed by its facts first (a draft's before its first
/// send, a provider session's from its open), then by the current
/// project — and gives up past both.
#[test]
fn new_session_scrolls_to_its_project_head() {
    let (ids, projects) = scroll_projects("new");
    let entries = vec![scroll_entry("s-row", &ids[0])];
    let (grouping, rows) = scroll_rows(&entries, &projects);
    // Filed by its facts: a draft's project before its first send.
    let mut overrides = crate::sessions::Overrides::new();
    overrides.insert(
        "s-new".to_owned(),
        crate::sessions::SessionMeta { project: Some(ids[1].clone()), ..Default::default() },
    );
    assert_eq!(
        reveal_head_row(&entries, &overrides, None, &rows, &grouping, "s-new"),
        Some(project_head_ix(&grouping, &rows, &ids[1])),
        "the facts file the rowless session"
    );
    // Filed by the current project: a new session starts in it.
    assert_eq!(
        reveal_head_row(&entries, &overrides, Some(ids[0].as_str()), &rows, &grouping, "s-unknown"),
        Some(project_head_ix(&grouping, &rows, &ids[0])),
        "the current project files an otherwise unknown session"
    );
    // Past both: nowhere to go.
    assert_eq!(reveal_head_row(&entries, &overrides, None, &rows, &grouping, "s-unknown"), None);
}

/// An open view on `session_id`, the way a draft opens before its
/// first send: no child, no wire, offline throughout.
fn active_view(vc: &mut gpui::VisualTestContext, workspace: &str, session_id: &str) -> Entity<crate::session::SessionView> {
    let workspace = workspace.to_owned();
    let session_id = session_id.to_owned();
    vc.update(|window, cx| {
        cx.new(|cx| {
            crate::session::SessionView::new(session_id, crate::session::SessionHost {
                    provider_id: "muse".to_owned(),
                    workspace,
                    overlays: cx.new(|_| crate::overlays::Overlays::default()),
                    capture: crate::runtime::CaptureToken::default(),
                    terminal_host: None,
                },
                window,
                cx,
            )
        })
    })
}

/// The selected row and the current group the sidebar draws, read the
/// way the frame reads them.
fn selected_and_current(
    baaz: &Entity<Harness>,
    vc: &mut gpui::VisualTestContext,
) -> (Option<String>, Option<String>) {
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
        let selected = h.sidebar_facts(cx).selected;
        let grouping = h.sidebar_grouping(cx);
        let crate::sidebar::Grouping::Project(groups) = &*grouping else {
            panic!("two adoptions group by project");
        };
        let current = groups.iter().find(|g| g.current).map(|g| g.id.to_string());
        (selected, current)
        })
    })
}

/// The active session's row is selected and its project group current:
/// first for a session with a row, then for a brand-new session with
/// none (its project resolves past the rows through the override).
#[gpui::test]
fn active_row_selected_and_project_current_for_existing_and_new(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("active");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let ids: Vec<String> = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            (0..2)
                .map(|i| {
                    let root = dir.join(format!("proj-{i}"));
                    std::fs::create_dir_all(&root).expect("temp root");
                    h.session_list.update(cx, |list, _| list.projects.add(&root).id.clone())
                })
                .collect()
        })
    });
    // One turned row in the first project, open in the window; the
    // list has landed.
    let workspace = dir.to_string_lossy().into_owned();
    let open = active_view(vc, &workspace, "s-row");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.push(scroll_entry("s-row", &ids[0])));
            h.session_list.update(cx, |list, _| list.sessions_loaded = true);
            h.session_list.update(cx, |list, _| list.index_loaded = true);
            h.active = Some(open.clone());
            h.invalidate_list(cx);
        })
    });
    let (selected, current) = selected_and_current(&baaz, vc);
    assert_eq!(selected.as_deref(), Some("s-row"), "the open session's row is selected");
    assert_eq!(current.as_deref(), Some(ids[0].as_str()), "its project group is current");
    // Brand-new: no row yet, filed in the second project by override.
    let draft = active_view(vc, &workspace, "s-new");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.set_override("s-new", |m| m.project = Some(ids[1].clone()), cx);
            h.active = Some(draft.clone());
            h.invalidate_list(cx);
        })
    });
    let (selected, current) = selected_and_current(&baaz, vc);
    assert_eq!(selected.as_deref(), Some("s-new"), "a new session still names its selection");
    assert_eq!(current.as_deref(), Some(ids[1].as_str()), "its project group is current");
    b3c_teardown(&dir, guard, old);
}

/// B2a-H2: the cached pane re-renders on a mode switch, so the switch
/// row at the top of the column never goes stale. The mode is a window
/// preference: the pane observes the layout global (task 4.1), so the
/// write alone notifies it — no fact, no notify at the write.
#[gpui::test]
fn sidebar_pane_rearms_on_mode_switch(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("mode-key");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.run_until_parked();
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    let notified = Rc::new(std::cell::Cell::new(0u32));
    let _watch = vc.update(|_, cx| {
        let notified = notified.clone();
        cx.observe(&pane, move |_, _| notified.set(notified.get() + 1))
    });
    vc.update(|_, cx| crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse));
    vc.run_until_parked();
    assert!(notified.get() > 0, "the mode switch re-arms the cached pane");
    assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).mode), crate::layout::Mode::Browse);
    b3c_teardown(&dir, guard, old);
}

/// B2a-H3: the cached pane re-renders when the Browse sidebar's inputs
/// change — a select, a pin, a close and the open tab menu all move the
/// facts the root pushes (`Harness::sidebar_facts`).
#[gpui::test]
fn sidebar_facts_change_with_browse_tabs(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("browse-key");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            // Browse's rows are facts only in Browse mode (a Sessions
            // frame never walks the tab model), so the test enters
            // Browse the way the switch does.
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
            h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
            let space = h.browser.read(cx).browse_space();
            h.browser.update(cx, |browser, _| browser.tabs.open(space.clone(), crate::browser::Owner::Person, "https://a.example/", None));
            h.browser.update(cx, |bv, _| bv.tabs.open(space, crate::browser::Owner::Person, "https://b.example/", None));
        })
    });
    let opened = vc.update(|_, cx| baaz.update(cx, |h, cx| h.sidebar_facts(cx)));
    // A select moves the facts.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let space = h.browser.read(cx).browse_space();
            let id = h.browser.read(cx).tabs.person_tabs(space.as_deref())[0].id;
            h.browser.update(cx, |browser, _| browser.tabs.activate(id));
        })
    });
    let selected = vc.update(|_, cx| baaz.update(cx, |h, cx| h.sidebar_facts(cx)));
    assert!(opened != selected, "a tab select moves the facts, so the cached pane re-renders");
    // A pin moves the facts (the pinned tile appears).
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let space = h.browser.read(cx).browse_space();
            let id = h.browser.read(cx).tabs.person_tabs(space.as_deref())[0].id;
            h.browser.update(cx, |browser, _| browser.tabs.set_pinned(id, true));
        })
    });
    let pinned = vc.update(|_, cx| baaz.update(cx, |h, cx| h.sidebar_facts(cx)));
    assert!(selected != pinned, "a pin moves the facts");
    // A close moves the facts.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let id = h.browser.read(cx).tabs.tabs[0].id;
            h.browser.update(cx, |browser, _| browser.tabs.close(id));
        })
    });
    let closed = vc.update(|_, cx| baaz.update(cx, |h, cx| h.sidebar_facts(cx)));
    assert!(pinned != closed, "a close moves the facts");
    // The open tab menu (Browse's right-click menu on a tab, an entry
    // on the overlay stack) is a fact too.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let id = h.browser.read(cx).tabs.tabs.first().map(|tab| tab.id).expect("a tab");
            h.open_browse_menu(
                aui::screens::sidebar::BrowseMenu {
                    target: aui::screens::sidebar::BrowseMenuTarget::Tab { id: format!("tab-{}", id.0).into(), pinned: false, in_folder: false, offers: Default::default() },
                    at: gpui::point(gpui::px(10.0), gpui::px(10.0)),
                },
                cx,
            );
        })
    });
    let menu = vc.update(|_, cx| baaz.update(cx, |h, cx| h.sidebar_facts(cx)));
    assert!(closed != menu, "the tab menu moves the facts");
    b3c_teardown(&dir, guard, old);
}

/// B2a-H3b item 1: with focus on the focus root in Browse, ⌘W's
/// handler closes the active person tab; the same handler in
/// Sessions is a no-op (the belt), so ⌘W falls through to
/// CloseWindow there. The context placement behind the dispatch —
/// `BaazBrowse` on an ancestor of the focus-root div, Browse-only —
/// is pinned in `browse_h3.rs`; this pins the handler half with
/// focus resting on the root (the first frame, after overlays
/// close), which is the case the ancestor fixes.
#[gpui::test]
fn browse_close_shortcut_closes_a_tab_only_in_browse(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("browse-close");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
            h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
            let space = h.browser.read(cx).browse_space();
            h.browser.update(cx, |browser, _| browser.tabs.open(space.clone(), crate::browser::Owner::Person, "https://a.example/", None));
            h.browser.update(cx, |bv, _| bv.tabs.open(space, crate::browser::Owner::Person, "https://b.example/", None));
        })
    });
    vc.update(|window, cx| window.focus(&baaz.read(cx).window_sync.focus_root.clone(), cx));
    vc.update(|window, cx| {
        assert!(
            baaz.read(cx).window_sync.focus_root.is_focused(window),
            "focus rests on the focus root"
        );
        baaz.update(cx, |h, cx| h.close_browse_shortcut(window, cx));
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let tabs = h.browser.read(cx).tabs.person_tabs(h.browser.read(cx).browse_space().as_deref());
        assert_eq!(tabs.len(), 1, "⌘W in Browse closes a tab, not the window");
    });
    // Sessions: the same handler must not touch the tabs — the belt
    // holds, and ⌘W keeps closing the window there.
    vc.update(|_, cx| {
        baaz.update(cx, |_, cx| {
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Sessions);
        })
    });
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.close_browse_shortcut(window, cx));
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let tabs = h.browser.read(cx).tabs.person_tabs(h.browser.read(cx).browse_space().as_deref());
        assert_eq!(tabs.len(), 1, "⌘W in Sessions closes no tab");
    });
    b3c_teardown(&dir, guard, old);
}

/// B2a-H3b item 6: while a session tab shows, ⌘W stops showing
/// it (back to the person's active tab, closing nothing) and the
/// moves are no-ops (they would act on the hidden person tab).
/// Owner screenshots 2026-10-11: the page's own row had no selected
/// pill. Each session's active tab also read "active", lighting every
/// agent row and taking the pill. Only the centre's tab is active now.
#[gpui::test]
fn only_the_centres_tab_is_active_in_browse(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("only-centre-active");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
            h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
            let space = h.browser.read(cx).browse_space();
            let mine = h.browser.update(cx, |bv, _| bv.tabs.open(space.clone(), crate::browser::Owner::Person, "https://a.example/", None));
            let agent = h.browser.update(cx, |bv, _| bv.tabs.open(space, crate::browser::Owner::Session("s-1".to_owned()), "https://b.example/", None));
            h.browser.update(cx, |browser, _| browser.tabs.activate(agent));
            h.browser.update(cx, |browser, _| browser.tabs.activate(mine));
            let model = h.browse_model(cx);
            let actives: Vec<_> = model
                .tabs
                .iter()
                .chain(model.task_folders.iter().flat_map(|folder| folder.tabs.iter()))
                .filter(|tab| tab.active)
                .map(|tab| tab.id.clone())
                .collect();
            assert_eq!(actives, vec![SharedString::from(browse_tab_key(mine))], "one active row: the centre's");
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// A tab already navigating is never the new-tab page, even while its
/// live page still reports about:blank (slow first load, 2026-10-11).
#[gpui::test]
fn a_navigating_tab_is_not_blank(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("navigating-not-blank");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
            h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
            let space = h.browser.read(cx).browse_space();
            let blank = h.browser.update(cx, |bv, _| bv.tabs.open(space.clone(), crate::browser::Owner::Person, crate::browser::tabs::BLANK, None));
            h.browser.update(cx, |browser, _| browser.tabs.activate(blank));
            assert!(h.browse_centre_tab_blank(cx), "a fresh tab is blank");
            let going = h.browser.update(cx, |bv, _| bv.tabs.open(space, crate::browser::Owner::Person, "https://news.example/", Some(blank)));
            h.browser.update(cx, |browser, _| browser.tabs.activate(going));
            assert!(!h.browse_centre_tab_blank(cx), "a tab opened on a URL is not blank");
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// Owner 2026-10-11: New tab opens next to the current tab, and inside
/// its folder when the current tab sits in one.
#[gpui::test]
fn new_tab_opens_beside_the_current_tab_in_its_folder(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("new-tab-beside");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let (first, folded) = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
            h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
            let space = h.browser.read(cx).browse_space();
            let first = h.browser.update(cx, |bv, _| bv.tabs.open(space.clone(), crate::browser::Owner::Person, "https://a.example/", None));
            h.browser.update(cx, |bv, _| bv.tabs.open(space.clone(), crate::browser::Owner::Person, "https://b.example/", None));
            let folded = h.browser.update(cx, |bv, _| bv.tabs.open(space.clone(), crate::browser::Owner::Person, "https://c.example/", None));
            let folder = h.browser.update(cx, |browser, _| browser.tabs.add_folder(space.as_deref().unwrap_or_default(), "Reading"));
            h.browser.update(cx, |browser, _| browser.tabs.set_folder(folded, Some(&folder)));
            h.browser.update(cx, |browser, _| browser.tabs.activate(first));
            (first, folded)
        })
    });
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.new_browse_sidebar_tab(window, cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let ids: Vec<_> = h.browser.read(cx).tabs.person_tabs(h.browser.read(cx).browse_space().as_deref()).iter().map(|tab| tab.id).collect();
        let at = ids.iter().position(|id| *id == first).expect("first");
        let new = ids[at + 1];
        assert!(h.browser.read(cx).tabs.get(new).is_some_and(|tab| tab.url == crate::browser::tabs::BLANK && tab.folder.is_none()), "a Today tab's new tab sits right after it, in Today");
    });
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |browser, _| browser.tabs.activate(folded))));
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.new_browse_sidebar_tab(window, cx)));
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let ids: Vec<_> = h.browser.read(cx).tabs.person_tabs(h.browser.read(cx).browse_space().as_deref()).iter().map(|tab| tab.id).collect();
        let at = ids.iter().position(|id| *id == folded).expect("folded");
        let new = h.browser.read(cx).tabs.get(ids[at + 1]).expect("a tab after the folded one");
        assert_eq!(new.url, crate::browser::tabs::BLANK);
        assert_eq!(new.folder, h.browser.read(cx).tabs.get(folded).and_then(|tab| tab.folder.clone()), "a folder tab's new tab joins its folder");
    });
    b3c_teardown(&dir, guard, old);
}

#[gpui::test]
fn browse_shortcuts_defer_to_the_shown_session_tab(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("browse-session-tab");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
            h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
            let space = h.browser.read(cx).browse_space();
            h.browser.update(cx, |browser, _| browser.tabs.open(space.clone(), crate::browser::Owner::Person, "https://a.example/", None));
            h.browser.update(cx, |bv, _| bv.tabs.open(space.clone(), crate::browser::Owner::Person, "https://b.example/", None));
            let shown = h.browser.update(cx, |browser, _| browser.tabs.open(space, crate::browser::Owner::Session("s-1".to_owned()), "https://c.example/", None));
            h.browser.update(cx, |browser, _| browser.tabs.activate(shown));
            h.browser.update(cx, |browser, cx| browser.set_session_tab(Some(shown), cx));
        })
    });
    let before = vc.update(|_, cx| baaz.read(cx).browser.read(cx).tabs.generation);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.move_browse_shortcut(1, window, cx));
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.browser.read(cx).sidebar_drag.browse_session_tab.is_some(), "the session show survives the move");
        assert_eq!(
            h.browser.read(cx).tabs.generation, before,
            "the move touches no person tab while a session tab shows"
        );
    });
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| h.close_browse_shortcut(window, cx));
    });
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        assert!(h.browser.read(cx).sidebar_drag.browse_session_tab.is_none(), "⌘W stops showing the session tab");
        let tabs = h.browser.read(cx).tabs.person_tabs(h.browser.read(cx).browse_space().as_deref());
        assert_eq!(tabs.len(), 2, "⌘W closes nothing while a session tab shows");
    });
    b3c_teardown(&dir, guard, old);
}

/// B3c: one date-bucket summary, pinned on request.
fn b3c_summary(id: &str, pinned: bool) -> aui::nav::SessionSummary {
    use aui_tokens::AgentState;
    let mut summary = aui::nav::SessionSummary::new(id, id, AgentState::Idle, "now");
    summary.pinned = pinned;
    summary
}

/// B3c: hermetic state plus boot args for a throwaway window, for
/// driving `SidebarPane::sync_list` the way the staged boot loads do. The
/// caller builds the window itself: the empty window borrows the test
/// context, so it cannot come back out of a helper.
fn b3c_state(
    tag: &str,
) -> (
    std::path::PathBuf,
    std::sync::MutexGuard<'static, ()>,
    Option<std::ffi::OsString>,
    crate::Args,
) {
    let (guard, old, dir) = crate::test_support::hermetic_state(tag);
    let args = crate::Args::test(&dir);
    (dir, guard, old, args)
}

/// B3c: a throwaway signed-in window on the hermetic state above.
fn b3c_window(vc: &mut gpui::VisualTestContext, args: crate::Args) -> Entity<Harness> {
    vc.update(|window, cx| {
        let baaz =
            cx.new(|cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
        baaz.update(cx, |h, _| {
            h.auth = crate::login::Auth::SignedIn(crate::auth::Identity {
                lane: provider::AccountLane::AccountLogin,
                name: "Probe".into(),
                email: String::new(),
            });
        });
        baaz
    })
}

/// B3c: put the hermetic state back.
fn b3c_teardown(
    dir: &std::path::Path,
    guard: std::sync::MutexGuard<'static, ()>,
    old: Option<std::ffi::OsString>,
) {
    crate::test_support::restore_state((guard, old, dir.to_path_buf()));
}

/// B3c: the list viewport the reveal probes draw: small enough that a
/// deep row starts below the fold.
const B3C_VIEWPORT: f32 = 120.0;

/// B3c: the harness's own list state through the screen the pane
/// draws, the column sized so the list itself is [`B3C_VIEWPORT`] tall.
/// The column's own rows (search, new session, account) are measured
/// first on a throwaway list state, so the real one only ever sees the
/// small viewport.
fn draw_b3c_list(vc: &mut gpui::VisualTestContext, grouping: &Grouping, state: &gpui::ListState) {
    let tall = 900.0;
    let scratch = sidebar_list_state(screen_item_count(&probe_model(grouping)));
    draw_screen(vc, grouping, &scratch, tall);
    let chrome = tall - f32::from(scratch.viewport_bounds().size.height);
    draw_screen(vc, grouping, state, chrome + B3C_VIEWPORT);
    vc.run_until_parked();
    let viewport = f32::from(state.viewport_bounds().size.height);
    assert!((viewport - B3C_VIEWPORT).abs() < 1.0, "the list viewport is {viewport} px, not {B3C_VIEWPORT}");
}

/// An offline window (`--no-connect`) has no wire: no list will ever
/// land, so the sidebar must settle on what it has instead of drawing
/// skeleton rows for ever.
#[gpui::test]
fn an_offline_window_with_no_list_does_not_show_skeleton_rows(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("offline-settles");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        let list = baaz.read(cx).session_list.clone();
        assert!(!list.read(cx).loading(), "no listing is coming; skeleton rows would never leave");
    });
    b3c_teardown(&dir, guard, old);
}

/// `row-detail:` pins the hover card at the row's laid-out bounds. A row
/// that exists but is not laid out would pin a card that can never draw, so
/// the step fails rather than reporting success (a capture verb that does
/// nothing must say so).
#[gpui::test]
fn row_detail_fails_for_a_row_that_is_not_laid_out(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("row-detail-bounds");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.push(scroll_entry("s-known", "p")));
            let pane = h.sidebar_pane.read(cx);
            assert!(pane.row_bounds("s-known").is_none(), "no frame has laid the sidebar out");
            let err = h.step_row_detail("s-known", cx).expect_err("a card cannot seat at a row with no bounds");
            assert!(err.contains("not laid out"), "{err}");
            assert!(h.sidebar_pane.read(cx).detail.forced.is_none(), "nothing was pinned");
            assert!(h.step_row_detail("", cx).is_ok(), "empty clears the pin");
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// `project-menu:<name>` seats where the group's `…` click stood, else at
/// the pointer, as a keyboard open does. With neither it used to return Ok
/// and draw nothing; it must fail and open no menu. With the pointer in the
/// window it opens there.
#[gpui::test]
fn project_menu_seats_at_the_pointer_and_fails_with_none(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("project-menu-bounds");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let root = dir.join("proj-menu");
    std::fs::create_dir_all(&root).expect("temp root");
    let name = vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_list.update(cx, |list, _| list.projects.add(&root).name.clone())));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let err = h.step_project_menu(&name, window, cx).expect_err("no click, no pointer: no menu can seat");
            assert!(err.contains("pointer is not in the window"), "{err}");
            assert!(h.overlays.read(cx).menu().is_none(), "nothing was opened");
            assert!(h.step_project_menu("no such project", window, cx).expect_err("unknown").contains("no project named"));
        })
    });
    vc.simulate_mouse_move(gpui::point(gpui::px(120.0), gpui::px(200.0)), None, gpui::Modifiers::default());
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.step_project_menu(&name, window, cx).expect("the pointer is in the window");
            assert!(h.overlays.read(cx).menu().is_some_and(|m| m.kind == crate::overlays::MenuKind::Project), "the project menu opened");
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// A toast nobody dismisses leaves by itself after `TOAST_LIFE` (the live
/// run found "Data exported" still up 20 minutes on).
#[gpui::test]
fn a_toast_nobody_dismisses_leaves_after_its_life(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("toast-life");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let overlays = vc.update(|_, cx| baaz.read(cx).overlays.clone());
    vc.update(|_, cx| {
        overlays.update(cx, |overlays, cx| {
            overlays.toast("Data exported", "5 files", cx);
        })
    });
    vc.update(|_, cx| assert_eq!(overlays.read(cx).toasts.len(), 1));
    vc.executor().advance_clock(crate::overlays::TOAST_LIFE / 2);
    vc.run_until_parked();
    vc.update(|_, cx| assert_eq!(overlays.read(cx).toasts.len(), 1, "still inside its life"));
    vc.executor().advance_clock(crate::overlays::TOAST_LIFE);
    vc.run_until_parked();
    vc.update(|_, cx| assert!(overlays.read(cx).toasts.is_empty(), "gone after its life"));
    b3c_teardown(&dir, guard, old);
}

/// B3c, no active session: the staged boot loads splice rows above a
/// top-parked list (a newly pinned row lifts a Pinned section over the
/// date bucket the first batch painted), and gpui's splice carries the
/// parked top down with the insertion. Launch must still open at row 0.
#[gpui::test]
fn b3c_staged_loads_keep_a_top_parked_list_at_row_zero(cx: &mut TestAppContext) {
    use aui::nav::DateGroup;

    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("top");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    // First batch: one date bucket, nothing pinned.
    let g1 = Grouping::Date(vec![DateGroup::new(
        "Older",
        vec![b3c_summary("u-1", false), b3c_summary("u-2", false), b3c_summary("u-3", false)],
    )]);
    let rows1 = flatten_sidebar(&g1, false);
    assert_eq!(rows1.len(), 4, "header plus three sessions");
    let g1 = Rc::new(g1);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            assert!(h.reveal.is_none(), "no session is active, so nothing arms a reveal");
            h.sync_list(&rows1, &g1, cx);
            assert_eq!(h.list_state.item_count(), rows1.len());
            // Park the list the way a painted top leaves it: the splice
            // below only carries a materialised scroll top.
            h.list_state.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) });
            assert_eq!(h.list_top().item_ix, 0, "the first paint parks at the top");
        })
    });
    // Second batch: the wire list adds a pinned session, which lifts a
    // Pinned section above the bucket the first batch painted — a pure
    // insertion at index 0 with the old rows as a verbatim suffix.
    let g2 = Grouping::Date(vec![DateGroup::new(
        "Older",
        vec![
            b3c_summary("u-1", false),
            b3c_summary("u-2", false),
            b3c_summary("u-3", false),
            b3c_summary("p-0", true),
        ],
    )]);
    let rows2 = flatten_sidebar(&g2, false);
    assert_eq!(rows2.len(), 6, "pinned header, pinned row, then the old rows");
    let g2 = Rc::new(g2);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.sync_list(&rows2, &g2, cx);
            assert_eq!(h.list_state.item_count(), rows2.len());
            assert_eq!(
                h.list_top().item_ix,
                0,
                "staged loads must not carry a top-parked list with no active session"
            );
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// B3c, boot reveal for a rowless id: a draft's reveal arms before its
/// row exists and waits while the staged loads land around it. The wait
/// must neither steer the list nor let the splices carry a top-parked
/// list away: with no session active the top stays row 0 and the arm
/// survives for the row's eventual birth.
#[gpui::test]
fn b3c_rowless_boot_reveal_waits_without_moving_the_list(cx: &mut TestAppContext) {
    use aui::nav::DateGroup;

    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("unknown");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    let g1 = Grouping::Date(vec![DateGroup::new(
        "Older",
        vec![b3c_summary("u-1", false), b3c_summary("u-2", false), b3c_summary("u-3", false)],
    )]);
    let rows1 = flatten_sidebar(&g1, false);
    let g1 = Rc::new(g1);
    // Boot order: the activation arms the reveal before any rows land.
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.reveal = Some("s-draft".to_owned());
            h.reveal_unknown = None;
            h.user_scrolled = false;
            h.sync_list(&rows1, &g1, cx);
            // Park the list the way a painted top leaves it (a parked
            // scroll, not a reveal steer — the draft has no row).
            h.list_state.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) });
            assert_eq!(h.list_top().item_ix, 0, "the first paint parks at the top");
        })
    });
    let g2 = Grouping::Date(vec![DateGroup::new(
        "Older",
        vec![
            b3c_summary("u-1", false),
            b3c_summary("u-2", false),
            b3c_summary("u-3", false),
            b3c_summary("p-0", true),
        ],
    )]);
    let rows2 = flatten_sidebar(&g2, false);
    let g2 = Rc::new(g2);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.sync_list(&rows2, &g2, cx);
            // The wait itself never steers, even called every frame: the
            // draft has no row anywhere yet.
            h.reveal_row(&rows2, &g2, "s-draft", cx);
            assert_eq!(
                h.list_top().item_ix,
                0,
                "a reveal for an id with no row must not move the list"
            );
            assert_eq!(
                h.reveal.as_deref(),
                Some("s-draft"),
                "the rowless reveal keeps waiting for its row"
            );
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// B3c, boot session open: the outside activation arms the reveal before
/// the rows land; the first batch shows the row, later batches reindex
/// around it. The reveal must track its row by id until the rows settle
/// (`sessions_loaded`), then complete — never strand the list mid-list
/// with the arm already consumed.
#[gpui::test]
fn b3c_boot_reveal_tracks_its_row_through_staged_loads(cx: &mut TestAppContext) {
    use aui::nav::DateGroup;

    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("reveal");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    // First batch: three sessions, the boot session last — small enough
    // that its row is on screen, so the reveal below completes (or, once
    // fixed, waits out the staging) before the big batch lands.
    let first: Vec<aui::nav::SessionSummary> =
        (0..3).map(|i| b3c_summary(&format!("s-{i}"), false)).collect();
    let g1 = Grouping::Date(vec![DateGroup::new("Today", first.clone())]);
    let rows1 = flatten_sidebar(&g1, false);
    assert_eq!(rows1.len(), 4, "header plus three sessions");
    let g1 = Rc::new(g1);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            // An offline window settles its sidebar at once (no list is
            // coming); this test is about the boot, where it has not landed.
            h.list.update(cx, |list, _| {
                list.sessions_loaded = false;
                list.index_loaded = false;
            });
            assert!(!h.list.read(cx).sessions_loaded, "the wire list has not landed yet");
            h.sync_list(&rows1, &g1, cx);
            assert_eq!(h.list_state.item_count(), rows1.len());
        })
    });
    let state = vc.update(|_, cx| pane.read(cx).list_state.clone());
    draw_b3c_list(vc, &g1, &state);
    // Boot order: the activation arms the reveal while staging.
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.reveal = Some("s-2".to_owned());
            h.reveal_unknown = None;
            h.user_scrolled = false;
            h.reveal_row(&rows1, &g1, "s-2", cx);
        })
    });
    draw_b3c_list(vc, &g1, &state);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.reveal_row(&rows1, &g1, "s-2", cx);
        })
    });
    // Second batch: twenty newer sessions land above (provider rows,
    // then the wire list), reindexing every batch-1 row and burying the
    // boot row far below a top-parked list.
    let mut second: Vec<aui::nav::SessionSummary> =
        (0..20).map(|i| b3c_summary(&format!("n-{i}"), false)).collect();
    second.extend(first);
    let g2 = Grouping::Date(vec![DateGroup::new("Today", second)]);
    let rows2 = flatten_sidebar(&g2, false);
    assert_eq!(rows2.len(), 24, "header plus twenty-three sessions");
    let g2 = Rc::new(g2);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.sync_list(&rows2, &g2, cx);
            assert_eq!(h.list_state.item_count(), rows2.len());
        })
    });
    // Frame pump, the way the renderer drives the armed reveal: each
    // frame steers by id again (measuring further each time) until the
    // row reports visible. A consumed reveal steers no more frames.
    let target = row_index_for_session(&rows2, &g2, &"s-2".into()).expect("the boot row has an index");
    for _ in 0..30 {
        vc.update(|_, cx| {
            pane.update(cx, |h, cx| {
                if let Some(id) = h.reveal.clone() {
                    h.reveal_row(&rows2, &g2, &id, cx);
                }
            })
        });
        draw_b3c_list(vc, &g2, &state);
        let settled = vc.update(|_, cx| {
            pane.read(cx).list_state.item_is_above_viewport(target) == Some(false)
                && pane.read(cx).list_state.item_is_below_viewport(target) == Some(false)
        });
        if settled {
            break;
        }
    }
    vc.update(|_, cx| {
        pane.update(cx, |h, _| {
            assert_eq!(
                h.reveal.as_deref(),
                Some("s-2"),
                "the staged reveal stays armed until the rows settle"
            );
            assert_eq!(
                h.list_state.item_is_above_viewport(target),
                Some(false),
                "the active row is not above the viewport after the loads settle"
            );
            assert_eq!(
                h.list_state.item_is_below_viewport(target),
                Some(false),
                "the active row is visible after the loads settle"
            );
            assert!(
                h.list_top().item_ix > 0,
                "the list steered to the active row, not row 0"
            );
        })
    });
    // The wire list lands: rows settle, the same reveal completes.
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.list.update(cx, |list, _| list.sessions_loaded = true);
            h.reveal_row(&rows2, &g2, "s-2", cx);
            assert_eq!(h.reveal, None, "the settled reveal completes once its row is visible");
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// A reveal for a row far below anything the list has measured (an
/// imported session near the bottom of a 2,400-row Unfiled) lands in a few frames. `scroll_to_reveal_item` steers by
/// measured heights only, so each frame crept a few rows and the
/// unmeasured target read "not laid out" — the reveal stalled with the
/// row out of sight, and opening the session or "Show in sidebar"
/// never showed it.
#[gpui::test]
fn a_reveal_for_a_far_unmeasured_row_lands_in_a_few_frames(cx: &mut TestAppContext) {
    use aui::nav::DateGroup;

    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("far");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    let rows: Vec<aui::nav::SessionSummary> = (0..2000).map(|i| b3c_summary(&format!("s-{i}"), false)).collect();
    let g = Grouping::Date(vec![DateGroup::new("Today", rows)]);
    let flat = flatten_sidebar(&g, false);
    let g = Rc::new(g);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.list.update(cx, |list, _| list.sessions_loaded = true);
            h.sync_list(&flat, &g, cx);
        })
    });
    let state = vc.update(|_, cx| pane.read(cx).list_state.clone());
    draw_b3c_list(vc, &g, &state);
    let target = row_index_for_session(&flat, &g, &"s-1950".into()).expect("the far row has an index");
    vc.update(|_, cx| {
        pane.update(cx, |h, _| {
            h.reveal = Some("s-1950".to_owned());
            h.reveal_unknown = None;
            h.user_scrolled = false;
        })
    });
    let mut settled = false;
    for _ in 0..6 {
        vc.update(|_, cx| {
            pane.update(cx, |h, cx| {
                if let Some(id) = h.reveal.clone() {
                    h.reveal_row(&flat, &g, &id, cx);
                }
            })
        });
        draw_b3c_list(vc, &g, &state);
        settled = vc.update(|_, cx| {
            pane.read(cx).list_state.item_is_above_viewport(target) == Some(false)
                && pane.read(cx).list_state.item_is_below_viewport(target) == Some(false)
        });
        if settled {
            break;
        }
    }
    let top = vc.update(|_, cx| pane.read(cx).list_top());
    assert!(settled, "the far row is on screen within a few frames (top {top:?}, target {target})");
    // A near target keeps the measured steer: no jump that would put
    // it at the very top and hide the rows above it (its group header).
    state.scroll_to(gpui::ListOffset { item_ix: 0, offset_in_item: px(0.0) });
    draw_b3c_list(vc, &g, &state);
    let row = vc.update(|_, cx| list_row_height(cx));
    assert!(!steer_to_row(&state, &flat, 2, row), "a near row is steered to, not jumped to");
    // Nor before the first layout measured anything: a fresh list's
    // first reveal steers, it does not jump.
    let fresh = gpui::ListState::new(2000, gpui::ListAlignment::Top, px(100.0));
    assert!(!steer_to_row(&fresh, &flat, 1, row), "nothing measured yet: no jump");
    b3c_teardown(&dir, guard, old);
}

/// 8.1: drive a reveal of `id` to rest, a frame at a time,
/// the way the pane's render does; true once the flag consumed.
fn reveal_until_settled(
    vc: &mut gpui::VisualTestContext,
    pane: &Entity<SidebarPane>,
    rows: &[SidebarRow],
    g: &Rc<Grouping>,
    state: &gpui::ListState,
    id: &str,
) -> bool {
    vc.update(|_, cx| {
        pane.update(cx, |h, _| {
            h.reveal = Some(id.to_owned());
            h.reveal_unknown = None;
            h.user_scrolled = false;
        })
    });
    for _ in 0..8 {
        vc.update(|_, cx| {
            pane.update(cx, |h, cx| {
                if let Some(id) = h.reveal.clone() {
                    h.reveal_row(rows, g, &id, cx);
                }
            })
        });
        draw_b3c_list(vc, g, state);
        if vc.update(|_, cx| pane.read(cx).reveal.is_none()) {
            return true;
        }
    }
    false
}

fn row_on_screen(state: &gpui::ListState, ix: usize) -> bool {
    state.item_is_above_viewport(ix) == Some(false) && state.item_is_below_viewport(ix) == Some(false)
}

/// 8.1: one project's first send gives its session a row
/// the list has never measured, right under the project's head. The
/// reveal used to jump it to the very top and hide "notes" above the
/// viewport; it is a near row, so the head stays in view.
#[gpui::test]
fn a_first_send_reveal_keeps_the_project_head_in_view(cx: &mut TestAppContext) {
    use aui::nav::ProjectGroup;

    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("first-send-head");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    vc.update(|_, cx| pane.update(cx, |h, cx| h.list.update(cx, |list, _| list.sessions_loaded = true)));
    // Other projects below, so the list is taller than its viewport.
    let others = || (0..20).map(|i| ProjectGroup::new(format!("p{i}"), format!("p{i}"), "0"));
    let before = Grouping::Project(
        std::iter::once(ProjectGroup::new("notes", "notes", "0").open(Vec::new())).chain(others()).collect(),
    );
    let flat_before = flatten_sidebar(&before, false);
    let before = Rc::new(before);
    vc.update(|_, cx| pane.update(cx, |h, cx| h.sync_list(&flat_before, &before, cx)));
    let state = vc.update(|_, cx| pane.read(cx).list_state.clone());
    draw_b3c_list(vc, &before, &state);
    let after = Grouping::Project(
        std::iter::once(ProjectGroup::new("notes", "notes", "1").open(vec![b3c_summary("born", false)]))
            .chain(others())
            .collect(),
    );
    let flat = flatten_sidebar(&after, false);
    let after = Rc::new(after);
    vc.update(|_, cx| pane.update(cx, |h, cx| h.sync_list(&flat, &after, cx)));
    let target = row_index_for_session(&flat, &after, &"born".into()).expect("the born row");
    assert!(state.bounds_for_item(target).is_none(), "the born row is not measured yet");
    let row = vc.update(|_, cx| list_row_height(cx));
    assert!(!steer_to_row(&state, &flat, target, row), "a just-born row next to its head is near: no jump");
    assert!(reveal_until_settled(vc, &pane, &flat, &after, &state, "born"), "the reveal settles");
    assert!(row_on_screen(&state, target), "the session's row shows");
    assert!(row_on_screen(&state, 0), "the project head stays in view (top {:?})", state.logical_scroll_top());
    b3c_teardown(&dir, guard, old);
}

/// 8.1: a Search open of a session far down a long list
/// (never measured) jumps by index — and lands its project head on top
/// with it, not the session row alone under the Projects header.
#[gpui::test]
fn a_far_reveal_brings_its_project_head(cx: &mut TestAppContext) {
    use aui::nav::ProjectGroup;

    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("far-head");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    vc.update(|_, cx| pane.update(cx, |h, cx| h.list.update(cx, |list, _| list.sessions_loaded = true)));
    let g = Grouping::Project(
        (0..60)
            .map(|p| {
                ProjectGroup::new(format!("p{p}"), format!("p{p}"), "3")
                    .open((0..3).map(|i| b3c_summary(&format!("s-{p}-{i}"), false)).collect())
            })
            .collect(),
    );
    let flat = flatten_sidebar(&g, false);
    let g = Rc::new(g);
    vc.update(|_, cx| pane.update(cx, |h, cx| h.sync_list(&flat, &g, cx)));
    let state = vc.update(|_, cx| pane.read(cx).list_state.clone());
    draw_b3c_list(vc, &g, &state);
    let target = row_index_for_session(&flat, &g, &"s-50-0".into()).expect("the far row");
    let head = target - 1;
    assert!(matches!(flat[head], SidebarRow::ProjectHead { group: 50 }), "row above is p50's head");
    assert!(state.bounds_for_item(target).is_none(), "the far row is not measured");
    assert!(reveal_until_settled(vc, &pane, &flat, &g, &state, "s-50-0"), "the reveal settles");
    assert!(row_on_screen(&state, target), "the far row shows");
    assert!(row_on_screen(&state, head), "its project head shows too (top {:?})", state.logical_scroll_top());
    b3c_teardown(&dir, guard, old);
}

/// 8.1: where a by-index reveal puts the top — the head when head and
/// row fit in a viewport, else the row at the bottom (jumping down) or
/// on the top edge (coming from below).
#[test]
fn reveal_top_keeps_the_head_when_it_fits() {
    use aui::nav::SessionScope;
    let session = |group, session| SidebarRow::Session { scope: SessionScope::Project, group, session };
    let mut rows = vec![SidebarRow::ProjectHead { group: 0 }];
    rows.extend((0..10).map(|i| session(0, i)));
    assert_eq!(reveal_top(&rows, 1, 4, true), 0, "the first row brings its head");
    assert_eq!(reveal_top(&rows, 3, 4, true), 0, "a row three below its head still fits");
    assert_eq!(reveal_top(&rows, 8, 4, true), 5, "too far from its head: the row lands at the bottom");
    assert_eq!(reveal_top(&rows, 8, 4, false), 8, "from below: the row on the top edge");
    assert_eq!(reveal_top(&rows, 0, 4, true), 0, "a head reveals itself");
}

/// B1: a new session gets no sidebar row until its first message is
/// sent — even while it is the open session. Runs `visible_sessions`
/// (not just `is_empty`): the fresh active zero-turn row stays out,
/// the first send reveals it, and a real handoff head with zero own
/// turns keeps its row.
#[gpui::test]
fn b1_fresh_active_session_has_no_row_until_its_first_send(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("b1-empty-row");
    let workspace = dir.to_string_lossy().into_owned();
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    fn empty_entry(id: &str) -> SessionEntry {
        SessionEntry {
            id: id.into(),
            label: crate::sidebar::UNNAMED.into(),
            updated: chrono::Local::now(),
            created: chrono::Local::now(),
            running: false,
            turns: 0,
            hidden: false,
            pinned: false,
            archived: false,
            description: String::new(),
            replayed: false,
            provider: crate::providers::ProviderId::Muse,
            named: false,
            needs_title: false,
            side_marker: false,
            title_pending: false,
            last_ask: None,
            local: false,
            provisional: false,
            turns_unknown: false,
            workspace: None,
            project: None,
            project_name: None,
            attention: Vec::new(),
            approval_command: None,
            pending_question: None,
            turn_started: None,
            last_error: None,
            unread: false,
            branch: None,
            tasks_running: 0,
            using_app: None,
            pages: 0,
            pull_request: None,
            message: None,
        }
    }
    // The open session, with no turns yet: the muse 1.3.0 shape, where
    // `session/list` already lists the draft as a zero-turn wire row.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.push(empty_entry("s-fresh")));
            // A new session is a draft until a turn starts: what keeps
            // the open session's own exemption off it.
            h.open_state.drafts.insert("p-fresh".into(), "s-fresh".into());
            let host = crate::session::SessionHost {
                provider_id: "echo".into(),
                workspace: workspace.clone(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view =
                cx.new(|cx| crate::session::SessionView::new("s-fresh".into(), host, window, cx));
            h.active = Some(view);
            h.invalidate_list(cx);
        });
    });
    let visible = vc.update(|_, cx| {
        baaz.read(cx)
            .visible_sessions(cx)
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>()
    });
    assert!(
        !visible.contains(&"s-fresh".to_owned()),
        "a fresh active zero-turn session has no row, got {visible:?}"
    );
    // The first send reveals it: `first_send_update` marks the row
    // running (`sidebar.rs:939`), which fails `is_empty` on its own.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| {
                let row = list.sessions.iter_mut().find(|entry| entry.id == "s-fresh").expect("fresh row");
                assert!(
                    crate::sidebar::first_send_update(row, Some("Fix the header"), chrono::Local::now(), false),
                    "the first send touches a zero-turn row"
                );
            });
            // The turn started: the session is no draft any more.
            h.open_state.drafts.retain(|_, id| id != "s-fresh");
            h.invalidate_list(cx);
        });
    });
    let visible = vc.update(|_, cx| {
        baaz.read(cx)
            .visible_sessions(cx)
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>()
    });
    assert!(visible.contains(&"s-fresh".to_owned()), "the row appears on the first send");
    // A new session with no project (an unadopted root) has no
    // `drafts` entry to keep the exemption off it: `unsent` does,
    // until its first turn starts.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.push(empty_entry("s-root")));
            h.open_state.unsent.insert("s-root".into());
            let host = crate::session::SessionHost {
                provider_id: "echo".into(),
                workspace: workspace.clone(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view =
                cx.new(|cx| crate::session::SessionView::new("s-root".into(), host, window, cx));
            h.active = Some(view);
            h.invalidate_list(cx);
        });
    });
    let visible = vc.update(|_, cx| {
        baaz.read(cx).visible_sessions(cx).iter().map(|entry| entry.id.clone()).collect::<Vec<_>>()
    });
    assert!(!visible.contains(&"s-root".to_owned()), "an unsent root session has no row, got {visible:?}");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| {
                let row = list.sessions.iter_mut().find(|entry| entry.id == "s-root").expect("root row");
                crate::sidebar::first_send_update(row, Some("Map the folder"), chrono::Local::now(), false);
            });
            h.open_state.unsent.remove("s-root");
            h.invalidate_list(cx);
        });
    });
    let visible = vc.update(|_, cx| {
        baaz.read(cx).visible_sessions(cx).iter().map(|entry| entry.id.clone()).collect::<Vec<_>>()
    });
    assert!(visible.contains(&"s-root".to_owned()), "the root session's row appears on its first send");
    // A real handoff head with zero own turns keeps its row: the
    // two-member chain exempts the head from the empty filter.
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.push(empty_entry("h-src")));
            h.session_list.update(cx, |list, _| list.sessions.push(empty_entry("h-dst")));
            h.set_override("h-src", |meta| meta.handoff_to = Some("h-dst".into()), cx);
            let host = crate::session::SessionHost {
                provider_id: "echo".into(),
                workspace: workspace.clone(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            let view =
                cx.new(|cx| crate::session::SessionView::new("h-dst".into(), host, window, cx));
            h.active = Some(view);
            h.invalidate_list(cx);
        });
    });
    let visible = vc.update(|_, cx| {
        baaz.read(cx)
            .visible_sessions(cx)
            .iter()
            .map(|entry| entry.id.clone())
            .collect::<Vec<_>>()
    });
    assert!(
        visible.contains(&"h-dst".to_owned()),
        "a real handoff head with zero own turns keeps its row, got {visible:?}"
    );
    b3c_teardown(&dir, guard, old);
}

/// A session that was sent to keeps its row at zero turns (live,
/// 2026-10-16): the open session's first turn never settled, so once
/// `running` read false the empty filter dropped the selected row. The
/// open session is never filtered once it is no draft, and a row the
/// stores record a send for — a byline ask, a provider first prompt —
/// is never empty, open or not.
#[gpui::test]
fn a_sent_session_keeps_its_row_when_its_first_turn_never_settles(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("sent-row");
    let workspace = dir.to_string_lossy().into_owned();
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let open = active_view(vc, &workspace, "s-live");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            // The open session: zero turns, not running, unnamed, no
            // draft — the turn started and never settled.
            let mut live = scroll_entry("s-live", "p");
            live.turns = 0;
            live.project = None;
            h.session_list.update(cx, |list, _| list.sessions.push(live));
            // Another session with a recorded ask and zero turns.
            let mut asked = scroll_entry("s-asked", "p");
            asked.turns = 0;
            asked.project = None;
            asked.last_ask = Some("Explain the schema".into());
            h.session_list.update(cx, |list, _| list.sessions.push(asked));
            h.session_list.update(cx, |list, _| {
                // A provider session admitted once: its record holds the
                // first prompt, nothing else.
                crate::provider_sessions::upsert_open(
                    &mut list.provider_sessions, &mut list.overrides,
                    "claude-code",
                    "s-admitted",
                    None,
                    None,
                    None,
                );
            });
            h.session_list.update(cx, |list, _| crate::provider_sessions::note_first_prompt(&list.provider_sessions, &mut list.overrides, "s-admitted", "Draw the db"));
            h.merge_provider_rows(cx);
            // And a true noise row, which still goes.
            let mut noise = scroll_entry("s-noise", "p");
            noise.turns = 0;
            noise.project = None;
            h.session_list.update(cx, |list, _| list.sessions.push(noise));
            h.session_list.update(cx, |list, _| list.sessions_loaded = true);
            h.session_list.update(cx, |list, _| list.index_loaded = true);
            h.active = Some(open.clone());
            h.invalidate_list(cx);
        })
    });
    let visible = vc.update(|_, cx| {
        baaz.read(cx).visible_sessions(cx).iter().map(|entry| entry.id.clone()).collect::<Vec<_>>()
    });
    for id in ["s-live", "s-asked", "s-admitted"] {
        assert!(visible.iter().any(|v| v == id), "{id} keeps its row, got {visible:?}");
    }
    assert!(!visible.iter().any(|v| v == "s-noise"), "a never-sent zero-turn row still goes, got {visible:?}");
    b3c_teardown(&dir, guard, old);
}

/// A session row for the real-path tests below.
fn list_entry(id: &str, pinned: bool) -> SessionEntry {
    let now = chrono::Local::now();
    SessionEntry {
        id: id.to_owned(),
        label: id.to_owned(),
        updated: now,
        created: now,
        running: false,
        turns: 1,
        hidden: false,
        pinned,
        archived: false,
        description: String::new(),
        replayed: false,
        provider: crate::providers::ProviderId::Muse,
        named: true,
        needs_title: false,
        side_marker: false,
        title_pending: false,
        last_ask: None,
        local: false,
        provisional: false,
        turns_unknown: false,
        workspace: None,
        project: None,
        project_name: None,
        attention: Vec::new(),
        approval_command: None,
        pending_question: None,
        turn_started: None,
        last_error: None,
        unread: false,
        branch: None,
        tasks_running: 0,
        using_app: None,
        pages: 0,
        pull_request: None,
        message: None,
    }
}

/// Fill the harness with `n` date-grouped sessions (the last pinned) and
/// mark the lists loaded.
fn load_sessions(h: &mut Harness, n: usize, cx: &mut gpui::App) {
    crate::layout::Layout::stage(cx, |layout| layout.group_by = Some(crate::layout::GroupBy::Date));
    h.session_list.update(cx, |list, _| list.sessions = (0..n).map(|i| list_entry(&format!("s{i}"), i == n - 1)).collect());
    h.session_list.update(cx, |list, _| list.sessions_loaded = true);
    h.session_list.update(cx, |list, _| list.index_loaded = true);
    h.invalidate_list(cx);
}

fn render_once(vc: &mut gpui::VisualTestContext, baaz: &Entity<Harness>) {
    // The root pushes its facts, then the pane renders itself.
    let pane = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.push_sidebar_facts(cx);
            h.sidebar_pane.clone()
        })
    });
    vc.update(|window, cx| {
        pane.update(cx, |pane, cx| {
            let _ = pane.render(window, cx);
        })
    });
}

#[gpui::test]
fn browse_mode_render_leaves_the_session_list_untouched(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("browse-keeps-list");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    vc.update(|_, cx| baaz.update(cx, |h, cx| load_sessions(h, 40, cx)));
    render_once(vc, &baaz);
    let (count, top) = vc.update(|_, cx| {
        pane.update(cx, |h, _| {
            h.list_state.scroll_to(gpui::ListOffset { item_ix: 9, offset_in_item: px(0.0) });
            (h.list_state.item_count(), h.list_state.logical_scroll_top())
        })
    });
    assert!(count > 20, "the sessions area has rows: {count}");
    assert_eq!(top.item_ix, 9);
    vc.update(|_, cx| baaz.update(cx, |_, cx| crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse)));
    render_once(vc, &baaz);
    let (browse_count, browse_top) =
        vc.update(|_, cx| pane.update(cx, |h, _| (h.list_state.item_count(), h.list_state.logical_scroll_top())));
    assert_eq!(browse_count, count, "Browse must not resize the Sessions list state");
    assert_eq!(browse_top.item_ix, top.item_ix);
    assert_eq!(browse_top.offset_in_item, top.offset_in_item);
    vc.update(|_, cx| baaz.update(cx, |_, cx| crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Sessions)));
    render_once(vc, &baaz);
    let back = vc.update(|_, cx| pane.read(cx).list_top());
    assert_eq!(back.item_ix, top.item_ix, "switching back lands where the person was");
    b3c_teardown(&dir, guard, old);
}

#[gpui::test]
fn a_sidebar_wheel_disarms_the_reveal_and_marks_user_scrolled(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("wheel-disarm");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.reveal = Some("s1".to_owned());
            h.reveal_unknown = Some(("s1".to_owned(), 2));
            h.user_scrolled = false;
            h.note_wheel(cx);
            assert!(h.reveal.is_none());
            assert!(h.reveal_unknown.is_none());
            assert!(h.user_scrolled);
        })
    });
    b3c_teardown(&dir, guard, old);
}

#[gpui::test]
fn a_pinned_sessions_reveal_clears_without_scrolling(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("pinned-reveal");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    vc.update(|_, cx| baaz.update(cx, |h, cx| load_sessions(h, 40, cx)));
    render_once(vc, &baaz);
    vc.update(|_, cx| {
        pane.update(cx, |h, cx| {
            h.list_state.scroll_to(gpui::ListOffset { item_ix: 6, offset_in_item: px(0.0) });
            let before = h.list_state.logical_scroll_top();
            let (pinned, grouping) = {
                let list = h.list.read(cx);
                (list.pinned(&h.facts.list, cx), list.grouping(&h.facts.list, cx))
            };
            assert!(pinned.iter().any(|row| row.id.as_ref() == "s39"), "s39 is pinned");
            let rows = flatten_sidebar(&grouping, false);
            h.reveal = Some("s39".to_owned());
            h.reveal_row(&rows, &grouping, "s39", cx);
            assert!(h.reveal.is_none(), "a pinned row is always in view");
            let after = h.list_state.logical_scroll_top();
            assert_eq!((after.item_ix, after.offset_in_item), (before.item_ix, before.offset_in_item));
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// Task 4.7: a window whose root view is the real `Harness`, so the
/// column renders through the shell's `.cached(...)` embed, the way the
/// app draws it.
fn rooted_window(
    cx: &mut TestAppContext,
    args: crate::Args,
) -> (Entity<Harness>, Entity<SidebarPane>, &mut gpui::VisualTestContext) {
    let (baaz, vc) =
        cx.add_window_view(|window, cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx));
    vc.run_until_parked();
    let pane = vc.update(|_, cx| baaz.read(cx).sidebar_pane.clone());
    (baaz, pane, vc)
}

/// The session rows the column draws, `(id, label)`, pinned first: what
/// its model says, date-grouped.
fn drawn_rows(vc: &mut gpui::VisualTestContext, pane: &Entity<SidebarPane>) -> Vec<(String, String)> {
    vc.update(|_, cx| {
        let model = pane.read(cx).model(cx);
        let Grouping::Date(groups) = &*model.grouping else { panic!("the probe groups by date") };
        model
            .pinned
            .iter()
            .chain(groups.iter().flat_map(|group| group.sessions.iter()))
            .map(|row| (row.id.to_string(), row.name.to_string()))
            .collect()
    })
}

/// Task 4.7, done-when: the sidebar re-renders from model events only. A
/// new session row, a title landing and a pin each reach the column
/// through the session list's own event — the pane re-renders and draws
/// the change — with not one notify of the root.
#[gpui::test]
fn a_list_change_redraws_the_column_with_no_root_notify(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("list-redraw");
    let (baaz, pane, vc) = rooted_window(cx, args);
    vc.update(|_, cx| baaz.update(cx, |h, cx| load_sessions(h, 5, cx)));
    vc.run_until_parked();
    let list = vc.update(|_, cx| baaz.read(cx).session_list.clone());
    let root_notifies = Rc::new(Cell::new(0u32));
    let count = root_notifies.clone();
    let _watch = vc.update(|_, cx| cx.observe(&baaz, move |_, _| count.set(count.get() + 1)));
    let renders = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| pane.read(cx).renders);

    // A new session lands in the list.
    let before = renders(vc);
    vc.update(|_, cx| {
        list.update(cx, |list, cx| {
            list.sessions.push(list_entry("s-new", false));
            list.invalidate(cx);
        })
    });
    vc.run_until_parked();
    assert!(renders(vc) > before, "a new row re-renders the column");
    assert!(drawn_rows(vc, &pane).iter().any(|(id, _)| id == "s-new"), "the column draws the new row");

    // A title lands: a one-row change (`RowChanged`).
    let ids: HashSet<String> = std::iter::once("s1".to_owned()).collect();
    let before = renders(vc);
    vc.update(|_, cx| {
        list.update(cx, |list, cx| {
            list.overrides.entry("s1".to_owned()).or_default().name = Some("Landed title".into());
            list.rejoin_scoped(Some(&ids), cx);
        })
    });
    vc.run_until_parked();
    assert!(renders(vc) > before, "a landed title re-renders the column");
    assert!(
        drawn_rows(vc, &pane).iter().any(|(id, label)| id == "s1" && label == "Landed title"),
        "the column draws the landed title"
    );

    // A pin: the row moves to the Pinned section.
    let before = renders(vc);
    vc.update(|_, cx| {
        list.update(cx, |list, cx| {
            list.overrides.entry("s2".to_owned()).or_default().pinned = true;
            list.rejoin_scoped(Some(&std::iter::once("s2".to_owned()).collect()), cx);
        })
    });
    vc.run_until_parked();
    assert!(renders(vc) > before, "a pin re-renders the column");
    assert!(
        vc.update(|_, cx| pane.read(cx).model(cx).pinned.iter().any(|row| row.id.as_ref() == "s2")),
        "the column draws the pin"
    );

    assert_eq!(root_notifies.get(), 0, "no list change notified the root");
    b3c_teardown(&dir, guard, old);
}

/// the Skills nav row shows only while the
/// Skills page works — the provider that manages skills set up — and
/// goes again when it is not.
#[gpui::test]
fn the_skills_row_shows_only_while_skills_are_set_up(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("skills-nav");
    let (baaz, pane, vc) = rooted_window(cx, args);
    let has_skills = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| {
                h.push_sidebar_facts(cx);
            });
            pane.read(cx).model(cx).nav.iter().any(|item| item.id.as_ref() == NAV_SKILLS)
        })
    };
    vc.update(|_, cx| crate::skills_page::note_statuses(&[], cx));
    assert!(!has_skills(vc), "no Skills row while nothing manages skills");
    vc.update(|_, cx| {
        let mut muse = crate::provider_status::ProviderStatus::checking(crate::providers::ProviderId::Muse);
        muse.installed = crate::provider_status::Installed::Yes { version: "1".into(), path: "/x/muse".into() };
        crate::skills_page::note_statuses(&[muse], cx);
    });
    assert!(has_skills(vc), "the Skills row once it is set up");
    vc.update(|_, cx| crate::skills_page::note_statuses(&[], cx));
    assert!(!has_skills(vc), "and gone again when it is not");
    b3c_teardown(&dir, guard, old);
}

/// Task 4.7, the other half: a root notify that changed nothing the
/// column draws re-renders the root (composition) and leaves the cached
/// column alone — no frame-time key, no re-arm. A root fact that did
/// move (a row menu opening) re-renders it.
#[gpui::test]
fn a_root_notify_with_no_list_change_leaves_the_column_alone(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("root-notify");
    let (baaz, pane, vc) = rooted_window(cx, args);
    vc.update(|_, cx| baaz.update(cx, |h, cx| load_sessions(h, 5, cx)));
    vc.run_until_parked();
    let renders = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| pane.read(cx).renders);
    let before = renders(vc);
    take_baaz_root_renders();
    for _ in 0..3 {
        vc.update(|_, cx| baaz.update(cx, |_, cx| cx.notify()));
        vc.run_until_parked();
    }
    assert!(take_baaz_root_renders() > 0, "the root re-rendered");
    assert_eq!(renders(vc), before, "the cached column did not re-render");
    // A fact only the root knows moved: the column takes it.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_row_menu_for("s1".to_owned(), cx)));
    vc.run_until_parked();
    assert!(renders(vc) > before, "an opened row menu re-renders the column");
    assert_eq!(vc.update(|_, cx| pane.read(cx).model(cx).row_menu), Some("s1".into()));
    b3c_teardown(&dir, guard, old);
}

/// Plan 4.9b: the owners notify, not the root. A notify of an owner
/// the root reads in every frame — the overlay stack, the browser, the
/// right pane, the Settings page — re-renders the root on its own, in
/// Sessions and in Browse, so a handler that changed one of them (and
/// facts of the root's own on the same path) needs no root notify.
#[gpui::test]
fn an_owner_the_root_draws_redraws_it_without_a_root_notify(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("owner-redraws-root");
    let (baaz, _pane, vc) = rooted_window(cx, args);
    vc.run_until_parked();
    let root_notifies = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let count = root_notifies.clone();
    let _watch = vc.update(|_, cx| cx.observe(&baaz, move |_, _| count.set(count.get() + 1)));
    for mode in [crate::layout::Mode::Sessions, crate::layout::Mode::Browse] {
        vc.update(|_, cx| crate::layout::Layout::update(cx, |layout| layout.mode = mode));
        vc.run_until_parked();
        let owners: Vec<(&str, gpui::AnyEntity)> = vc.update(|_, cx| {
            let h = baaz.read(cx);
            vec![
                ("overlays", h.overlays.clone().into_any()),
                ("browser", h.browser.clone().into_any()),
                ("right pane", h.right_pane.clone().into_any()),
                ("settings page", h.settings_page.clone().into_any()),
                ("session list", h.session_list.clone().into_any()),
                ("connect screen", h.connect_screen.clone().into_any()),
                ("skills page", h.skills_page.clone().into_any()),
                ("provider model", h.provider_model.clone().into_any()),
                ("terminal dock", h.terminal_dock.clone().into_any()),
            ]
        });
        for (name, owner) in owners {
            take_baaz_root_renders();
            root_notifies.set(0);
            vc.update(|_, cx| cx.notify(owner.entity_id()));
            vc.run_until_parked();
            assert!(take_baaz_root_renders() > 0, "a {name} notify re-rendered the root in {mode:?}");
            assert_eq!(root_notifies.get(), 0, "the root itself was never notified ({name}, {mode:?})");
        }
    }
    // The control: an entity the root never reads redraws nothing.
    let stranger = vc.update(|_, cx| cx.new(|_| ()));
    vc.run_until_parked();
    take_baaz_root_renders();
    vc.update(|_, cx| stranger.update(cx, |_, cx| cx.notify()));
    vc.run_until_parked();
    assert_eq!(take_baaz_root_renders(), 0, "a notify of an entity the root does not read redraws nothing");
    b3c_teardown(&dir, guard, old);
}

/// Plan 4.9c: the sign-in flow is its own entity. A step of the flow
/// (here the device flow failing) notifies the `Login` the Muse sheet
/// draws: the window redraws, the sheet reads the new state, and the
/// root is never notified.
#[gpui::test]
fn the_login_flow_redraws_its_sheet_without_notifying_the_root(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("login-entity-redraws");
    let (baaz, _pane, vc) = rooted_window(cx, args);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_muse_sheet(cx)));
    vc.run_until_parked();
    let login = vc.update(|_, cx| baaz.read(cx).login.clone());
    let (root_notifies, login_notifies) = (std::rc::Rc::new(std::cell::Cell::new(0usize)), std::rc::Rc::new(std::cell::Cell::new(0usize)));
    let (r, l) = (root_notifies.clone(), login_notifies.clone());
    let _watch = vc.update(|_, cx| {
        (cx.observe(&baaz, move |_, _| r.set(r.get() + 1)), cx.observe(&login, move |_, _| l.set(l.get() + 1)))
    });
    take_baaz_root_renders();
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.set_login_state(aui::screens::LoginState::Error { message: "Sign-in failed.".into(), method: None }, cx)
        })
    });
    vc.run_until_parked();
    assert!(login_notifies.get() > 0, "the flow's own entity was notified");
    assert!(take_baaz_root_renders() > 0, "the window redrew the sheet");
    assert_eq!(root_notifies.get(), 0, "the root itself was never notified");
    assert_eq!(vc.update(|_, cx| login.read(cx).state_name()), "error");
    b3c_teardown(&dir, guard, old);
}

/// Plan 4.9c: the sidebar pane owns the divider's drag. A press and a
/// move notify the pane, whose shell (the root, its ancestor) redraws
/// at the new width; the release persists through the layout global.
/// The root is never notified along the way.
#[gpui::test]
fn a_sidebar_drag_redraws_the_shell_without_notifying_the_root(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("sidebar-drag-redraws");
    let (baaz, pane, vc) = rooted_window(cx, args);
    let root_notifies = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let count = root_notifies.clone();
    let _watch = vc.update(|_, cx| cx.observe(&baaz, move |_, _| count.set(count.get() + 1)));
    let start = vc.update(|_, cx| baaz.read(cx).sidebar_width(cx));
    take_baaz_root_renders();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.begin_resize(start, cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| pane.read(cx).resize.active), "the pane holds the drag");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.drag_resize(start + 24.0, cx)));
    vc.run_until_parked();
    assert!(take_baaz_root_renders() > 0, "the shell redrew under the drag");
    let moved = vc.update(|_, cx| baaz.read(cx).sidebar_width(cx));
    assert!((moved - start).abs() > 1.0, "the divider followed the pointer: {start} -> {moved}");
    assert_eq!(root_notifies.get(), 0, "the press and the move never notified the root");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.end_resize(cx)));
    vc.run_until_parked();
    assert!(!vc.update(|_, cx| pane.read(cx).resize.active), "the release settled it");
    assert_eq!(
        vc.update(|_, cx| crate::layout::Layout::get(cx).sidebar_width),
        Some(moved),
        "the release persisted the width"
    );
    // The release's layout write reaches the root through the global's
    // observer (every preference write does), never a notify of the
    // drag's own.
    b3c_teardown(&dir, guard, old);
}

#[gpui::test]
fn the_browse_model_files_tabs_into_folders_pins_and_task_folders(cx: &mut TestAppContext) {
    use crate::browser::Owner;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("browse-model");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let (filed, pinned, session) = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
            h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
            h.browser.update(cx, |browser, _| browser.tabs.ensure_spaces());
            let space = h.browser.read(cx).browse_space();
            let folder = h.browser.update(cx, |bv, _| bv.tabs.add_folder(crate::browser::tabs::PERSONAL, "Reading"));
            let filed = h.browser.update(cx, |browser, _| browser.tabs.open(space.clone(), Owner::Person, "https://filed.example/", None));
            let pinned = h.browser.update(cx, |browser, _| browser.tabs.open(space, Owner::Person, "https://pinned.example/", None));
            let session = h.browser.update(cx, |browser, _| browser.tabs.open(None, Owner::Session("sess-1".into()), "https://task.example/", None));
            h.browser.update(cx, |browser, _| assert!(browser.tabs.set_folder(filed, Some(&folder))));
            h.browser.update(cx, |browser, _| assert!(browser.tabs.set_pinned(pinned, true)));
            (filed, pinned, session)
        })
    });
    let browse = vc.update(|_, cx| baaz.update(cx, |h, cx| h.sidebar_facts(cx).browse));
    let browse = browse.expect("Browse mode carries a browse model");
    assert_eq!(browse.folders.len(), 1);
    assert_eq!(browse.folders[0].name.as_ref(), "Reading");
    let ids: Vec<String> = browse.folders[0].tabs.iter().map(|t| t.id.to_string()).collect();
    assert_eq!(ids, vec![browse_tab_key(filed)]);
    assert_eq!(browse.pins.len(), 1);
    assert_eq!(browse.pins[0].id.as_ref(), browse_tab_key(pinned));
    assert!(browse.tabs.is_empty(), "nothing is left loose in Today");
    assert_eq!(browse.task_folders.len(), 1);
    assert_eq!(browse.task_folders[0].id.as_ref(), "sess-1");
    assert_eq!(browse.task_folders[0].tabs[0].id.as_ref(), browse_tab_key(session));
    b3c_teardown(&dir, guard, old);
}

/// Five sessions, newest first by `updated` (s0 newest), s2 waiting on
/// an approval; Browse mode with its tabs loaded.
fn context_sessions(h: &mut Harness, cx: &mut gpui::App) {
    let now = chrono::Local::now();
    h.session_list.update(cx, |list, _| {
        list.sessions = (0..5)
            .map(|i| {
                let mut entry = list_entry(&format!("s{i}"), false);
                entry.updated = now - chrono::Duration::minutes(i);
                if i == 2 {
                    entry.approval_command = Some("cargo test".into());
                }
                entry
            })
            .collect();
        list.sessions_loaded = true;
        list.index_loaded = true;
    });
    h.invalidate_list(cx);
    h.browser.update(cx, |browser, _| browser.tabs_loaded = true);
    h.browser.update(cx, |browser, _| browser.tabs.ensure_spaces());
}

/// Browse's footer says how many sessions wait and names
/// the session Sessions stood on — the newest one with nothing open,
/// the open one once a session is open — with its row's state.
#[gpui::test]
fn the_browse_footer_names_what_waits_and_the_session_left(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("browse-footer");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let footer = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.sidebar_facts(cx).browse.expect("Browse carries its model")))
    };
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse);
        })
    });
    let browse = footer(vc);
    assert_eq!(browse.needs_you, 1, "one session waits");
    let last = browse.last_session.expect("a session to go back to");
    assert_eq!(last.id.as_ref(), "s0", "nothing open: the newest session");
    assert_eq!(last.state, aui_tokens::AgentState::Idle);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.resume_quiet("s2".into(), window, cx)));
    vc.update(|_, cx| baaz.update(cx, |_, cx| crate::layout::Layout::stage(cx, |layout| layout.mode = crate::layout::Mode::Browse)));
    let last = footer(vc).last_session.expect("the open session");
    assert_eq!(last.id.as_ref(), "s2", "the open session is the one Sessions stood on");
    assert_eq!(last.state, aui_tokens::AgentState::Waiting, "its row's mark: needs you");
    // Nothing waiting: no "Needs you" row.
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.session_list.update(cx, |list, _| list.sessions.iter_mut().for_each(|e| e.approval_command = None));
            h.invalidate_list(cx);
        })
    });
    assert_eq!(footer(vc).needs_you, 0);
    b3c_teardown(&dir, guard, old);
}

/// the footer's rows go back to Sessions — the last
/// session on that session, "Needs you" with its filter on and the
/// first waiting session open.
#[gpui::test]
fn the_browse_footer_rows_go_back_to_sessions(cx: &mut TestAppContext) {
    use aui::screens::sidebar::{BrowseIntent, SidebarIntent};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("browse-footer-routes");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            h.set_mode(crate::layout::Mode::Browse, window, cx);
            h.sidebar_intent(SidebarIntent::Browse(BrowseIntent::LastSession("s1".into())), window, cx);
            assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Sessions);
            assert_eq!(h.active_id(cx).as_deref(), Some("s1"), "back on that session");
            h.set_mode(crate::layout::Mode::Browse, window, cx);
            h.sidebar_intent(SidebarIntent::Browse(BrowseIntent::NeedsYou), window, cx);
            assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Sessions);
            assert!(crate::attention::Notifier::filter_on(cx), "only what waits is listed");
            assert_eq!(h.active_id(cx).as_deref(), Some("s2"), "the first waiting session opens");
            h.toggle_needs_you_filter(cx);
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// a row's page count is the tabs its session owns, and
/// it follows ownership — a kept tab (`Tabs::move_to`) leaves the
/// count, a closed one too.
#[gpui::test]
fn a_rows_page_count_follows_tab_ownership(cx: &mut TestAppContext) {
    use crate::browser::Owner;
    use crate::sidebar::SessionRow as _;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("page-count");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let pages = |vc: &mut gpui::VisualTestContext, id: &str| {
        vc.update(|_, cx| {
            baaz.update(cx, |h, cx| {
                let row = h.visible_sessions(cx).iter().find(|e| e.id == id).cloned().expect("the row");
                assert_eq!(row.summary(chrono::Local::now()).pages, row.pages, "the summary carries it");
                row.pages
            })
        })
    };
    let (a, b) = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            let owner = Owner::Session("s1".into());
            let a = h.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), "https://a.example/", None));
            let b = h.browser.update(cx, |browser, _| browser.tabs.open(None, owner, "https://b.example/", None));
            (a, b)
        })
    });
    assert_eq!(pages(vc, "s1"), 2);
    assert_eq!(pages(vc, "s0"), 0, "a session with no tabs owns no pages");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |browser, _| assert!(browser.tabs.move_to(a, Owner::Person, None)))));
    assert_eq!(pages(vc, "s1"), 1, "a kept tab is the person's");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |browser, _| browser.tabs.close(b))));
    assert_eq!(pages(vc, "s1"), 0, "a closed tab leaves the count");
    b3c_teardown(&dir, guard, old);
}

/// "N pages" opens them — one on the session's Page in
/// Sessions, several in Browse on the session's own tab.
#[gpui::test]
fn a_page_count_opens_the_page_or_browse(cx: &mut TestAppContext) {
    use crate::browser::Owner;
    use aui::nav::RowAction;
    use aui::screens::sidebar::SidebarIntent;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("page-count-open");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            let owner = Owner::Session("s1".into());
            let one = h.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), "https://a.example/", None));
            h.sidebar_intent(SidebarIntent::RowAction("s1".into(), RowAction::Pages), window, cx);
            assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Sessions);
            assert_eq!(h.active_id(cx).as_deref(), Some("s1"), "the session opens");
            assert!(crate::layout::Layout::get(cx).right_open, "its pane opens");
            assert_eq!(crate::layout::right_kind(crate::layout::Layout::get(cx)), crate::layout::RightKind::Browser, "on its Page");
            assert_eq!(h.browser.read(cx).tabs.active_of(&owner, None), Some(one));
            let two = h.browser.update(cx, |browser, _| browser.tabs.open(None, owner.clone(), "https://b.example/", None));
            h.sidebar_intent(SidebarIntent::RowAction("s1".into(), RowAction::Pages), window, cx);
            assert_eq!(crate::layout::Layout::get(cx).mode, crate::layout::Mode::Browse, "several open in Browse");
            assert_eq!(h.browser.read(cx).sidebar_drag.browse_session_tab, Some(two), "on the session's active page");
            assert!(!h.open_session_pages("s0".into(), window, cx), "no pages: nothing opens");
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// Two adopted projects under the hermetic state dir, s0..s4 listed in
/// the first (their folder its root).
fn menu_projects(h: &mut Harness, dir: &std::path::Path, cx: &mut gpui::App) -> (String, String) {
    let (a, b) = (dir.join("alpha"), dir.join("beta"));
    std::fs::create_dir_all(&a).unwrap();
    std::fs::create_dir_all(&b).unwrap();
    let (a_id, b_id) = h.session_list.update(cx, |list, _| (list.projects.add(&a).id.clone(), list.projects.add(&b).id.clone()));
    let root = crate::projects::canonical_str(&a.to_string_lossy());
    h.session_list.update(cx, |list, _| {
        for entry in &mut list.sessions {
            entry.workspace = Some(root.clone());
            entry.project = Some(a_id.clone());
        }
    });
    h.invalidate_list(cx);
    (a_id, b_id)
}

/// the row menu offers per capability and state — Fork only
/// where the provider forks and a turn exists, Continue in… only on a
/// started session, nothing but Unarchive / Reveal / Delete on an
/// archived row, Delete only where Baaz keeps the record.
#[gpui::test]
fn the_row_menu_offers_what_works_for_the_session(cx: &mut TestAppContext) {
    use crate::providers::ProviderId;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("row-menu-offers");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            let (alpha, beta) = menu_projects(h, &dir, cx);
            let offers = h.row_menu_offers("s1", cx);
            // docs/90 10.5: a started session on a provider whose fork
            // passed its probe offers Fork again (1.10 hid it).
            assert!(offers.fork, "Fork is back where a fork keeps its history");
            assert!(offers.reveal, "its folder exists");
            assert!(!offers.delete, "Baaz keeps no record of a session its provider lists");
            assert!(!offers.archived);
            let targets: Vec<(Option<String>, bool)> =
                offers.move_to.iter().map(|t| (t.project.as_ref().map(|p| p.to_string()), t.current)).collect();
            assert!(targets.contains(&(Some(alpha), true)), "its own project, checked: {targets:?}");
            assert!(targets.contains(&(Some(beta), false)), "the other one: {targets:?}");
            assert!(targets.iter().all(|(project, _)| project.is_some()), "no Unfiled under a project root: {targets:?}");
            // A provider that cannot fork offers no Fork.
            let cannot = ProviderId::all().into_iter().find(|id| !crate::providers::offers(*id, provider::Capability::ForkSession));
            if let Some(cannot) = cannot {
                h.session_list.update(cx, |list, _| list.sessions.iter_mut().filter(|e| e.id == "s1").for_each(|e| e.provider = cannot));
                assert!(!h.row_menu_offers("s1", cx).fork, "{cannot:?} cannot fork");
            }
            // A draft (no turns) has nothing to fork or continue.
            h.session_list.update(cx, |list, _| list.sessions.iter_mut().filter(|e| e.id == "s3").for_each(|e| e.turns = 0));
            let draft = h.row_menu_offers("s3", cx);
            assert!(!draft.fork && !draft.continue_in, "a draft offers no Fork and no Continue in…");
            // An archived row: Unarchive, Reveal, Delete only.
            h.session_list.update(cx, |list, _| list.sessions.iter_mut().filter(|e| e.id == "s4").for_each(|e| e.archived = true));
            let archived = h.row_menu_offers("s4", cx);
            assert!(archived.archived && !archived.fork && !archived.continue_in && archived.move_to.is_empty());
            // A recorded session (a provider with no list of its own) can be deleted.
            h.session_list.update(cx, |list, _| {
                crate::provider_sessions::upsert_open(&mut list.provider_sessions, &mut list.overrides, "codex", "s0", None, None, None);
            });
            assert!(h.row_menu_offers("s0", cx).delete);
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// a right-click opens the same menu as the `⋯`, at the
/// pointer, with the same offers.
#[gpui::test]
fn a_right_click_opens_the_rows_menu_at_the_pointer(cx: &mut TestAppContext) {
    use aui::screens::sidebar::SidebarIntent;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("row-menu-right-click");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    let at = gpui::point(px(120.0), px(340.0));
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            h.sidebar_intent(SidebarIntent::RowAction("s1".into(), aui::nav::RowAction::More), window, cx);
            let dots = h.sidebar_facts(cx);
            assert_eq!(dots.row_menu.as_deref(), Some("s1"));
            assert_eq!(dots.row_menu_at, None, "the ⋯ seats it under itself");
            h.sidebar_intent(SidebarIntent::RowMenuAt("s1".into(), at), window, cx);
            let right = h.sidebar_facts(cx);
            assert_eq!(right.row_menu.as_deref(), Some("s1"), "the same row's menu");
            assert_eq!(right.row_menu_at, Some(at), "at the pointer");
            assert_eq!(right.row_menu_offers, dots.row_menu_offers, "the same rows");
            h.sidebar_intent(SidebarIntent::RowMenuAt("s2".into(), at), window, cx);
            assert_eq!(h.open_row_menu(cx).as_deref(), Some("s2"), "another row's right-click replaces it");
        })
    });
    let model = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| h.push_sidebar_facts(cx));
        baaz.read(cx).sidebar_pane.read(cx).model(cx)
    });
    assert_eq!(model.row_menu.as_deref(), Some("s2"));
    assert_eq!(model.row_menu_at, Some(at), "the screen draws it at the pointer");
    b3c_teardown(&dir, guard, old);
}

/// Delete… asks first and says exactly what goes; its
/// button forgets the session; Move to project lists the row under
/// the project picked; Reveal folder hands the folder to the helper.
#[gpui::test]
fn delete_move_and_reveal_do_what_the_rows_say(cx: &mut TestAppContext) {
    use aui::screens::sidebar::SidebarIntent;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("row-menu-actions");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            let (_, beta) = menu_projects(h, &dir, cx);
            // Move to project: listed under beta now, its folder unchanged.
            h.sidebar_intent(SidebarIntent::MoveToProject("s1".into(), Some(beta.clone().into())), window, cx);
            let row = h.session_list.read(cx).sessions.iter().find(|e| e.id == "s1").cloned().unwrap();
            assert_eq!(row.project.as_deref(), Some(beta.as_str()), "listed under the project picked");
            assert!(row.workspace.as_deref().is_some_and(|w| w.ends_with("alpha")), "its folder stays");
            assert!(!h.move_session_to_project("s1", None, cx), "Unfiled is not offered under a project root");
            // Reveal folder: the helper gets the session's folder.
            crate::open_in::REVEALED.with(|r| r.borrow_mut().clear());
            h.sidebar_intent(SidebarIntent::RowAction("s1".into(), aui::nav::RowAction::Reveal), window, cx);
            let revealed = crate::open_in::REVEALED.with(|r| r.borrow().clone());
            assert_eq!(revealed.len(), 1);
            assert!(revealed[0].ends_with("alpha"), "{revealed:?}");
            // Delete…: the confirm first, naming what goes.
            h.session_list.update(cx, |list, _| {
                crate::provider_sessions::upsert_open(&mut list.provider_sessions, &mut list.overrides, "codex", "s0", None, None, None);
            });
            h.sidebar_intent(SidebarIntent::RowAction("s0".into(), aui::nav::RowAction::Delete), window, cx);
            let dialog = h.overlays.read(cx).dialog().cloned().expect("Delete asks first");
            assert_eq!(dialog.action, crate::overlays::DialogAction::DeleteSession);
            assert_eq!(dialog.archive_target.as_deref(), Some("s0"));
            assert_eq!(dialog.primary, "Delete");
            for goes in ["turns", "attachments", "pictures", "hand-off snapshot", "checkpoints", "Trash"] {
                assert!(dialog.detail.contains(goes), "the confirm names {goes}: {}", dialog.detail);
            }
            assert!(!dialog.title.contains("Codex") && !dialog.detail.contains("Codex"), "no provider name in the copy");
            assert!(h.session_list.read(cx).sessions.iter().any(|e| e.id == "s0"), "nothing goes before the button");
            h.confirm_delete_dialog(dialog.archive_target.clone(), window, cx);
            assert!(!h.session_list.read(cx).sessions.iter().any(|e| e.id == "s0"), "its button deletes");
            assert!(!h.session_list.read(cx).provider_sessions.contains_key("s0"));
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// Fork and Continue in… from a row open that session and
/// then its fork picker / its provider menu (the hand-off).
#[gpui::test]
fn fork_and_continue_in_open_the_session_then_act(cx: &mut TestAppContext) {
    use aui::screens::sidebar::SidebarIntent;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("row-menu-follow-ups");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            h.sidebar_intent(SidebarIntent::RowAction("s3".into(), aui::nav::RowAction::ContinueIn), window, cx);
            assert_eq!(h.active_id(cx).as_deref(), Some("s3"), "the session opens");
            assert!(h.overlays.read(cx).is_open(crate::overlays::MenuKind::Provider), "its provider menu opens: Continue in…");
            h.sidebar_intent(SidebarIntent::RowAction("s1".into(), aui::nav::RowAction::Fork), window, cx);
            assert_eq!(h.active_id(cx).as_deref(), Some("s1"));
            assert_eq!(
                h.overlays.read(cx).palette().map(|p| p.kind),
                Some(crate::overlays::PaletteKind::Fork),
                "its fork picker opens"
            );
        })
    });
    b3c_teardown(&dir, guard, old);
}

/// The follow-up the Stage 6 gate listed: after Archive, the centre
/// header named the archived session — the open target outlived the
/// view. It names nothing (or what opened in its place) now.
#[gpui::test]
fn the_header_after_archive_names_what_is_open(cx: &mut TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (dir, guard, old, args) = b3c_state("archive-header");
    let vc = cx.add_empty_window();
    let baaz = b3c_window(vc, args);
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            context_sessions(h, cx);
            h.resume_quiet("s1".into(), window, cx);
            assert_eq!(h.session_header_label(cx).as_deref(), Some("s1"));
            h.archive_session("s1".into(), Some(window), cx);
            let header = h.session_header_label(cx);
            assert_ne!(header.as_deref(), Some("s1"), "the archived title leaves the header");
            assert_eq!(header, h.active_id(cx).and_then(|id| h.collapsed_head_label(&id, cx)), "it names what is open");
            assert_eq!(h.sidebar_facts(cx).selected, h.active_id(cx), "the selection agrees");
        })
    });
    b3c_teardown(&dir, guard, old);
}

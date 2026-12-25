//! The pane shows this session's things: a view
//! pushed on a screen (an image, a full output, an outside text copy) is
//! held for the session it was pushed in, so another session never draws
//! it; an agent's `pane_show` pops the pushed view on the screen it targets
//! and answers what the pane now draws.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{pane_call, reply};
use super::*;

fn files_screen() -> usize {
    crate::right::screen_index(crate::layout::RightKind::Files)
}

/// The pushed view the pane would draw on Files now, with fresh facts.
fn drawn_on_files(baaz: &Entity<Harness>, vc: &mut gpui::VisualTestContext) -> Option<String> {
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            h.with_right_pane(cx, |pane, _| match pane.cache.pushed.get(files_screen()) {
                Some(crate::right_views::Pushed::Image(image)) => Some(image.name.clone()),
                Some(crate::right_views::Pushed::Output(out)) => Some(out.command.clone()),
                Some(crate::right_views::Pushed::Markdown { title, .. }) => Some(title.clone()),
                Some(crate::right_views::Pushed::Screens(screens)) => Some(screens.title.clone()),
                None => None,
            })
        })
    })
}

/// The poster pushed in one session showed in another's pane. A
/// view pushed in session A is A's: B draws its own screen, A gets its view
/// back, and deleting A drops it.
#[gpui::test]
fn an_image_pushed_in_one_session_is_not_drawn_in_another(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("pane-pushed-per-session");
    let root = folder(&state.2, true);
    let (baaz, vc, a) = session_with(cx, &root, scripted_factory());
    let shot = state.2.join("poster.png");
    image::RgbaImage::new(4, 3).save(&shot).expect("a picture");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_image(shot.clone(), cx)));
    assert_eq!(drawn_on_files(&baaz, vc).as_deref(), Some("poster.png"), "A draws its image");

    let first = vc.update(|_, cx| baaz.read(cx).active.clone()).expect("A is open");
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            let host = crate::session::SessionHost {
                provider_id: "echo".to_owned(),
                workspace: root.to_string_lossy().into_owned(),
                overlays: h.overlays.clone(),
                capture: crate::runtime::CaptureToken::default(),
                terminal_host: None,
            };
            h.active = Some(cx.new(|cx| SessionView::new("s-b".to_owned(), host, window, cx)));
        })
    });
    assert_eq!(drawn_on_files(&baaz, vc), None, "B never draws A's image");

    vc.update(|_, cx| baaz.update(cx, |h, _| h.active = Some(first)));
    assert_eq!(drawn_on_files(&baaz, vc).as_deref(), Some("poster.png"), "back in A, its image is still there");

    vc.update(|_, cx| baaz.update(cx, |h, cx| h.forget_sessions(std::slice::from_ref(&a), crate::app::Leave::PutAway, cx)));
    assert_eq!(drawn_on_files(&baaz, vc), None, "A left the list: its pushed view went with it");
    cleanup(&root, state);
}

/// "open brief.md" landed under a text view pushed on Files and
/// still answered success. `pane_show` pops the pushed view, the preview
/// is what draws, and the answer names it.
#[gpui::test]
fn pane_show_over_a_pushed_view_shows_the_preview_and_says_so(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("pane-show-over-pushed");
    let root = folder(&state.2, true);
    std::fs::write(root.join("brief.md"), "# Brief\n\nSome words.\n").expect("brief.md");
    let (baaz, vc, session) = session_with(cx, &root, scripted_factory());
    let copy = state.2.join("found-copy.txt");
    std::fs::write(&copy, "a found session's copy\n").expect("copy");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_right_on(crate::layout::RightKind::Files, cx)));
    assert!(vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_text_file(&copy, cx))), "the copy is pushed");
    assert_eq!(drawn_on_files(&baaz, vc).as_deref(), Some("found-copy.txt"), "setup: the copy stands on Files");

    let out = reply(&pane_call(&baaz, vc, &session, &root, "pane_show", serde_json::json!({"view": "file", "path": "brief.md"})));
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["result"]["draws"], "Files: the preview of brief.md", "the answer says what draws: {out}");
    assert_eq!(drawn_on_files(&baaz, vc), None, "the pushed copy is popped");
    let preview = vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).map(|p| p.path));
    assert_eq!(preview.as_deref(), Some("brief.md"), "the preview is what the screen shows");

    // "Show the file tree" over an open preview: the tree, and it says so.
    let out = reply(&pane_call(&baaz, vc, &session, &root, "pane_show", serde_json::json!({"view": "files"})));
    assert_eq!(out["result"]["draws"], "Files: the file tree", "{out}");
    cleanup(&root, state);
}

/// The pushed views' own bookkeeping: per (session, screen), switching
/// sessions shows only the shown session's, forgetting drops them.
#[test]
fn pushed_views_are_keyed_by_session() {
    use crate::right_views::{ImagePush, Pushed, PushedViews};
    let image = |name: &str| Pushed::Image(ImagePush { name: name.into(), path: name.into(), facts: None, actual: false });
    let mut views = PushedViews::default();
    assert!(views.show("a"));
    views.insert(1, image("a.png"));
    assert!(views.contains(1) && !views.is_empty());
    assert!(views.show("b"));
    assert!(!views.contains(1) && views.is_empty(), "b sees none of a's");
    views.insert(1, image("b.png"));
    assert!(!views.show("b"), "same session: no change");
    views.show("a");
    assert!(matches!(views.get(1), Some(Pushed::Image(i)) if i.name == "a.png"));
    views.forget_sessions(&["a".to_owned()]);
    assert!(views.get(1).is_none());
    views.show("b");
    assert!(matches!(views.get(1), Some(Pushed::Image(i)) if i.name == "b.png"), "b's own stays");
}

/// A brief whose line 74 is the "Risks and open questions" heading, deep
/// enough that it starts well below the first screen.
fn brief_with_risks_at_74() -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push("# Brief".into());
    while lines.len() < 73 {
        let n = lines.len();
        lines.push(String::new());
        lines.push(format!("## Part {n}"));
        lines.push(String::new());
        lines.push(format!("Words about part {n}, enough to fill a line."));
    }
    lines.truncate(73);
    lines.push("## Risks and open questions".into());
    lines.push(String::new());
    lines.push("- The timeline slips.".into());
    lines.push("- Nobody owns the rollout.".into());
    lines.join("\n") + "\n"
}

/// "open brief.md at Risks" opened the
/// rendered file at its top. Opened at line 74, the block holding it is
/// banded and scrolled to the top of the preview; a line no block holds
/// opens the source instead, where the band works.
#[gpui::test]
fn a_markdown_file_opened_at_a_line_shows_that_block(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("pane-md-at-line");
    let root = folder(&state.2, true);
    let brief = brief_with_risks_at_74();
    assert_eq!(brief.lines().nth(73), Some("## Risks and open questions"), "setup: line 74");
    std::fs::write(root.join("brief.md"), &brief).expect("brief.md");
    let (baaz, vc, session) = session_with(cx, &root, scripted_factory());
    let out = reply(&pane_call(&baaz, vc, &session, &root, "pane_show", serde_json::json!({"view": "file", "path": "brief.md", "line": 74})));
    assert_eq!(out["result"]["draws"], "Files: the preview of brief.md", "{out}");
    vc.run_until_parked();
    let (markdown, band) = vc.update(|_, cx| {
        let preview = baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).expect("a preview");
        (matches!(preview.content, crate::right::PreviewContent::Markdown { .. }), preview.highlight)
    });
    assert!(markdown, "it renders");
    assert_eq!(band, Some(74..75), "the line rides with the preview");
    assert_eq!(crate::right::markdown_block(&brief, 74), Some(73..74), "the heading is its own block");
    // Drawn: the banded block sits in the preview's viewport, not below it.
    vc.update(|window, _| window.refresh());
    vc.run_until_parked();
    let (viewport, banded, offset) = vc.update(|_, cx| {
        let scroll = baaz.read(cx).right_pane.read(cx).cache.files_ui.md_scroll.clone();
        (scroll.bounds(), scroll.bounds_for_item(1), scroll.offset())
    });
    let banded = banded.expect("the banded block is laid out");
    assert!(offset.y < gpui::px(0.0), "the preview scrolled down to it (offset {offset:?})");
    assert!(banded.top() + offset.y >= viewport.top() - gpui::px(1.0) && banded.top() + offset.y < viewport.bottom(), "the block is in view: {banded:?} + {offset:?} in {viewport:?}");

    // A line past every block: the source, banded there.
    let out = reply(&pane_call(&baaz, vc, &session, &root, "pane_show", serde_json::json!({"view": "file", "path": "brief.md", "line": 500})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let (text, source) = vc.update(|_, cx| {
        let preview = baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).expect("a preview");
        (matches!(preview.content, crate::right::PreviewContent::Text { .. }), preview.source)
    });
    assert!(text && source, "no block holds line 500: the source opens");
    cleanup(&root, state);
}

/// An agent's `pane_show` of a file outside the
/// project never hands it to the system opener. An image shows in the
/// pane's image view, a small text file in its text view; anything else is
/// refused with the reason.
#[gpui::test]
fn pane_show_outside_the_project_stays_in_the_pane(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("pane-show-outside");
    let root = folder(&state.2, true);
    let (baaz, vc, session) = session_with(cx, &root, scripted_factory());
    let outside = state.2.join("outside");
    std::fs::create_dir_all(&outside).expect("outside");
    let picture = outside.join("side-by-side.png");
    image::RgbaImage::new(4, 3).save(&picture).expect("a picture");
    std::fs::write(outside.join("notes.txt"), "a note\n").expect("text");
    std::fs::write(outside.join("blob.bin"), [0u8, 159, 146, 150, 255]).expect("binary");
    let show = |vc: &mut gpui::VisualTestContext, name: &str| {
        let path = outside.join(name).to_string_lossy().into_owned();
        reply(&pane_call(&baaz, vc, &session, &root, "pane_show", serde_json::json!({"view": "file", "path": path})))
    };

    let out = show(vc, "side-by-side.png");
    assert_eq!(out["result"]["draws"], "Files: the image side-by-side.png", "the image view: {out}");
    assert_eq!(drawn_on_files(&baaz, vc).as_deref(), Some("side-by-side.png"));

    let out = show(vc, "notes.txt");
    assert_eq!(out["result"]["draws"], "Files: the text of notes.txt", "the text view: {out}");

    let out = show(vc, "blob.bin");
    assert_eq!(out["ok"], false, "refused: {out}");
    assert!(out["error"]["error"].as_str().unwrap_or_default().contains("the pane cannot show it"), "{out}");
    // The text view is still what draws: the refusal changed nothing.
    assert_eq!(drawn_on_files(&baaz, vc).as_deref(), Some("notes.txt"));
    cleanup(&root, state);
}

/// Live end check: an Unfiled session ran its agent in its own folder
/// while the Files pane drew the current project's tree and the Changes
/// pane offered Push for the current project's repository. The right pane
/// reads the open session's folder, whatever project is current.
#[gpui::test]
fn the_pane_reads_the_open_sessions_folder_not_the_current_project(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("pane-session-folder");
    let own = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &own, scripted_factory());
    let other = own.with_file_name(format!("{}-other", own.file_name().expect("named").to_string_lossy()));
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(&other).expect("the other project");
    let other = other.canonicalize().expect("canonical");
    // Another project becomes current while the session stays open (an
    // Unfiled session leaves the current project where it was).
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let id = h.session_list.update(cx, |list, _| list.projects.add(&other).id.clone());
            h.session_list.update(cx, |list, _| list.projects.current = Some(id.clone()));
            h.current_project = Some(id);
        })
    });
    let (root, name) = vc.update(|_, cx| baaz.read(cx).right_project(cx)).expect("the pane has a folder");
    assert_eq!(root, own, "the pane reads the session's folder");
    assert_eq!(name, own.file_name().expect("named").to_string_lossy(), "under the session's folder's name");
    let _ = std::fs::remove_dir_all(&other);
    cleanup(&own, state);
}

/// A-029: after a picture was shown, a later file link did nothing — the
/// preview started under the pushed image. A link reveal pops the pushed
/// view, so the preview is what the screen draws.
#[gpui::test]
fn a_link_after_a_picture_shows_its_preview(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("link-after-picture");
    let root = folder(&state.2, true);
    std::fs::write(root.join("guide.md"), "# Guide\n").expect("guide.md");
    let (baaz, vc, _session) = session_with(cx, &root, scripted_factory());
    let shot = root.join("picture.png");
    image::RgbaImage::new(4, 3).save(&shot).expect("a picture");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_image(shot.clone(), cx)));
    assert_eq!(drawn_on_files(&baaz, vc).as_deref(), Some("picture.png"), "setup: the picture stands on Files");
    let guide = root.join("guide.md");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.reveal_link_path(&root, &guide, Some(false), None, cx)));
    assert_eq!(drawn_on_files(&baaz, vc), None, "the picture is popped");
    let preview = vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).map(|p| p.path));
    assert_eq!(preview.as_deref(), Some("guide.md"), "the link's preview is on top");
    cleanup(&root, state);
}

/// A-029 seed 2: the Page toggle over a pushed note lit while the note
/// stayed on screen (and a first click closed the pane). While a pushed
/// view stands on the screen no toggle is lit, and a toggle's click pops it
/// and shows that screen.
#[gpui::test]
fn a_pane_toggle_over_a_pushed_view_shows_its_screen(cx: &mut gpui::TestAppContext) {
    use crate::layout::RightKind;
    let state = hermetic_state("toggle-over-pushed");
    let root = folder(&state.2, true);
    let (baaz, vc, _session) = session_with(cx, &root, scripted_factory());
    let note = state.2.join("memory-note.md");
    std::fs::write(&note, "# A memory note\n\nRemembered.\n").expect("note");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_right_on(RightKind::Files, cx)));
    assert!(vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_text_file(&note, cx))), "the note is pushed");
    assert!(
        !vc.update(|_, cx| baaz.update(cx, |h, cx| h.pane_toggle_lit(RightKind::Files, cx))),
        "no toggle is lit while the note covers the screen"
    );
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.pane_toggle_click(RightKind::Files, cx)));
    assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_open), "the click never closes the pane");
    assert_eq!(drawn_on_files(&baaz, vc), None, "the note is popped: the tree shows");
    assert!(vc.update(|_, cx| baaz.update(cx, |h, cx| h.pane_toggle_lit(RightKind::Files, cx))), "now Files is lit");

    // The same over the Page: the toggle shows the Page.
    assert!(vc.update(|_, cx| baaz.update(cx, |h, cx| h.show_text_file(&note, cx))));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.pane_toggle_click(RightKind::Browser, cx)));
    assert_eq!(vc.update(|_, cx| crate::layout::right_kind(crate::layout::Layout::get(cx))), RightKind::Browser);
    let on_page = vc.update(|_, cx| {
        baaz.update(cx, |h, cx| h.with_right_pane(cx, |pane, _| pane.cache.pushed.contains(crate::right::screen_index(RightKind::Browser))))
    });
    assert!(!on_page, "nothing covers the Page");
    cleanup(&root, state);
}

/// A-030: a folder link while a file preview is open left the preview on
/// screen. A folder reveal closes the preview and shows the tree.
#[gpui::test]
fn a_folder_link_over_a_preview_shows_the_tree(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("folder-over-preview");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join("src")).expect("src");
    std::fs::write(root.join("guide.md"), "# Guide\n").expect("guide.md");
    let (baaz, vc, _session) = session_with(cx, &root, scripted_factory());
    let guide = root.join("guide.md");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.reveal_link_path(&root, &guide, Some(false), None, cx)));
    let preview = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).map(|p| p.path));
    assert_eq!(preview(vc).as_deref(), Some("guide.md"), "setup: guide.md previews");
    let src = root.join("src");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.reveal_link_path(&root, &src, Some(true), None, cx)));
    assert_eq!(preview(vc), None, "the folder link leaves the preview for the tree");
    cleanup(&root, state);
}

/// A-053: text typed in the empty Page's address field in one session
/// showed in another's. A session switch drops the field; the same
/// session keeps it.
#[gpui::test]
fn the_empty_pages_address_is_per_session(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let mut cache = crate::right::RightCache::default();
    cache.show_pushed_for("a");
    let input = vc.update(|window, cx| cx.new(|cx| gpui_kit::base::input::InputState::new(window, cx)));
    cache.page_address = Some(input);
    cache.show_pushed_for("a");
    assert!(cache.page_address.is_some(), "the same session keeps its field");
    cache.show_pushed_for("b");
    assert!(cache.page_address.is_none(), "another session starts empty");
}

/// A-012: closing the last page left a fresh blank page that read
/// "Opening the page" while it started. Only a tab asked for an address
/// reads "Opening"; a blank one nobody asked anything of is "No page yet".
#[test]
fn a_fresh_blank_page_is_no_page_yet() {
    use crate::right_page::page_opening;
    assert!(page_opening(true, true, true), "a first address slow to answer");
    assert!(!page_opening(true, true, false), "a fresh blank page starting up");
    assert!(!page_opening(false, true, true), "a page with an address shows itself");
}

/// A-015: an Unfiled session's terminal drew nothing (or opened where Baaz
/// was launched): the dock read the current project, not the session's
/// folder. The dock, like Files and Changes, reads the session's folder.
#[gpui::test]
fn the_dock_reads_the_open_sessions_folder(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("dock-session-folder");
    let own = folder(&state.2, true);
    let (baaz, vc, _) = session_with(cx, &own, scripted_factory());
    let other = own.with_file_name(format!("{}-other", own.file_name().expect("named").to_string_lossy()));
    let _ = std::fs::remove_dir_all(&other);
    std::fs::create_dir_all(&other).expect("the other project");
    let other = other.canonicalize().expect("canonical");
    vc.update(|_, cx| {
        baaz.update(cx, |h, cx| {
            let id = h.session_list.update(cx, |list, _| list.projects.add(&other).id.clone());
            h.session_list.update(cx, |list, _| list.projects.current = Some(id.clone()));
            h.current_project = Some(id);
        })
    });
    let dock = vc.update(|_, cx| baaz.read(cx).dock_facts(cx).project);
    assert_eq!(dock.as_deref(), Some(own.as_path()), "the dock reads the session's folder");
    // With no project current at all (a launch from elsewhere), still the session's.
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.session_list.update(cx, |list, _| list.projects.current = None);
        h.current_project = None;
    }));
    let dock = vc.update(|_, cx| baaz.read(cx).dock_facts(cx).project);
    assert_eq!(dock.as_deref(), Some(own.as_path()), "no project current: still the session's folder");
    let _ = std::fs::remove_dir_all(&other);
    cleanup(&own, state);
}

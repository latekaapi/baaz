use crate::test_support::*;
/// docs/90 10.3: a `file://` page's file, decoded; other pages have none.
#[test]
fn a_file_page_names_its_file_and_no_other_page_does() {
    let abs = std::path::Path::new("/Users/me/My Site/index #1.html");
    assert_eq!(super::page_file_of(&super::file_url(abs)).as_deref(), Some(abs));
    assert_eq!(super::page_file_of("file:///tmp/a.html#top").as_deref(), Some(std::path::Path::new("/tmp/a.html")));
    assert_eq!(super::page_file_of("file:///tmp/a.html?x=1").as_deref(), Some(std::path::Path::new("/tmp/a.html")));
    assert_eq!(super::page_file_of("http://localhost:3000/index.html"), None);
    assert_eq!(super::page_file_of("https://example.com"), None);
}


#[test]
fn only_the_foreground_agent_flips_the_visible_pane() {
    // Review finding (Z7b): a background session's agent opening its
    // browser must not flip the person's visible pane.
    assert!(super::agent_open_flips_visible_pane(Some("a"), "a"));
    assert!(!super::agent_open_flips_visible_pane(Some("a"), "b"));
    assert!(!super::agent_open_flips_visible_pane(None, "b"));
}

use super::*;
use gpui::TestAppContext;

fn temp_root(name: &str) -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("baaz-right-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

// ── B8b: this session first, the rest below ──

fn status_file(path: &str, added: u32, removed: u32) -> FileChange {
    FileChange { path: path.to_owned(), change: ChangeKind::Modified, added, removed }
}

#[test]
fn session_files_come_first_in_edit_order_and_others_stay_below() {
    // B8b: a session with two Edit blocks lists those two files first
    // (in edit order) and every other working-tree file below.
    let root = std::path::Path::new("/work/tree");
    let files = vec![
        status_file("docs/guide.md", 2, 1),
        status_file("src/b.rs", 8, 3),
        status_file("src/a.rs", 5, 0),
    ];
    let edits = vec!["src/b.rs".to_owned(), "src/a.rs".to_owned()];
    let (session, other) = partition_session_files(&files, &edits, root);
    let session_paths: Vec<&str> = session
        .iter()
        .map(|change| change.path.as_str())
        .collect();
    let other_paths: Vec<&str> = other
        .iter()
        .map(|change| change.path.as_str())
        .collect();
    assert_eq!(session_paths, vec!["src/b.rs", "src/a.rs"]);
    assert_eq!(other_paths, vec!["docs/guide.md"]);
}

#[test]
fn outside_transcript_links_reveal_runnable_files() {
    for (name, dir) in [("Tool.app", true), ("launch.CoMmAnD", false), ("job.workflow", true),
        ("profile.terminal", false), ("tool", false), ("alias", false), ("build.sh", false)] {
        assert_eq!(outside_link(Path::new(name), dir), OutsideLink::Finder, "{name}");
    }
    assert_eq!(outside_link(Path::new("note.md"), false), OutsideLink::Text);
    assert_eq!(outside_link(Path::new("diagram.pdf"), false), OutsideLink::Page);
}

#[test]
fn absolute_edit_targets_still_match_relative_status_paths() {
    let root = std::path::Path::new("/work/tree");
    let files = vec![status_file("src/a.rs", 1, 1)];
    let edits = vec!["/work/tree/src/a.rs".to_owned()];
    let (session, other) = partition_session_files(&files, &edits, root);
    assert_eq!(session.len(), 1);
    assert!(other.is_empty());
    // An edit the tree does not contain matches nothing, and a repeat
    // never duplicates a row.
    let edits = vec![
        "nope.rs".to_owned(),
        "/work/tree/src/a.rs".to_owned(),
        "src/a.rs".to_owned(),
    ];
    let (session, other) = partition_session_files(&files, &edits, root);
    assert_eq!(session.len(), 1);
    assert!(other.is_empty());
}

#[test]
fn a_suffix_only_edit_never_matches() {
    // B8c: the old `ends_with("/<status path>")` let a root-level `a.rs`
    // claim an edit to `/work/src/a.rs`. Matching is exact now: the
    // edit relativized against the root must equal the whole status path.
    let root = std::path::Path::new("/work");
    let files = vec![status_file("a.rs", 1, 1)];
    let edits = vec!["/work/src/a.rs".to_owned()];
    let (session, other) = partition_session_files(&files, &edits, root);
    assert!(session.is_empty());
    assert_eq!(other.len(), 1);
    // An edit outside the root matches nothing either.
    let edits = vec!["/elsewhere/a.rs".to_owned()];
    let (session, other) = partition_session_files(&files, &edits, root);
    assert!(session.is_empty());
    assert_eq!(other.len(), 1);
}

#[test]
fn an_empty_session_leaves_the_whole_tree_for_other_changes() {
    let root = std::path::Path::new("/work/tree");
    let files = vec![status_file("src/a.rs", 1, 1)];
    let (session, other) = partition_session_files(&files, &[], root);
    assert!(session.is_empty());
    assert_eq!(other.len(), 1);
}

// ── the file walk ──

#[test]
fn the_walk_lists_one_level_and_skips_vendored_dirs() {
    let root = temp_root("walk");
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("inner.txt"), "inner").unwrap();
    for skipped in SKIP_DIRS {
        std::fs::create_dir_all(root.join(skipped)).unwrap();
        std::fs::write(root.join(skipped).join("x"), "x").unwrap();
    }
    let (nodes, truncated) = walk_root_capped(&root, FILE_WALK_CAP);
    assert!(!truncated);
    let names: Vec<String> = nodes.iter().map(|node| node.name.to_string()).collect();
    assert_eq!(names, vec!["a.txt".to_string(), "sub".to_string()]);
    assert!(nodes.iter().all(|node| node.depth == 0));
    assert!(nodes[1].is_dir());
    assert!(!nodes[0].is_dir());
    let _ = std::fs::remove_dir_all(&root);
}

/// A git worktree's `.git` is a FILE, not a directory. The skip must be
/// by name alone: the directory-shaped test above passes either way, so
/// only this one fails if the `is_dir &&` guard comes back.
#[test]
fn the_walk_skips_a_file_shaped_dot_git() {
    let root = temp_root("walk-worktree");
    std::fs::write(root.join("a.txt"), "a").unwrap();
    std::fs::write(root.join(".git"), "gitdir: /somewhere/else\n").unwrap();
    let (nodes, _) = walk_root_capped(&root, FILE_WALK_CAP);
    let names: Vec<String> = nodes.iter().map(|node| node.name.to_string()).collect();
    assert_eq!(
        names,
        vec!["a.txt".to_string()],
        "a file-shaped .git must be skipped too"
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn the_walk_caps_huge_directories() {
    let root = temp_root("walk-cap");
    for index in 0..5 {
        std::fs::write(root.join(format!("f{index}.txt")), "x").unwrap();
    }
    let (nodes, truncated) = walk_root_capped(&root, 3);
    // D6: the folder shows its first three, then its faint line.
    assert_eq!(nodes.iter().filter(|n| !n.note).count(), 3);
    assert!(nodes.last().is_some_and(|n| n.note && n.name.contains("first 3 of 5")), "{:?}", nodes.last());
    assert!(truncated);
    let _ = std::fs::remove_dir_all(&root);
}

/// Live 2026-10-19: the folder cap is per folder — the siblings after a
/// capped, open folder still list.
#[test]
fn folders_after_a_capped_folder_still_list() {
    let root = temp_root("walk-capped-sibling");
    std::fs::create_dir_all(root.join("big")).unwrap();
    std::fs::create_dir_all(root.join("src")).unwrap();
    for index in 0..(FILE_WALK_CAP + 50) {
        std::fs::write(root.join("big").join(format!("f{index}.txt")), "x").unwrap();
    }
    std::fs::write(root.join("src/main.rs"), "fn main() {}").unwrap();
    let mut cache = RightCache::default();
    let expanded: HashSet<String> = ["big".to_string(), "src".to_string()].into();
    let (nodes, _) = walk_root_expanded_cached(&root, FILE_WALK_CAP, &expanded, cache.dir_cache_for_root(&root));
    assert!(nodes.iter().any(|n| n.note), "the capped folder ends with its line");
    assert!(nodes.iter().any(|n| n.id.as_ref() == "src"), "src follows the capped folder");
    assert!(nodes.iter().any(|n| n.id.as_ref() == "src/main.rs"), "and lists its file");
    let _ = std::fs::remove_dir_all(&root);
}

/// H1: a huge directory is read bounded — never sorted-and-truncated
/// from an unbounded Vec. 2000 entries collect at most `cap + 1` (the
/// `+ 1` probe) while the listing still truncates at the cap.
#[test]
fn a_huge_directory_is_read_bounded() {
    let root = temp_root("walk-bounded");
    for index in 0..2000 {
        std::fs::write(root.join(format!("f{index:04}.txt")), "x").unwrap();
    }
    let mut cache = RightCache::default();
    reset_io_count();
    let (nodes, truncated) = walk_root_expanded_cached(
        &root,
        FILE_WALK_CAP,
        &HashSet::new(),
        cache.dir_cache_for_root(&root),
    );
    assert!(truncated, "2000 entries over a 300 cap must truncate");
    assert_eq!(nodes.iter().filter(|n| !n.note).count(), FILE_WALK_CAP);
    assert!(nodes.last().is_some_and(|n| n.note && n.name.contains("of 2,000")));
    assert!(
        walk_collected_count() <= FILE_WALK_CAP + 1,
        "the read must stay bounded, held {}",
        walk_collected_count()
    );
    let names: Vec<&str> = nodes.iter().filter(|n| !n.note).map(|n| n.name.as_ref()).collect();
    assert_eq!(names.first(), Some(&"f0000.txt"));
    assert_eq!(names.last(), Some(&"f0299.txt"), "the folder's real first 300, alphabetically");
    let _ = std::fs::remove_dir_all(&root);
}

/// H1: two refreshes of a root with an expanded 2000-file directory read
/// that directory once, then not at all — until a new file moves its
/// mtime, which re-reads just that directory.
#[test]
fn unchanged_expanded_directories_are_not_reread() {
    let root = temp_root("walk-dir-cache");
    std::fs::create_dir_all(root.join("big")).unwrap();
    for index in 0..2000 {
        std::fs::write(root.join("big").join(format!("f{index:04}.txt")), "x").unwrap();
    }
    let mut expanded = HashSet::new();
    expanded.insert("big".to_string());
    let mut cache = RightCache::default();
    reset_io_count();
    let (nodes, truncated) = walk_root_expanded_cached(
        &root,
        FILE_WALK_CAP,
        &expanded,
        cache.dir_cache_for_root(&root),
    );
    assert!(truncated);
    // `big` itself plus its first 300 (each folder caps on its own now).
    assert_eq!(nodes.iter().filter(|n| !n.note).count(), FILE_WALK_CAP + 1);
    let first_reads = io_count();
    assert!(first_reads > 0, "the first refresh must read");
    let first_hits = cache_hit_count();
    // Nothing changed: the second refresh replays both directories.
    let (again, _) = walk_root_expanded_cached(
        &root,
        FILE_WALK_CAP,
        &expanded,
        cache.dir_cache_for_root(&root),
    );
    assert_eq!(again.len(), nodes.len());
    assert_eq!(
        io_count(),
        first_reads,
        "an unchanged tree must not re-read any directory (would re-read on the old wholesale walk)"
    );
    assert!(
        cache_hit_count() > first_hits,
        "both directories must replay from the cache"
    );
    // A new file moves only `big`'s mtime: only `big` is re-read.
    std::fs::write(root.join("big").join("f2000.txt"), "x").unwrap();
    let (later, truncated) = walk_root_expanded_cached(
        &root,
        FILE_WALK_CAP,
        &expanded,
        cache.dir_cache_for_root(&root),
    );
    assert!(truncated);
    assert_eq!(later.iter().filter(|n| !n.note).count(), FILE_WALK_CAP + 1);
    assert!(
        io_count() > first_reads,
        "a changed directory must be re-read"
    );
    let _ = std::fs::remove_dir_all(&root);
}

/// H1: the preview follows the file. A rewrite (here a longer one, so
/// the size stamp moves even on a coarse-mtime filesystem) reloads on
/// the next refresh; an unchanged file reloads nothing; a deleted file
/// lands the existing not-found card instead of stale text.
#[test]
fn a_previewed_file_rewritten_on_disk_reloads_on_refresh() {
    let root = temp_root("preview-follows");
    std::fs::write(root.join("doc.txt"), "version one\n").unwrap();
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, &root, "doc.txt", None, false);
    let probe = probe_file_preview(&root.join("doc.txt"));
    assert!(land_file_preview(&mut cache, &root, "doc.txt", probe));
    let preview = cache.preview_for(&root).expect("a preview must be open");
    assert!(
        matches!(&preview.content, PreviewContent::Text { code, .. } if code.contains("version one")),
        "unexpected content: {:?}",
        preview.content
    );
    // Unchanged: no reload.
    assert!(
        preview_reload_for(&root, &preview).is_none(),
        "an unchanged file must not reload"
    );
    // Rewritten: the next refresh reloads and lands the new bytes.
    std::fs::write(root.join("doc.txt"), "version two, rewritten at length\n").unwrap();
    let preview = cache.preview_for(&root).expect("the preview stays open");
    let reload = preview_reload_for(&root, &preview).expect("a rewritten file must reload");
    assert_eq!(reload.id, "doc.txt");
    assert!(apply_preview_reload(&mut cache, &root, reload));
    let preview = cache.preview_for(&root).expect("the preview stays open");
    assert!(
        matches!(&preview.content, PreviewContent::Text { code, .. } if code.contains("version two")),
        "the preview must show the new bytes, got: {:?}",
        preview.content
    );
    // Settled again: no further reload.
    let preview = cache.preview_for(&root).expect("the preview stays open");
    assert!(preview_reload_for(&root, &preview).is_none());
    // Deleted: the existing not-found card, not the stale text.
    std::fs::remove_file(root.join("doc.txt")).unwrap();
    let preview = cache.preview_for(&root).expect("the preview stays open");
    let reload = preview_reload_for(&root, &preview).expect("a deleted file must reload");
    assert!(apply_preview_reload(&mut cache, &root, reload));
    let preview = cache.preview_for(&root).expect("a preview must be open");
    assert!(
        matches!(&preview.content, PreviewContent::Card { meta } if meta.contains("gone")),
        "a deleted file must show the not-found card, got: {:?}",
        preview.content
    );
    // The gone card never loops: nothing more to reload.
    let preview = cache.preview_for(&root).expect("a preview must be open");
    assert!(preview_reload_for(&root, &preview).is_none());
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn preview_reload_lands_the_snapshot_even_if_the_file_changes_again() {
    let root = temp_root("preview-reload-snapshot");
    let id = "note.md";
    let path = root.join(id);
    std::fs::write(&path, "# original").unwrap();
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, &root, id, Some(1..2), true);
    assert!(land_file_preview(&mut cache, &root, id, probe_file_preview(&path)));

    let rewritten = "# rewritten snapshot";
    std::fs::write(&path, rewritten).unwrap();
    let preview = cache.preview_for(&root).unwrap();
    let reload = preview_reload_for(&root, &preview).unwrap();
    std::fs::remove_file(&path).unwrap();
    assert!(apply_preview_reload(&mut cache, &root, reload));

    let preview = cache.preview_for(&root).unwrap();
    assert_eq!(preview_text_shown(&preview), Some(rewritten));
    assert_eq!(preview.size, rewritten.len() as u64);
    assert_eq!(preview.highlight, Some(1..2));
    assert!(preview.source);
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn file_icons_follow_extensions() {
    assert_eq!(file_type_for("a.ts"), FileType::Ts);
    assert_eq!(file_type_for("a.tsx"), FileType::Tsx);
    assert_eq!(file_type_for("a.json"), FileType::Json);
    assert_eq!(file_type_for("a.md"), FileType::Md);
    assert_eq!(file_type_for("Cargo.lock"), FileType::Lock);
    assert_eq!(file_type_for("a.test.ts"), FileType::Test);
    assert_eq!(file_type_for("a.png"), FileType::Image);
    assert_eq!(file_type_for("main.rs"), FileType::File);
}

// ── the file preview ──

#[test]
fn preview_languages_come_from_the_extension() {
    assert_eq!(preview_language("main.rs"), "rust");
    assert_eq!(preview_language("probe.py"), "python");
    assert_eq!(preview_language("app.tsx"), "tsx");
    assert_eq!(preview_language("data.json"), "json");
    assert_eq!(preview_language("note.md"), "markdown");
    assert_eq!(preview_language("run.sh"), "bash");
    assert_eq!(preview_language("Makefile"), "text");
    assert_eq!(preview_language(".gitignore"), "text");
}

#[test]
fn selecting_a_text_file_holds_its_path_and_language() {
    let root = temp_root("preview-text");
    std::fs::write(root.join("hello.rs"), "fn main() {}\n").unwrap();
    let mut cache = RightCache::default();
    // The click lands the selection and the loading state at once and
    // asks for the background read.
    mark_file_preview_loading(&mut cache, &root, "hello.rs", None, false);
    let preview = cache.preview_for(&root).expect("a preview must be open");
    assert_eq!(preview.path, "hello.rs");
    assert_eq!(preview.name, "hello.rs");
    assert_eq!(preview.language, "rust");
    assert_eq!(preview.content, PreviewContent::Loading);
    assert_eq!(cache.selected_for(&root).as_deref(), Some("hello.rs"));
    // The background read lands the bytes as text with the language.
    let probe = probe_file_preview(&root.join("hello.rs"));
    assert!(land_file_preview(&mut cache, &root, "hello.rs", probe));
    let preview = cache.preview_for(&root).expect("the preview stays open");
    assert!(
        matches!(&preview.content, PreviewContent::Text { language, code }
            if language == "rust" && code.contains("fn main")),
        "unexpected content: {:?}",
        preview.content
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn selecting_a_markdown_file_holds_markdown() {
    let root = temp_root("preview-md");
    std::fs::write(root.join("note.md"), "# Title\n\nbody\n").unwrap();
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, &root, "note.md", None, false);
    let probe = probe_file_preview(&root.join("note.md"));
    assert!(land_file_preview(&mut cache, &root, "note.md", probe));
    let preview = cache.preview_for(&root).expect("the preview stays open");
    assert_eq!(preview.language, "markdown");
    assert!(
        matches!(&preview.content, PreviewContent::Markdown { text } if text.contains("body")),
        "unexpected content: {:?}",
        preview.content
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_folder_toggles_open_and_closed() {
    let root = temp_root("preview-toggle");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("sub").join("inner.txt"), "inner\n").unwrap();
    let mut cache = RightCache::default();
    // Closed: one level only.
    let (nodes, _) = walk_root_expanded(&root, FILE_WALK_CAP, &cache.expanded_for(&root));
    assert!(nodes.iter().all(|node| node.depth == 0));
    assert!(!nodes.iter().any(|node| node.id.as_ref() == "sub/inner.txt"));
    // Open: the child row arrives under its directory.
    assert!(toggle_expanded(&mut cache, &root, "sub"));
    let (nodes, _) = walk_root_expanded(&root, FILE_WALK_CAP, &cache.expanded_for(&root));
    assert!(nodes
        .iter()
        .any(|node| node.id.as_ref() == "sub/inner.txt" && node.depth == 1));
    assert!(nodes
        .iter()
        .find(|node| node.id.as_ref() == "sub")
        .is_some_and(|node| node.open == Some(true)));
    // Closed again: back to one level.
    assert!(!toggle_expanded(&mut cache, &root, "sub"));
    let (nodes, _) = walk_root_expanded(&root, FILE_WALK_CAP, &cache.expanded_for(&root));
    assert!(!nodes.iter().any(|node| node.id.as_ref() == "sub/inner.txt"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_large_or_binary_file_gets_the_card() {
    let root = temp_root("preview-card");
    let mut cache = RightCache::default();
    // Oversized: the probe reports its size without reading the bytes.
    let big = root.join("big.bin");
    std::fs::write(&big, vec![b'x'; (PREVIEW_MAX_BYTES + 1) as usize]).unwrap();
    mark_file_preview_loading(&mut cache, &root, "big.bin", None, false);
    let probe = probe_file_preview(&big);
    assert!(matches!(probe, PreviewProbe::TooLarge(..)));
    assert!(land_file_preview(&mut cache, &root, "big.bin", probe));
    let preview = cache.preview_for(&root).expect("a preview must be open");
    assert!(
        matches!(&preview.content, PreviewContent::Card { meta } if meta.contains("too large")),
        "unexpected content: {:?}",
        preview.content
    );
    // Binary: small enough to read, but not UTF-8 — the landing cards it.
    std::fs::write(root.join("blob"), [0x89, 0x50, 0x4e, 0x47, 0xff, 0xfe]).unwrap();
    mark_file_preview_loading(&mut cache, &root, "blob", None, false);
    let probe = probe_file_preview(&root.join("blob"));
    assert!(land_file_preview(&mut cache, &root, "blob", probe));
    let preview = cache.preview_for(&root).expect("the preview stays open");
    assert!(
        matches!(&preview.content, PreviewContent::Card { meta } if meta.contains("binary")),
        "unexpected content: {:?}",
        preview.content
    );
    // A failed read cards it too.
    mark_file_preview_loading(&mut cache, &root, "blob", None, false);
    assert!(land_file_preview(&mut cache, &root, "blob", PreviewProbe::File(6, None, None)));
    assert!(matches!(
        cache.preview_for(&root).map(|preview| preview.content),
        Some(PreviewContent::Card { .. })
    ));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn closing_a_preview_keeps_the_selected_marker() {
    let root = temp_root("preview-close");
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, &root, "a.txt", None, false);
    assert!(close_file_preview(&mut cache, &root));
    assert!(
        cache.preview_for(&root).is_none(),
        "the preview must be gone"
    );
    assert!(
        !close_file_preview(&mut cache, &root),
        "closing twice reports nothing open"
    );
    // The tree still marks the row the preview showed.
    let (nodes, _) = walk_root_capped(&root, FILE_WALK_CAP);
    let nodes = mark_selected(nodes, cache.selected_for(&root).as_deref());
    assert!(nodes
        .iter()
        .any(|node| node.id.as_ref() == "a.txt" && node.selected));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_stale_preview_landing_changes_nothing() {
    let root = temp_root("preview-stale");
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, &root, "a.txt", None, false);
    // The selection moved on before the first read landed.
    mark_file_preview_loading(&mut cache, &root, "b.txt", None, false);
    let probe = probe_file_preview(&root.join("a.txt"));
    assert!(!land_file_preview(&mut cache, &root, "a.txt", probe));
    let preview = cache.preview_for(&root).expect("the preview stays open");
    assert_eq!(preview.path, "b.txt");
    assert_eq!(preview.content, PreviewContent::Loading);
    let _ = std::fs::remove_dir_all(&root);
}

// ── the inert handlers, invoked directly ──

/// Select and Toggle no longer toast: they preview and expand through
/// the exact handler the pane wires up, on a hermetic [`Harness`].
/// Only Search stays inert.
#[gpui::test]
fn files_select_and_toggle_act_instead_of_toasting(cx: &mut TestAppContext) {
    let state = hermetic_state("files-actions");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = vc.update(|window, cx| {
        use gpui::AppContext as _;
        cx.new(|cx| {
            Harness::new(
                crate::Args::test(&state.2),
                crate::runtime::CaptureToken::default(),
                window,
                cx,
            )
        })
    });
    std::fs::write(state.2.join("note.md"), "# Note\n\nhello\n").unwrap();
    std::fs::create_dir_all(state.2.join("sub")).unwrap();
    std::fs::write(state.2.join("sub").join("inner.txt"), "inner\n").unwrap();
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.show_right(crate::layout::RightKind::Files, cx)
        })
    });
    vc.run_until_parked();
    let root = vc
        .update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root))
        .expect("the hermetic workspace is adopted at boot");
    vc.update(|_, cx| {
        baaz.read(cx).right_pane.clone().update(cx, |pane, cx| {
            pane.begin_file_preview_for(&root, "note.md", cx);
            pane.toggle_files_dir(&root, "sub", cx);
        })
    });
    vc.run_until_parked();
    // Select opened the markdown preview (bytes land off the click),
    // Toggle expanded the directory — neither toasted.
    let preview = vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.preview_for(&root));
    let Some(preview) = preview else {
        panic!("selecting note.md must open a preview");
    };
    assert_eq!(preview.path, "note.md");
    assert!(
        matches!(&preview.content, PreviewContent::Markdown { text } if text.contains("hello")),
        "unexpected preview content: {:?}",
        preview.content
    );
    assert!(
        vc.update(|_, cx| baaz
            .read(cx)
            .right_pane
            .read(cx)
            .cache
            .expanded_for(&root)
            .contains("sub")),
        "toggling sub must expand it"
    );
    // The re-read the toggle requested draws the child row.
    let nodes = vc
        .update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.files_for(&root))
        .expect("the refresh lands the listing")
        .0;
    assert!(
        nodes
            .iter()
            .any(|node| node.id.as_ref() == "sub/inner.txt" && node.depth == 1),
        "an open directory shows its children: {:?}",
        nodes
            .iter()
            .map(|node| node.id.to_string())
            .collect::<Vec<_>>()
    );
    restore_state(state);
}

/// Task 4.3: the pane is its own entity. A refresh of a real git
/// repository — the pane's own, as its file watch runs it — lands on the
/// pane and notifies the pane alone: the root is never notified. The
/// next frame draws the new row, so the pane's notify reaches the screen
/// (the root composes it uncached).
#[gpui::test]
fn a_refresh_lands_on_the_pane_without_notifying_the_root(cx: &mut TestAppContext) {
    use gpui::IntoElement as _;
    use std::cell::Cell;
    use std::rc::Rc;
    let state = hermetic_state("pane-entity");
    let repo = state.2.join("repo");
    std::fs::create_dir_all(&repo).unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(&repo)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@t")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@t")
            .output()
            .unwrap();
        assert!(out.status.success(), "{args:?}: {}", String::from_utf8_lossy(&out.stderr));
    };
    git(&["init", "-q", "-b", "main"]);
    std::fs::write(repo.join("a.txt"), "a\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-qm", "base"]);
    std::fs::write(repo.join("b.txt"), "b\n").unwrap();
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    // The window boots with the pane standing open on Changes, so the
    // first frame lays it out at its width (an open by hand animates).
    cx.update(|cx| {
        crate::layout::Layout::init(cx);
        crate::layout::Layout::stage(cx, |layout| {
            layout.right_open = true;
            layout.right_kind = Some(RightKind::Changes);
        });
    });
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &repo);
    macro_rules! draw {
        () => {
            vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(1440.), gpui::px(900.)), |_, _| {
                baaz.clone().into_any_element()
            })
        };
    }
    // Signed in, so the shell (and the pane in it) draws.
    sign_in(vc, &baaz);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.refresh_right_now(cx)));
    vc.run_until_parked();
    let pane = vc.update(|_, cx| baaz.read(cx).right_pane.clone());
    let root = vc.update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root)).expect("the repo is the project");
    let rows = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            pane.read(cx)
                .cache
                .git_for(&root)
                .flatten()
                .map(|tree| tree.files.iter().map(|f| f.path.clone()).collect::<Vec<_>>())
                .unwrap_or_default()
        })
    };
    assert!(rows(vc).iter().any(|path| path == "b.txt"), "the open read the repo: {:?}", rows(vc));
    draw!();
    assert_eq!(crate::right_pane::drawn_changes(), Some(1), "the pane draws the one change (b.txt)");
    // Whatever the signed-in frame set going settles first.
    vc.run_until_parked();
    let (pane_notes, root_notes) = (Rc::new(Cell::new(0usize)), Rc::new(Cell::new(0usize)));
    let _watch = vc.update(|_, cx| {
        let (p, r) = (pane_notes.clone(), root_notes.clone());
        (
            cx.observe(&pane, move |_, _| p.set(p.get() + 1)),
            cx.observe(&baaz, move |_, _| r.set(r.get() + 1)),
        )
    });
    std::fs::write(repo.join("c.txt"), "c\n").unwrap();
    vc.update(|_, cx| pane.update(cx, |pane, cx| pane.refresh_now(cx)));
    vc.run_until_parked();
    assert!(rows(vc).iter().any(|path| path == "c.txt"), "the refresh landed the new file: {:?}", rows(vc));
    assert!(pane_notes.get() > 0, "the landing notifies the pane");
    assert_eq!(root_notes.get(), 0, "the root is not notified for the pane's own data");
    draw!();
    assert_eq!(crate::right_pane::drawn_changes(), Some(2), "the next frame draws the new row too");
    restore_state(state);
}

/// Owner 2026-10-31: the code preview soft-wraps by default; the Wrap
/// button and ⌥Z flip it for every file and keep it in the layout.
#[gpui::test]
fn the_code_preview_wraps_and_alt_z_flips_it(cx: &mut TestAppContext) {
    let state = hermetic_state("files-wrap");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    std::fs::write(state.2.join("long.py"), format!("x = {}\n", "1 + ".repeat(200))).unwrap();
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.show_right(crate::layout::RightKind::Files, cx)));
    vc.run_until_parked();
    let root = vc.update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root)).expect("the hermetic workspace is adopted at boot");
    vc.update(|_, cx| baaz.read(cx).right_pane.clone().update(cx, |pane, cx| pane.begin_file_preview_for(&root, "long.py", cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).code_preview_open()), "a .py file previews as code");
    assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).code_wrap), "wrapping is on by default");
    // ⌥Z is the preview body's key (VS Code's Toggle Word Wrap); the
    // Wrap button and the key both land in `toggle_code_wrap`.
    assert!(crate::right_files::is_wrap_key(&crate::keymap::parse_keystroke("alt-z").unwrap()));
    assert!(!crate::right_files::is_wrap_key(&crate::keymap::parse_keystroke("cmd-alt-z").unwrap()));
    assert!(!crate::right_files::is_wrap_key(&crate::keymap::parse_keystroke("z").unwrap()));
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.right_pane.update(cx, |pane, cx| pane.toggle_code_wrap(cx))));
    assert!(!vc.update(|_, cx| crate::layout::Layout::get(cx).code_wrap), "the toggle turns wrapping off, in the layout");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.right_pane.update(cx, |pane, cx| pane.toggle_code_wrap(cx))));
    assert!(vc.update(|_, cx| crate::layout::Layout::get(cx).code_wrap), "the Wrap button turns it back on");
    restore_state(state);
}

/// Z7a: the Browser pane's nav actions belong to the webview now, not to
/// [`inert`] — Back/Forward/Reload/Screenshot/Console/annotate reach the
/// session's [`WebviewState`](aui_webview::WebviewState) through the
/// library's `webview_pane`. What this pins is the data contract the pane
/// renders: navigating the state moves the URL the nav row shows, and the
/// scripted backend (what tests and captures run on) is never native.
/// what is typed over a suggested commit message replaces it; the
/// person's own words are gone on with.
#[gpui::test]
fn a_suggested_commit_message_is_typed_over(cx: &mut TestAppContext) {
    let state = hermetic_state("commit-suggestion");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    let root = state.2.clone();
    let mut opened_with = |message: &str, edited: bool| {
        vc.update(|window, cx| {
            let pane = baaz.read(cx).right_pane.clone();
            pane.update(cx, |pane, cx| {
                let ui = pane.changes_ui(&root);
                ui.message = message.to_owned();
                ui.message_edited = edited;
                pane.edit_commit_message(&root, window, cx);
                pane.changes_ui(&root).editor.clone().expect("the box opened").read(cx).selected_range()
            })
        })
    };
    assert_eq!(opened_with("Add a function", false), 0..14);
    assert_eq!(opened_with("My own words", true), 12..12);
}

/// A suggested message stands over the files Commit would take;
/// with every one unticked it goes, and one still being written does not
/// land. The person's own words stay.
#[gpui::test]
fn a_suggestion_goes_with_the_files_it_was_for(cx: &mut TestAppContext) {
    let state = hermetic_state("commit-suggestion-ticks");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    let root = state.2.clone();
    let mut unticked = |message: &str, edited: bool, late: Option<&str>| {
        vc.update(|_, cx| {
            let pane = baaz.read(cx).right_pane.clone();
            pane.update(cx, |pane, cx| {
                let file = aui_protocol::FileChange { path: "a.py".into(), change: aui_protocol::ChangeKind::Modified, added: 1, removed: 0 };
                let tree = crate::git_ops::GitTree { files: vec![file], ..Default::default() };
                pane.cache.git = Some(Stamped { root: root.clone(), at: std::time::Instant::now(), value: Some(tree) });
                let ui = pane.changes_ui(&root);
                ui.ticks.insert("a.py".into(), false);
                ui.message = message.to_owned();
                ui.message_edited = edited;
                ui.drafted_for = (!edited).then_some(1);
                pane.draft_for_ticks(&root, cx);
                if let Some(late) = late {
                    pane.land_draft(&root, crate::right_changes::DraftKind::Commit, Some(late.to_owned()), cx);
                }
                pane.changes_ui(&root).message.clone()
            })
        })
    };
    assert_eq!(unticked("Add a function", false, None), "");
    assert_eq!(unticked("", false, Some("Add a function")), "");
    assert_eq!(unticked("My own words", true, Some("Add a function")), "My own words");
}

#[gpui::test]
fn browser_pane_state_drives_the_nav_row(cx: &mut TestAppContext) {
    let vc = cx.add_empty_window();
    vc.update(|_, cx| {
        let state = cx.new(|cx| {
            aui_webview::WebviewState::new(Box::new(aui_webview::FakeWebBackend::new()), cx)
        });
        assert!(
            !state.read(cx).is_native(),
            "the scripted page is gpui, never a native overlay"
        );
        state.update(cx, |state, _| state.navigate("https://example.com"));
        assert_eq!(state.read(cx).url().as_ref(), "https://example.com");
    });
}

/// B9: `expand_to` stands every ancestor — and the folder itself —
/// open, keeping whatever was already open.
#[test]
fn expand_to_opens_every_ancestor() {
    let root = temp_root("expand-to");
    let mut cache = RightCache::default();
    expand_to(&mut cache, &root, "crates/baaz/src");
    let open = cache.expanded_for(&root);
    assert!(open.contains("crates"), "the top ancestor opens");
    assert!(open.contains("crates/baaz"), "the middle ancestor opens");
    assert!(open.contains("crates/baaz/src"), "the folder itself opens");
    // Insert-only: a second reveal keeps the first folder's state.
    expand_to(&mut cache, &root, "docs");
    let open = cache.expanded_for(&root);
    assert!(
        open.contains("crates/baaz/src"),
        "the earlier folder stays open"
    );
    assert!(open.contains("docs"), "the new folder opens");
    let _ = std::fs::remove_dir_all(&root);
}

/// B9: selecting a directory moves the marker onto it and never
/// previews — a folder reveal shows the tree, not a file.
#[test]
fn selecting_a_directory_sets_selection_and_no_preview() {
    let root = temp_root("select-dir");
    std::fs::create_dir_all(root.join("crates/baaz/src")).unwrap();
    let mut cache = RightCache::default();
    select_dir(&mut cache, &root, "crates/baaz/src");
    assert_eq!(
        cache.selected_for(&root).as_deref(),
        Some("crates/baaz/src")
    );
    assert!(
        cache.preview_for(&root).is_none(),
        "a folder reveal previews nothing"
    );
    let open = cache.expanded_for(&root);
    assert!(open.contains("crates") && open.contains("crates/baaz/src"));
    let _ = std::fs::remove_dir_all(&root);
}

/// B9: a file preview opened with a line band keeps it from the
/// loading state through the landed bytes.
#[test]
fn a_file_preview_carries_its_line_band() {
    let root = temp_root("preview-line");
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/main.rs"), "fn main() {}\n").unwrap();
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, &root, "src/main.rs", Some(2..3), false);
    assert_eq!(
        cache
            .preview_for(&root)
            .and_then(|preview| preview.highlight),
        Some(2..3),
        "the loading state already carries the band"
    );
    let probe = probe_file_preview(&root.join("src/main.rs"));
    assert!(land_file_preview(&mut cache, &root, "src/main.rs", probe));
    let preview = cache.preview_for(&root).expect("a preview");
    assert_eq!(
        preview.highlight,
        Some(2..3),
        "the landed bytes keep the band"
    );
    assert_eq!(preview.language, "rust", "a .rs file previews as rust");
    let _ = std::fs::remove_dir_all(&root);
}

/// The probe/mark/land trio against a real directory.
fn landed(root: &std::path::Path, id: &str) -> (RightCache, bool) {
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, root, id, None, false);
    let probe = probe_file_preview(&root.join(id));
    let changed = land_file_preview(&mut cache, root, id, probe);
    (cache, changed)
}

#[gpui::test]
fn files_distinguishes_a_deleted_folder_from_an_empty_one(cx: &mut TestAppContext) {
    let state = hermetic_state("files-unavailable");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    let root = state.2.join("orchard");
    let mut cache = RightCache::default();
    let mut shows_tree = || {
        cache.apply_snapshot(read_snapshot(&root), Instant::now());
        assert_eq!(cache.folder_gone(&root), !root.is_dir());
        assert!(!cache.folder_gone(&state.2), "the missing state belongs to this root alone");
        vc.update(|window, cx| {
            let focus = cx.focus_handle();
            baaz.read(cx).right_pane.clone().update(cx, |_, cx| {
                let project = Some((root.clone(), "Orchard".into()));
                crate::right_files::files_screen(&cache, project, 400.0, &focus, window, cx).0.is_some()
            })
        })
    };
    std::fs::create_dir(&root).unwrap();
    assert!(shows_tree(), "an existing empty folder still offers file search");
    std::fs::remove_dir(&root).unwrap();
    assert!(!shows_tree(), "a deleted folder must show the gone state instead of an empty tree");
    std::fs::create_dir(&root).unwrap();
    assert!(shows_tree(), "the next refresh reflects a restored folder");
    crate::store::flush_all();
    restore_state(state);
}

#[test]
fn landing_a_missing_path_shows_the_gone_card() {
    let root = temp_root("land-gone");
    let (cache, changed) = landed(&root, "nope.txt");
    assert!(changed);
    let preview = cache.preview_for(&root).expect("preview stays open");
    assert!(
        matches!(&preview.content, PreviewContent::Card { meta } if meta.starts_with("The file is gone")),
        "{:?}",
        preview.content
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn landing_a_directory_closes_the_preview_and_expands_it() {
    let root = temp_root("land-dir");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    let (cache, changed) = landed(&root, "sub");
    assert!(changed);
    assert!(cache.preview_for(&root).is_none());
    assert!(cache.expanded_for(&root).contains("sub"));
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn landing_an_oversized_file_shows_the_too_large_card_with_its_size() {
    let root = temp_root("land-big");
    std::fs::write(root.join("big.bin"), vec![b'x'; (PREVIEW_MAX_BYTES + 1) as usize]).unwrap();
    let (cache, changed) = landed(&root, "big.bin");
    assert!(changed);
    let preview = cache.preview_for(&root).expect("preview");
    assert_eq!(preview.size, PREVIEW_MAX_BYTES + 1);
    assert!(preview.mtime.is_some());
    assert!(
        matches!(&preview.content, PreviewContent::Card { meta } if meta.contains("too large")),
        "{:?}",
        preview.content
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn landing_a_small_text_file_shows_its_text_with_size_and_mtime() {
    let root = temp_root("land-text");
    std::fs::write(root.join("a.txt"), "hello\n").unwrap();
    let (cache, changed) = landed(&root, "a.txt");
    assert!(changed);
    let preview = cache.preview_for(&root).expect("preview");
    assert_eq!(preview.size, 6);
    assert!(preview.mtime.is_some());
    assert!(
        matches!(&preview.content, PreviewContent::Text { code, .. } if code == "hello\n"),
        "{:?}",
        preview.content
    );
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_stale_landing_after_the_selection_moved_changes_nothing() {
    let root = temp_root("land-stale");
    std::fs::write(root.join("a.txt"), "a\n").unwrap();
    std::fs::write(root.join("b.txt"), "b\n").unwrap();
    let mut cache = RightCache::default();
    mark_file_preview_loading(&mut cache, &root, "a.txt", None, false);
    mark_file_preview_loading(&mut cache, &root, "b.txt", None, false);
    let probe = probe_file_preview(&root.join("a.txt"));
    assert!(!land_file_preview(&mut cache, &root, "a.txt", probe));
    let preview = cache.preview_for(&root).expect("preview");
    assert_eq!(preview.path, "b.txt");
    assert_eq!(preview.content, PreviewContent::Loading);
    assert_eq!(preview.size, 0);
    let _ = std::fs::remove_dir_all(&root);
}


/// HTML, SVG and PDF render in the Page; the rest previews.
#[test]
fn pages_open_html_svg_and_pdf() {
    assert!(super::opens_in_page("site/index.HTML"));
    assert!(super::opens_in_page("logo.svg"));
    assert!(super::opens_in_page("report.pdf"));
    assert!(!super::opens_in_page("notes.md"));
}

/// The file-drop cover lasts only while the drag does. A drag
/// that leaves the window, or drops where the session column does not
/// catch it, used to leave the cover up for good — every session's Page
/// hidden under its URL until the next drop on the column.
#[gpui::test]
fn a_file_drag_that_ends_elsewhere_uncovers_the_page(cx: &mut TestAppContext) {
    use gpui::{ExternalPaths, FileDropEvent, PlatformInput};
    let state = hermetic_state("drop-cover");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    vc.run_until_parked();
    let at = gpui::point(gpui::px(700.0), gpui::px(400.0));
    let paths = || ExternalPaths(vec![state.2.join("dragged.txt")].into());
    let drop = |vc: &mut gpui::VisualTestContext, event: FileDropEvent| {
        vc.update(|window, cx| {
            window.dispatch_event(PlatformInput::FileDrop(event), cx);
        });
        vc.run_until_parked();
    };
    // What the column's drag-move does while a drag is over it.
    let raise = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.browser.update(cx, |browser, _| browser.sidebar_drag.drop_cover = true)));
    };
    let covered = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).browser.read(cx).sidebar_drag.drop_cover);
    for (name, end) in [("left the window", FileDropEvent::Exited), ("dropped elsewhere", FileDropEvent::Submit { position: at })] {
        drop(vc, FileDropEvent::Entered { position: at, paths: paths() });
        raise(vc);
        drop(vc, FileDropEvent::Pending { position: at });
        vc.update(|window, _| window.refresh());
        vc.run_until_parked();
        assert!(covered(vc), "{name}: the cover stands while the drag is over the window");
        drop(vc, end);
        vc.update(|window, _| window.refresh());
        vc.run_until_parked();
        assert!(!covered(vc), "{name}: the cover comes off when the drag ends");
    }
    restore_state(state);
}

/// An agent's `browser_navigate` in a session that is not on
/// screen gets a page registered for its tools. Only the session on
/// screen, with the pane open on the Page, used to get one, so the tool
/// waited out the job and answered "the page did not answer".
#[gpui::test]
fn an_agent_in_a_background_session_gets_its_page(cx: &mut TestAppContext) {
    let state = hermetic_state("agent-page");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    vc.run_until_parked();
    let page = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).terminal_service.page_tools.test_browser_state("bg-agent"));
    assert!(page(vc).is_none(), "no page before the agent asks for one");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_browser_for_agent("bg-agent", cx)));
    vc.run_until_parked();
    assert!(page(vc).is_some(), "the background session's tools have a page to act on");
    assert_ne!(
        vc.update(|_, cx| baaz.read(cx).browser_key(cx)),
        "bg-agent",
        "the session is not the one on screen"
    );
    restore_state(state);
}

/// A-036, A-047, A-054: window shortcuts after the keyboard leaves a
/// focusable. A click in the pane focused nothing in it, so ⌘[ (Back,
/// bound in the pane's context) never reached the pane on a file
/// preview; and with the keyboard on the window root (a click in the
/// transcript, the pane, or an empty field's frame), the shortcuts whose
/// handlers sat on the chat column (⌘⇧D, ⌃`, ⌘F) dispatched into the
/// void. A click in the pane now focuses the pane, and those handlers sit
/// on the root.
#[gpui::test]
fn window_shortcuts_reach_their_handlers_wherever_the_keyboard_rests(cx: &mut TestAppContext) {
    let state = hermetic_state("focus-family");
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    cx.update(|cx| {
        crate::app::bind_keys(cx);
    });
    let (baaz, vc) = cx.add_window_view(|window, cx| {
        Harness::new(crate::Args::test(&state.2), crate::runtime::CaptureToken::default(), window, cx)
    });
    std::fs::write(state.2.join("note.txt"), "hello\n").unwrap();
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.show_right(crate::layout::RightKind::Files, cx)));
    vc.run_until_parked();
    let root = vc.update(|_, cx| baaz.read(cx).right_project(cx).map(|(root, _)| root)).expect("the hermetic workspace is adopted at boot");
    vc.update(|_, cx| baaz.read(cx).right_pane.clone().update(cx, |pane, cx| pane.begin_file_preview_for(&root, "note.txt", cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).is_some()), "the preview is open");
    // The keyboard on the window root: ⌘⇧D still shows Changes.
    vc.update(|window, cx| {
        let focus = baaz.read(cx).window_sync.focus_root.clone();
        window.focus(&focus, cx);
    });
    vc.simulate_keystrokes("cmd-shift-d");
    vc.run_until_parked();
    assert_eq!(vc.update(|_, cx| crate::layout::Layout::get(cx).right_kind), Some(crate::layout::RightKind::Changes), "⌘⇧D from the root");
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.select_right(crate::layout::RightKind::Files, cx)));
    vc.update(|_, cx| baaz.read(cx).right_pane.clone().update(cx, |pane, cx| pane.begin_file_preview_for(&root, "note.txt", cx)));
    vc.run_until_parked();
    // A click in the pane, then ⌘[: Back leaves the preview. The
    // pane settles open first (a test clock never runs the open slide).
    vc.update(|window, cx| {
        let pane = baaz.read(cx).right_pane.clone();
        pane.update(cx, |pane, _| pane.snap = true);
        window.refresh();
    });
    vc.run_until_parked();
    let bounds = vc.debug_bounds("right-screen-files").expect("the Files screen is drawn");
    // On the title row's name, where nothing in the pane took the
    // keyboard before (the preview body focuses itself on a press).
    let on_title = gpui::point(bounds.center().x, bounds.origin.y + gpui::px(22.0));
    vc.simulate_click(on_title, gpui::Modifiers::none());
    assert!(
        vc.update(|window, _| window.context_stack().iter().any(|context| context.contains("RightPane"))),
        "a press in the pane gives it the keyboard"
    );
    vc.simulate_keystrokes("cmd-[");
    vc.run_until_parked();
    assert!(vc.update(|_, cx| baaz.read(cx).right_pane.read(cx).cache.preview_for(&root).is_none()), "⌘[ after a click in the pane goes back");
    restore_state(state);
}

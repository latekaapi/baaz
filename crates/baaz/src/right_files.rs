//! D6's Files screen in Baaz (docs/43 §2.4–2.5, §4): the project tree with
//! git letters and faint ignored paths, its filter, a capped folder's line,
//! the keyboard, and the file preview as a pushed view — code (banded on a
//! link's lines), Markdown that reads like an answer, an image, a file Baaz
//! does not show, a file that is gone.

use aui::util::ScrollAxisLock as _;
use aui::util::ElementExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use aui::workbench::{
    code_skeleton, code_view, file_tree, filter_bar, image_facts, image_missing, image_view, pane_action, pushed_row,
    secondary_action, skeleton_rows, state_block, FileNode, FileTreeAction,
};
use aui_icons::{FileType, IconName};
use aui_tokens::{scale, ActiveAui};
use gpui::{div, prelude::*, px, AnyElement, Context, Entity, IntoElement, SharedString, Window};
use gpui_kit::base::input::InputState;
use gpui_kit::base::v_flex;

use crate::right_pane::RightPane;
use crate::right::{FilePreview, PreviewContent, RightCache};
use crate::layout::LayoutGlobal as _;

/// A text preview's split lines: (path, text length, lines).
type LinesMemo = (String, usize, Arc<Vec<String>>);

/// Files' own UI state: the filter and the keyboard cursor.
#[derive(Default)]
pub(crate) struct FilesUi {
    /// The filter field while it stands open.
    pub filter: Option<Entity<InputState>>,
    /// Every file path in the project (for the filter), read once per open.
    pub all_paths: Option<(PathBuf, Arc<Vec<String>>)>,
    pub all_paths_reading: bool,
    /// The row the keyboard is on.
    pub cursor: Option<String>,
    /// The code preview's lines, split once per loaded file.
    pub lines_memo: std::cell::RefCell<Option<LinesMemo>>,
    /// The reveal token the code view last banded with.
    pub band_token: u64,
    /// The rendered Markdown preview's scroll, so an open at a line lands
    /// on its block (docs/90 8.3).
    pub md_scroll: gpui::ScrollHandle,
    /// Whether this open already scrolled the rendered preview to its
    /// band: once per open, never against the reader's own scrolling.
    pub md_band_scrolled: std::cell::Cell<bool>,
}

/// The lines of a text preview, split once per file and kept.
fn preview_lines(ui: &FilesUi, preview: &FilePreview, code: &str) -> Arc<Vec<String>> {
    let mut memo = ui.lines_memo.borrow_mut();
    if let Some((path, len, lines)) = memo.as_ref() {
        if *path == preview.path && *len == code.len() {
            return lines.clone();
        }
    }
    let lines: Arc<Vec<String>> = Arc::new(code.lines().map(str::to_string).collect());
    *memo = Some((preview.path.clone(), code.len(), lines.clone()));
    lines
}

/// What a file Baaz does not show is, by its extension.
fn kind_of(name: &str) -> String {
    let ext = name.rsplit_once('.').map(|(_, e)| e.to_ascii_lowercase()).unwrap_or_default();
    match ext.as_str() {
        "db" | "sqlite" | "sqlite3" => "SQLite database".into(),
        "zip" => "ZIP archive".into(),
        "gz" | "tgz" => "gzip archive".into(),
        "pdf" => "PDF document".into(),
        "wasm" => "WebAssembly module".into(),
        "" => "Binary file".into(),
        other => format!("{} file", other.to_uppercase()),
    }
}

/// Bytes as the canvas writes them: `4.2 MB`, `312 KB`.
fn size_label(bytes: u64) -> String {
    if bytes >= 1024 * 1024 {
        format!("{:.1} MB", bytes as f64 / (1024.0 * 1024.0))
    } else {
        format!("{} KB", bytes.div_ceil(1024))
    }
}

/// The filter's matches over `paths`: every file whose path contains the
/// query (case-insensitive), with its folders open above it — nothing else.
pub(crate) fn filtered_nodes(paths: &[String], query: &str) -> (Vec<FileNode>, usize) {
    let q = query.trim().to_lowercase();
    let mut matches: Vec<&String> = paths.iter().filter(|p| p.to_lowercase().contains(&q)).collect();
    matches.sort();
    let count = matches.len();
    let mut nodes = Vec::new();
    let mut emitted: std::collections::HashSet<String> = std::collections::HashSet::new();
    for path in matches.into_iter().take(300) {
        let parts: Vec<&str> = path.split('/').collect();
        for depth in 0..parts.len() {
            let id = parts[..=depth].join("/");
            if depth + 1 < parts.len() {
                if emitted.insert(id.clone()) {
                    nodes.push(FileNode::dir(id, parts[depth].to_string(), true).depth(depth));
                }
            } else {
                nodes.push(FileNode::file(id, parts[depth].to_string(), file_type(parts[depth])).depth(depth));
            }
        }
    }
    (nodes, count)
}

fn file_type(name: &str) -> FileType {
    let l = name.to_ascii_lowercase();
    if l.ends_with(".json") {
        FileType::Json
    } else if l.ends_with(".lock") {
        FileType::Lock
    } else {
        FileType::File
    }
}

/// Every file in the project for the filter: `git ls-files` (tracked and
/// untracked, ignores honoured) in a repo, else a walk that skips the
/// vendored folders. Blocking.
fn list_all_paths(root: &Path) -> Vec<String> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    if let Some(out) = crate::git_ops::spawn("git", root, &["ls-files", "--cached", "--others", "--exclude-standard", "-z"], None, false).and_then(|j| j.finish(deadline)) {
        if out.ok {
            return out.text.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect();
        }
    }
    let mut paths = Vec::new();
    for entry in ignore::WalkBuilder::new(root).hidden(false).build().flatten().take(50_000) {
        if entry.file_type().is_some_and(|t| t.is_file()) {
            if let Ok(rel) = entry.path().strip_prefix(root) {
                paths.push(rel.to_string_lossy().into_owned());
            }
        }
    }
    paths
}

impl RightPane {
    /// Open (or focus) Files' filter (⌘F, /, the row's search button).
    pub(crate) fn open_files_filter(&mut self, root: &Path, window: &mut Window, cx: &mut Context<Self>) {
        if self.cache.files_ui.filter.is_none() {
            let state = cx.new(|cx| InputState::new(window, cx).placeholder("Filter files"));
            cx.observe(&state, |_, _, cx| cx.notify()).detach();
            self.cache.files_ui.filter = Some(state);
        }
        if let Some(state) = &self.cache.files_ui.filter {
            let focus = gpui::Focusable::focus_handle(state.read(cx), cx);
            window.focus(&focus, cx);
        }
        let stale = self.cache.files_ui.all_paths.as_ref().is_none_or(|(r, _)| r != root);
        if stale && !self.cache.files_ui.all_paths_reading {
            self.cache.files_ui.all_paths_reading = true;
            let root = root.to_path_buf();
            cx.spawn(async move |this, cx| {
                let r = root.clone();
                let paths = cx.background_executor().spawn(async move { list_all_paths(&r) }).await;
                let _ = this.update(cx, |this: &mut Self, cx| {
                    this.cache.files_ui.all_paths = Some((root, Arc::new(paths)));
                    this.cache.files_ui.all_paths_reading = false;
                    cx.notify();
                });
            })
            .detach();
        }
        cx.notify();
    }

    /// Esc in the filter: clear it and close it.
    pub(crate) fn close_files_filter(&mut self, cx: &mut Context<Self>) -> bool {
        let open = self.cache.files_ui.filter.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    /// A key in the Files screen (docs/43 §4): ↑ ↓ move, → opens a folder or
    /// enters it, ← closes or goes to the parent, ⏎ previews, ⌘F or /
    /// opens the filter, Esc closes the filter or pops the preview.
    pub(crate) fn files_key(&mut self, key: &str, cmd: bool, nodes: &[FileNode], root: &Path, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if (key == "f" && cmd) || (key == "/" && !cmd) {
            self.open_files_filter(root, window, cx);
            return true;
        }
        if key == "escape" {
            return self.close_files_menu(cx) || self.close_files_filter(cx) || self.close_file_preview_for(root, cx);
        }
        let rows: Vec<&FileNode> = nodes.iter().filter(|n| !n.note).collect();
        if rows.is_empty() {
            return false;
        }
        let at = self.cache.files_ui.cursor.as_ref().and_then(|c| rows.iter().position(|n| n.id.as_ref() == c));
        let set = |this: &mut Self, ix: usize| {
            this.cache.files_ui.cursor = Some(rows[ix].id.to_string());
            this.cache.note_reveal(root, rows[ix].id.as_ref());
        };
        match key {
            "down" => set(self, at.map_or(0, |i| (i + 1).min(rows.len() - 1))),
            "up" => set(self, at.map_or(0, |i| i.saturating_sub(1))),
            "right" => {
                let Some(i) = at else { return false };
                match rows[i].open {
                    Some(false) => self.toggle_files_dir(root, rows[i].id.as_ref(), cx),
                    Some(true) if i + 1 < rows.len() && rows[i + 1].depth > rows[i].depth => set(self, i + 1),
                    _ => {}
                }
            }
            "left" => {
                let Some(i) = at else { return false };
                if rows[i].open == Some(true) {
                    self.toggle_files_dir(root, rows[i].id.as_ref(), cx);
                } else if let Some(p) = (0..i).rev().find(|&j| rows[j].depth + 1 == rows[i].depth && rows[i].depth > 0) {
                    set(self, p);
                }
            }
            "enter" => {
                let Some(i) = at else { return false };
                let id = rows[i].id.to_string();
                if rows[i].is_dir() {
                    self.toggle_files_dir(root, &id, cx);
                } else {
                    self.open_file_entry(root, &id, cx);
                }
            }
            _ => return false,
        }
        aui::keys::set_keyboard_nav(true, cx);
        cx.notify();
        true
    }
}

/// The Files screen: its sub-header and body. A preview is a pushed view.
/// The sub-header (docs/83 §6) names the project's folder (`t-caption`,
/// `fg-muted`, as the preview names its path) and holds the filter; while
/// filtering it is the field. No project: no sub-header.
#[allow(clippy::too_many_arguments)]
pub(crate) fn files_screen(
    cache: &RightCache,
    project: Option<(PathBuf, String)>,
    width: f32,
    focus: &gpui::FocusHandle,
    window: &mut Window,
    cx: &mut Context<RightPane>,
) -> (Option<AnyElement>, AnyElement) {
    let Some((root, name)) = project else {
        return (
            None,
            state_block("right-files-empty", IconName::Folder, "No project").line("Open or add a project to see its files.").into_any_element(),
        );
    };
    if let Some(preview) = cache.preview_for(&root) {
        return preview_screen(cache, &root, &preview, width, focus, window, cx);
    }
    let ui = &cache.files_ui;
    let filter_open = ui.filter.is_some();
    let search_root = root.clone();
    let mut row = pushed_row("right-files-head", name)
        .action(pane_action("right-files-filter", IconName::Search, "Filter files").toggled(filter_open).on_click(cx.listener(move |this: &mut RightPane, _, window, cx| {
            if this.cache.files_ui.filter.is_some() {
                this.close_files_filter(cx);
            } else {
                this.open_files_filter(&search_root, window, cx);
            }
        })))
        .into_any_element();
    let tree = cache.git_for(&root).flatten();
    let query = ui.filter.as_ref().map(|f| f.read(cx).value().to_string()).unwrap_or_default();
    let (nodes, count): (Vec<FileNode>, Option<String>) = if filter_open && !query.trim().is_empty() {
        match &ui.all_paths {
            Some((r, paths)) if *r == root => {
                let (nodes, n) = filtered_nodes(paths, &query);
                let total = paths.len();
                (crate::right::decorate_nodes(nodes, tree.as_ref()), Some(format!("{} of {}", aui::workbench::group_thousands(n).replace(' ', ","), aui::workbench::group_thousands(total).replace(' ', ","))))
            }
            _ => (Vec::new(), None),
        }
    } else {
        match cache.files_for(&root) {
            Some((nodes, _)) => {
                let selected = cache.selected_for(&root);
                (crate::right::decorate_nodes(crate::right::mark_selected_pub(nodes, selected.as_deref()), tree.as_ref()), None)
            }
            None => {
                let body = skeleton_rows(&[(0, 64.0), (0, 88.0), (0, 56.0), (0, 112.0), (1, 72.0), (1, 96.0), (0, 60.0)], cx).into_any_element();
                return (Some(row), body);
            }
        }
    };
    let handler_root = root.clone();
    let weak = cx.weak_entity();
    let mut t = file_tree("right-files", nodes.clone())
        .flush()
        .track_scroll(&cache.files_scroll_for(&root))
        .focused(ui.cursor.clone().map(SharedString::from))
        .on_action(move |action, window, cx| {
            let root = handler_root.clone();
            let _ = weak.update(cx, |this, cx| {
                match action {
                    FileTreeAction::Toggle(id) => {
                        this.cache.files_ui.cursor = Some(id.to_string());
                        this.toggle_files_dir(&root, id, cx);
                    }
                    FileTreeAction::Select(id) => {
                        this.cache.files_ui.cursor = Some(id.to_string());
                        this.open_file_entry(&root, id, cx);
                    }
                }
                window.focus(&this.focus.clone(), cx);
            });
        })
        .on_context_menu({
            let (root, weak) = (root.clone(), cx.weak_entity());
            move |menu, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    let menu = FilesMenu { root: root.clone(), id: menu.id.to_string(), is_dir: menu.is_dir, at: menu.at };
                    let owner = cx.entity_id();
                    this.overlays.update(cx, |o, cx| o.push(crate::overlay_stack::Entry::new(crate::overlay_stack::Layer::FilesMenu(menu)).owner(owner), cx));
                });
            }
        });
    if let Some((reveal, token)) = cache.reveal.get(&root) {
        t = t.scroll_to(reveal.clone()).scroll_token(*token);
    }
    let key_root = root.clone();
    let key_nodes = nodes;
    let (bar_root, bar_nodes) = (key_root.clone(), key_nodes.clone());
    let body = v_flex()
        .id("right-files-body")
        .size_full()
        .track_focus(focus)
        .key_context("RightFiles")
        .on_key_down(cx.listener(move |this: &mut RightPane, e: &gpui::KeyDownEvent, window, cx| {
            let key = e.keystroke.key.as_str();
            if this.files_key(key, e.keystroke.modifiers.platform, &key_nodes, &key_root, window, cx) {
                cx.stop_propagation();
            }
        }));
    // One bar (owner 2026-10-21, canvas D6OneBar): while filtering, the
    // sub-header itself is the field — no second row under it.
    if let Some(filter) = &ui.filter {
        // The field's keys (Esc, ↑ ↓, ⏎) reach the tree's handler as they
        // did when the field sat inside the body.
        row = filter_bar("right-files-filter-field", filter, count.map(SharedString::from), cx.listener(|this: &mut RightPane, _: &gpui::ClickEvent, _, cx| {
            this.close_files_filter(cx);
        }), window, cx)
        .key_context("RightFiles")
        .on_key_down(cx.listener(move |this: &mut RightPane, e: &gpui::KeyDownEvent, window, cx| {
            let key = e.keystroke.key.as_str();
            if this.files_key(key, e.keystroke.modifiers.platform, &bar_nodes, &bar_root, window, cx) {
                cx.stop_propagation();
            }
        }))
        .into_any_element();
    }
    let body = body.child(div().flex_1().min_h(px(0.0)).child(t)).into_any_element();
    (Some(row), body)
}

/// The preview: a view pushed on Files (docs/43 §2.5). Its row is ← (back
/// to the tree), the file's path (`t-caption`, `fg-muted`) and its actions
/// (owner 2026-11-27: the way back sits in the title bar beside the file's
/// name, not in a tab); Esc goes back too.
fn preview_screen(
    cache: &RightCache,
    root: &Path,
    preview: &FilePreview,
    width: f32,
    focus: &gpui::FocusHandle,
    window: &mut Window,
    cx: &mut Context<RightPane>,
) -> (Option<AnyElement>, AnyElement) {
    let p = cx.aui().colors;
    let abs = root.join(&preview.path);
    let open_abs = abs.clone();
    let gone = matches!(&preview.content, PreviewContent::Card { meta } if meta.contains("gone"));
    let back_root = root.to_path_buf();
    let mut row = pushed_row("right-file-row", preview.path.clone()).back_label("Back to files").on_back(cx.listener(move |this: &mut RightPane, _, window, cx| {
        this.close_file_preview_for(&back_root, cx);
        // The tree takes the keyboard back, so ↑ ↓ go on from the row that
        // was open (live 2026-10-19).
        window.focus(&this.focus.clone(), cx);
    }));
    if !gone {
        // docs/82 7.5: the one open button follows Settings › General ›
        // "Open files in" ("Open in Zed"), at the first held line (7.1), else
        // a link's banded line, when the editor takes one.
        let held = cache
            .line_select
            .range_for(&crate::right_quote::LineTarget::Preview { root: root.to_path_buf(), path: preview.path.clone() });
        let line = preview_open_line(held.as_ref(), preview.highlight.as_ref());
        row = row.action(pane_action("right-file-open", IconName::External, crate::open_in::open_label(cx)).on_click(move |_, _, cx| {
            if open_abs.exists() {
                crate::open_in::open_path(&open_abs, line, cx);
            }
        }));
    }
    // docs/90 10.1: a Markdown file's title row toggles its source.
    let markdown = !gone && matches!(&preview.content, PreviewContent::Markdown { .. }) || (preview.source && is_markdown_path(&preview.path));
    if markdown {
        let (src_root, src_path, showing) = (root.to_path_buf(), preview.path.clone(), preview.source);
        row = row.action(
            pane_action("right-file-source", IconName::Braces, if showing { "Show rendered" } else { "Show source" })
                .toggled(showing)
                .on_click(cx.listener(move |this: &mut RightPane, _, _, cx| {
                    this.clear_md_selection(cx);
                    if showing {
                        this.begin_file_preview_for(&src_root, &src_path, cx);
                    } else {
                        this.begin_file_source_for(&src_root, &src_path, cx);
                    }
                })),
        );
    }
    let image = crate::right::is_image_path(&preview.name);
    // Whether the preview soft-wraps: `layout.json`'s `codeWrap`.
    let wrap = crate::layout::Layout::get(cx).code_wrap;
    // The row holds two actions: a Markdown file's source view keeps Open
    // and the Source toggle (⌥Z still wraps it).
    if matches!(&preview.content, PreviewContent::Text { .. }) && !gone && !markdown {
        row = row.action(
            pane_action("right-file-wrap", IconName::Wrap, if wrap { "Don't wrap lines (⌥Z)" } else { "Wrap lines (⌥Z)" })
                .toggled(wrap)
                .on_click(cx.listener(|this: &mut RightPane, _, _, cx| this.toggle_code_wrap(cx))),
        );
    }
    let body: AnyElement = match &preview.content {
        PreviewContent::Loading => code_skeleton(&[118.0, 92.0, 152.0, 132.0, 66.0, 112.0, 142.0, 74.0, 126.0, 100.0], cx).into_any_element(),
        _ if gone => state_block("right-file-gone", IconName::File, "This file is gone")
            .line_with(div().child(div().font_family(scale::FONT_MONO).text_color(p.fg_muted).child(preview.path.clone())).child("was moved or deleted since you opened it."))
            .into_any_element(),
        _ if image => match crate::right_views::image_size(&abs) {
            Some((w, h)) => {
                let kind = preview.name.rsplit_once('.').map(|(_, e)| e.to_string()).unwrap_or_default();
                let actual = cache.files_image_actual;
                image_view("right-file-image", abs.clone(), image_facts(w, h, &kind, preview.size), Some((w as f32, h as f32)), actual, window, cx)
                    .on_click(cx.listener(|this: &mut RightPane, _, _, cx| {
                        this.cache.files_image_actual = !this.cache.files_image_actual;
                        cx.notify();
                    }))
                    .into_any_element()
            }
            None => image_missing("right-file-image-missing", &preview.name, cx).into_any_element(),
        },
        PreviewContent::Text { language, code } => {
            let lines = preview_lines(&cache.files_ui, preview, code);
            // docs/82 7.1: the lines select, for the quote bar.
            let target = crate::right_quote::LineTarget::Preview { root: root.to_path_buf(), path: preview.path.clone() };
            let held = cache.line_select.range_for(&target);
            let mut view = code_view("right-file-code", lines)
                .language(language.clone())
                .soft_wrap(wrap)
                .width_hint(width)
                .selected(held)
                .selection_geometry(&cache.line_select.geometry)
                .on_select_lines({
                    let weak = cx.weak_entity();
                    move |range, window, cx| {
                        let _ = weak.update(cx, |this: &mut RightPane, cx| this.select_lines(target.clone(), range, window, cx));
                    }
                });
            if let Some(band) = preview.highlight.clone() {
                view = view.band(band, cache.files_ui.band_token);
            }
            view.into_any_element()
        }
        PreviewContent::Markdown { text } => {
            let target = crate::right_quote::LineTarget::Preview { root: root.to_path_buf(), path: preview.path.clone() };
            markdown_preview(cache, &target, text, preview.highlight.as_ref(), cx)
        }
        PreviewContent::Card { .. } => {
            let open_abs = abs.clone();
            state_block("right-file-notshown", IconName::File, preview.name.clone())
                .line(format!("{} · {}. Baaz shows text, Markdown and images here.", kind_of(&preview.name), size_label(preview.size)))
                .action(secondary_action("right-file-notshown-open", "Open in default app", Some(IconName::External), cx).on_click(move |_, _, cx| {
                    if open_abs.exists() {
                        cx.open_with_system(&open_abs);
                    }
                }))
                .into_any_element()
        }
    };
    // docs/82 7.1: the quote bar over lines selected in the code.
    let target = crate::right_quote::LineTarget::Preview { root: root.to_path_buf(), path: preview.path.clone() };
    let held_here = cache.line_select.range_for(&target).is_some();
    let shown = matches!(&preview.content, PreviewContent::Text { .. }) && !gone && !image;
    let bar = held_here.then(|| crate::right_quote::screen_bar(cache, &target, shown, window, cx)).flatten();
    let rendered = matches!(&preview.content, PreviewContent::Markdown { .. }) && !gone;
    let md_bar = rendered.then(|| md_selection_bar(cache, &target, true, window, cx)).flatten();
    let body_cell = cache.line_select.body.clone();
    // ⌥Z flips wrapping, as in VS Code. The preview takes the Files focus
    // so the key lands here; every other key goes on as before.
    let body = div()
        .id("right-file-body")
        .relative()
        .size_full()
        .track_focus(focus)
        .key_context("RightFiles")
        // A click into the code takes the keyboard, so ⌥Z works from there;
        // a press off the selected lines clears them (a press on a line
        // never reaches here).
        .on_mouse_down(gpui::MouseButton::Left, cx.listener(|this: &mut RightPane, _: &gpui::MouseDownEvent, window, cx| {
            this.clear_line_selection(cx);
            window.focus(&this.focus.clone(), cx);
        }))
        .on_key_down(cx.listener(|this: &mut RightPane, e: &gpui::KeyDownEvent, _, cx| {
            if is_wrap_key(&e.keystroke) && this.code_preview_open() {
                this.toggle_code_wrap(cx);
                cx.stop_propagation();
            } else if e.keystroke.key == "escape" && (this.clear_line_selection(cx) | this.clear_md_selection(cx)) {
                cx.stop_propagation();
            }
        }))
        .when(held_here, |d| d.on_prepaint(move |bounds, _, _| body_cell.set(Some(bounds))))
        .child(body)
        .children(bar)
        .children(md_bar)
        .into_any_element();
    (Some(row.into_any_element()), body)
}

/// The rendered Markdown preview. Opened at a line (docs/90 8.3, F-082: a
/// `pane_show` of brief.md at line 74 opened at the top), the block that
/// holds the line ([`crate::right::markdown_block`]) renders on the band's
/// ground and the view scrolls it to the top, once per open. The text is
/// rendered in three runs (before, the block, after), cut at block
/// boundaries, so each renders as it would whole.
fn markdown_preview(cache: &RightCache, target: &crate::right_quote::LineTarget, text: &str, band: Option<&std::ops::Range<u32>>, cx: &mut Context<RightPane>) -> AnyElement {
    use crate::right_quote::MdRun;
    let ui = &cache.files_ui;
    // docs/90 10.1 (F-039): every run selects; the held span paints in the
    // run it was made in.
    let held = cache.line_select.md.held.as_ref().filter(|(t, _, _)| t == target);
    let run_view = |id: &'static str, run: MdRun, source: String, cx: &mut Context<RightPane>| {
        let span = held.filter(|(_, r, _)| *r == run).map(|(_, _, span)| span.clone());
        let weak = cx.weak_entity();
        let target = target.clone();
        aui::workbench::selectable_markdown_view(id, source, span.as_ref(), move |event, window, cx| {
            let _ = weak.update(cx, |this: &mut RightPane, cx| this.md_span_event(target.clone(), run, event, window, cx));
        }, cx)
    };
    let scroll = div().id("right-file-md").size_full().overflow_y_scroll().scroll_axis_locked().track_scroll(&ui.md_scroll);
    let block = band.and_then(|band| crate::right::markdown_block(text, band.start));
    let Some(block) = block else {
        return scroll.child(run_view("right-file-md-body", MdRun::Whole, text.to_owned(), cx)).into_any_element();
    };
    let lines: Vec<&str> = text.lines().collect();
    let before = lines[..block.start].join("\n");
    let banded = lines[block.clone()].join("\n");
    let after = lines[block.end..].join("\n");
    let p = cx.aui().colors;
    let ground = p.overlay_ink(if p.is_dark() { 0.07 } else { 0.05 });
    let banded_ix = usize::from(!before.trim().is_empty());
    if !ui.md_band_scrolled.replace(true) {
        ui.md_scroll.scroll_to_top_of_item(banded_ix);
    }
    let before_view = (banded_ix == 1).then(|| run_view("right-file-md-before", MdRun::Before, before, cx).pb(px(0.0)));
    let band_view = run_view("right-file-md-body", MdRun::Band, banded, cx).pt(px(8.0)).pb(px(8.0));
    let after_view = (!after.trim().is_empty()).then(|| run_view("right-file-md-after", MdRun::After, after, cx).pt(px(8.0)));
    scroll
        .children(before_view)
        .child(div().id("right-file-md-band").bg(ground).aria_label("The asked-for lines").child(band_view))
        .children(after_view)
        .into_any_element()
}

/// The rendered preview's selection bar (docs/90 10.1): Quote and Comment
/// over the preview's foot while words are held there and a session can
/// take them; Comment opens the note field above it (the Page note's
/// popover, docs/43), whose Save — or ⏎ — adds the comment to the
/// composer.
fn md_selection_bar(cache: &RightCache, target: &crate::right_quote::LineTarget, shown: bool, window: &mut Window, cx: &mut Context<RightPane>) -> Option<AnyElement> {
    let md = &cache.line_select.md;
    let present = shown && cache.line_select.can_quote && md.held.as_ref().is_some_and(|(t, _, _)| t == target);
    let quote = cx.listener(|this: &mut RightPane, _: &gpui::ClickEvent, _, cx| {
        if let Err(reason) = this.quote_held_words(None, cx) {
            crate::baaz_log!("quote words: nothing quoted ({reason})");
        }
    });
    let comment = cx.listener(|this: &mut RightPane, _: &gpui::ClickEvent, window, cx| this.open_md_comment(window, cx));
    let bar = aui::transcript::selection_bar("right-file-md-bar", present, quote, Some(comment), window, cx);
    let note = md.note.clone().filter(|_| present).map(|input| {
        let label = cache_md_label(cache).unwrap_or_default();
        aui::workbench::note_popover("right-file-md-note", label, "")
            .input(input.clone())
            .on_action({
                let weak = cx.weak_entity();
                move |action, _, cx| {
                    let _ = weak.update(cx, |this: &mut RightPane, cx| match action {
                        aui::workbench::NoteAction::Save => {
                            let note = input.read(cx).value().to_string();
                            if let Err(reason) = this.quote_held_words(Some(note), cx) {
                                crate::baaz_log!("comment: nothing added ({reason})");
                            }
                        }
                        aui::workbench::NoteAction::Cancel => {
                            let held = this.cache.line_select.md.held.clone();
                            this.hold_md(held, None, cx);
                        }
                    });
                }
            })
            .into_any_element()
    });
    if bar.is_none() && note.is_none() {
        return None;
    }
    Some(
        gpui_kit::base::v_flex()
            .absolute()
            .right(px(12.0))
            .bottom(px(12.0))
            .items_end()
            .gap(px(8.0))
            // A press on the bar or the note is not a press on the page.
            .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .children(note)
            .children(bar)
            .into_any_element(),
    )
}

/// `brief.md:40–46`: where the held rendered selection's words are.
fn cache_md_label(cache: &RightCache) -> Option<String> {
    let (target, run, span) = cache.line_select.md.held.clone()?;
    let crate::right_quote::LineTarget::Preview { root, path } = target else { return None };
    let preview = cache.previews.get(&root).filter(|p| p.path == path)?;
    let PreviewContent::Markdown { text } = &preview.content else { return None };
    crate::right_quote::md_selection_quote(&path, text, preview.highlight.as_ref(), run, &span).ok().map(|q| q.location.label())
}

impl RightPane {
    #[cfg(feature = "probe")]
    /// `file-rewrite:<path>:<text>` (docs/90 10.3): append a line `<text>`
    /// to `path` in the project on disk, as an agent's edit would, then
    /// run the pane's re-read; fails unless the open preview of `path` now
    /// draws `<text>`. Only in a throwaway project under the temp folder —
    /// a capture never writes a real one.
    pub(crate) fn step_file_rewrite(&mut self, rest: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (path, text) = rest.trim().split_once(':').ok_or("expected <path>:<text>")?;
        if text.trim().is_empty() {
            return Err("nothing to write".into());
        }
        let (root, _) = self.facts.project.clone().ok_or("no project for the right pane")?;
        let temp = std::env::temp_dir().canonicalize().unwrap_or_else(|_| std::env::temp_dir());
        let real = root.canonicalize().map_err(|e| format!("the project is not readable: {e}"))?;
        if !real.starts_with(&temp) {
            return Err("file-rewrite writes only a project under the temp folder".into());
        }
        let file = root.join(path);
        let old = std::fs::read_to_string(&file).map_err(|e| format!("`{path}` is not readable: {e}"))?;
        // Written whole to a temporary and renamed over, as editors save.
        let tmp = file.with_extension("baaz-rewrite");
        std::fs::write(&tmp, format!("{}\n{text}\n", old.trim_end())).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &file).map_err(|e| e.to_string())?;
        self.refresh_now(cx);
        let preview = self.cache.preview_for(&root).filter(|p| p.path == path).ok_or_else(|| format!("no preview of `{path}` is open"))?;
        let drawn = match &preview.content {
            PreviewContent::Markdown { text } => text.clone(),
            PreviewContent::Text { code, .. } => code.clone(),
            other => return Err(format!("the preview of `{path}` draws {other:?}")),
        };
        if drawn.contains(text) {
            Ok(())
        } else {
            Err(format!("the preview of `{path}` did not follow the file"))
        }
    }
}

/// Whether `path` renders as Markdown in the preview.
fn is_markdown_path(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(".md") || lower.ends_with(".markdown")
}

/// ⌥Z, VS Code's "Toggle Word Wrap".
pub(crate) fn is_wrap_key(keystroke: &gpui::Keystroke) -> bool {
    let m = &keystroke.modifiers;
    keystroke.key == "z" && m.alt && !m.platform && !m.control && !m.shift && !m.function
}

impl RightPane {
    /// Whether the right pane shows a text file's preview now.
    pub(crate) fn code_preview_open(&self) -> bool {
        self.facts
            .project
            .as_ref()
            .and_then(|(root, _)| self.cache.preview_for(root))
            .is_some_and(|preview| matches!(preview.content, PreviewContent::Text { .. }))
    }

    /// The preview's Wrap button and ⌥Z: soft wrap on or off, for every
    /// file, kept in `layout.json`.
    pub(crate) fn toggle_code_wrap(&mut self, cx: &mut Context<Self>) {
        crate::layout::Layout::update(cx, |layout| layout.code_wrap = !layout.code_wrap);
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {
    use super::*;

    /// docs/82 7.5: the preview's "Open in …" opens at the first held line
    /// (0-based held → 1-based line), else a link's band, else the top.
    #[test]
    fn the_preview_opens_at_the_held_line_then_the_band() {
        assert_eq!(preview_open_line(Some(&(9..12)), Some(&(40..41))), Some(10));
        assert_eq!(preview_open_line(None, Some(&(40..41))), Some(40));
        assert_eq!(preview_open_line(None, Some(&(40..40))), None, "an empty band is no line");
        assert_eq!(preview_open_line(None, None), None);
    }

    #[test]
    fn the_filter_keeps_matches_inside_their_open_folders() {
        let paths = vec!["crates/baaz/src/right.rs".to_string(), "crates/baaz/src/app.rs".into(), "docs/right-pane.md".into(), "README.md".into()];
        let (nodes, n) = filtered_nodes(&paths, "RIGHT");
        assert_eq!(n, 2);
        let ids: Vec<(String, usize, bool)> = nodes.iter().map(|n| (n.id.to_string(), n.depth, n.is_dir())).collect();
        assert_eq!(
            ids,
            vec![
                ("crates".into(), 0, true),
                ("crates/baaz".into(), 1, true),
                ("crates/baaz/src".into(), 2, true),
                ("crates/baaz/src/right.rs".into(), 3, false),
                ("docs".into(), 0, true),
                ("docs/right-pane.md".into(), 1, false),
            ]
        );
    }

    #[test]
    fn a_file_baaz_does_not_show_names_its_kind() {
        assert_eq!(kind_of("app.db"), "SQLite database");
        assert_eq!(kind_of("x.bin"), "BIN file");
        assert_eq!(size_label(4_404_019), "4.2 MB");
    }
}

/// The open Files context menu (owner 2026-10-21): the row it belongs to and
/// where the secondary click landed.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct FilesMenu {
    pub root: PathBuf,
    pub id: String,
    pub is_dir: bool,
    pub at: gpui::Point<gpui::Pixels>,
}

/// One row of the Files context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FilesMenuAction {
    OpenDefault,
    Reveal,
    ViewSource,
}

/// The 1-based line a preview's open button opens at: the first held line
/// (`held` is 0-based, end exclusive), else the first line a link banded;
/// `None` opens at the top.
pub(crate) fn preview_open_line(held: Option<&std::ops::Range<usize>>, band: Option<&std::ops::Range<u32>>) -> Option<u32> {
    held.map(|r| r.start as u32 + 1).or_else(|| band.filter(|r| !r.is_empty()).map(|r| r.start)).filter(|n| *n > 0)
}

/// The menu's rows for a row: every file gets Open in default app and Reveal
/// in Finder, a file that otherwise renders (HTML, SVG, Markdown) also View
/// source; a folder gets Reveal in Finder only.
pub(crate) fn files_menu_rows(id: &str, is_dir: bool) -> Vec<(&'static str, FilesMenuAction)> {
    if is_dir {
        return vec![("Reveal in Finder", FilesMenuAction::Reveal)];
    }
    let mut rows = vec![("Open in default app", FilesMenuAction::OpenDefault), ("Reveal in Finder", FilesMenuAction::Reveal)];
    if crate::right::has_source_view(id) {
        rows.push(("View source", FilesMenuAction::ViewSource));
    }
    rows
}

impl RightPane {
    /// Open a file row (click or ⏎): HTML, SVG and PDF render in the Page;
    /// everything else previews here (owner 2026-10-21).
    pub(crate) fn open_file_entry(&mut self, root: &Path, id: &str, cx: &mut Context<Self>) {
        if crate::right::opens_in_page(id) {
            self.cache.selected.insert(root.to_path_buf(), id.to_string());
            cx.emit(crate::right_pane::RightPaneEvent::OpenUrl(crate::right::file_url(&root.join(id))));
        } else {
            self.begin_file_preview_for(root, id, cx);
        }
    }

    /// Close the Files context menu; whether one was open.
    pub(crate) fn close_files_menu(&mut self, cx: &mut Context<Self>) -> bool {
        self.overlays.update(cx, |o, cx| o.close(crate::overlay_stack::LayerKind::FilesMenu, cx)).is_some()
    }

    fn run_files_menu(&mut self, menu: &FilesMenu, action: FilesMenuAction, cx: &mut Context<Self>) {
        let abs = menu.root.join(&menu.id);
        match action {
            FilesMenuAction::OpenDefault => cx.open_with_system(&abs),
            FilesMenuAction::Reveal => cx.reveal_path(&abs),
            FilesMenuAction::ViewSource => {
                self.cache.files_ui.cursor = Some(menu.id.clone());
                self.begin_file_source_for(&menu.root, &menu.id, cx);
            }
        }
    }

    /// The Files context menu, seated at the secondary click: the app's one
    /// menu over a window-wide catcher, as the project menu draws.
    pub(crate) fn render_files_menu(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let menu = self.overlays.read(cx).stack.files_menu().cloned()?;
        let rows = files_menu_rows(&menu.id, menu.is_dir);
        let actions: Vec<FilesMenuAction> = rows.iter().map(|(_, a)| *a).collect();
        let view_rows: Vec<aui::nav::MenuRow> = rows.iter().map(|(label, _)| aui::nav::MenuRow::Toggle { label: (*label).into(), checked: false }).collect();
        let held = menu.clone();
        let activate = cx.listener(move |this: &mut Self, index: &usize, _, cx| {
            this.overlays.update(cx, |o, cx| { o.close(crate::overlay_stack::LayerKind::FilesMenu, cx); });
            if let Some(action) = actions.get(*index) {
                this.run_files_menu(&held, *action, cx);
            }
            cx.notify();
        });
        let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| {
            this.overlays.update(cx, |o, cx| { o.close(crate::overlay_stack::LayerKind::FilesMenu, cx); });
        });
        let catcher = div()
            .id("files-menu-scrim")
            .occlude()
            .absolute()
            .inset_0()
            .on_mouse_down(gpui::MouseButton::Right, move |_, w, cx| dismiss(&(), w, cx))
            .on_click({
                let dismiss = cx.listener(|this: &mut Self, _: &(), _, cx| {
                    this.overlays.update(cx, |o, cx| { o.close(crate::overlay_stack::LayerKind::FilesMenu, cx); });
                });
                move |_, w, cx| dismiss(&(), w, cx)
            });
        let trigger = gpui::Bounds { origin: menu.at, size: gpui::size(px(0.0), px(0.0)) };
        let list = aui::nav::view_menu("files-menu", view_rows).at_rest().on_activate(move |i, w, cx| activate(&i, w, cx));
        Some(
            div()
                .absolute()
                .inset_0()
                .child(catcher)
                .child(aui::overlay::anchored_menu(trigger, aui::overlay::MenuSide::Below, aui::overlay::MenuAlign::Start, list))
                .into_any_element(),
        )
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod menu_tests {
    use super::{files_menu_rows, FilesMenuAction};

    #[test]
    fn the_menu_offers_view_source_only_where_a_file_renders() {
        let actions = |id: &str, dir: bool| files_menu_rows(id, dir).into_iter().map(|(_, a)| a).collect::<Vec<_>>();
        use FilesMenuAction::*;
        assert_eq!(actions("site/index.html", false), [OpenDefault, Reveal, ViewSource]);
        assert_eq!(actions("README.md", false), [OpenDefault, Reveal, ViewSource]);
        assert_eq!(actions("logo.svg", false), [OpenDefault, Reveal, ViewSource]);
        assert_eq!(actions("src/main.rs", false), [OpenDefault, Reveal]);
        assert_eq!(actions("report.pdf", false), [OpenDefault, Reveal]);
        assert_eq!(actions("docs", true), [Reveal]);
    }
}

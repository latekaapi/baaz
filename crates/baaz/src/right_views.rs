//! D6's pushed views in Baaz that any screen can carry (docs/43 §2.9–2.10):
//! the full output of a command and an image. The transcript opens them on
//! the screen the pane shows (with the pane closed, on its last screen); ←,
//! Esc and ⌘[ pop them; ✕ closes the pane.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use aui::util::{h_flex, v_flex};
use aui::workbench::{image_facts, image_missing, image_view, output_fetching, output_title, output_view, pane_action, pushed_row, pushed_row_with};
use aui_icons::IconName;
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
use gpui::{div, prelude::*, px, AnyElement, ClipboardItem, Context, IntoElement, SharedString, Window};

use crate::app::Harness;
use crate::right_pane::RightPane;
use crate::layout::LayoutGlobal as _;

/// Where a full output's lines come from.
#[derive(Clone, Debug)]
pub(crate) enum OutputLines {
    /// Still being fetched from the provider.
    Fetching,
    /// The lines, and the total when capped.
    Ready { lines: Arc<Vec<String>>, capped: Option<usize> },
}

/// A full-output view.
#[derive(Clone, Debug)]
pub(crate) struct OutputPush {
    /// The command as it ran.
    pub command: String,
    pub exit: Option<i32>,
    /// The run's time, as shown (`43.8 s`).
    pub time: Option<String>,
    /// Still running since: the header tails and counts.
    pub running_since: Option<Instant>,
    pub lines: OutputLines,
    /// For a fetched output: the session and block it belongs to, so a
    /// finished fetch lands on the right view.
    pub source: Option<(String, String)>,
}

/// An image view.
#[derive(Clone, Debug)]
pub(crate) struct ImagePush {
    pub name: String,
    pub path: PathBuf,
    /// Natural size, kind and bytes, when readable.
    pub facts: Option<(u32, u32, String, u64)>,
    /// 100 % instead of fitted.
    pub actual: bool,
}

/// A view pushed on a screen.
#[derive(Clone, Debug)]
pub(crate) enum Pushed {
    Output(OutputPush),
    Image(ImagePush),
    /// A Markdown file from outside the project, rendered under its title:
    /// a memory note, a found session's read-only copy (docs/90 8.5: never
    /// a `$ <file>` output).
    Markdown { title: String, text: Arc<str> },
    /// A delegated task's screens, before and after (plan 101 V4).
    Screens(ScreensPush),
}

/// A task's captures as Baaz made them, and the one opened large.
#[derive(Clone, Debug)]
pub(crate) struct ScreensPush {
    /// The task's title.
    pub title: String,
    pub pairs: Arc<Vec<crate::walks::Pair>>,
    /// Its title and its file.
    pub open: Option<(String, PathBuf)>,
}

/// The views pushed on the pane's screens, per session: a view is pushed for the session open at the time and only
/// that session's draw — another session's image or text copy never covers
/// this one's screen. Keyed by (session, screen); the session that draws is
/// set from the pane's facts on every root call and render
/// ([`crate::right::RightCache::show_pushed_for`]), "" with none open.
/// Dropped with their session when it leaves the list
/// ([`Self::forget_sessions`]).
#[derive(Default)]
pub(crate) struct PushedViews {
    shown: String,
    views: std::collections::HashMap<(String, usize), (Pushed, Instant)>,
}

impl PushedViews {
    /// Draw `session`'s views from now on; true when that changed.
    pub(crate) fn show(&mut self, session: &str) -> bool {
        if self.shown == session {
            return false;
        }
        session.clone_into(&mut self.shown);
        true
    }

    /// The view pushed on `screen` for the shown session.
    pub(crate) fn get(&self, screen: usize) -> Option<&Pushed> {
        self.views.get(&(self.shown.clone(), screen)).map(|(view, _)| view)
    }

    pub(crate) fn get_mut(&mut self, screen: usize) -> Option<&mut Pushed> {
        self.views.get_mut(&(self.shown.clone(), screen)).map(|(view, _)| view)
    }

    pub(crate) fn contains(&self, screen: usize) -> bool {
        self.get(screen).is_some()
    }

    /// When the shown session's view on `screen` went on.
    pub(crate) fn pushed_at(&self, screen: usize) -> Option<Instant> {
        self.views.get(&(self.shown.clone(), screen)).map(|(_, at)| *at)
    }

    /// Push `view` on `screen` for the shown session.
    pub(crate) fn insert(&mut self, screen: usize, view: Pushed) {
        self.views.insert((self.shown.clone(), screen), (view, Instant::now()));
    }

    /// Pop the shown session's view on `screen`.
    pub(crate) fn remove(&mut self, screen: usize) -> Option<Pushed> {
        self.views.remove(&(self.shown.clone(), screen)).map(|(view, _)| view)
    }

    /// Whether the shown session has any view pushed.
    pub(crate) fn is_empty(&self) -> bool {
        !self.views.keys().any(|(session, _)| *session == self.shown)
    }

    /// The shown session's views, to keep their outputs current.
    pub(crate) fn shown_mut(&mut self) -> impl Iterator<Item = &mut Pushed> {
        let shown = self.shown.clone();
        self.views.iter_mut().filter(move |((session, _), _)| *session == shown).map(|(_, (view, _))| view)
    }

    /// Drop every view pushed for `sessions` (deleted, archived, hidden).
    pub(crate) fn forget_sessions(&mut self, sessions: &[String]) {
        self.views.retain(|(session, _), _| !sessions.contains(session));
    }
}

/// The natural size of an image file, from its header (PNG, JPEG, GIF, WebP).
pub(crate) fn image_size(path: &std::path::Path) -> Option<(u32, u32)> {
    use std::io::Read as _;
    let mut head = vec![0u8; 64 * 1024];
    let n = std::fs::File::open(path).ok()?.read(&mut head).ok()?;
    imagesize_from(&head[..n])
}

/// Width × height from an image's first bytes.
fn imagesize_from(b: &[u8]) -> Option<(u32, u32)> {
    if b.len() > 24 && &b[..8] == b"\x89PNG\r\n\x1a\n" {
        return Some((u32::from_be_bytes(b[16..20].try_into().ok()?), u32::from_be_bytes(b[20..24].try_into().ok()?)));
    }
    if b.len() > 10 && &b[..6] == b"GIF89a" || b.len() > 10 && &b[..6] == b"GIF87a" {
        return Some((u16::from_le_bytes([b[6], b[7]]) as u32, u16::from_le_bytes([b[8], b[9]]) as u32));
    }
    if b.len() > 4 && b[0] == 0xFF && b[1] == 0xD8 {
        let mut i = 2;
        while i + 9 < b.len() {
            if b[i] != 0xFF {
                i += 1;
                continue;
            }
            let marker = b[i + 1];
            let len = u16::from_be_bytes([b[i + 2], b[i + 3]]) as usize;
            if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
                let h = u16::from_be_bytes([b[i + 5], b[i + 6]]) as u32;
                let w = u16::from_be_bytes([b[i + 7], b[i + 8]]) as u32;
                return Some((w, h));
            }
            i += 2 + len;
        }
    }
    if b.len() > 30 && &b[..4] == b"RIFF" && &b[8..12] == b"WEBP" && &b[12..16] == b"VP8X" {
        let w = 1 + (b[24] as u32 | (b[25] as u32) << 8 | (b[26] as u32) << 16);
        let h = 1 + (b[27] as u32 | (b[28] as u32) << 8 | (b[29] as u32) << 16);
        return Some((w, h));
    }
    None
}

impl Harness {
    /// Push `view` on the screen the pane shows (opening the pane on its
    /// last screen when closed).
    pub(crate) fn push_right_view(&mut self, view: Pushed, cx: &mut Context<Self>) {
        if !crate::layout::Layout::get(cx).right_open {
            let kind = crate::layout::right_kind(crate::layout::Layout::get(cx));
            self.select_right(kind, cx);
        }
        self.with_right_pane(cx, |pane, cx| pane.push_view(view, cx));
    }

    /// A shell card's full output (docs/43 §2.9): the card's lines at once,
    /// or "Fetching…" while the provider pages the rest in.
    pub(crate) fn open_tool_output(&mut self, out: crate::transcript::OutputOpen, cx: &mut Context<Self>) {
        let session = self.active.as_ref().map(|view| view.read(cx).rt(cx).session_id.clone()).unwrap_or_default();
        let lines = if out.fetchable { OutputLines::Fetching } else { OutputLines::Ready { lines: Arc::new(out.lines.clone()), capped: None } };
        self.push_right_view(
            Pushed::Output(OutputPush {
                command: out.command.clone(),
                exit: out.exit,
                time: out.duration_ms.map(|ms| format!("{:.1} s", ms as f64 / 1000.0)),
                running_since: out.live.then(Instant::now),
                lines,
                source: Some((session, out.block_id.clone())),
            }),
            cx,
        );
    }

    /// A small text file from outside any project — a memory note, a found
    /// session's read-only copy — read-only with Copy: a
    /// Markdown file rendered under its title (docs/90 8.5: its first `# `
    /// heading, else its file name), any other as a text view titled by its
    /// file name. `false` when it is not one: missing, not UTF-8, or over
    /// 256 KB.
    pub(crate) fn show_text_file(&mut self, path: &std::path::Path, cx: &mut Context<Self>) -> bool {
        let small = std::fs::metadata(path).is_ok_and(|meta| meta.is_file() && meta.len() <= 256 * 1024);
        let Some(text) = small.then(|| std::fs::read_to_string(path).ok()).flatten() else { return false };
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        if path.extension().is_some_and(|ext| ext == "md" || ext == "markdown") {
            let title = text.lines().find_map(|line| line.strip_prefix("# ")).map(|t| t.trim().to_owned()).filter(|t| !t.is_empty()).unwrap_or(name);
            self.push_right_view(Pushed::Markdown { title, text: text.into() }, cx);
            return true;
        }
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        self.push_right_view(
            Pushed::Output(OutputPush {
                command: name,
                exit: None,
                time: None,
                running_since: None,
                lines: OutputLines::Ready { lines: Arc::new(lines), capped: None },
                source: None,
            }),
            cx,
        );
        true
    }

    /// An image file or attachment in the image view.
    ///
    /// docs/90 7.9: never under the Page. The image view is pushed
    /// on the screen the pane shows; on the Page screen the native page
    /// draws above it (likely why an agent's screenshot clicked while the
    /// pane showed the session's Page "did nothing", the pattern), so
    /// the pane moves to Files first and the picture shows on its own.
    pub(crate) fn show_image(&mut self, path: PathBuf, cx: &mut Context<Self>) {
        let layout = crate::layout::Layout::get(cx);
        if layout.right_open && crate::layout::right_kind(layout) == crate::layout::RightKind::Browser {
            self.open_right_on(crate::layout::RightKind::Files, cx);
        }
        let name = image_title(&path, &crate::store::support_dir().join("sent"));
        let facts = std::fs::metadata(&path).ok().and_then(|meta| {
            let (w, h) = image_size(&path)?;
            let kind = path.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
            Some((w, h, kind, meta.len()))
        });
        self.push_right_view(Pushed::Image(ImagePush { name, path, facts, actual: false }), cx);
    }
}

/// What the image view is titled: "Pasted image" for a picture Baaz saved
/// from the composer (under `sent_root`, named by its hash: A-035), else
/// the file's name.
pub(crate) fn image_title(path: &std::path::Path, sent_root: &std::path::Path) -> String {
    if path.starts_with(sent_root) {
        return "Pasted image".to_owned();
    }
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

impl RightPane {
    /// Push `view` on the screen the pane shows.
    pub(crate) fn push_view(&mut self, view: Pushed, cx: &mut Context<Self>) {
        let kind = crate::layout::right_kind(crate::layout::Layout::get(cx));
        let screen = crate::right::screen_index(kind);
        self.cache.pushed.insert(screen, view);
        cx.notify();
    }

    /// Pop the view pushed on `screen`; true when one was there.
    pub(crate) fn pop_right_view(&mut self, screen: usize, cx: &mut Context<Self>) -> bool {
        let popped = self.cache.pushed.remove(screen).is_some();
        if popped {
            cx.notify();
        }
        popped
    }

    /// Keep pushed output views current: a fetch that landed, a command
    /// still printing. Reads the active session view; called from the
    /// pane's render.
    pub(crate) fn sync_pushed_outputs(&mut self, cx: &mut Context<Self>) {
        let Some(view) = self.facts.session.clone() else { return };
        let session = view.read(cx).rt(cx).session_id.clone();
        for pushed in self.cache.pushed.shown_mut() {
            let Pushed::Output(out) = pushed else { continue };
            let Some((sid, block)) = out.source.clone() else { continue };
            if sid != session {
                continue;
            }
            let Some((lines, live, exit, fetched)) = view.read(cx).rt(cx).tool_output(&block) else { continue };
            match (&out.lines, fetched) {
                (OutputLines::Fetching, Some((full, capped))) => {
                    let total = full.len();
                    out.lines = OutputLines::Ready { lines: Arc::new(full), capped: capped.then_some(total) };
                }
                (OutputLines::Ready { lines: shown, .. }, None) if out.running_since.is_some() && shown.len() != lines.len() => {
                    out.lines = OutputLines::Ready { lines: Arc::new(lines), capped: None };
                }
                _ => {}
            }
            if !live && out.running_since.is_some() {
                out.running_since = None;
                out.exit = exit;
            }
        }
    }

    /// The pre-commit hook's output as a full-output view on Changes.
    pub(crate) fn show_hook_output(&mut self, _root: &std::path::Path, lines: Vec<String>, cx: &mut Context<Self>) {
        self.push_view(
            Pushed::Output(OutputPush {
                command: "git commit".into(),
                exit: Some(1),
                time: None,
                running_since: None,
                lines: OutputLines::Ready { lines: Arc::new(lines), capped: None },
                source: None,
            }),
            cx,
        );
    }
}

/// The pushed view's row and body for `screen`, when one is pushed.
pub(crate) fn pushed_screen(screen: usize, view: &Pushed, window: &mut Window, cx: &mut Context<RightPane>) -> (AnyElement, AnyElement) {
    let back = cx.listener(move |this: &mut RightPane, _: &gpui::ClickEvent, _, cx| {
        this.pop_right_view(screen, cx);
    });
    match view {
        Pushed::Output(out) => {
            let running = out.running_since.map(|t| t.elapsed().as_secs());
            if running.is_some() {
                aui_motion::request_frame(window);
            }
            let title = output_title(&out.command, out.exit, out.time.clone().map(Into::into), running, cx);
            let ready = matches!(out.lines, OutputLines::Ready { .. });
            let text = match &out.lines {
                OutputLines::Ready { lines, .. } => lines.join("\n"),
                OutputLines::Fetching => String::new(),
            };
            let copy = pane_action(SharedString::from(format!("right-output-copy-{screen}")), IconName::Copy, "Copy the output")
                .disabled(!ready)
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(text.clone())));
            let row = pushed_row_with(SharedString::from(format!("right-output-row-{screen}")), title)
                .back_label("Back")
                .action(copy)
                .on_back(back)
                .into_any_element();
            let body = match &out.lines {
                OutputLines::Fetching => output_fetching(cx).into_any_element(),
                OutputLines::Ready { lines, capped } => output_view(SharedString::from(format!("right-output-{screen}")), lines.clone())
                    .capped(*capped)
                    .follow(out.running_since.is_some())
                    .into_any_element(),
            };
            (row, body)
        }
        Pushed::Markdown { title, text } => {
            let copied = text.to_string();
            let copy = pane_action(SharedString::from(format!("right-markdown-copy-{screen}")), IconName::Copy, "Copy the text")
                .on_click(move |_, _, cx| cx.write_to_clipboard(ClipboardItem::new_string(copied.clone())));
            let row = pushed_row(SharedString::from(format!("right-markdown-row-{screen}")), title.clone())
                .back_label("Back")
                .action(copy)
                .on_back(back)
                .into_any_element();
            // Its links open as the chat's do, from the session's folder.
            let pane = cx.weak_entity();
            let host = aui::workbench::DocumentHost {
                image_root: None,
                on_link: Some(std::rc::Rc::new(move |target, window, cx| {
                    let cmd = window.modifiers().platform;
                    let _ = pane.update(cx, |_, cx| cx.emit(crate::right_pane::RightPaneEvent::DocumentLink { target, cmd }));
                })),
            };
            let body = div()
                .id(SharedString::from(format!("right-markdown-{screen}")))
                .size_full()
                .overflow_y_scroll()
                .child(aui::workbench::markdown_view(SharedString::from(format!("right-markdown-body-{screen}")), text.to_string(), host, cx))
                .into_any_element();
            (row, body)
        }
        Pushed::Screens(screens) => screens_view(screen, screens, back, window, cx),
        Pushed::Image(image) => {
            let open_path = image.path.clone();
            let row = pushed_row(SharedString::from(format!("right-image-row-{screen}")), image.name.clone())
                .back_label("Back")
                .action(pane_action(SharedString::from(format!("right-image-open-{screen}")), IconName::External, "Open in default app").on_click(move |_, _, cx| {
                    if open_path.exists() {
                        cx.open_with_system(&open_path);
                    }
                }))
                .on_back(back)
                .into_any_element();
            let body = match image.facts.clone() {
                Some((w, h, kind, bytes)) => {
                    let facts = image_facts(w, h, &kind, bytes);
                    let toggle = change_pushed(screen, cx, |pushed| {
                        if let Pushed::Image(i) = pushed {
                            i.actual = !i.actual;
                        }
                    });
                    image_view(SharedString::from(format!("right-image-{screen}")), image.path.clone(), facts, Some((w as f32, h as f32)), image.actual, window, cx)
                        .on_click(toggle)
                        .into_any_element()
                }
                None => image_missing(SharedString::from(format!("right-image-missing-{screen}")), &image.name, cx).into_any_element(),
            };
            (row, div().size_full().child(body).into_any_element())
        }
    }
}

type Press = Box<dyn Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App)>;

/// A press on pushed screen `screen` that changes what it shows.
fn change_pushed(screen: usize, cx: &mut Context<RightPane>, change: impl Fn(&mut Pushed) + 'static) -> Press {
    Box::new(cx.listener(move |this: &mut RightPane, _: &gpui::ClickEvent, _, cx| {
        if let Some(pushed) = this.cache.pushed.get_mut(screen) {
            change(pushed);
            cx.notify();
        }
    }))
}

/// The before and after of each screen, or the one opened large.
fn screens_view(screen: usize, screens: &ScreensPush, back: impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static, window: &mut Window, cx: &mut Context<RightPane>) -> (AnyElement, AnyElement) {
    let id = |part: &str| SharedString::from(format!("right-screens-{part}-{screen}"));
    let open = |to: Option<(String, PathBuf)>, cx: &mut Context<RightPane>| {
        change_pushed(screen, cx, move |pushed| {
            if let Pushed::Screens(screens) = pushed {
                screens.open.clone_from(&to);
            }
        })
    };
    if let Some((title, path)) = &screens.open {
        let row = pushed_row(id("one-row"), title.clone()).back_label("All screens").on_back(open(None, cx)).into_any_element();
        let size = image_size(path);
        let bytes = std::fs::metadata(path).map_or(0, |meta| meta.len());
        let facts = size.map_or_else(|| title.clone(), |(w, h)| image_facts(w, h, "png", bytes));
        let body = image_view(id("one"), path.clone(), facts, size.map(|(w, h)| (w as f32, h as f32)), false, window, cx).into_any_element();
        return (row, div().size_full().child(body).into_any_element());
    }
    let p = cx.aui().colors;
    let row = pushed_row(id("row"), format!("Screens: {}", screens.title)).back_label("Back").on_back(back).into_any_element();
    let mut list = v_flex().id(id("list")).size_full().overflow_y_scroll().p(px(scale::SP_3)).gap(px(scale::SP_4));
    for (n, pair) in screens.pairs.iter().enumerate() {
        let mut sides = h_flex().w_full().items_start().gap(px(scale::SP_2));
        for (side, picture) in [("Before", &pair.before), ("After", &pair.after)] {
            let name = format!("{}, {}", pair.title, side.to_lowercase());
            let shown: AnyElement = match picture {
                Some((path, (w, h))) => div()
                    .id(id(&format!("{side}-{n}")))
                    .w_full()
                    .aspect_ratio((*w).max(1) as f32 / (*h).max(1) as f32)
                    .overflow_hidden()
                    .rounded(px(scale::R_SM))
                    .border_1()
                    .border_color(p.line)
                    .cursor_pointer()
                    .role(gpui::Role::Button)
                    .aria_label(SharedString::from(format!("Open {name}")))
                    .on_click(open(Some((name, path.clone())), cx))
                    .child(gpui::img(path.clone()).size_full())
                    .into_any_element(),
                None => div().child("Not captured").into_any_element(),
            };
            sides = sides.child(v_flex().flex_1().min_w_0().gap(px(scale::SP_1)).child(div().child(side)).child(shown));
        }
        list = list.child(
            v_flex()
                .w_full()
                .flex_none()
                .gap(px(scale::SP_1))
                // Its words are small, but for the screen's name.
                .text_role(TextRole::Caption, cx)
                .text_color(p.fg_muted)
                .child(div().text_role(TextRole::Body, cx).text_color(p.ink).child(pair.title.clone()))
                .child(div().w_full().whitespace_normal().child(pair.words.clone()))
                .child(sides),
        );
    }
    (row, list.into_any_element())
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests {

    /// A-035: a picture pasted into the composer is saved under `sent/`
    /// by its hash; the image view calls it "Pasted image".
    #[test]
    fn a_pasted_picture_is_titled_pasted_image() {
        let sent = std::path::Path::new("/state/sent");
        assert_eq!(super::image_title(std::path::Path::new("/state/sent/s-1/433a91583c44731a92.png"), sent), "Pasted image");
        assert_eq!(super::image_title(std::path::Path::new("/repo/shots/poster.png"), sent), "poster.png");
    }
    use super::*;

    #[test]
    fn png_and_gif_headers_give_their_size() {
        let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
        png.extend_from_slice(&1440u32.to_be_bytes());
        png.extend_from_slice(&900u32.to_be_bytes());
        png.extend_from_slice(&[0; 8]);
        assert_eq!(imagesize_from(&png), Some((1440, 900)));
        let gif = b"GIF89a\x10\x00\x20\x00\0\0\0".to_vec();
        assert_eq!(imagesize_from(&gif), Some((16, 32)));
        assert_eq!(imagesize_from(b"not an image at all, no"), None);
    }
}

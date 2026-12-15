//! "Track changes" on a plain folder: the
//! Changes screen's "Not a git repository" state offers a local git
//! repository with a first commit, behind a sheet that shows what will be
//! committed first. Why a button and not automatic: Baaz never writes into a
//! folder unasked. The plan and the repository are
//! [`baaz_core::track`]'s; this is the pane's half.
//!
//! State lives on the Changes screen's own [`crate::right_changes::ChangesUi`]
//! (`track`), reset with it when the root changes.

use std::path::Path;

use aui::util::{h_flex, v_flex};
use aui::workbench::{commit_foot, primary_action, pushed_row, state_block, text_action};
use aui_icons::IconName;
use aui_tokens::{scale, ActiveAui, AuiStyled, TextRole};
#[cfg(feature = "probe")]
use baaz_core::track::LeftOut;
use baaz_core::track::{size_words, TrackPlan};
use gpui::{div, prelude::*, px, AnyElement, Context, SharedString};

use crate::right_pane::RightPane;

/// The sheet's state.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum TrackSheet {
    /// Reading the folder.
    Planning,
    /// What the first commit will take, waiting on the person.
    Ready(TrackPlan),
    /// Making the repository.
    Making(TrackPlan),
    /// The plan or the repository failed, in git's words.
    Failed(String),
}

/// The plan a capture's sheet shows: a capture reads no real folder.
#[cfg(feature = "probe")]
pub(crate) fn fixture_plan() -> TrackPlan {
    let files = [("index.html", 2_140), ("src/app.ts", 18_420), ("src/store.ts", 6_310), ("src/styles.css", 4_096), ("assets/logo.svg", 1_210), ("README.md", 880)];
    let files: Vec<(String, u64)> = files.iter().map(|(p, s)| ((*p).to_owned(), *s)).collect();
    let total = files.iter().map(|(_, s)| s).sum();
    TrackPlan { files, total, left_out: vec![("assets/demo.mov".into(), 48 * 1024 * 1024, LeftOut::TooLarge)] }
}

impl RightPane {
    /// "Track changes": read what a first commit of `root` would take, off
    /// the UI thread, and show it on the sheet. Writes nothing.
    pub(crate) fn open_track_sheet(&mut self, root: &Path, cx: &mut Context<Self>) {
        #[cfg(feature = "probe")]
        if crate::runtime::captures() {
            self.set_track(root, Some(TrackSheet::Ready(fixture_plan())), cx);
            return;
        }
        self.set_track(root, Some(TrackSheet::Planning), cx);
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let r = root.clone();
            let plan = cx.background_executor().spawn(async move { baaz_core::track::plan(&r) }).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                // Only if the sheet still waits for it.
                if this.changes_ui(&root).track == Some(TrackSheet::Planning) {
                    let sheet = match plan {
                        Ok(plan) => TrackSheet::Ready(plan),
                        Err(reason) => TrackSheet::Failed(reason),
                    };
                    this.set_track(&root, Some(sheet), cx);
                }
            });
        })
        .detach();
    }

    /// The sheet's Cancel / back: nothing was written.
    pub(crate) fn close_track_sheet(&mut self, root: &Path, cx: &mut Context<Self>) {
        self.set_track(root, None, cx);
    }

    /// The sheet's one writer: every step of the flow lands here and redraws
    /// once (the notify ratchet, docs/90 Gate 8).
    fn set_track(&mut self, root: &Path, sheet: Option<TrackSheet>, cx: &mut Context<Self>) {
        self.changes_ui(root).track = sheet;
        cx.notify();
    }

    /// The sheet's "Make the repository": `git init`, the `.gitignore` and
    /// the first commit of the plan, then the tree is read again and the
    /// screen becomes Changes. Never in a capture.
    pub(crate) fn make_track_repo(&mut self, root: &Path, cx: &mut Context<Self>) {
        let Some(TrackSheet::Ready(plan)) = self.changes_ui(root).track.clone() else { return };
        if crate::runtime::captures() {
            crate::baaz_log!("changes: a capture makes no repository");
            return;
        }
        self.set_track(root, Some(TrackSheet::Making(plan.clone())), cx);
        let root = root.to_path_buf();
        cx.spawn(async move |this, cx| {
            let r = root.clone();
            let made = cx.background_executor().spawn(async move { baaz_core::track::apply(&r, &plan) }).await;
            let _ = this.update(cx, |this: &mut Self, cx| {
                let sheet = match made {
                    Ok(()) => {
                        crate::baaz_log!("changes: tracking {} (a local repository, first commit)", root.display());
                        None
                    }
                    Err(reason) => Some(TrackSheet::Failed(reason)),
                };
                this.set_track(&root, sheet, cx);
                this.refresh_now(cx);
            });
        })
        .detach();
    }
}

/// Both panes use the session's existing Locate action. The banner may
/// appear only on the next send, after the pane has refreshed.
pub(crate) fn folder_gone_state(id: &'static str) -> AnyElement {
    state_block(id, IconName::Folder, "This folder is gone")
        .line("It was moved or deleted. Choose Locate… when prompted to reconnect this session.")
        .into_any_element()
}

/// A plain folder can be tracked unless it disappeared, including
/// between the refresh and drawing the offer or its confirmation sheet.
pub(crate) fn untracked_screen(cache: &crate::right::RightCache, root: &Path, cx: &mut Context<RightPane>) -> (Option<AnyElement>, AnyElement) {
    if cache.folder_gone(root) || !root.is_dir() {
        return (None, folder_gone_state("right-changes-gone"));
    }
    if let Some(sheet) = cache.changes.track.as_ref().filter(|_| cache.changes.root.as_deref() == Some(root)) {
        return track_screen(sheet, root, cx);
    }
    (None, not_git_state(root, cx))
}

/// The "Not a git repository" state with its offer (git runs the
/// same for every provider, so the control works on all of them).
fn not_git_state(root: &Path, cx: &mut Context<RightPane>) -> AnyElement {
    // Nothing here works without git, and a bare Mac has none.
    if provider::env_path::git_missing() {
        return state_block("right-changes-nogit", IconName::Git, "Git isn't installed")
            .line("Changes, Undo and branches need it. It comes with Apple's command line tools, which macOS downloads and installs.")
            .action(primary_action("right-install-git", "Install git…", Some(IconName::Download), false, false, cx).on_click(cx.listener(|_, _, _, _| install_git())))
            .into_any_element();
    }
    let open = root.to_path_buf();
    state_block("right-changes-norepo", IconName::Git, "Not a git repository")
        .line("Track changes makes a local git repository here with a first commit of these files, so Changes and Undo work. Nothing is pushed.")
        .action(primary_action("right-track-changes", "Track changes", Some(IconName::Git), false, false, cx).on_click(cx.listener(move |this, _, _, cx| this.open_track_sheet(&open, cx))))
        .into_any_element()
}

/// "Install git…": macOS's own installer window for the command line tools,
/// which asks before it downloads anything. Never in a capture.
fn install_git() {
    if crate::runtime::captures() {
        return;
    }
    baaz_core::editors::spawn_detached(vec!["/usr/bin/xcode-select".into(), "--install".into()], |error| {
        crate::baaz_log!("changes: the command line tools' installer did not open: {error}");
    });
}

/// The sheet: what the first commit takes (count, total size, the largest
/// files), what is left out and why, the `.gitignore`'s rules; Cancel and
/// "Make the repository". Drawn as the Changes screen with a back row, like
/// the PR form.
fn track_screen(sheet: &TrackSheet, root: &Path, cx: &mut Context<RightPane>) -> (Option<AnyElement>, AnyElement) {
    let p = cx.aui().colors;
    let back = root.to_path_buf();
    let row = pushed_row("right-track-row", "Track changes")
        .back_label("Back to changes")
        .on_back(cx.listener(move |this, _, _, cx| this.close_track_sheet(&back, cx)))
        .into_any_element();
    let line = |text: String| div().ui(TextRole::Body, cx).text_color(p.fg).child(text);
    let muted = |text: String| div().ui(TextRole::Body, cx).text_color(p.fg_muted).child(text);
    let heading = |text: &str| div().ui(TextRole::Caption, cx).font_weight(gpui::FontWeight::SEMIBOLD).text_color(p.fg_muted).child(text.to_owned());
    let file_row = |path: &str, size: u64| {
        h_flex()
            .gap(px(scale::SP_3))
            .child(div().flex_1().min_w(px(0.0)).overflow_hidden().whitespace_nowrap().text_ellipsis().font_family(scale::FONT_MONO).ui(TextRole::Caption, cx).text_color(p.fg).child(path.to_owned()))
            .child(div().flex_none().ui(TextRole::Caption, cx).text_color(p.fg_muted).child(size_words(size)))
    };
    let mut body = v_flex().id("right-track-sheet").size_full().overflow_y_scroll().p(px(scale::SP_4)).pb(px(96.0)).gap(px(scale::SP_4));
    let (plan, making) = match sheet {
        TrackSheet::Planning => (None, false),
        TrackSheet::Ready(plan) => (Some(plan), false),
        TrackSheet::Making(plan) => (Some(plan), true),
        TrackSheet::Failed(_) => (None, false),
    };
    match sheet {
        TrackSheet::Planning => body = body.child(muted("Reading the folder…".into())),
        TrackSheet::Failed(reason) => body = body.child(line(format!("Could not track changes: {reason}"))),
        _ => {}
    }
    if let Some(plan) = plan {
        let count = plan.files.len();
        let noun = if count == 1 { "file" } else { "files" };
        body = body
            .child(line(format!("The first commit takes {count} {noun}, {} in all. It stays on this Mac: nothing is pushed.", size_words(plan.total))))
            .child(v_flex().gap(px(scale::SP_2)).child(heading("Largest files")).children(plan.largest().iter().map(|(path, size)| file_row(path, *size))));
        if !plan.left_out.is_empty() {
            body = body.child(
                v_flex().gap(px(scale::SP_2)).child(heading("Left out (over 10 MB, or past 100 MB in all)")).children(plan.left_out.iter().map(|(path, size, why)| {
                    let _ = why;
                    file_row(path, *size)
                })),
            );
        }
        body = body.child(
            v_flex()
                .gap(px(scale::SP_2))
                .child(heading("Never committed (.gitignore)"))
                .child(muted(baaz_core::track::GITIGNORE_RULES.join("  "))),
        );
    }
    let cancel = root.to_path_buf();
    let make = root.to_path_buf();
    let ready = matches!(sheet, TrackSheet::Ready(_));
    let foot = h_flex()
        .justify_end()
        .gap(px(scale::SP_2))
        .px(px(scale::SP_2))
        .child(text_action("right-track-cancel", "Cancel", None, 28.0, cx).on_click(cx.listener(move |this, _, _, cx| this.close_track_sheet(&cancel, cx))))
        .child(
            primary_action("right-track-make", "Make the repository", Some(IconName::Git), making, !ready, cx)
                .on_click(cx.listener(move |this, _, _, cx| this.make_track_repo(&make, cx))),
        );
    let _: SharedString = SharedString::default();
    let screen = div().relative().size_full().child(body).child(commit_foot(foot, cx));
    (Some(row), screen.into_any_element())
}

impl crate::app::Harness {
    #[cfg(feature = "probe")]
    /// `changes-norepo` (capture aid): the Changes screen reads the
    /// project as a plain folder, so it draws "Not a git repository" and
    /// its offer. The flag goes up first, so the open's own re-read (a
    /// capture's is synchronous) applies it and redraws the pane.
    pub(crate) fn step_changes_norepo(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if !crate::runtime::captures() {
            return Err("only a capture's fixture tree can read as a plain folder".into());
        }
        let (root, _) = self.right_project(cx).ok_or("no project for the right pane")?;
        self.with_right_pane(cx, |pane, _| pane.changes_ui(&root).fixture_norepo = true);
        self.select_right(crate::layout::RightKind::Changes, cx);
        if self.right_pane.read(cx).cache.git_for(&root) != Some(None) {
            return Err("the Changes screen did not re-read the project as a plain folder".into());
        }
        Ok(())
    }

    #[cfg(feature = "probe")]
    /// `changes-nogit` (capture aid): `changes-norepo` on a Mac that has no
    /// git, so the screen offers to install it.
    pub(crate) fn step_changes_nogit(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if !crate::runtime::captures() {
            return Err("only a capture pretends git is missing".into());
        }
        provider::env_path::pretend_git_is_missing();
        self.step_changes_norepo(cx)
    }

    #[cfg(feature = "probe")]
    /// `track-changes`: "Track changes" pressed on the plain-folder state —
    /// the sheet opens (in a capture on a fixture plan). Fails unless the
    /// screen reads the project as a plain folder.
    pub(crate) fn step_track_changes(&mut self, cx: &mut Context<Self>) -> crate::steps::StepResult {
        let (root, _) = self.right_project(cx).ok_or("no project for the right pane")?;
        self.select_right(crate::layout::RightKind::Changes, cx);
        self.with_right_pane(cx, |pane, cx| {
            if pane.cache.git_for(&root) != Some(None) {
                return Err("the project is a git repository: Track changes is not offered".to_owned());
            }
            pane.open_track_sheet(&root, cx);
            Ok(())
        })
    }
}

#[cfg(feature = "probe")]
impl RightPane {
    /// `changes-norepo`'s pane half: the fixture tree reads as no tree.
    pub(crate) fn apply_fixture_norepo(&mut self, root: &Path) {
        if !self.changes_ui(root).fixture_norepo {
            return;
        }
        if let Some(slot) = self.cache.git.as_mut().filter(|slot| slot.root == root) {
            slot.value = None;
        }
    }
}

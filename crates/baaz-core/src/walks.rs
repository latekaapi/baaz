//! Walks (plan 101 V4): the named screens Baaz captures itself, with no
//! model, before a writer starts and after it reports.
//!
//! * **Declared** as `[[walk.screen]]` in `.baaz/project.toml`, or as
//!   `delegate`'s `walk`: a name, a path, the widths, and the steps to reach
//!   a state (press a control by its name, wait for a text).
//! * **Captured** once per screen and width ([`matrix`]) into
//!   `<state>/task-screens/<task>/before` and `…/after`, each with a
//!   [`Manifest`]: the address, the width, the commit, the page's errors and
//!   the facts `browser_measure` reads.
//! * **Opened**: a reviewer opens a capture with `screens_open`, and its task
//!   keeps that ([`Opened`]). It is what proves a `screen` criterion: a
//!   reviewer's word that cites a capture it opened, of the very commit
//!   judged ([`cites`]).
//!
//! Baaz passes and fails nothing here: it supplies the pictures, the facts
//! and who looked. No gpui.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::tasks::Task;

/// The widths of a screen that names none: a laptop's and a phone's.
pub const WIDTHS: [u32; 2] = [1280, 390];
/// The most captures one walk makes.
pub const MOST_SHOTS: usize = 24;
/// The most steps one screen takes.
const MOST_STEPS: usize = 12;
/// How many tasks' captures are kept; the oldest go first.
pub const TASKS_KEPT: usize = 30;
/// Where the captures are kept, under the state dir.
const FOLDER: &str = "task-screens";

/// One screen of a walk, as the project or the lead declares it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Screen {
    pub name: String,
    /// From the preview's address: `/packs?lang=ta`.
    pub path: String,
    #[serde(default = "widths")]
    pub widths: Vec<u32>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<Step>,
}

fn widths() -> Vec<u32> {
    WIDTHS.to_vec()
}

/// One step to a screen's state: `{click = "Open menu"}`, `{wait = "Saved"}`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    /// Press the control with this accessible name.
    Click(String),
    /// Wait until the page shows this text.
    Wait(String),
}

impl Screen {
    /// One the project's file declares and Baaz could not read, kept so that
    /// it is reported as never captured rather than dropped.
    pub(crate) fn unread(name: Option<&str>, at: usize) -> Self {
        Self { name: name.map_or_else(|| format!("screen {at}"), str::to_owned), path: String::new(), widths: widths(), steps: Vec::new() }
    }

    /// Why Baaz cannot walk it, when it cannot.
    pub fn unfit(&self) -> Option<String> {
        let path = self.path.as_str();
        if self.name.trim().is_empty() {
            Some("a screen needs a name".into())
        } else if !path.starts_with('/') || path.starts_with("//") || path.contains(['\\', '\n']) {
            Some(format!("{}: its path has to start with one / (it is opened on the project's own preview)", self.name))
        } else if self.widths.is_empty() || self.widths.iter().any(|w| !(240..=3840).contains(w)) {
            Some(format!("{}: widths are from 240 to 3840 pixels", self.name))
        } else if self.steps.len() > MOST_STEPS {
            Some(format!("{}: at most {MOST_STEPS} steps", self.name))
        } else {
            None
        }
    }
}

/// `delegate`'s `walk`: every screen fit to walk, or why not.
pub fn read(walk: &Value) -> Result<Vec<Screen>, String> {
    if walk.is_null() {
        return Ok(Vec::new());
    }
    let screens: Vec<Screen> = serde_json::from_value(walk.clone())
        .map_err(|why| format!("walk is a list of screens, each {{name, path, widths, steps: [{{click}} or {{wait}}]}} ({why})"))?;
    if let Some(why) = screens.iter().find_map(Screen::unfit) {
        return Err(why);
    }
    let shots: usize = screens.iter().map(|s| s.widths.len()).sum();
    if shots > MOST_SHOTS {
        return Err(format!("a walk makes at most {MOST_SHOTS} captures, and this one asks for {shots}"));
    }
    Ok(screens)
}

/// One capture to make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Want {
    /// `trip-sheet-390`: its file's name, and how a reviewer cites it.
    pub id: String,
    pub name: String,
    pub path: String,
    pub width: u32,
    pub steps: Vec<Step>,
    /// Why it will not be made.
    pub unfit: Option<String>,
}

/// Every capture of `walk`: each screen at each of its widths, each under a
/// name of its own.
pub fn matrix(walk: &[Screen]) -> Vec<Want> {
    let mut wants: Vec<Want> = Vec::new();
    for screen in walk {
        let unfit = screen.unfit();
        let widths = if screen.widths.is_empty() { widths() } else { screen.widths.clone() };
        for width in widths {
            let base = format!("{}-{width}", slug(&screen.name));
            let id = (1..).map(|n| if n == 1 { base.clone() } else { format!("{base}-{n}") }).find(|id| wants.iter().all(|w| &w.id != id)).unwrap_or(base);
            let unfit = unfit.clone().or_else(|| (wants.len() >= MOST_SHOTS).then(|| format!("a walk makes at most {MOST_SHOTS} captures")));
            wants.push(Want { id, name: screen.name.clone(), path: screen.path.clone(), width, steps: screen.steps.clone(), unfit });
        }
    }
    wants
}

/// `name` as a file's name: a name with no Latin letter is `screen`.
fn slug(name: &str) -> String {
    let words: Vec<String> = name.split(|c: char| !c.is_ascii_alphanumeric()).filter(|w| !w.is_empty()).map(str::to_ascii_lowercase).collect();
    if words.is_empty() { "screen".into() } else { words.join("-").chars().take(48).collect() }
}

/// One capture, made or not.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Shot {
    pub id: String,
    pub name: String,
    pub width: u32,
    pub url: String,
    /// Why there is no picture; `None` when there is one.
    pub problem: Option<String>,
    /// How much of the page the picture shows, when it is longer: CSS pixels
    /// from its top.
    pub cut: Option<u32>,
    /// Why the picture shows more than its commit, when it does.
    pub loose: Option<String>,
    /// The page's uncaught errors.
    pub errors: Vec<String>,
    /// What `browser_measure` read there.
    pub facts: Value,
}

impl Shot {
    pub fn missing(want: &Want, why: impl Into<String>) -> Self {
        Self { id: want.id.clone(), name: want.name.clone(), width: want.width, problem: Some(why.into()), ..Self::default() }
    }

    /// "Trip sheet at 390 px".
    pub fn title(&self) -> String {
        format!("{} at {} px", self.name, self.width)
    }

    /// What was measured, what the page threw and what the picture leaves
    /// out, in a line; empty when there is nothing to say.
    pub fn found(&self) -> String {
        let errors = Some(self.errors.len()).filter(|n| *n > 0).map(|n| counted(n, "page error", "page errors"));
        let cut = self.cut.map(|at| format!("only its first {at} px are in the picture"));
        errors.into_iter().chain(facts_words(&self.facts)).chain(cut).chain(self.loose.clone()).collect::<Vec<_>>().join(" · ")
    }
}

fn counted(n: usize, one: &str, more: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { more })
}

/// `browser_measure`'s facts, one short phrase for each it found.
pub fn facts_words(facts: &Value) -> Vec<String> {
    let count = |key: &str| facts[key]["count"].as_u64().unwrap_or(0) as usize;
    let mut words = Vec::new();
    if let Some(over) = facts["overflow"]["by"].as_f64().filter(|by| *by > 0.0) {
        words.push(format!("{over:.0} px wider than the window"));
    }
    for (key, one, more) in [("broken_words", "word broken across lines", "words broken across lines"), ("boxes", "box in a box or doubled border", "boxes in a box or doubled borders")] {
        if count(key) > 0 {
            words.push(counted(count(key), one, more));
        }
    }
    // One is what most screens have: said only past that.
    if count("filled_buttons") > 1 {
        words.push(counted(count("filled_buttons"), "filled button in view", "filled buttons in view"));
    }
    words
}

/// Which side of the work a walk saw.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    /// The lead's folder, as the writer was cut from it.
    Before,
    /// The writer's worktree, as it reported.
    After,
    /// The lead's folder, once the work is in it.
    Landed,
}

impl Side {
    pub fn as_str(self) -> &'static str {
        match self {
            Side::Before => "before",
            Side::After => "after",
            Side::Landed => "landed",
        }
    }

    /// `screens_open`'s `side`: the after when it names none.
    pub fn parse(side: Option<&str>) -> Result<Self, String> {
        match side {
            None => Ok(Side::After),
            Some(side) => [Side::Before, Side::After, Side::Landed].into_iter().find(|one| one.as_str() == side).ok_or_else(|| format!("side is before, after or landed, not {side}")),
        }
    }
}

/// What one walk saw.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Manifest {
    /// The commit the folder stood at, when the pictures show that and no
    /// more ([`Shot::loose`]).
    pub commit: Option<String>,
    pub at: i64,
    /// Why nothing was captured at all.
    pub problem: Option<String>,
    pub shots: Vec<Shot>,
}

impl Manifest {
    /// Nothing of `walk` was captured, for one reason.
    pub fn none(walk: &[Screen], commit: Option<String>, at: i64, why: &str) -> Self {
        Self { commit, at, problem: Some(why.to_owned()), shots: matrix(walk).iter().map(|want| Shot::missing(want, why)).collect() }
    }

    pub fn captured(&self) -> usize {
        self.shots.iter().filter(|shot| shot.problem.is_none()).count()
    }

    /// Whether what an earlier walk `had` seen of the commit that stands now,
    /// `head`, proves more than this one: a server that would not start, or a
    /// file it wrote, takes no good capture away.
    pub fn gives_way_to(&self, had: &Manifest, head: Option<&str>) -> bool {
        let same = self.shots.iter().map(|shot| &shot.id).eq(had.shots.iter().map(|shot| &shot.id));
        let less = self.captured() == 0 || (same && (self.commit.is_none() || self.captured() < had.captured()));
        less && had.captured() > 0 && had.commit.is_some() && had.commit.as_deref() == head
    }
}

/// Where `task`'s captures of `side` are. A task's id is Baaz's own; one that
/// is no plain name has no folder.
pub fn folder(state_dir: &Path, task: &str, side: Side) -> Option<PathBuf> {
    let plain = !task.is_empty() && task.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'));
    plain.then(|| state_dir.join(FOLDER).join(task).join(side.as_str()))
}

/// Capture `shot` of `task`, when its file is there.
pub fn picture(state_dir: &Path, task: &str, side: Side, shot: &str) -> Option<PathBuf> {
    let plain = shot.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    folder(state_dir, task, side).filter(|_| plain).map(|dir| dir.join(format!("{shot}.png"))).filter(|file| file.is_file())
}

/// The before and after side by side, in one picture.
pub fn contact_sheet(state_dir: &Path, task: &str) -> Option<PathBuf> {
    Some(state_dir.join(FOLDER).join(folder(state_dir, task, Side::After)?.parent()?.file_name()?).join("contact.png"))
}

/// Keep what a walk saw, over what an earlier one of this side did.
/// Blocking.
pub fn keep(state_dir: &Path, task: &str, side: Side, manifest: &Manifest, pictures: &[(String, Vec<u8>)]) -> std::io::Result<()> {
    let dir = folder(state_dir, task, side).ok_or_else(|| std::io::Error::other("not a task's id"))?;
    match std::fs::remove_dir_all(&dir) {
        Err(why) if why.kind() != std::io::ErrorKind::NotFound => return Err(why),
        _ => std::fs::create_dir_all(&dir)?,
    }
    for (id, png) in pictures {
        std::fs::write(dir.join(format!("{id}.png")), png)?;
    }
    std::fs::write(dir.join("manifest.json"), serde_json::to_vec_pretty(manifest)?)?;
    prune(state_dir, task);
    Ok(())
}

/// What the walk of `side` saw. Blocking.
pub fn load(state_dir: &Path, task: &str, side: Side) -> Option<Manifest> {
    serde_json::from_slice(&std::fs::read(folder(state_dir, task, side)?.join("manifest.json")).ok()?).ok()
}

/// Only the newest [`TASKS_KEPT`] tasks keep their captures; `kept` stays.
fn prune(state_dir: &Path, kept: &str) {
    let Ok(entries) = std::fs::read_dir(state_dir.join(FOLDER)) else { return };
    let mut tasks: Vec<(std::time::SystemTime, PathBuf)> = entries
        .flatten()
        .filter(|entry| entry.file_name().to_string_lossy() != kept)
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .collect();
    tasks.sort();
    for (_, old) in tasks.iter().take((tasks.len() + 1).saturating_sub(TASKS_KEPT)) {
        drop_folder(old);
    }
}

/// Delete a task's captures, and say so when they stay.
fn drop_folder(dir: &Path) {
    match std::fs::remove_dir_all(dir) {
        Err(why) if why.kind() != std::io::ErrorKind::NotFound => crate::baaz_log!("walks: the captures in {} stay ({why})", dir.display()),
        _ => {}
    }
}

/// The captures of `tasks`, gone with the session that led them. Blocking.
pub fn forget(state_dir: &Path, tasks: &[Task]) {
    for task in tasks {
        if let Some(dir) = folder(state_dir, &task.id, Side::After).as_deref().and_then(Path::parent) {
            drop_folder(dir);
        }
    }
}

/// What a verdict says of its screens: `after`, short enough for a row.
pub fn verdict(after: &Manifest, sheet: Option<&Path>) -> Value {
    let shots: Vec<Value> = after
        .shots
        .iter()
        .map(|shot| json!({"id": shot.id, "name": shot.name, "width": shot.width, "problem": shot.problem, "found": shot.found()}))
        .collect();
    json!({"commit": after.commit, "problem": after.problem, "declared": after.shots.len(), "captured": after.captured(), "shots": shots, "contact_sheet": sheet})
}

/// A capture a reviewer opened: of which task, which one, and the commit it
/// showed.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Opened {
    pub task: String,
    pub shot: String,
    #[serde(default)]
    pub commit: Option<String>,
}

/// Whether `evidence` names a capture of `task` that `reviewer` opened, of
/// the commit judged.
pub fn cites(reviewer: &Task, task: &str, judged: Option<&str>, evidence: &str) -> bool {
    reviewer.opened.iter().any(|open| open.task == task && judged.is_some() && open.commit.as_deref() == judged && names(evidence, &open.shot))
}

/// `shot` as a word of `text`: `trip-390` is not named by `trip-390-2`.
fn names(text: &str, shot: &str) -> bool {
    let part = |c: char| c.is_ascii_alphanumeric() || c == '-';
    text.to_ascii_lowercase().split(|c| !part(c)).any(|word| word == shot)
}

/// One of a task's captures, and who opened it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Looked {
    pub id: String,
    /// "Trip sheet at 390 px".
    pub title: String,
    pub problem: Option<String>,
    pub found: String,
    /// It shows no one commit, so no look at it counts.
    pub loose: bool,
    /// The reviewers that opened it, as the commit judged stands.
    pub by: Vec<String>,
}

impl Looked {
    /// What the lead and the person read of it.
    pub fn words(&self) -> String {
        match (&self.problem, self.by.as_slice()) {
            (Some(why), _) => format!("not captured ({why})"),
            (None, _) if self.loose => "proves nothing: it is of no one commit".into(),
            (None, []) => "no reviewer opened it".into(),
            (None, by) => format!("opened by {}", by.join(", ")),
        }
    }
}

/// `task`'s captures and who opened each, in `all`.
pub fn looked(task: &Task, all: &[Task]) -> Vec<Looked> {
    let Some(screens) = task.judged().and_then(|v| v.get("screens")) else { return Vec::new() };
    let commit = screens["commit"].as_str();
    let said = |shot: &Value, key: &str| shot[key].as_str().unwrap_or_default().to_owned();
    screens["shots"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|shot| {
            let id = said(shot, "id");
            let by = all.iter().filter(|r| r.opened.iter().any(|open| open.task == task.id && open.shot == id && commit.is_some() && open.commit.as_deref() == commit)).map(|r| r.title.clone()).collect();
            let title = format!("{} at {} px", said(shot, "name"), shot["width"].as_u64().unwrap_or_default());
            Looked { id, title, problem: shot["problem"].as_str().map(str::to_owned), found: said(shot, "found"), loose: commit.is_none(), by }
        })
        .collect()
}

/// "4 screens, 3 captured, 1 opened by a reviewer".
pub fn headline(looked: &[Looked]) -> String {
    let captured = looked.iter().filter(|l| l.problem.is_none()).count();
    let opened = looked.iter().filter(|l| l.problem.is_none() && !l.by.is_empty()).count();
    format!("{}, {captured} captured, {opened} opened by a reviewer", counted(looked.len(), "screen", "screens"))
}

/// What a reviewer of `writer` is told of its captures; `None` with none.
pub fn for_reviewer(writer: &Task) -> Option<String> {
    let looked = looked(writer, &[]);
    let made: Vec<String> = looked
        .iter()
        .filter(|l| l.problem.is_none())
        .map(|l| if l.found.is_empty() { format!("{} ({})", l.id, l.title) } else { format!("{} ({}; {})", l.id, l.title, l.found) })
        .collect();
    let missing: Vec<String> = looked.iter().filter_map(|l| Some(format!("{} ({})", l.title, l.problem.as_ref()?))).collect();
    if looked.is_empty() {
        return None;
    }
    let mut words = if made.is_empty() {
        "Baaz captured none of its screens.".to_owned()
    } else if looked[0].loose {
        format!("Baaz captured its screens while its files were changing or not committed, so these settle no criterion; open them with screens_open (task {}, shot) to see it, and name them in not_checked: {}.", writer.id, made.join(", "))
    } else {
        format!("Baaz captured its screens. Open each with screens_open (task {}, shot, and side before for how it was): {}. A criterion about a screen is met only by a capture you opened: name it in that criterion's evidence.", writer.id, made.join(", "))
    };
    if !missing.is_empty() {
        words.push_str(&format!(" Not captured, so name them in not_checked unless you see them yourself: {}.", missing.join(", ")));
    }
    Some(words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{Role, Status};

    fn screen(name: &str, widths: &[u32]) -> Screen {
        Screen { name: name.into(), path: "/trip".into(), widths: widths.to_vec(), steps: Vec::new() }
    }

    #[test]
    fn a_walk_expands_to_each_screen_at_each_width() {
        let walk = [screen("Trip sheet", &[1280, 390]), screen("Trip: sheet", &[390]), screen("பயணம்", &[390])];
        let ids: Vec<String> = matrix(&walk).into_iter().map(|w| w.id).collect();
        assert_eq!(ids, ["trip-sheet-1280", "trip-sheet-390", "trip-sheet-390-2", "screen-390"], "each its own name");
        let many = [screen("a", &[390; MOST_SHOTS + 1])];
        let wants = matrix(&many);
        assert!(wants[MOST_SHOTS - 1].unfit.is_none() && wants[MOST_SHOTS].unfit.is_some(), "one past the most is named, not dropped");
    }

    #[test]
    fn a_walk_is_read_or_refused_with_its_reason() {
        let read = |v: Value| super::read(&v);
        let screens = read(json!([{"name": "Menu", "path": "/", "steps": [{"click": "Open menu"}, {"wait": "Settings"}]}])).expect("reads");
        assert_eq!(screens[0].widths, WIDTHS);
        assert_eq!(screens[0].steps, [Step::Click("Open menu".into()), Step::Wait("Settings".into())]);
        assert_eq!(read(Value::Null), Ok(Vec::new()));
        for (walk, why) in [
            (json!([{"name": "x", "path": "https://example.com"}]), "start with one /"),
            (json!([{"name": "x", "path": "//example.com"}]), "start with one /"),
            (json!([{"name": " ", "path": "/"}]), "needs a name"),
            (json!([{"name": "x", "path": "/", "widths": [20]}]), "240"),
            (json!([{"name": "x", "path": "/", "width": 390}]), "width"),
            (json!([{"name": "x", "path": "/", "widths": vec![390; MOST_SHOTS + 1]}]), "at most"),
        ] {
            let said = read(walk.clone()).expect_err("refused");
            assert!(said.contains(why), "{walk}: {said}");
        }
    }

    #[test]
    fn a_manifest_is_kept_with_its_pictures_and_read_back() {
        let state = std::env::temp_dir().join(format!("baaz-walks-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&state);
        let walk = [screen("Trip", &[1280, 390])];
        let mut manifest = Manifest { commit: Some("abc".into()), at: 7, ..Manifest::default() };
        let wants = matrix(&walk);
        manifest.shots = vec![Shot { id: wants[0].id.clone(), name: "Trip".into(), width: 1280, url: "http://localhost:1/trip".into(), ..Shot::default() }, Shot::missing(&wants[1], "it did not load")];
        keep(&state, "task-1", Side::After, &manifest, &[("trip-1280".into(), vec![1, 2])]).expect("kept");
        assert_eq!(load(&state, "task-1", Side::After), Some(manifest.clone()));
        assert!(picture(&state, "task-1", Side::After, "trip-1280").is_some() && picture(&state, "task-1", Side::After, "trip-390").is_none());
        assert_eq!(picture(&state, "task-1", Side::After, "../after/trip-1280"), None, "a name, never a path");
        assert_eq!(folder(&state, "../x", Side::After), None);
        // A second walk replaces the first, pictures and all.
        keep(&state, "task-1", Side::After, &Manifest::default(), &[]).expect("kept");
        assert!(picture(&state, "task-1", Side::After, "trip-1280").is_none());
        for n in 0..TASKS_KEPT + 3 {
            keep(&state, &format!("task-n{n}"), Side::Before, &manifest, &[]).expect("kept");
        }
        assert_eq!(std::fs::read_dir(state.join(FOLDER)).unwrap().count(), TASKS_KEPT, "the oldest went");
        // Its walk was the lead's own (`screens_walk`): the task names none.
        let mine = Task { id: format!("task-n{}", TASKS_KEPT + 2), ..Task::blank() };
        forget(&state, std::slice::from_ref(&mine));
        assert_eq!(load(&state, &mine.id, Side::Before), None);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn a_worse_look_at_the_same_commit_replaces_nothing() {
        let walk = [screen("Trip", &[1280, 390])];
        let look = |commit: Option<&str>, seen: usize| {
            let mut one = Manifest::none(&walk, commit.map(str::to_owned), 1, "it did not load");
            one.shots.iter_mut().take(seen).for_each(|shot| shot.problem = None);
            one
        };
        let had = look(Some("abc"), 2);
        for (new, why) in [(look(None, 0), "it saw nothing"), (look(Some("abc"), 1), "it saw less"), (look(None, 2), "it saw uncommitted work")] {
            assert!(new.gives_way_to(&had, Some("abc")), "{why}");
            assert!(!new.gives_way_to(&had, Some("def")), "{why}, but the work moved on");
            assert!(!new.gives_way_to(&look(None, 2), Some("abc")), "{why}, but the earlier one proved nothing");
        }
        assert!(!look(Some("abc"), 2).gives_way_to(&had, Some("abc")), "as good, and newer");
        assert!(!Manifest { shots: vec![Shot::default()], ..look(Some("abc"), 0) }.gives_way_to(&had, Some("abc")), "other screens");
    }

    #[test]
    fn what_was_measured_reads_in_a_line() {
        let facts = json!({"overflow": {"by": 14.0}, "broken_words": {"count": 1}, "boxes": {"count": 2}, "filled_buttons": {"count": 1}});
        let shot = Shot { errors: vec!["x is not defined".into()], cut: Some(1560), facts, ..Shot::default() };
        assert_eq!(shot.found(), "1 page error · 14 px wider than the window · 1 word broken across lines · 2 boxes in a box or doubled borders · only its first 1560 px are in the picture");
        assert_eq!(Shot { facts: json!({"overflow": {"by": 0}, "filled_buttons": {"count": 1}}), ..Shot::default() }.found(), "", "one filled button is nothing to say");
    }

    /// The reader of the verdict sees every screen nobody looked at.
    #[test]
    fn the_verdict_lists_screens_no_reviewer_opened() {
        let shots = [("trip-1280", 1280, None), ("trip-390", 390, None), ("menu-390", 390, Some("no control is named \"Menu\""))];
        let after = Manifest {
            commit: Some("tip".into()),
            shots: shots.iter().map(|(id, width, problem)| Shot { id: (*id).into(), name: id.split('-').next().unwrap_or_default().into(), width: *width, problem: problem.map(str::to_owned), ..Shot::default() }).collect(),
            ..Manifest::default()
        };
        let writer = Task { id: "task-w".into(), status: Status::Passed, verdict: Some(json!({"passed": true, "tip": "tip", "criteria": [], "screens": verdict(&after, None)})), ..Task::blank() };
        let open = |shot: &str, commit: &str| Opened { task: "task-w".into(), shot: shot.into(), commit: Some(commit.into()) };
        let reviewer = Task { id: "task-r".into(), title: "Look".into(), role: Role::Reviewer, opened: vec![open("trip-1280", "tip"), open("trip-390", "older")], ..Task::blank() };
        let all = [writer.clone(), reviewer.clone()];
        let said: Vec<String> = looked(&writer, &all).iter().map(|l| format!("{}: {}", l.title, l.words())).collect();
        assert_eq!(said, ["trip at 1280 px: opened by Look", "trip at 390 px: no reviewer opened it", "menu at 390 px: not captured (no control is named \"Menu\")"]);
        assert_eq!(headline(&looked(&writer, &all)), "3 screens, 2 captured, 1 opened by a reviewer");
        assert!(cites(&reviewer, "task-w", Some("tip"), "after/trip-1280.png is calm"));
        assert!(!cites(&reviewer, "task-w", Some("tip"), "trip-390 is calm"), "it opened that one before the last commit");
        assert!(!cites(&reviewer, "task-w", Some("tip"), "trip-1280-2 is calm"), "another capture");
        assert!(!cites(&reviewer, "task-x", Some("tip"), "trip-1280"), "another task's");
        assert!(!cites(&reviewer, "task-w", None, "trip-1280"), "no commit was judged");
        let told = for_reviewer(&writer).expect("told");
        assert!(told.contains("trip-1280 (trip at 1280 px)") && told.contains("not_checked"), "{told}");
        // Of no one commit, a look counts for nothing.
        let loose = Task { verdict: Some(json!({"passed": true, "tip": "tip", "criteria": [], "screens": verdict(&Manifest { commit: None, ..after }, None)})), ..writer };
        let looker = Task { opened: vec![Opened { commit: None, ..open("trip-1280", "") }], ..reviewer };
        let said = looked(&loose, &[loose.clone(), looker]);
        assert_eq!((said[0].words().as_str(), said[0].by.len()), ("proves nothing: it is of no one commit", 0));
        assert!(for_reviewer(&loose).is_some_and(|told| told.contains("settle no criterion") && !told.contains("is met only by")));
    }
}

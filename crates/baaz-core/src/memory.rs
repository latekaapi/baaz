//! Memory notes every provider shares (docs/85 12.3, D-Q7).
//!
//! **Where.** A project's notes live in the folder Claude Code's auto
//! memory uses for that repo (docs/85 10.1): `~/.claude/projects/<main
//! repo slug>/memory` for the owner's own run, and
//! `<state dir>/claude-memory/<slug>` whenever the state dir is redirected,
//! the run is a capture or the build is a test build (rule 25: then nothing
//! is written into the owner's `~/.claude`). That folder is the canonical memory for every
//! provider. Personal notes — about the person, across projects — live in
//! Baaz's own folder, `<state dir>/memory`.
//!
//! **Format.** Claude's own: one Markdown file per note with a frontmatter
//! (`name`, `description`, `metadata.type`) and a body, and a `MEMORY.md`
//! index of one line per note (`- [Title](file.md) — description`).
//! [`save`] and [`edit`] change one note at a time and keep the index in
//! step; Baaz never edits `AGENTS.md` or `CLAUDE.md` (rule 21).
//!
//! **The index in the prompt.** Claude loads `MEMORY.md` itself. Codex,
//! Muse and ACP get it as a notice after a session's first message, and
//! again after a later one when the index changed since (docs/90 6.5,
//! [`index_notice`]), capped at [`INDEX_LINES`] lines.
//!
//! **Claude's own writes.** Claude's auto-memory writes the same folder.
//! Baaz's PostToolUse hook hands each Write or Edit there to
//! [`record_native_write`], so the note gets the log entry and index line
//! [`save`] gives (docs/90 6.5). A change there by any other tool — a
//! shell's `sed` or `rm`, another provider's edit — is seen by comparing
//! the folder's [`manifest`] before and after each tool call (the session
//! runtime's watch, docs/90 6.11) and recorded by [`record_changes`].
//! Agents read a note through `memory_read` ([`read_note`]), never by the
//! folder's path.

use std::path::{Path, PathBuf};

/// The index file's name.
pub const INDEX: &str = "MEMORY.md";

/// How many index lines go into a prompt before "N more".
pub const INDEX_LINES: usize = 60;

/// Which folder a note goes to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    /// The project's shared folder.
    Project,
    /// Baaz's own folder: about the person, across projects.
    Personal,
}

impl Scope {
    /// From the tool's `scope` argument (`project` when absent).
    pub fn parse(raw: Option<&str>) -> Result<Scope, String> {
        match raw.unwrap_or("project") {
            "project" => Ok(Scope::Project),
            "personal" => Ok(Scope::Personal),
            other => Err(format!("scope must be project or personal, not {other:?}")),
        }
    }

    /// How a row names it: "project memory" or "personal memory".
    pub fn words(self) -> &'static str {
        match self {
            Scope::Project => "project memory",
            Scope::Personal => "personal memory",
        }
    }
}

/// The project memory folder for a session in `workspace`.
pub fn project_dir(workspace: &Path) -> PathBuf {
    #[cfg(any(test, feature = "test-support"))]
    check_read_thread();
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    // Rule 25: a redirected state dir, a capture or a test build never
    // writes the owner's `~/.claude`. A test build pins one folder for the
    // process: tests that point BAAZ_STATE_DIR elsewhere while they run must
    // not move another test's notes between its save and its edit.
    let redirected = if cfg!(any(test, feature = "test-support")) {
        Some(std::env::temp_dir().join(format!("baaz-test-memory-{}", std::process::id())))
    } else {
        crate::store::state_dir_override().or_else(|| crate::runtime::captures().then(crate::store::support_dir))
    };
    crate::providers::claude_memory_dir(workspace, &home, redirected.as_deref())
}

/// The personal memory folder.
pub fn personal_dir() -> PathBuf {
    crate::store::support_dir().join("memory")
}

/// The folder for `scope` and a session in `workspace`.
pub fn dir_for(scope: Scope, workspace: &Path) -> PathBuf {
    match scope {
        Scope::Project => project_dir(workspace),
        Scope::Personal => personal_dir(),
    }
}

/// One note as the tools write it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Note {
    /// The title the index and the row show.
    pub title: String,
    /// One line: what the note is about (the index's hook).
    pub description: String,
    /// `user`, `feedback`, `project` or `reference` (Claude's types).
    pub kind: String,
    /// The note itself.
    pub body: String,
}

/// A note's file name: its title as a kebab-case slug.
pub fn slug(title: &str) -> String {
    let mut slug = String::new();
    for c in title.trim().chars() {
        if c.is_ascii_alphanumeric() {
            slug.push(c.to_ascii_lowercase());
        } else if !slug.ends_with('-') && !slug.is_empty() {
            slug.push('-');
        }
    }
    let slug = slug.trim_end_matches('-');
    let slug: String = slug.chars().take(60).collect();
    if slug.is_empty() { "note".to_owned() } else { slug }
}

/// The note's file text, in Claude's format.
fn render(note: &Note) -> String {
    let one_line = |text: &str| text.replace(['\n', '\r'], " ").replace('"', "'");
    format!(
        "---\nname: {}\ndescription: \"{}\"\nmetadata:\n  type: {}\n---\n\n{}\n",
        slug(&note.title),
        one_line(&note.description),
        one_line(&note.kind),
        note.body.trim_end()
    )
}

/// The index line for a note.
fn index_line(note: &Note, file: &str) -> String {
    format!("- [{}]({file}) — {}", note.title.replace(['\n', '[', ']'], " "), note.description.replace('\n', " "))
}

/// The append-only record of memory changes beside the notes (docs/85
/// 12.5, from the LLM wiki): one entry per save, change or removal, with
/// the old text of a note that changed or went.
pub const LOG: &str = "log.md";

/// Append one entry to `dir`'s log.
pub fn append_log(dir: &Path, action: &str, title: &str, old: Option<&str>) {
    use std::io::Write as _;
    let when = chrono::Local::now().format("%Y-%m-%d %H:%M");
    let mut entry = format!("## {when} · {action} · {title}\n");
    if let Some(old) = old {
        entry.push_str("\nWas:\n\n");
        for line in old.lines() {
            entry.push_str(&format!("> {line}\n"));
        }
    }
    entry.push('\n');
    if let Ok(mut file) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join(LOG)) {
        let _ = file.write_all(entry.as_bytes());
    }
}

/// Save `note` into `dir`, replacing a note of the same title; the index
/// gains (or updates) its line, and the log an entry. Returns the note's
/// path.
pub fn save(dir: &Path, note: &Note) -> Result<PathBuf, String> {
    if note.title.trim().is_empty() || note.body.trim().is_empty() {
        return Err("a note needs a title and a body".into());
    }
    let kind = note.kind.trim();
    if !["user", "feedback", "project", "reference"].contains(&kind) {
        return Err(format!("type must be user, feedback, project or reference, not {kind:?}"));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("cannot make {}: {e}", dir.display()))?;
    let file = format!("{}.md", slug(&note.title));
    let path = dir.join(&file);
    let old = std::fs::read_to_string(&path).ok();
    std::fs::write(&path, render(note)).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    set_index_line(dir, &file, Some(&index_line(note, &file)))?;
    append_log(dir, if old.is_some() { "replaced" } else { "saved" }, &note.title, old.as_deref());
    Ok(path)
}

/// What [`edit`] changes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Change {
    /// A new body.
    pub body: Option<String>,
    /// A new description.
    pub description: Option<String>,
    /// Remove the note and its index line.
    pub delete: bool,
}

/// Change or remove the note named `name` (its title or file name) in
/// `dir`. Returns its title.
pub fn edit(dir: &Path, name: &str, change: &Change) -> Result<String, String> {
    let file = find(dir, name).ok_or_else(|| format!("no note named {name:?} in {}", dir.display()))?;
    let path = dir.join(&file);
    let text = std::fs::read_to_string(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let mut note = parse(&text, &file);
    // The title the person saw is the index's.
    if let Some((title, _, _)) = list(dir).into_iter().find(|(_, listed, _)| *listed == file) {
        note.title = title;
    }
    if change.delete {
        std::fs::remove_file(&path).map_err(|e| format!("cannot remove {}: {e}", path.display()))?;
        set_index_line(dir, &file, None)?;
        append_log(dir, "removed", &note.title, Some(&text));
        return Ok(note.title);
    }
    if let Some(body) = &change.body {
        note.body = body.clone();
    }
    if let Some(description) = &change.description {
        note.description = description.clone();
    }
    std::fs::write(&path, render(&note)).map_err(|e| format!("cannot write {}: {e}", path.display()))?;
    set_index_line(dir, &file, Some(&index_line(&note, &file)))?;
    append_log(dir, "changed", &note.title, Some(&text));
    Ok(note.title)
}

/// docs/90 6.11 (F-142): one note's whole text by `name` — its index
/// title (any case), its file name or a title's slug — as `(title, file,
/// text)`: what `memory_read` answers, so no agent reads the folder itself.
pub fn read_note(dir: &Path, name: &str) -> Result<(String, String, String), String> {
    let listed = list(dir);
    let wanted = name.trim();
    let file = listed
        .iter()
        .find(|(title, _, _)| title.eq_ignore_ascii_case(wanted))
        .map(|(_, file, _)| file.clone())
        .or_else(|| find(dir, wanted))
        // Never the index or the log, in any case (the folder may not
        // tell `memory.md` from `MEMORY.md`), nor a path out of the folder.
        .filter(|file| !file.eq_ignore_ascii_case(INDEX) && !file.eq_ignore_ascii_case(LOG) && !file.contains('/') && dir.join(file).is_file())
        .ok_or_else(|| format!("no note named {wanted:?}; the notes are: {}", listed.iter().map(|(title, _, _)| title.as_str()).collect::<Vec<_>>().join(", ")))?;
    let text = std::fs::read_to_string(dir.join(&file)).map_err(|e| format!("cannot read the note: {e}"))?;
    Ok((note_title(dir, &file, &text), file, text))
}

/// The note file `name` names: the file itself, or a title's slug.
fn find(dir: &Path, name: &str) -> Option<String> {
    let name = name.trim();
    let direct = name.strip_suffix(".md").unwrap_or(name);
    [format!("{direct}.md"), format!("{}.md", slug(name))]
        .into_iter()
        .find(|file| file != INDEX && dir.join(file).is_file())
}

/// A note read back from its file (a file without frontmatter is all body).
pub fn parse(text: &str, file: &str) -> Note {
    let stem = file.strip_suffix(".md").unwrap_or(file).to_owned();
    let mut note = Note { title: stem.clone(), description: String::new(), kind: "project".into(), body: text.to_owned() };
    let Some(rest) = text.strip_prefix("---\n") else { return note };
    let Some(end) = rest.find("\n---\n") else { return note };
    for line in rest[..end].lines() {
        if let Some(value) = line.strip_prefix("description:") {
            note.description = value.trim().trim_matches('"').to_owned();
        } else if let Some(value) = line.trim_start().strip_prefix("type:") {
            note.kind = value.trim().to_owned();
        }
    }
    note.body = rest[end + 5..].trim_start_matches('\n').to_owned();
    // The title is the index's, when the index names this file.
    note
}

/// Serialize index edits by directory inode, including edits by another
/// Baaz process. Creating the index for the first time uses the same lock.
fn lock_index(dir: &Path) -> Result<std::fs::File, String> {
    let folder = std::fs::File::open(dir).map_err(|e| format!("cannot open {}: {e}", dir.display()))?;
    crate::state::lock_file(&folder, libc::LOCK_EX).map_err(|e| format!("cannot lock {}: {e}", dir.display()))?;
    Ok(folder)
}

/// Put (or with `None`, take out) the index line for `file`.
fn set_index_line(dir: &Path, file: &str, line: Option<&str>) -> Result<(), String> {
    let _lock = lock_index(dir)?;
    let path = dir.join(INDEX);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let target = format!("]({file})");
    let mut lines: Vec<String> = text.lines().filter(|l| !l.contains(&target)).map(str::to_owned).collect();
    if let Some(line) = line {
        lines.push(line.to_owned());
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    std::fs::write(&path, out).map_err(|e| format!("cannot write {}: {e}", path.display()))
}

/// The notes in `dir`, from its index: `(title, file, description)`.
pub fn list(dir: &Path) -> Vec<(String, String, String)> {
    let text = std::fs::read_to_string(dir.join(INDEX)).unwrap_or_default();
    text.lines()
        .filter_map(|line| {
            let line = line.trim().strip_prefix("- [")?;
            let (title, rest) = line.split_once("](")?;
            let (file, rest) = rest.split_once(')')?;
            let description = rest.trim().trim_start_matches(['—', '-']).trim().to_owned();
            Some((title.to_owned(), file.to_owned(), description))
        })
        .collect()
}

/// The index as a prompt section for a provider that does not load it
/// itself: at most [`INDEX_LINES`] lines, then "N more". `None` when the
/// folder has no notes.
pub fn index_for_prompt(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(INDEX)).ok()?;
    let lines: Vec<&str> = text.lines().filter(|line| !line.trim().is_empty()).collect();
    if lines.is_empty() {
        return None;
    }
    // docs/90 6.11 (F-142): named by Baaz's own tool, never by the folder's
    // path — an agent told the path read the folder under the person's
    // home itself.
    let mut out = String::from("Project memory notes (read one with memory_read, by its title):\n");
    for line in lines.iter().take(INDEX_LINES) {
        out.push_str(line);
        out.push('\n');
    }
    if lines.len() > INDEX_LINES {
        out.push_str(&format!("{} more: use the memory tools.\n", lines.len() - INDEX_LINES));
    }
    Some(out)
}

/// docs/90 6.5 (F-075): whether `path` is a note in a project's shared
/// memory folder, by its shape alone (no disk read, so a transcript can ask
/// on every draw): a `.md` file other than the index or the log, directly
/// in `<…>/.claude/projects/<slug>/memory` (the owner's folder) or
/// `<…>/claude-memory/<slug>` (a redirected or test state dir) — the two
/// shapes [`project_dir`] gives.
pub fn is_shared_note_path(path: &Path) -> bool {
    let Some(file) = path.file_name().and_then(|f| f.to_str()) else { return false };
    if !file.ends_with(".md") || file == INDEX || file == LOG {
        return false;
    }
    let names: Vec<&str> = path.parent().map(|dir| dir.iter().filter_map(|c| c.to_str()).collect()).unwrap_or_default();
    match names.as_slice() {
        [.., config, "projects", _slug, "memory"] => config.ends_with(".claude") || *config == "claude-home",
        [.., "claude-memory", _slug] => true,
        _ => false,
    }
}

/// The title a note in `dir` goes by: its index line's, else its
/// frontmatter `name`, else its file name.
fn note_title(dir: &Path, file: &str, text: &str) -> String {
    if let Some((title, _, _)) = list(dir).into_iter().find(|(_, listed, _)| listed == file) {
        return title;
    }
    let named = text
        .strip_prefix("---\n")
        .and_then(|rest| rest.split("\n---\n").next())
        .and_then(|front| front.lines().find_map(|line| line.strip_prefix("name:")))
        .map(|name| name.trim().trim_matches('"').to_owned())
        .filter(|name| !name.is_empty());
    named.unwrap_or_else(|| file.strip_suffix(".md").unwrap_or(file).to_owned())
}

/// docs/90 6.5 (F-075): a Claude `Write` or `Edit` the PostToolUse hook saw
/// (its stdin, `hook_input`), in the session's memory folder `dir` (its
/// `autoMemoryDirectory`): a note written there gets the log entry
/// [`save`] would have written and, when Claude has not indexed it yet,
/// its index line; a write of the index itself drops a second line for the
/// same note (Claude's own line wins). Returns the note's title, `None`
/// for anything else. Never fails the tool: what it cannot read it leaves.
pub fn record_native_write(dir: &Path, hook_input: &str) -> Option<String> {
    let call: serde_json::Value = serde_json::from_str(hook_input).ok()?;
    let tool = call.get("tool_name")?.as_str()?;
    let action = match tool {
        "Write" => "saved",
        "Edit" | "MultiEdit" => "changed",
        _ => return None,
    };
    let path = PathBuf::from(call.pointer("/tool_input/file_path")?.as_str()?);
    let parent = path.parent()?;
    if !same_dir(parent, dir) {
        return None;
    }
    let file = path.file_name()?.to_str()?.to_owned();
    if file == INDEX {
        let _ = dedupe_index(dir);
        return None;
    }
    record_note(dir, &file, action)
}

/// Whether two paths name the same folder.
fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || std::fs::canonicalize(a).ok().zip(std::fs::canonicalize(b).ok()).is_some_and(|(a, b)| a == b)
}

/// The log entry (and, for a note the index does not name yet, its index
/// line) for the note `file` in `dir` that something other than
/// memory_save wrote (`saved` / `changed`); a removed note's index line
/// goes and its removal is logged. The note's title; `None` for anything
/// that is not a note.
fn record_note(dir: &Path, file: &str, action: &str) -> Option<String> {
    if !file.ends_with(".md") || file == LOG || file == INDEX {
        return None;
    }
    if action == "removed" {
        let title = list(dir).into_iter().find(|(_, listed, _)| listed == file).map(|(title, _, _)| title).unwrap_or_else(|| file.trim_end_matches(".md").to_owned());
        let _ = set_index_line(dir, file, None);
        append_log(dir, action, &title, None);
        return Some(title);
    }
    let text = std::fs::read_to_string(dir.join(file)).ok()?;
    let title = note_title(dir, file, &text);
    if !list(dir).iter().any(|(_, listed, _)| listed == file) {
        let note = parse(&text, file);
        let _ = set_index_line(dir, file, Some(&index_line(&Note { title: title.clone(), ..note }, file)));
    }
    append_log(dir, action, &title, None);
    Some(title)
}

/// docs/90 6.11 (F-142): what the notes in a memory folder look like now —
/// each note file (not the index or the log) with its modified time and
/// length — so a change by any tool (a shell's `sed`, `cat >`, `rm`) is
/// seen by comparing before and after.
pub type Manifest = std::collections::BTreeMap<String, (std::time::SystemTime, u64)>;

#[cfg(any(test, feature = "test-support"))]
thread_local! {
    /// How many folder reads [`manifest`] made on this thread: a test's
    /// proof that a path did not read the folder.
    static MANIFEST_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
    static READ_CHECK: std::cell::RefCell<Option<Box<dyn Fn()>>> = const { std::cell::RefCell::new(None) };
}

/// Observe folder resolution and manifest reads on the deterministic executor.
#[cfg(any(test, feature = "test-support"))]
pub fn set_read_check(check: Option<Box<dyn Fn()>>) {
    READ_CHECK.with(|slot| *slot.borrow_mut() = check);
}

#[cfg(any(test, feature = "test-support"))]
fn check_read_thread() {
    READ_CHECK.with(|slot| {
        if let Some(check) = slot.borrow().as_ref() { check(); }
    });
}

/// How many times [`manifest`] read a folder on the calling thread.
#[cfg(any(test, feature = "test-support"))]
pub fn manifest_reads_here() -> u64 {
    MANIFEST_READS.with(std::cell::Cell::get)
}

/// `dir`'s [`Manifest`]; empty when it does not exist.
pub fn manifest(dir: &Path) -> Manifest {
    #[cfg(any(test, feature = "test-support"))]
    {
        check_read_thread();
        MANIFEST_READS.with(|reads| reads.set(reads.get() + 1));
    }
    let Ok(entries) = std::fs::read_dir(dir) else { return Manifest::new() };
    entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let file = entry.file_name().to_str()?.to_owned();
            if !file.ends_with(".md") || file == INDEX || file == LOG {
                return None;
            }
            let meta = entry.metadata().ok().filter(std::fs::Metadata::is_file)?;
            Some((file, (meta.modified().ok()?, meta.len())))
        })
        .collect()
}

/// What changed between two manifests: `(file, "saved" | "changed" |
/// "removed")`, by file name.
pub fn changed_notes(before: &Manifest, after: &Manifest) -> Vec<(String, &'static str)> {
    let mut out: Vec<(String, &'static str)> = after
        .iter()
        .filter_map(|(file, stamp)| match before.get(file) {
            None => Some((file.clone(), "saved")),
            Some(was) if was != stamp => Some((file.clone(), "changed")),
            Some(_) => None,
        })
        .collect();
    out.extend(before.keys().filter(|file| !after.contains_key(*file)).map(|file| (file.clone(), "removed")));
    out
}

/// docs/90 6.11 (F-142): record what [`changed_notes`] found, except the
/// files in `logged` (a Write or Edit Baaz's hook already logged): each a
/// log entry and index line as [`record_native_write`] gives. The changes
/// recorded, `(file, action, title)`.
pub fn record_changes(dir: &Path, changes: &[(String, &'static str)], logged: &[String]) -> Vec<(String, &'static str, String)> {
    changes
        .iter()
        .filter(|(file, _)| !logged.contains(file))
        .filter_map(|(file, action)| record_note(dir, file, action).map(|title| (file.clone(), *action, title)))
        .collect()
}

/// Keep one index line per note: the last one (Claude's, when it added its
/// own after Baaz's).
fn dedupe_index(dir: &Path) -> Result<(), String> {
    let _lock = lock_index(dir)?;
    let path = dir.join(INDEX);
    let text = std::fs::read_to_string(&path).map_err(|e| e.to_string())?;
    let lines: Vec<&str> = text.lines().collect();
    let target = |line: &str| line.split_once("](").and_then(|(_, rest)| rest.split_once(')')).map(|(file, _)| file.to_owned());
    let kept: Vec<&str> = lines
        .iter()
        .enumerate()
        .filter(|(at, line)| match target(line) {
            Some(file) => !lines[at + 1..].iter().any(|later| target(later).as_deref() == Some(file.as_str())),
            None => true,
        })
        .map(|(_, line)| *line)
        .collect();
    if kept.len() == lines.len() {
        return Ok(());
    }
    let mut out = kept.join("\n");
    out.push('\n');
    std::fs::write(&path, out).map_err(|e| e.to_string())
}

/// docs/90 6.5: what a session last saw of the project's index, so an open
/// session on a provider that does not load `MEMORY.md` itself is told
/// when it changed (rule 17: a notice after its next message). The mark is
/// a hash of the index text, one small file per session under
/// `<state>/memory-marks`; rule 10: cleared when the session leaves the
/// list ([`forget_marks`]), copied to a fork ([`copy_mark`]).
pub const MARKS: &str = "memory-marks";

/// The index's stamp: a hash of its text; `None` with no notes.
pub fn index_stamp(dir: &Path) -> Option<String> {
    let text = std::fs::read_to_string(dir.join(INDEX)).ok()?;
    if text.trim().is_empty() {
        return None;
    }
    Some(format!("{:016x}", crate::stable_hash::StableHash::of(text.as_bytes())))
}

fn mark_path(state_dir: &Path, session: &str) -> Option<PathBuf> {
    let safe = !session.is_empty() && session.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')) && session != "." && session != "..";
    safe.then(|| state_dir.join(MARKS).join(session))
}

/// Whether `session` is an id a mark can be kept for.
pub fn can_mark(session: &str) -> bool {
    mark_path(Path::new(""), session).is_some()
}

/// `session`'s mark, if it has one.
pub fn mark(state_dir: &Path, session: &str) -> Option<String> {
    std::fs::read_to_string(mark_path(state_dir, session)?).ok().map(|text| text.trim().to_owned())
}

/// Set `session`'s mark. `false` for an id that cannot hold one.
pub fn set_mark(state_dir: &Path, session: &str, stamp: &str) -> bool {
    let Some(path) = mark_path(state_dir, session) else { return false };
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    std::fs::write(path, stamp).is_ok()
}

/// Clear the marks of `sessions` (they left the list).
pub fn forget_marks(state_dir: &Path, sessions: &[String]) {
    for session in sessions {
        if let Some(path) = mark_path(state_dir, session) {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// A fork starts from what its source saw.
pub fn copy_mark(state_dir: &Path, from: &str, to: &str) {
    if let Some(stamp) = mark(state_dir, from) {
        set_mark(state_dir, to, &stamp);
    }
}

/// The notice for `session`'s next message (docs/85 12.3, docs/90 6.5):
/// the index when it changed since the session's mark (or there is none:
/// a first message, or a session from before marks), and the mark moved to
/// it. `None` when the project has no notes or nothing changed.
pub fn index_notice(dir: &Path, state_dir: &Path, session: &str, first: bool) -> Option<String> {
    let stamp = index_stamp(dir)?;
    let seen = mark(state_dir, session);
    if seen.as_deref() == Some(stamp.as_str()) {
        return None;
    }
    let index = index_for_prompt(dir)?;
    set_mark(state_dir, session, &stamp);
    Some(if first || seen.is_none() { index } else { format!("Project memory changed since you last saw it. {index}") })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-memory-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn note(title: &str) -> Note {
        Note { title: title.into(), description: "Postcodes are validated per country".into(), kind: "project".into(), body: "CA and GB branch.".into() }
    }

    #[test]
    fn concurrent_note_changes_keep_every_index_entry() {
        let dir = temp("concurrent-index");
        std::fs::create_dir_all(&dir).unwrap();
        let count = 12;
        let start = std::sync::Barrier::new(count);
        std::thread::scope(|scope| {
            for n in 0..count {
                let (dir, start) = (&dir, &start);
                scope.spawn(move || {
                    let file = format!("note-{n}.md");
                    std::fs::write(dir.join(&file), "A new note").unwrap();
                    start.wait();
                    assert_eq!(record_changes(dir, &[(file, "saved")], &[]).len(), 1);
                });
            }
        });
        assert_eq!(list(&dir).len(), count, "every session's note is indexed");
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn persistent_hash_for_the_memory_index_is_fixed() {
        let dir = temp("stamp-vector");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join(INDEX), b"hello").unwrap();
        assert_eq!(index_stamp(&dir).as_deref(), Some("a430d84680aabd0b"));
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_note_saves_in_claudes_format_with_its_index_line_and_edits_one_at_a_time() {
        let dir = temp("save");
        let path = save(&dir, &note("Postcode rules")).expect("saved");
        assert_eq!(path.file_name().unwrap(), "postcode-rules.md");
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.starts_with("---\nname: postcode-rules\ndescription: \"Postcodes are validated per country\"\nmetadata:\n  type: project\n---\n\nCA and GB branch.\n"), "{text}");
        assert_eq!(list(&dir), [("Postcode rules".to_owned(), "postcode-rules.md".to_owned(), "Postcodes are validated per country".to_owned())]);
        save(&dir, &Note { body: "CA, GB and NL branch.".into(), ..note("Postcode rules") }).expect("replaced");
        assert_eq!(list(&dir).len(), 1, "the same title replaces, never duplicates");
        let title = edit(&dir, "postcode-rules", &Change { body: Some("Only CA now.".into()), ..Change::default() }).unwrap();
        assert_eq!(title, "Postcode rules", "the index's title, not the file's");
        assert!(std::fs::read_to_string(&path).unwrap().contains("Only CA now."));
        edit(&dir, "Postcode rules", &Change { delete: true, ..Change::default() }).expect("forgotten");
        assert!(!path.exists() && list(&dir).is_empty(), "forget removes the note and its line");
        let log = std::fs::read_to_string(dir.join(LOG)).unwrap();
        assert_eq!(log.matches("## ").count(), 4, "saved, replaced, changed, removed:\n{log}");
        assert!(log.contains("· removed · Postcode rules") && log.contains("> Only CA now."), "the old text is kept:\n{log}");
        assert!(edit(&dir, "nothing", &Change::default()).is_err());
        assert!(save(&dir, &Note { kind: "gossip".into(), ..note("x") }).is_err(), "Claude's four types only");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 6.11 (F-142): a change in the folder by any tool — a new
    /// note, an edit, a removal — is told by comparing before and after,
    /// recorded with its log entry and index line (a removal drops the line),
    /// and a file the hook already logged is left to it.
    #[test]
    fn a_change_by_any_tool_is_seen_and_recorded() {
        let dir = temp("any-tool");
        std::fs::create_dir_all(&dir).unwrap();
        save(&dir, &note("Postcode rules")).unwrap();
        let before = manifest(&dir);
        assert_eq!(before.keys().collect::<Vec<_>>(), ["postcode-rules.md"], "notes only, never the index or the log");
        assert!(changed_notes(&before, &manifest(&dir)).is_empty(), "nothing changed");
        // A shell writes a new note and rewrites the old one, longer.
        std::fs::write(dir.join("package-manager.md"), "---\nname: package-manager\ndescription: \"pnpm, never npm\"\nmetadata:\n  type: project\n---\n\nUse pnpm.\n").unwrap();
        std::fs::write(dir.join("postcode-rules.md"), "---\nname: postcode-rules\n---\n\nCA, GB and NL now branch.\n").unwrap();
        let after = manifest(&dir);
        let changes = changed_notes(&before, &after);
        assert_eq!(changes, [("package-manager.md".to_owned(), "saved"), ("postcode-rules.md".to_owned(), "changed")]);
        let recorded = record_changes(&dir, &changes, &[]);
        assert_eq!(recorded.iter().map(|(_, action, title)| (*action, title.as_str())).collect::<Vec<_>>(), [("saved", "package-manager"), ("changed", "Postcode rules")]);
        assert!(list(&dir).iter().any(|(_, file, _)| file == "package-manager.md"), "the new note is indexed");
        let log = std::fs::read_to_string(dir.join(LOG)).unwrap();
        assert!(log.contains("· saved · package-manager") && log.contains("· changed · Postcode rules"), "{log}");
        // A file the hook logged is not logged twice.
        let before = after;
        std::fs::write(dir.join("package-manager.md"), "Use pnpm only.\n").unwrap();
        let changes = changed_notes(&before, &manifest(&dir));
        assert!(record_changes(&dir, &changes, &["package-manager.md".to_owned()]).is_empty());
        // `rm`: the removal is logged and the index line goes.
        let before = manifest(&dir);
        std::fs::remove_file(dir.join("package-manager.md")).unwrap();
        let changes = changed_notes(&before, &manifest(&dir));
        assert_eq!(changes, [("package-manager.md".to_owned(), "removed")]);
        record_changes(&dir, &changes, &[]);
        assert!(!list(&dir).iter().any(|(_, file, _)| file == "package-manager.md"), "its index line goes");
        assert!(std::fs::read_to_string(dir.join(LOG)).unwrap().contains("· removed · package-manager"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 6.11 (F-142): memory_read's lookup — by the index's title in
    /// any case, the file name or the slug; the index and the log are no
    /// notes; an unknown name lists the notes there are. The prompt's index
    /// names the tool, never the folder's path.
    #[test]
    fn a_note_is_read_by_its_title_and_the_notice_names_the_tool_not_the_path() {
        let dir = temp("read");
        std::fs::create_dir_all(&dir).unwrap();
        save(&dir, &note("Postcode rules")).unwrap();
        for name in ["Postcode rules", "postcode RULES", "postcode-rules.md", "postcode-rules"] {
            let (title, file, text) = read_note(&dir, name).expect(name);
            assert_eq!((title.as_str(), file.as_str()), ("Postcode rules", "postcode-rules.md"), "{name}");
            assert!(text.contains("CA and GB branch."));
        }
        for name in ["MEMORY.md", "MEMORY", "log.md", "log"] {
            assert!(read_note(&dir, name).is_err(), "{name} is no note");
        }
        let missing = read_note(&dir, "Release day").unwrap_err();
        assert!(missing.contains("Postcode rules"), "{missing}");
        let prompt = index_for_prompt(&dir).expect("an index");
        assert!(prompt.starts_with("Project memory notes (read one with memory_read, by its title):"), "{prompt}");
        assert!(!prompt.contains(&dir.display().to_string()) && !prompt.contains(".claude"), "no path: {prompt}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_prompt_index_is_capped_with_n_more() {
        let dir = temp("cap");
        std::fs::create_dir_all(&dir).unwrap();
        let index: String = (0..75).map(|i| format!("- [Note {i}](note-{i}.md) — about {i}\n")).collect();
        std::fs::write(dir.join(INDEX), index).unwrap();
        let prompt = index_for_prompt(&dir).expect("an index");
        assert_eq!(prompt.lines().filter(|l| l.starts_with("- [")).count(), INDEX_LINES);
        assert!(prompt.ends_with("15 more: use the memory tools.\n"), "{prompt}");
        assert_eq!(index_for_prompt(&temp("none")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 6.5 (F-075): Claude's own Write of a note in the session's
    /// memory folder (the PostToolUse hook's stdin) gets memory_save's log
    /// entry and index line; an Edit logs a change; Claude's own index line
    /// afterwards replaces Baaz's rather than doubling it; anything else is
    /// left alone.
    #[test]
    fn a_native_write_in_the_memory_folder_is_logged_and_indexed() {
        let dir = temp("native");
        std::fs::create_dir_all(&dir).unwrap();
        let note = dir.join("notes-writing-conventions.md");
        std::fs::write(&note, "---\nname: Writing conventions\ndescription: \"Dates as YYYY-MM-DD; never 'utilize'\"\nmetadata:\n  type: feedback\n---\n\nDates as YYYY-MM-DD.\n").unwrap();
        let hook = |tool: &str, path: &Path| serde_json::json!({"session_id": "s", "tool_name": tool, "tool_input": {"file_path": path.to_string_lossy()}, "tool_response": {}}).to_string();
        assert_eq!(record_native_write(&dir, &hook("Write", &note)).as_deref(), Some("Writing conventions"));
        assert_eq!(list(&dir), [("Writing conventions".to_owned(), "notes-writing-conventions.md".to_owned(), "Dates as YYYY-MM-DD; never 'utilize'".to_owned())]);
        let log = std::fs::read_to_string(dir.join(LOG)).unwrap();
        assert!(log.contains("· saved · Writing conventions"), "{log}");
        // Claude then indexes it itself: one line, Claude's.
        let index = std::fs::read_to_string(dir.join(INDEX)).unwrap();
        std::fs::write(dir.join(INDEX), format!("{index}- [Conventions](notes-writing-conventions.md) — how we write\n")).unwrap();
        assert_eq!(record_native_write(&dir, &hook("Edit", &dir.join(INDEX))), None, "the index is no note");
        assert_eq!(list(&dir), [("Conventions".to_owned(), "notes-writing-conventions.md".to_owned(), "how we write".to_owned())]);
        assert_eq!(record_native_write(&dir, &hook("Edit", &note)).as_deref(), Some("Conventions"), "the index's title");
        assert!(std::fs::read_to_string(dir.join(LOG)).unwrap().contains("· changed · Conventions"));
        assert_eq!(list(&dir).len(), 1, "an edit adds no second line");
        // Elsewhere, another tool, the log itself: nothing.
        let outside = temp("native-outside");
        std::fs::create_dir_all(&outside).unwrap();
        std::fs::write(outside.join("x.md"), "x").unwrap();
        assert_eq!(record_native_write(&dir, &hook("Write", &outside.join("x.md"))), None);
        assert_eq!(record_native_write(&dir, &hook("Read", &note)), None);
        assert_eq!(record_native_write(&dir, &hook("Write", &dir.join(LOG))), None);
        assert_eq!(record_native_write(&dir, "not json"), None);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&outside);
    }

    #[test]
    fn a_shared_note_is_told_by_its_paths_shape() {
        assert!(is_shared_note_path(Path::new("/Users/x/.claude/projects/-Users-x-notes/memory/conventions.md")));
        assert!(is_shared_note_path(Path::new("/state/claude-memory/-Users-x-notes/conventions.md")));
        assert!(!is_shared_note_path(Path::new("/Users/x/.claude/projects/-Users-x-notes/memory/MEMORY.md")));
        assert!(!is_shared_note_path(Path::new("/state/claude-memory/-Users-x-notes/log.md")));
        assert!(!is_shared_note_path(Path::new("/Users/x/notes/memory/conventions.md")), "a project's own memory folder");
        assert!(!is_shared_note_path(Path::new("/Users/x/.claude/projects/-Users-x-notes/memory/sub/a.md")));
        assert!(!is_shared_note_path(Path::new("/state/claude-memory/-Users-x-notes/a.txt")));
    }

    /// docs/90 6.5: the index rides a session's first message, then only
    /// when it changed since that session's mark; a mark is cleared when
    /// the session leaves the list and a fork starts from its source's.
    #[test]
    fn the_index_notice_follows_each_sessions_mark() {
        let (dir, state) = (temp("marks-notes"), temp("marks-state"));
        assert_eq!(index_notice(&dir, &state, "s-1", true), None, "no notes, no notice");
        save(&dir, &note("Postcode rules")).unwrap();
        let first = index_notice(&dir, &state, "s-1", true).expect("the first message");
        assert!(first.starts_with("Project memory notes") && first.contains("Postcode rules"), "{first}");
        assert_eq!(index_notice(&dir, &state, "s-1", false), None, "unchanged: nothing");
        save(&dir, &note("Release day")).unwrap();
        let changed = index_notice(&dir, &state, "s-1", false).expect("changed");
        assert!(changed.starts_with("Project memory changed since you last saw it.") && changed.contains("Release day"), "{changed}");
        copy_mark(&state, "s-1", "s-fork");
        assert_eq!(index_notice(&dir, &state, "s-fork", false), None, "a fork saw what its source saw");
        forget_marks(&state, &["s-1".to_owned()]);
        assert_eq!(mark(&state, "s-1"), None);
        assert!(index_notice(&dir, &state, "s-1", false).is_some(), "back in the list: told again");
        assert!(!can_mark("../x") && can_mark("s-1"));
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&state);
    }

    #[test]
    fn slugs_are_claudes_kebab_names() {
        assert_eq!(slug("  Postcode rules (GB/CA)! "), "postcode-rules-gb-ca");
        assert_eq!(slug("!!!"), "note");
    }
}

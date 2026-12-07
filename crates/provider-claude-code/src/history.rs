//! Stored history: what a resume replays, read from disk, not the stream.
//!
//! A resumed child does not replay its transcript on stdout (doc §3), so
//! history comes from the stored file:
//!
//! ```text
//! <claude-config-dir>/projects/<cwd-slug>/<session-id>.jsonl
//! ```
//!
//! where `<claude-config-dir>` is [`config_dir`] (the Baaz-owned
//! `claude-home` in production, `~/.claude` only when neither the env nor
//! an override says otherwise) and `<cwd-slug>` is the **resolved**
//! absolute cwd with `/` → `-` (`/private/tmp/ccprobe/work` →
//! `-private-tmp-ccprobe-work`). Doc §3 flags this as the least confident
//! part of the seam — `/tmp` resolves to `/private/tmp` and the slug
//! follows the resolved path — so this module resolves before slugging,
//! and when the directory is absent it degrades to an honest
//! empty/unavailable answer, never a guess at a different file.

use std::path::{Path, PathBuf};
use aui_protocol::Delta;
use provider::ProviderError;
use crate::{frame, ClaudeCodeAdapter, ClaudeFold};

/// The Claude config dir history resolves through: `$CLAUDE_CONFIG_DIR`
/// when set non-empty (what every claude child spawns with — the
/// Baaz-owned `claude-home`), else `home/.claude`. Every projects-path
/// lookup in this crate goes through here, so history follows the same dir
/// the children write to.
pub fn config_dir(home: &Path) -> PathBuf {
    std::env::var_os("CLAUDE_CONFIG_DIR")
        .filter(|dir| !dir.is_empty())
        .map(PathBuf::from)
        .unwrap_or_else(|| home.join(".claude"))
}

/// Resolve symlinks in `cwd` (`/tmp` → `/private/tmp` on macOS) before
/// slugging. Fails when the directory does not exist — the caller turns
/// that into empty/unavailable, never into a guess.
pub fn resolve_cwd(cwd: &Path) -> std::io::Result<PathBuf> {
    std::fs::canonicalize(cwd)
}

/// Slug a resolved absolute cwd the CLI's way ([`crate::home::project_slug`]:
/// every character outside `[A-Za-z0-9]` → `-`).
/// `/private/tmp/ccprobe/work` → `-private-tmp-ccprobe-work`. It once
/// replaced only `/`, so a session in a folder with a space or a dot
/// (`Application Support`, `.claude/worktrees`) named a slug the CLI never
/// writes (docs/85 10.1).
pub fn slug_for_cwd(resolved: &Path) -> String {
    crate::home::project_slug(resolved)
}

/// The stored transcript path for one session under an explicit config
/// dir, or `None` when it cannot be named honestly: the cwd does not
/// resolve, or the slug directory is absent. `None` means
/// empty/unavailable — the caller must not try a different file.
pub fn transcript_path_for_config(
    cwd: &Path,
    session_id: &str,
    config_dir: &Path,
) -> Option<PathBuf> {
    let resolved = resolve_cwd(cwd).ok()?;
    let slug = slug_for_cwd(&resolved);
    let dir = config_dir.join("projects").join(slug);
    if !dir.is_dir() {
        return None;
    }
    Some(dir.join(format!("{session_id}.jsonl")))
}

/// The stored transcript path for one session, or `None` when it cannot be
/// named honestly: the cwd does not resolve, or the slug directory is
/// absent. `None` means empty/unavailable — the caller must not try a
/// different file.
///
/// `home` overrides `$HOME` (tests); `None` reads the environment. The
/// projects root resolves through [`config_dir`], so a set
/// `$CLAUDE_CONFIG_DIR` redirects this exactly the way it redirects the
/// children that wrote the file.
pub fn stored_transcript_path(
    cwd: &Path,
    session_id: &str,
    home: Option<&Path>,
) -> Option<PathBuf> {
    let home = match home {
        Some(home) => home.to_path_buf(),
        None => std::env::var_os("HOME").map(PathBuf::from)?,
    };
    transcript_path_for_config(cwd, session_id, &config_dir(&home))
}

/// The cwd a stored transcript says its session ran in: the first line
/// (of at most [`TRANSCRIPT_CWD_LINES`]) carrying a non-empty `cwd` — the
/// same field P7 import reads into a record's workspace. `None` when the
/// file is unreadable or names none. A resume runs its child there, so
/// tools act in the session's own folder (docs/72 §6).
pub fn transcript_cwd(transcript: &Path) -> Option<String> {
    use std::io::BufRead as _;
    let file = std::fs::File::open(transcript).ok()?;
    std::io::BufReader::new(file)
        .lines()
        .take(TRANSCRIPT_CWD_LINES)
        .map_while(Result::ok)
        .filter(|line| line.contains("\"cwd\""))
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(&line).ok())
        .find_map(|value| value.get("cwd").and_then(|cwd| cwd.as_str()).filter(|cwd| !cwd.is_empty()).map(str::to_owned))
}

/// Lines [`transcript_cwd`] reads before giving up: Claude Code stamps
/// `cwd` on the first user line, after at most a handful of bookkeeping
/// lines.
pub const TRANSCRIPT_CWD_LINES: usize = 200;

/// The uuid `--resume-session-at` cuts at for "Branch from here" through
/// the assistant turn `turn_id` (docs/85 16.3, probed live 26 Nov 2026,
/// claude 2.1.276): the turn starts at the first `assistant` row whose
/// `message.id` is the turn id (the fold keys a turn by its first
/// message), and the cut is the last row carrying a `uuid` before the next
/// prompt the person typed — so the turn's tool results and closing rows
/// stay in the branch. `None` when the turn is not in the transcript.
pub fn cut_uuid_for_turn(transcript: &str, turn_id: &str) -> Option<String> {
    let mut started = false;
    let mut cut = None;
    for line in transcript.lines() {
        let Ok(row) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        let kind = row.get("type").and_then(serde_json::Value::as_str).unwrap_or_default();
        if !started {
            started = kind == "assistant"
                && row.pointer("/message/id").and_then(serde_json::Value::as_str) == Some(turn_id);
        } else if kind == "user" && is_typed_prompt(&row) {
            break;
        }
        if started {
            if let Some(uuid) = row.get("uuid").and_then(serde_json::Value::as_str) {
                cut = Some(uuid.to_owned());
            }
        }
    }
    cut
}

/// docs/90 10.5 (F-061): whether a branch cut at `cut` can start. The CLI
/// resumes only what follows the session's last `compact_boundary` (probed
/// live 2 Dec 2026, docs/90-evidence/10.5: a cut before it ends the first
/// turn `error_during_execution` and writes no branch), so a cut row before
/// the last boundary cannot. A transcript with no boundary forks anywhere;
/// a cut the transcript does not hold is not before anything.
pub fn cut_before_last_compaction(transcript: &str, cut: &str) -> bool {
    let mut cut_row = None;
    let mut boundary_row = None;
    for (row, line) in transcript.lines().enumerate() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else { continue };
        if value.get("type").and_then(serde_json::Value::as_str) == Some("system")
            && value.get("subtype").and_then(serde_json::Value::as_str) == Some("compact_boundary")
        {
            boundary_row = Some(row);
        }
        if cut_row.is_none() && value.get("uuid").and_then(serde_json::Value::as_str) == Some(cut) {
            cut_row = Some(row);
        }
    }
    matches!((cut_row, boundary_row), (Some(cut), Some(boundary)) if cut < boundary)
}

/// A `user` row the person typed: not meta, not a sub-agent's (docs/90
/// 7.2: an `Agent` call's prompt is a `user` text row with `isSidechain`
/// or `parent_tool_use_id` set — it never ends the turn that called it),
/// and its content is text rather than a tool result.
fn is_typed_prompt(row: &serde_json::Value) -> bool {
    let flagged = |key: &str| row.get(key).and_then(serde_json::Value::as_bool) == Some(true);
    if flagged("isMeta") || flagged("isSidechain") {
        return false;
    }
    if row.get("parent_tool_use_id").and_then(serde_json::Value::as_str).is_some_and(|parent| !parent.is_empty()) {
        return false;
    }
    match row.pointer("/message/content") {
        Some(serde_json::Value::String(_)) => true,
        Some(serde_json::Value::Array(blocks)) => {
            !blocks.iter().any(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("tool_result"))
        }
        _ => false,
    }
}

/// Every stored transcript under one config dir, by session id: one walk
/// of `<config-dir>/projects/*/`, so a search sync that needs many bodies
/// lists the directories once rather than once per session. A session id
/// stored under two slugs keeps the newer file.
pub fn stored_transcripts(config_dir: &Path) -> std::collections::HashMap<String, PathBuf> {
    let mut out: std::collections::HashMap<String, (Option<std::time::SystemTime>, PathBuf)> =
        std::collections::HashMap::new();
    let Ok(slugs) = std::fs::read_dir(config_dir.join("projects")) else { return Default::default() };
    for slug in slugs.filter_map(|entry| entry.ok()) {
        let Ok(files) = std::fs::read_dir(slug.path()) else { continue };
        for file in files.filter_map(|entry| entry.ok()) {
            let path = file.path();
            if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                continue;
            }
            let Some(id) = path.file_stem().and_then(|s| s.to_str()).map(str::to_owned) else { continue };
            let modified = file.metadata().and_then(|m| m.modified()).ok();
            match out.get(&id) {
                Some((seen, _)) if *seen >= modified => {}
                _ => {
                    out.insert(id, (modified, path));
                }
            }
        }
    }
    out.into_iter().map(|(id, (_, path))| (id, path)).collect()
}

/// Where a native `/goal` stands, from the CLI's own session file (docs/90
/// 3.5, probed in `docs/90-evidence/3.5`): the CLI writes every goal check
/// as an `attachment` of type `goal_status`, and nothing about it reaches
/// stream-json.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoalVerdict {
    /// Set, or checked and not met yet (`met: false`).
    Open,
    /// `met: true`, with the check's reason.
    Met(String),
    /// `failed: true`: the check found it cannot be met, with its reason.
    Failed(String),
}

/// The newest `goal_status` record for `condition` in a session file's
/// text (the whole file or its tail), if there is one.
pub fn goal_verdict(text: &str, condition: &str) -> Option<GoalVerdict> {
    let condition = condition.trim();
    text.lines().rev().filter(|line| line.contains("\"goal_status\"")).find_map(|line| {
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        let status = value.get("attachment").filter(|a| a.get("type").and_then(serde_json::Value::as_str) == Some("goal_status"))?;
        if status.get("condition").and_then(serde_json::Value::as_str).map(str::trim) != Some(condition) {
            return None;
        }
        let reason = status.get("reason").and_then(serde_json::Value::as_str).unwrap_or_default().to_owned();
        let flag = |key: &str| status.get(key).and_then(serde_json::Value::as_bool) == Some(true);
        Some(if flag("met") {
            GoalVerdict::Met(reason)
        } else if flag("failed") {
            GoalVerdict::Failed(reason)
        } else {
            GoalVerdict::Open
        })
    })
}

/// [`goal_verdict`] over the last 512 KiB of the session file at `path`
/// (goal records sit at its end). Blocking.
pub fn goal_verdict_in_file(path: &Path, condition: &str) -> Option<GoalVerdict> {
    use std::io::{Read as _, Seek as _};
    const TAIL: u64 = 512 * 1024;
    let mut file = std::fs::File::open(path).ok()?;
    let len = file.metadata().ok()?.len();
    file.seek(std::io::SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes).ok()?;
    goal_verdict(&String::from_utf8_lossy(&bytes), condition)
}

impl ClaudeCodeAdapter {
    pub(super) fn find_stored(&self, session_id: &str) -> Option<PathBuf> {
        // The session's own folder's slug directory first, then the exact
        // `<id>.jsonl` under any other: a fork's file is written beside its
        // source's and a landed session's stays where it began, while the
        // app holds each in another folder (docs/90 F-326). The id is a
        // UUID, and none or several matches still refuse, so this never
        // serves a neighbor's.
        let config = self.config_dir_for(session_id);
        let workspace = self.workspace.lock().expect("workspace mutex").clone();
        workspace
            .and_then(|workspace| transcript_path_for_config(&workspace, session_id, &config))
            .filter(|candidate| candidate.is_file())
            .or_else(|| Self::scan_stored(&config, session_id))
    }

    /// Whether any `<id>.jsonl` exists for `session_id` under the session's
    /// config dir: the session's own slug directory, or any other (two
    /// matches still count — the CLI may resolve them; only none at all
    /// means the history is gone).
    pub(super) fn transcript_exists_anywhere(&self, session_id: &str) -> bool {
        self.stored_anywhere(session_id).is_some()
    }

    /// The session's own stored transcript ([`Self::find_stored`]), else
    /// the first `<id>.jsonl` under any slug directory of its config dir.
    pub(super) fn stored_anywhere(&self, session_id: &str) -> Option<PathBuf> {
        if let Some(found) = self.find_stored(session_id) {
            return Some(found);
        }
        if session_id.is_empty() || session_id.contains('/') {
            return None;
        }
        let projects = self.config_dir_for(session_id).join("projects");
        let entries = std::fs::read_dir(&projects).ok()?;
        let file_name = format!("{session_id}.jsonl");
        entries.filter_map(|entry| entry.ok()).map(|entry| entry.path().join(&file_name)).find(|path| path.is_file())
    }

    /// The stored transcript for `session_id` by exact filename, over
    /// every slug directory under `<config>/projects`. `Some` only on
    /// exactly one match: none — or two files claiming one id — refuses.
    fn scan_stored(config: &std::path::Path, session_id: &str) -> Option<PathBuf> {
        if session_id.is_empty() || session_id.contains('/') {
            return None;
        }
        let projects = config.join("projects");
        let entries = std::fs::read_dir(&projects).ok()?;
        let file_name = format!("{session_id}.jsonl");
        let mut hits = Vec::new();
        for entry in entries.filter_map(|entry| entry.ok()) {
            let candidate = entry.path().join(&file_name);
            if candidate.is_file() {
                hits.push(candidate);
            }
        }
        match hits.len() {
            1 => hits.pop(),
            _ => None,
        }
    }

    /// Best-effort resume seeding: mark every user echo uuid the stored
    /// transcript already carries, so the resumed child's stream cannot
    /// re-bubble history the adapter already showed. Returns the marked
    /// count. Zero when no file is found, the file is unreadable, or the
    /// scan is ambiguous — the same honest-unavailable cases as
    /// [`Self::find_stored`] — in which case no disk history exists to
    /// collide with, and the fold still dedupes within the stream itself.
    /// A fresh adapter resuming without a workspace locates the file by
    /// exact `<id>.jsonl` match (see [`Self::scan_stored`]), never by
    /// guessing a neighbor's.
    pub(super) fn seed_history_echoes(&self, session_id: &str) -> usize {
        let Some(path) = self.find_stored(session_id) else { return 0 };
        let Ok(text) = std::fs::read_to_string(&path) else { return 0 };
        let mut fold = self.fold.lock().expect("fold mutex");
        let mut marked = 0;
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(frame) = frame::decode_line(line) else { continue };
            if let frame::Frame::UserText { uuid, .. } = frame {
                if !uuid.is_empty() {
                    fold.mark_user_echo_seen(&uuid);
                    marked += 1;
                }
            }
        }
        marked
    }

    /// The stored transcript folded to deltas plus the session's model:
    /// what a reopen shows before any live delta. Still-open turns close
    /// with their stored footers (the file carries no `result` frame), so
    /// a reopened view settles instead of hanging on "working".
    pub(super) fn stored_history(
        &self,
        session_id: &str,
    ) -> Result<(Vec<Delta>, Option<String>), ProviderError> {
        let Some(path) = self.find_stored(session_id) else {
            return Err(ProviderError::Unavailable {
                reason: format!(
                    "no stored transcript for session {session_id}: a resumed child does not \
                     replay history, and no file names it — refusing to guess a different file"
                ),
            });
        };
        let text = std::fs::read_to_string(&path).map_err(|error| ProviderError::Unavailable {
            reason: format!("stored transcript is unreadable: {error}"),
        })?;
        Ok(self.fold_stored_text(&text))
    }

    /// Fold stored transcript `text` the way a resume shows it: the
    /// history's deltas and the model it last ran on.
    pub(super) fn fold_stored_text(&self, text: &str) -> (Vec<Delta>, Option<String>) {
        let mut fold = ClaudeFold::new();
        // The live fold holds this session's submit display map; the
        // replay fold is fresh, so it inherits the map before the stored
        // lines fold — a reopened handoff pack still bubbles its summary.
        let seeded = self.fold.lock().expect("fold mutex").display_overrides();
        fold.set_display_overrides(seeded);
        let mut deltas = Vec::new();
        for line in text.lines() {
            if line.trim().is_empty() {
                continue;
            }
            let Ok(frame) = frame::decode_line(line) else { continue };
            deltas.extend(fold.apply(&frame));
        }
        deltas.extend(fold.finish_stored_turns());
        (deltas, fold.stored_model().map(str::to_owned))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    /// docs/90 3.5: the goal records as the probe captured them
    /// (`docs/90-evidence/3.5/session-goal-records.ndjson`, trimmed).
    #[test]
    fn a_native_goal_is_read_from_its_goal_status_records() {
        let file = [
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":false,"sentinel":true,"condition":"the file done.txt exists here and contains the word ok"}}"#,
            r#"{"type":"user","message":{"role":"user","content":"<command-name>/goal</command-name>"}}"#,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":true,"condition":"the file done.txt exists here and contains the word ok","reason":"The file was created.","iterations":1}}"#,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":false,"sentinel":true,"condition":"the integer 7 is an even number"}}"#,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":false,"failed":true,"condition":"the integer 7 is an even number","reason":"7 is odd."}}"#,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":false,"sentinel":true,"condition":"six lines"}}"#,
            r#"{"type":"attachment","attachment":{"type":"goal_status","met":false,"condition":"six lines","reason":"Two so far."}}"#,
        ]
        .join("\n");
        assert_eq!(goal_verdict(&file, "the file done.txt exists here and contains the word ok"), Some(GoalVerdict::Met("The file was created.".into())));
        assert_eq!(goal_verdict(&file, "the integer 7 is an even number"), Some(GoalVerdict::Failed("7 is odd.".into())));
        assert_eq!(goal_verdict(&file, "six lines"), Some(GoalVerdict::Open), "checked, not met yet");
        assert_eq!(goal_verdict(&file, "another goal"), None, "an earlier goal's verdict is not this one's");
    }

    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("cc-history-test-{name}"));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("tmpdir");
        dir
    }

    /// Serialize the tests that read or mutate `CLAUDE_CONFIG_DIR`: the
    /// runner executes tests on threads sharing one environment, and a
    /// set var redirects every config resolution in this binary.
    pub(crate) static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    pub(crate) fn lock_config_env() -> std::sync::MutexGuard<'static, ()> {
        ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub(crate) struct SavedConfigDir {
        previous: Option<std::ffi::OsString>,
    }

    impl SavedConfigDir {
        pub(crate) fn set(dir: &Path) -> Self {
            let previous = std::env::var_os("CLAUDE_CONFIG_DIR");
            std::env::set_var("CLAUDE_CONFIG_DIR", dir);
            Self { previous }
        }

        pub(crate) fn clear() -> Self {
            let previous = std::env::var_os("CLAUDE_CONFIG_DIR");
            std::env::remove_var("CLAUDE_CONFIG_DIR");
            Self { previous }
        }
    }

    impl Drop for SavedConfigDir {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(previous) => std::env::set_var("CLAUDE_CONFIG_DIR", previous),
                None => std::env::remove_var("CLAUDE_CONFIG_DIR"),
            }
        }
    }

    #[test]
    fn slug_follows_the_resolved_path() {
        let _guard = lock_config_env();
        let _cleared = SavedConfigDir::clear();
        let dir = tmp("slug");
        let resolved = resolve_cwd(&dir).expect("tmpdir resolves");
        let slug = slug_for_cwd(&resolved);
        assert!(slug.starts_with('-'), "absolute path slugs start with `-`: {slug}");
        assert!(!slug.contains('/'));
        assert_eq!(slug, resolved.to_string_lossy().replace('/', "-"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn absent_directory_degrades_to_none_never_a_guess() {
        let _guard = lock_config_env();
        let _cleared = SavedConfigDir::clear();
        let missing = PathBuf::from("/definitely/not/here/ccprobe-work");
        assert!(stored_transcript_path(&missing, "sess", Some(Path::new("/"))).is_none());
        // Present cwd but no slug dir under home: still None.
        let dir = tmp("noslug");
        let home = tmp("home-empty");
        assert!(stored_transcript_path(&dir, "sess", Some(&home)).is_none());
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn stored_file_resolves_through_symlinked_tmp() {
        let _guard = lock_config_env();
        let _cleared = SavedConfigDir::clear();
        // The /tmp → /private/tmp counter-example from doc §3: the slug
        // must follow the resolved path, so plant the file under the
        // resolved slug and find it via the unresolved cwd.
        let home = tmp("home");
        let unresolved = PathBuf::from("/tmp");
        let Ok(resolved) = resolve_cwd(&unresolved) else { return };
        let slug = slug_for_cwd(&resolved);
        let dir = home.join(".claude").join("projects").join(&slug);
        std::fs::create_dir_all(&dir).expect("slug dir");
        std::fs::write(dir.join("sess-1.jsonl"), "{}\n").expect("plant");
        let found = stored_transcript_path(&unresolved, "sess-1", Some(&home));
        assert_eq!(found, Some(dir.join("sess-1.jsonl")));
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn history_follows_claude_config_dir() {
        let _guard = lock_config_env();
        // Without the var, history reads `home/.claude`.
        let _cleared = SavedConfigDir::clear();
        let home = tmp("cfg-home");
        assert_eq!(config_dir(&home), home.join(".claude"));
        // An empty var is unset: the CLI treats only a non-empty value
        // as a redirect.
        std::env::set_var("CLAUDE_CONFIG_DIR", "");
        assert_eq!(config_dir(&home), home.join(".claude"));
        // A set var redirects the whole lookup: the file lives under it,
        // not under `home/.claude`.
        let work = tmp("cfg-work");
        let config = tmp("cfg-dir");
        let slug = slug_for_cwd(&resolve_cwd(&work).expect("work resolves"));
        let dir = config.join("projects").join(&slug);
        std::fs::create_dir_all(&dir).expect("slug dir under the config dir");
        std::fs::write(dir.join("sess-1.jsonl"), "{}\n").expect("plant");
        let _saved = SavedConfigDir::set(&config);
        assert_eq!(config_dir(&home), config);
        assert_eq!(
            stored_transcript_path(&work, "sess-1", Some(&home)),
            Some(dir.join("sess-1.jsonl")),
            "history follows CLAUDE_CONFIG_DIR, not ~/.claude"
        );
        assert_eq!(
            stored_transcript_path(&work, "sess-absent", Some(&home)),
            Some(dir.join("sess-absent.jsonl")),
            "an id names its would-be file under the redirected dir, as before"
        );
        let _ = std::fs::remove_dir_all(&home);
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&config);
    }

    #[test]
    fn an_explicit_config_dir_names_transcripts_directly() {
        let _guard = lock_config_env();
        let _cleared = SavedConfigDir::clear();
        let work = tmp("explicit-work");
        let config = tmp("explicit-cfg");
        let slug = slug_for_cwd(&resolve_cwd(&work).expect("work resolves"));
        let dir = config.join("projects").join(&slug);
        std::fs::create_dir_all(&dir).expect("slug dir");
        std::fs::write(dir.join("sess-9.jsonl"), "{}\n").expect("plant");
        assert_eq!(
            transcript_path_for_config(&work, "sess-9", &config),
            Some(dir.join("sess-9.jsonl"))
        );
        assert!(
            transcript_path_for_config(&work, "sess-9", &tmp("explicit-missing")).is_none(),
            "an absent slug dir names nothing"
        );
        let _ = std::fs::remove_dir_all(&work);
        let _ = std::fs::remove_dir_all(&config);
    }

    #[test]
    fn stored_transcripts_walks_every_slug_once() {
        let dir = tmp("stored-transcripts");
        for (slug, id) in [("-work-a", "sess-a"), ("-work-b", "sess-b")] {
            let slug = dir.join("projects").join(slug);
            std::fs::create_dir_all(&slug).expect("slug");
            std::fs::write(slug.join(format!("{id}.jsonl")), "{}\n").expect("plant");
            std::fs::write(slug.join("notes.txt"), "x").expect("plant other");
        }
        let found = stored_transcripts(&dir);
        assert_eq!(found.len(), 2);
        assert_eq!(found["sess-b"], dir.join("projects").join("-work-b").join("sess-b.jsonl"));
        assert!(stored_transcripts(&dir.join("absent")).is_empty());
    }

    /// docs/85 16.3: the cut for a turn is its last row with a uuid
    /// before the next typed prompt (the live source of the 26 Nov probe,
    /// scrubbed); the last turn runs to the end; a tool result does not
    /// end a turn; an unknown turn has no cut.
    #[test]
    fn a_turns_cut_is_its_last_row_before_the_next_typed_prompt() {
        const SOURCE: &str = include_str!("../../../fixtures/claude-code/fork-source.ndjson");
        assert_eq!(cut_uuid_for_turn(SOURCE, "msg_011ChQyGv7gFNYb56LXj8TTf").as_deref(), Some("68477577-b2e6-478d-8bf3-d287ec563f2d"));
        assert_eq!(cut_uuid_for_turn(SOURCE, "msg_011ChQyH4ftH7pRJVgbmj3S1").as_deref(), Some("4f0c3ca4-7073-4c73-906a-e639b558857c"));
        assert_eq!(cut_uuid_for_turn(SOURCE, "msg_nope"), None);
        let tools = [
            r#"{"type":"user","uuid":"u1","message":{"content":"run it"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","content":[{"type":"tool_use"}]}}"#,
            r#"{"type":"user","uuid":"t1","message":{"content":[{"type":"tool_result"}]}}"#,
            r#"{"type":"user","uuid":"meta","isMeta":true,"message":{"content":"<reminder>"}}"#,
            r#"{"type":"assistant","uuid":"a2","message":{"id":"m2","content":[{"type":"text","text":"done"}]}}"#,
            r#"{"type":"user","uuid":"u2","message":{"content":[{"type":"text","text":"next"}]}}"#,
        ]
        .join("\n");
        assert_eq!(cut_uuid_for_turn(&tools, "m1").as_deref(), Some("a2"), "the tool result and the second message stay in the turn");
        // docs/90 7.2: a sub-agent's prompt row is not the person's, so it
        // never cuts the turn that called the agent short.
        let agents = [
            r#"{"type":"user","uuid":"u1","message":{"content":"review the folders"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","content":[{"type":"tool_use","name":"Agent"}]}}"#,
            r#"{"type":"user","uuid":"s1","isSidechain":true,"message":{"content":"Review src/ and report"}}"#,
            r#"{"type":"user","uuid":"s2","parent_tool_use_id":"toolu_1","message":{"content":[{"type":"text","text":"Review tests/"}]}}"#,
            r#"{"type":"assistant","uuid":"a2","message":{"id":"m2","content":[{"type":"text","text":"combined"}]}}"#,
            r#"{"type":"user","uuid":"u2","message":{"content":"next"}}"#,
        ]
        .join("\n");
        assert_eq!(cut_uuid_for_turn(&agents, "m1").as_deref(), Some("a2"), "the sub-agent prompts stay inside the turn");
    }

    /// docs/90 10.5: a cut before the last `compact_boundary` cannot start
    /// a branch; one after it, or in a session never compacted, can.
    #[test]
    fn a_cut_before_the_last_compaction_cannot_branch() {
        let rows = [
            r#"{"type":"user","uuid":"u1","message":{"content":"ALPHA"}}"#,
            r#"{"type":"assistant","uuid":"a1","message":{"id":"m1","content":[]}}"#,
            r#"{"type":"system","subtype":"compact_boundary","uuid":"b1"}"#,
            r#"{"type":"user","uuid":"u2","message":{"content":"GAMMA"}}"#,
            r#"{"type":"assistant","uuid":"a2","message":{"id":"m2","content":[]}}"#,
        ]
        .join("\n");
        assert!(cut_before_last_compaction(&rows, "a1"));
        assert!(!cut_before_last_compaction(&rows, "a2"));
        assert!(!cut_before_last_compaction(&rows, "missing"));
        let never = rows.lines().filter(|row| !row.contains("compact_boundary")).collect::<Vec<_>>().join("\n");
        assert!(!cut_before_last_compaction(&never, "a1"));
    }
}

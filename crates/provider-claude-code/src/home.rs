//! Baaz's own Claude home: `CLAUDE_CONFIG_DIR` for every claude child.
//!
//! Baaz used to write into the owner's `~/.claude` (`projects/`,
//! `sessions/`), which is exactly the store Claude for Mac scans — and a
//! Baaz launched from a desktop agent session stamped its transcripts as
//! the desktop's own. Children now run with
//! `CLAUDE_CONFIG_DIR=<state dir>/claude-home` plus an empty
//! `CLAUDE_SECURESTORAGE_CONFIG_DIR` (empty, not unset: only the empty form
//! keeps the shared `Claude Code-credentials` Keychain item instead of a
//! suffixed one that does not exist).
//!
//! The home holds a copy of the owner's `settings.json`, symlinks to their
//! `CLAUDE.md`, `agents/` and `commands/` when they exist, `skills/` as one
//! link per skill, and its own `plugins/` folder: hooks, permissions,
//! skills and plugins keep applying, while `projects/` and `sessions/` stay
//! private to Baaz. Links are created only when absent, never overwritten.
//! `settings.json` is a copy, not a link (docs/90 1.0, rule 32): re-made
//! from the owner's file at every spawn, so a CLI's own write in a Baaz
//! session (a plugin's `enabledPlugins`, a `/model` pick) lands in Baaz's
//! copy and never in the owner's `~/.claude`. Baaz's own keys ride
//! `--settings`, on top of it. `plugins/` is Baaz's own folder (docs/90
//! 4.1, [`ensure_plugins_dir`]): the owner's plugins reach a Baaz session
//! as the CLI's read-only plugin seed ([`plugin_seed_env`]), so an install
//! or a marketplace refresh in a Baaz session writes Baaz's folder only.
//!
//! One folder is shared on purpose (docs/85 10.1): Claude's per-project
//! auto memory. Every Baaz-homed child carries `--settings
//! {"autoMemoryDirectory": …}` naming `~/.claude/projects/<slug>/memory` —
//! the folder the terminal's `claude` reads and writes for the same repo
//! ([`memory_dir`]; a worktree or subfolder uses its main repo's slug,
//! [`project_root`]). So the agent may write notes there; Baaz itself
//! writes nothing inside the owner's `~/.claude`, and transcripts stay in
//! the private home. Under redirected state (`BAAZ_STATE_DIR`, which the
//! check build always sets) the folder is `<state>/claude-memory/<slug>/`
//! instead, so a scratch run never touches the owner's files (rule 25).

use std::path::{Path, PathBuf};

/// The Baaz-owned Claude home's name under the state dir.
pub const HOME_DIR_NAME: &str = "claude-home";

/// Owner entries symlinked into the Baaz home when they exist. Not
/// `plugins`: that is Baaz's own folder (docs/90 4.1, [`ensure_plugins_dir`]).
pub const LINKED_ENTRIES: &[&str] = &["CLAUDE.md", "agents", "commands"];

/// The home's own plugin folder (docs/90 4.1): a real folder, never a link.
pub const PLUGINS_DIR: &str = "plugins";

/// The variable claude 2.1.276 reads a read-only plugin seed from: a folder
/// shaped like `~/.claude/plugins` whose marketplaces and cached plugins it
/// registers and loads in place, never writing there, with the seed's
/// marketplaces set to `autoUpdate: false` in the home's own
/// `known_marketplaces.json` (probed 1 Dec 2026, docs/90-evidence/4.1).
pub const PLUGIN_SEED_ENV: &str = "CLAUDE_CODE_PLUGIN_SEED_DIR";

/// Owner files the Baaz home holds as its own copy (docs/90 1.0): a CLI
/// writes them, so a link would carry its write into the owner's file.
pub const COPIED_ENTRIES: &[&str] = &["settings.json"];

/// The home's links and copies over `owner_config` (the owner's
/// `~/.claude`): the absent-only links of [`LINKED_ENTRIES`] and a fresh
/// copy of each [`COPIED_ENTRIES`] file, the owner's text as it is.
/// Run before every spawn.
pub fn ensure_entries(home: &Path, owner_config: &Path) -> std::io::Result<()> {
    provider::child_env::ensure_linked_dir(&home.to_path_buf(), owner_config, LINKED_ENTRIES)?;
    for name in COPIED_ENTRIES {
        provider::child_env::ensure_copied_file(home, owner_config, name, &|owner, _| owner.to_owned())?;
    }
    ensure_plugins_dir(home, owner_config)
}

/// The home's `plugins/` (docs/90 4.1, rule 32): Baaz's own folder, so a
/// `claude plugin install`, a marketplace refresh or a plugin's data write
/// in a Baaz session lands here and never in the owner's
/// `~/.claude/plugins`. A whole-folder link Baaz made before is removed
/// (the link only, never what it points at). The owner's plugins still
/// load: the CLI reads their folder as a read-only seed
/// ([`plugin_seed_env`]).
///
/// One kind of link stays, for the owner's own terminal: a plugin or
/// marketplace installed while Baaz's home was the config dir is recorded
/// in the owner's `installed_plugins.json` / `known_marketplaces.json` at a
/// path inside this folder, and its files went through the old link into
/// the owner's folder. Each such path is linked to the same entry of the
/// owner's folder, so their `claude` keeps finding what it recorded. Every
/// other link under `cache/` and `marketplaces/` is removed; Baaz's own
/// installs (real folders) stay.
pub fn ensure_plugins_dir(home: &Path, owner_config: &Path) -> std::io::Result<()> {
    let dir = home.join(PLUGINS_DIR);
    if std::fs::symlink_metadata(&dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
        std::fs::remove_file(&dir)?;
    }
    std::fs::create_dir_all(&dir)?;
    let owner_plugins = owner_config.join(PLUGINS_DIR);
    let wanted: Vec<PathBuf> = owner_recorded_paths(&owner_plugins, &dir)
        .into_iter()
        .filter(|rel| std::fs::symlink_metadata(owner_plugins.join(rel)).is_ok())
        .collect();
    for top in ["cache", "marketplaces"] {
        remove_unwanted_links(&dir, &dir.join(top), &owner_plugins, &wanted, 4)?;
    }
    for rel in &wanted {
        let link = dir.join(rel);
        if std::fs::symlink_metadata(&link).is_ok() {
            continue;
        }
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::os::unix::fs::symlink(owner_plugins.join(rel), &link)?;
    }
    drop_gone_records(&dir)
}

/// Drop the records of Baaz's own `installed_plugins.json` and
/// `known_marketplaces.json` whose files are gone (F-165). The CLI copies the
/// owner's plugins and marketplaces from the seed into these two files, by
/// path, so after the person uninstalls one in their own setup the record
/// stayed here, listed as installed, and the next start downloaded its
/// marketplace again. A record whose folder exists is left as it is, and a
/// file that does not read as JSON is never rewritten.
fn drop_gone_records(dir: &Path) -> std::io::Result<()> {
    let gone = |entry: &serde_json::Value, key: &str| entry.get(key).and_then(|path| path.as_str()).is_some_and(|path| !Path::new(path).exists());
    let rewrite = |name: &str, prune: &dyn Fn(&mut serde_json::Value)| -> std::io::Result<()> {
        let path = dir.join(name);
        let Some(before) = std::fs::read_to_string(&path).ok().and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok()) else {
            return Ok(());
        };
        let mut after = before.clone();
        prune(&mut after);
        if after == before {
            return Ok(());
        }
        let staged = dir.join(format!("{name}.baaz-{}", std::process::id()));
        std::fs::write(&staged, after.to_string())?;
        std::fs::rename(&staged, &path)
    };
    rewrite("installed_plugins.json", &|value| {
        let Some(plugins) = value.get_mut("plugins").and_then(serde_json::Value::as_object_mut) else { return };
        plugins.retain(|_, entries| {
            let Some(entries) = entries.as_array_mut() else { return true };
            let had = entries.len();
            entries.retain(|entry| !gone(entry, "installPath"));
            had == 0 || !entries.is_empty()
        });
    })?;
    rewrite("known_marketplaces.json", &|value| {
        if let Some(marketplaces) = value.as_object_mut() {
            marketplaces.retain(|_, entry| !gone(entry, "installLocation"));
        }
    })
}

/// The paths inside `dir` (relative to it) that the owner's plugin records
/// name: each `installPath` of `installed_plugins.json` and each
/// `installLocation` of `known_marketplaces.json` that lies under `dir`,
/// with only plain path parts (no `..`).
fn owner_recorded_paths(owner_plugins: &Path, dir: &Path) -> Vec<PathBuf> {
    let read = |name: &str| -> serde_json::Value {
        std::fs::read_to_string(owner_plugins.join(name)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
    };
    let mut recorded: Vec<String> = Vec::new();
    if let Some(plugins) = read("installed_plugins.json").get("plugins").and_then(serde_json::Value::as_object) {
        for entries in plugins.values().filter_map(serde_json::Value::as_array) {
            recorded.extend(entries.iter().filter_map(|entry| entry.get("installPath")?.as_str().map(str::to_owned)));
        }
    }
    if let Some(marketplaces) = read("known_marketplaces.json").as_object() {
        recorded.extend(marketplaces.values().filter_map(|entry| entry.get("installLocation")?.as_str().map(str::to_owned)));
    }
    let mut rels: Vec<PathBuf> = recorded
        .iter()
        .filter_map(|path| Path::new(path).strip_prefix(dir).ok().map(Path::to_path_buf))
        .filter(|rel| {
            rel.components().next().is_some() && rel.components().all(|part| matches!(part, std::path::Component::Normal(_)))
        })
        .collect();
    rels.sort();
    rels.dedup();
    rels
}

/// Remove every link under `at` (to `depth` levels, never following one)
/// that is not a `wanted` path of `dir` pointing at its owner entry.
fn remove_unwanted_links(dir: &Path, at: &Path, owner_plugins: &Path, wanted: &[PathBuf], depth: usize) -> std::io::Result<()> {
    let Ok(entries) = std::fs::read_dir(at) else { return Ok(()) };
    for entry in entries.filter_map(Result::ok) {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue };
        if kind.is_symlink() {
            let rel = path.strip_prefix(dir).unwrap_or(&path).to_path_buf();
            let keep = wanted.contains(&rel) && std::fs::read_link(&path).ok() == Some(owner_plugins.join(&rel));
            if !keep {
                std::fs::remove_file(&path)?;
            }
        } else if kind.is_dir() && depth > 1 {
            remove_unwanted_links(dir, &path, owner_plugins, wanted, depth - 1)?;
        }
    }
    Ok(())
}

/// The seed pair a Baaz-homed claude child carries (docs/90 4.1): the
/// owner's `~/.claude/plugins` as [`PLUGIN_SEED_ENV`], so their plugins
/// load read-only in a Baaz session. `None` when the owner has no plugin
/// folder, or when `home` is the owner's own config dir.
pub fn plugin_seed_env(home: &Path, owner_config: &Path) -> Option<(String, String)> {
    let seed = owner_config.join(PLUGINS_DIR);
    if !seed.is_dir() || home == owner_config {
        return None;
    }
    Some((PLUGIN_SEED_ENV.to_owned(), seed.to_string_lossy().into_owned()))
}

/// The skill folders whose skills the home's `skills/` links one by one
/// (docs/85 16.2), first wins on a name two hold: the owner's own Claude
/// skills, the shared `~/.agents/skills` every provider reads, then the
/// owner's Codex skills, so every skill of the person's reaches Claude Code
/// with no Share control (docs/90 4.5). Codex's `.system` built-ins hold no
/// top-level `SKILL.md` and are never linked.
pub fn skill_sources(owner_home: &Path) -> Vec<PathBuf> {
    vec![owner_config_dir(owner_home).join("skills"), owner_home.join(".agents").join("skills"), owner_home.join(".codex").join("skills")]
}

/// The home's `skills/`: a real folder of one link per skill (docs/85
/// 16.2), so `~/.agents/skills` joins the owner's own without anything
/// being written into either ([`provider::child_env::ensure_skill_links`]).
pub fn ensure_skills_dir(home: &Path, sources: &[PathBuf]) -> std::io::Result<()> {
    provider::child_env::ensure_skill_links(&home.join("skills"), sources)
}

/// The folder Baaz hands Claude Code as `--add-dir` so it sees a repo's
/// `.agents/skills` (docs/85 16.2): claude 2.1.276 reads only
/// `.claude/skills` (probed live 26 Nov 2026), and lists the skills in an
/// added folder's `.claude/skills` under their own names (a
/// `--plugin-dir` would prefix them). The folder is
/// `<state_dir>/claude-repo-skills/<slug>` with one link per skill in
/// `.claude/skills/`; nothing is written into the repo (rule 21). A name
/// the repo's own `.claude/skills` or any of `taken` (the home's skill
/// folders) already holds is left to them. `None` when the repo has no
/// `.agents/skills` skill to add.
pub fn repo_skills_dir(state_dir: &Path, cwd: &Path, taken: &[PathBuf]) -> std::io::Result<Option<PathBuf>> {
    let root = cwd.ancestors().find(|dir| dir.join(".git").exists()).unwrap_or(cwd);
    let Ok(entries) = std::fs::read_dir(root.join(".agents").join("skills")) else { return Ok(None) };
    let held = |name: &str| {
        std::iter::once(root.join(".claude").join("skills")).chain(taken.iter().cloned()).any(|folder| folder.join(name).join("SKILL.md").is_file())
    };
    let mut wanted: Vec<(String, PathBuf)> = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().join("SKILL.md").is_file())
        .map(|e| (e.file_name().to_string_lossy().into_owned(), e.path()))
        .filter(|(name, _)| !held(name))
        .collect();
    if wanted.is_empty() {
        return Ok(None);
    }
    wanted.sort();
    let folder = state_dir.join("claude-repo-skills").join(project_slug(root));
    let dir = folder.join(".claude").join("skills");
    std::fs::create_dir_all(&dir)?;
    provider::child_env::sync_skill_links(&dir, &wanted)?;
    Ok(Some(folder))
}

/// `<state_dir>/claude-home`.
pub fn home_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(HOME_DIR_NAME)
}

/// The default Baaz-owned home for this run: under
/// [`provider::child_env::state_dir`], so `BAAZ_STATE_DIR` redirects it.
/// Env-only: creates nothing.
pub fn default_home() -> PathBuf {
    home_dir(&provider::child_env::state_dir())
}

/// The owner's Claude root: `~/.claude` under `owner_home`.
pub fn owner_config_dir(owner_home: &Path) -> PathBuf {
    owner_home.join(".claude")
}

/// Ensure the Baaz home exists with its owner entries ([`ensure_entries`]):
/// creates `<state_dir>/claude-home`, links every [`LINKED_ENTRIES`] entry
/// whose source exists in the owner's `~/.claude` and whose target is
/// absent, re-makes the [`COPIED_ENTRIES`] copies and keeps its own
/// `plugins/` ([`ensure_plugins_dir`]). Never writes inside
/// the owner's home. Returns the home path.
pub fn ensure_home(owner_home: &Path, state_dir: &Path) -> std::io::Result<PathBuf> {
    let home = home_dir(state_dir);
    ensure_entries(&home, &owner_config_dir(owner_home))?;
    ensure_skills_dir(&home, &skill_sources(owner_home))?;
    Ok(home)
}

/// The CLI's project-folder name for `path`: every character outside
/// `[A-Za-z0-9]` becomes `-` (`/Users/me/My App.x` →
/// `-Users-me-My-App-x`). Checked read-only against the owner's
/// `~/.claude/projects` on 25 Nov 2026 (claude 2.1.276): every folder
/// there is a path spelled this way — `.claude/worktrees` reads
/// `--claude-worktrees`, `Application Support` reads `Application-Support`.
pub fn project_slug(path: &Path) -> String {
    path.to_string_lossy().chars().map(|char| if char.is_ascii_alphanumeric() { char } else { '-' }).collect()
}

/// The folder whose slug names a session's memory: the main repo's root
/// for anything inside a git repo — a subfolder walks up to it, and a
/// linked worktree (`.git` is a file pointing at
/// `<main>/.git/worktrees/<name>`) resolves through its `commondir` to the
/// main repo — else `cwd` itself. The CLI does the same: auto memory is
/// one folder per repo, shared by its worktrees and subfolders (none of
/// the owner's worktree project folders has a `memory/`). Reads only.
pub fn project_root(cwd: &Path) -> PathBuf {
    let mut at = Some(cwd);
    while let Some(dir) = at {
        let dot_git = dir.join(".git");
        if dot_git.is_dir() {
            return dir.to_path_buf();
        }
        if dot_git.is_file() {
            return worktree_main_root(&dot_git).unwrap_or_else(|| dir.to_path_buf());
        }
        at = dir.parent();
    }
    cwd.to_path_buf()
}

/// `<main>` for a worktree's `.git` file: `gitdir: <main>/.git/worktrees/x`,
/// whose `commondir` names `<main>/.git` (relative to the gitdir).
fn worktree_main_root(dot_git_file: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dot_git_file).ok()?;
    let gitdir = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim();
    let gitdir = dot_git_file.parent()?.join(gitdir);
    let common = std::fs::read_to_string(gitdir.join("commondir")).ok()?;
    let common = gitdir.join(common.trim());
    let common = std::fs::canonicalize(&common).unwrap_or(common);
    common.parent().map(Path::to_path_buf)
}

/// The repo's AGENTS.md text when the folder `cwd` is in has one and no
/// CLAUDE.md (at the repo root or in `cwd`): what a CLI that does not read
/// AGENTS.md would otherwise miss (docs/85 10.2). Reads only.
pub fn agents_md_only(cwd: &Path) -> Option<String> {
    let root = project_root(cwd);
    let has_claude_md = [root.as_path(), cwd].iter().any(|dir| dir.join("CLAUDE.md").is_file());
    if has_claude_md {
        return None;
    }
    std::fs::read_to_string(root.join("AGENTS.md")).ok().filter(|text| !text.trim().is_empty())
}

/// Name of the redirected memory root under a redirected state dir.
pub const REDIRECTED_MEMORY_DIR: &str = "claude-memory";

/// The auto-memory folder for a session in `cwd` (docs/85 10.1, rule 25):
/// `<owner_config>/projects/<slug>/memory` for the owner's own run, or
/// `<state>/claude-memory/<slug>` when `redirected_state` (the
/// `BAAZ_STATE_DIR` override) is set — then nothing points into the owner's
/// `~/.claude`.
pub fn memory_dir(cwd: &Path, owner_config: &Path, redirected_state: Option<&Path>) -> PathBuf {
    let slug = project_slug(&project_root(cwd));
    match redirected_state {
        Some(state) => state.join(REDIRECTED_MEMORY_DIR).join(slug),
        None => owner_config.join("projects").join(slug).join("memory"),
    }
}

/// One owner-side file the sessions migration (B4M) may move: its
/// absolute source plus its path relative to the Claude config dir. The
/// target keeps the same relative path under the Baaz home, so a moved
/// transcript resumes where the CLI expects it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSource {
    /// Absolute owner-side path (`~/.claude/projects/<slug>/…`).
    pub source: PathBuf,
    /// Path relative to the config dir (`projects/<slug>/…`).
    pub rel: PathBuf,
    /// Whether the source is a directory (the `<id>/` companion).
    pub is_dir: bool,
}

/// Whether `session_id` is safe to match against file names: registry ids
/// are Baaz-minted UUIDs, and anything carrying a separator is refused
/// rather than walked — a hostile or corrupt id must never escape the
/// projects tree.
fn id_is_safe(session_id: &str) -> bool {
    !session_id.is_empty()
        && !session_id.contains('/')
        && !session_id.contains('\\')
        && session_id != "."
        && session_id != ".."
}

/// The owner-side Claude files for one registered session id: the
/// `projects/<slug>/<id>.jsonl` transcript (the `<slug>` is whatever slug
/// directory holds it — the registry never records it) plus the `<id>/`
/// companion directory when present. Unregistered files are never listed:
/// only this id is matched. Pure reads; creates nothing.
pub fn session_sources(owner_home: &Path, session_id: &str) -> Vec<SessionSource> {
    if !id_is_safe(session_id) {
        return Vec::new();
    }
    let projects = owner_config_dir(owner_home).join("projects");
    let Ok(slugs) = std::fs::read_dir(&projects) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for slug in slugs.flatten() {
        if !slug.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let slug_name = slug.file_name();
        let transcript = slug.path().join(format!("{session_id}.jsonl"));
        if std::fs::symlink_metadata(&transcript).is_ok_and(|meta| meta.file_type().is_file()) {
            out.push(SessionSource {
                source: transcript,
                rel: PathBuf::from("projects")
                    .join(&slug_name)
                    .join(format!("{session_id}.jsonl")),
                is_dir: false,
            });
        }
        let companion = slug.path().join(session_id);
        if std::fs::symlink_metadata(&companion).is_ok_and(|meta| meta.file_type().is_dir()) {
            out.push(SessionSource {
                source: companion,
                rel: PathBuf::from("projects").join(&slug_name).join(session_id),
                is_dir: true,
            });
        }
    }
    out
}

/// The Baaz-home target for a [`SessionSource`] relative path: the same
/// relative path under `<state_dir>/claude-home`.
pub fn baaz_target(state_dir: &Path, rel: &Path) -> PathBuf {
    home_dir(state_dir).join(rel)
}

/// The child environment additions for a claude child rooted at `home`:
/// `CLAUDE_CONFIG_DIR` naming the Baaz home plus an empty
/// `CLAUDE_SECURESTORAGE_CONFIG_DIR` so the child keeps the owner's
/// existing Keychain login. Applied on top of the
/// [`provider::child_env`] scrub — never instead of it.
pub fn child_env(home: &Path) -> Vec<(String, String)> {
    vec![
        ("CLAUDE_CONFIG_DIR".to_owned(), home.to_string_lossy().into_owned()),
        ("CLAUDE_SECURESTORAGE_CONFIG_DIR".to_owned(), String::new()),
    ]
}

// ---------------------------------------------------------- legacy resume

/// Sessions pinned to resume from the owner's home instead of the Baaz
/// home: one entry per pre-consent resume the host admitted (see
/// [`legacy_home_for`]). Level-triggered, not one-shot — an effort-swap
/// `--resume` relaunch of the same session must see the same home — so
/// the host clears each entry when the consented lazy move lands it (and
/// all of them when consent itself lands).
///
/// Each pin may carry the owner home it resumes from (P7 import:
/// [`pin_legacy_resume_at`]); a bare pin means the real `HOME`.
#[allow(clippy::type_complexity)]
/// Forks waiting for their branch's own adapter (docs/85 16.3): branch id
/// → (source id, the cut uuid). Pinned by the source's `ForkSession`,
/// taken by the branch's `ResumeSession`.
static PENDING_FORKS: std::sync::LazyLock<std::sync::Mutex<std::collections::HashMap<String, (String, Option<String>)>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// docs/90 10.5: every id pinned as a fork in this process. Unlike
/// [`PENDING_FORKS`] it outlives the first launch, so a relaunch of a branch
/// that never saved a transcript starts as the fork again, never fresh.
/// Rule 10: keyed by the branch's session id; an entry is a few bytes and
/// lives as long as the app.
static FORK_BRANCHES: std::sync::LazyLock<std::sync::Mutex<ForkOrigins>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Branch id → (source id, cut uuid).
type ForkOrigins = std::collections::HashMap<String, (String, Option<String>)>;

/// Pin `branch` to start as a fork of `source`, cut at `cut` when given.
pub fn pin_fork(branch: &str, source: &str, cut: Option<&str>) {
    if let Ok(mut pending) = PENDING_FORKS.lock() {
        pending.insert(branch.to_owned(), (source.to_owned(), cut.map(str::to_owned)));
    }
    if let Ok(mut branches) = FORK_BRANCHES.lock() {
        branches.insert(branch.to_owned(), (source.to_owned(), cut.map(str::to_owned)));
    }
}

/// Where `session` was forked from in this process (source id, cut uuid):
/// a relaunch before the branch saved anything starts the fork again.
pub fn fork_origin(session: &str) -> Option<(String, Option<String>)> {
    FORK_BRANCHES.lock().ok()?.get(session).cloned()
}

/// Take `branch`'s pinned fork, if one waits: (source id, cut uuid).
pub fn take_fork(branch: &str) -> Option<(String, Option<String>)> {
    PENDING_FORKS.lock().ok()?.remove(branch)
}

static LEGACY_RESUME: std::sync::LazyLock<
    std::sync::Mutex<std::collections::HashMap<String, Option<PathBuf>>>,
> = std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashMap::new()));

/// Pin `session_id` to resume from the owner's home: the host's consent
/// gate calls this for the one child it admitted, before the spawn.
pub fn pin_legacy_resume(session_id: &str) {
    if let Ok(mut pinned) = LEGACY_RESUME.lock() {
        pinned.insert(session_id.to_owned(), None);
    }
}

/// Pin `session_id` to resume from `owner_home` (an imported session,
/// docs/72 §1): the same pin as [`pin_legacy_resume`], naming the home
/// explicitly — the real `HOME` in production, a fixture owner home in a
/// probe. The adapter resumes from the real `HOME`'s files unchanged and
/// points the child at any other home's config dir.
pub fn pin_legacy_resume_at(session_id: &str, owner_home: &Path) {
    if let Ok(mut pinned) = LEGACY_RESUME.lock() {
        pinned.insert(session_id.to_owned(), Some(owner_home.to_path_buf()));
    }
}

/// The owner home `session_id`'s pin names, when it named one other than
/// the real `HOME` (see [`pin_legacy_resume_at`]); `None` for a bare pin,
/// for a pin at the real `HOME`, and for an unpinned session.
pub fn legacy_owner_home(session_id: &str) -> Option<PathBuf> {
    let home = LEGACY_RESUME.lock().ok()?.get(session_id).cloned().flatten()?;
    let real = std::env::var_os("HOME").map(PathBuf::from);
    (real.as_deref() != Some(home.as_path())).then_some(home)
}

/// Whether `session_id` resumes from the owner's home right now.
pub fn is_legacy_resume(session_id: &str) -> bool {
    LEGACY_RESUME.lock().is_ok_and(|pinned| pinned.contains_key(session_id))
}

/// Drop one legacy pin: what the host calls after the consented lazy
/// move lands the session's files under the Baaz home.
pub fn clear_legacy_resume(session_id: &str) {
    if let Ok(mut pinned) = LEGACY_RESUME.lock() {
        pinned.remove(session_id);
    }
}

/// Drop every legacy pin: what the host calls when consent lands, so no
/// later resume keeps reading the owner's home after the move was
/// admitted.
pub fn clear_legacy_resumes() {
    if let Ok(mut pinned) = LEGACY_RESUME.lock() {
        pinned.clear();
    }
}

/// Whether `session_id` should resume from the owner's home: its files
/// still live only there (owner-side sources exist, no Baaz-side target
/// does — a session the move already half-carried resumes where its
/// transcript is, under the Baaz home) and `consented` is false. Pure
/// over explicit dirs; the host passes its own consent read, so this
/// stays testable with temp dirs.
pub fn legacy_home_for(
    owner_home: &Path,
    state_dir: &Path,
    session_id: &str,
    consented: bool,
) -> Option<PathBuf> {
    if consented {
        return None;
    }
    let sources = session_sources(owner_home, session_id);
    if sources.is_empty() {
        return None;
    }
    if sources.iter().any(|entry| baaz_target(state_dir, &entry.rel).exists()) {
        return None;
    }
    Some(owner_config_dir(owner_home))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "provider-cc-home-{name}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).expect("temp root");
        root
    }

    #[test]
    fn the_home_lives_under_the_given_state_dir() {
        let state = PathBuf::from("/tmp/baaz-state");
        assert_eq!(home_dir(&state), PathBuf::from("/tmp/baaz-state/claude-home"));
    }

    /// docs/85 16.2 (probed 26 Nov 2026): a repo's `.agents/skills` reaches
    /// claude as links in a state-dir folder handed over with `--add-dir`;
    /// a session in a subfolder finds the repo root; a name the repo's
    /// `.claude/skills` or the home's folders hold is left to them; a skill
    /// that went away loses its link; nothing is written into the repo; a
    /// repo without `.agents/skills` gets no folder.
    #[test]
    fn a_repos_agents_skills_become_links_in_an_added_folder() {
        let root = temp_root("repo-skills");
        let (state, repo, personal) = (root.join("state"), root.join("repo"), root.join("owner/.claude/skills"));
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        std::fs::create_dir_all(repo.join("src/deep")).unwrap();
        for (dir, name) in [(repo.join(".agents/skills"), "deploy"), (repo.join(".agents/skills"), "lint"), (repo.join(".agents/skills"), "review"), (repo.join(".claude/skills"), "lint"), (personal.clone(), "review")] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("SKILL.md"), "---\nname: x\n---\n").unwrap();
        }
        let before: Vec<_> = walk(&repo);
        let folder = repo_skills_dir(&state, &repo.join("src/deep"), std::slice::from_ref(&personal)).unwrap().expect("a folder");
        assert!(folder.starts_with(state.join("claude-repo-skills")));
        let links = folder.join(".claude/skills");
        let names = |dir: &Path| { let mut n: Vec<String> = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect(); n.sort(); n };
        assert_eq!(names(&links), vec!["deploy"], "lint is the repo's .claude skill, review the person's");
        assert_eq!(std::fs::read_link(links.join("deploy")).unwrap(), repo.join(".agents/skills/deploy"));
        assert_eq!(walk(&repo), before, "nothing written into the repo");

        std::fs::create_dir_all(repo.join(".agents/skills/ship")).unwrap();
        std::fs::write(repo.join(".agents/skills/ship/SKILL.md"), "x").unwrap();
        std::fs::remove_dir_all(repo.join(".agents/skills/deploy")).unwrap();
        repo_skills_dir(&state, &repo, std::slice::from_ref(&personal)).unwrap().expect("a folder");
        assert_eq!(names(&links), vec!["ship"], "a gone skill loses its link, a new one gains one");

        let bare = root.join("bare");
        std::fs::create_dir_all(bare.join(".git")).unwrap();
        assert_eq!(repo_skills_dir(&state, &bare, &[]).unwrap(), None);
        let _ = std::fs::remove_dir_all(&root);
    }

    fn walk(dir: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        for entry in std::fs::read_dir(dir).unwrap().filter_map(Result::ok) {
            out.push(entry.path());
            if entry.file_type().unwrap().is_dir() {
                out.extend(walk(&entry.path()));
            }
        }
        out.sort();
        out
    }

    /// docs/85 16.2: a home made before had `skills` as one link to the
    /// owner's folder; it becomes a real folder of per-skill links, the
    /// owner's skills untouched, the owner's own name winning over a
    /// shared skill of the same name.
    #[test]
    fn an_old_skills_link_becomes_a_folder_of_skill_links() {
        let root = temp_root("skills-migrate");
        let owner = root.join("owner-home");
        let home = root.join("claude-home");
        for (dir, name) in [(owner.join(".claude/skills"), "review"), (owner.join(".agents/skills"), "review"), (owner.join(".agents/skills"), "shared"), (owner.join(".codex/skills"), "codex-only")] {
            std::fs::create_dir_all(dir.join(name)).unwrap();
            std::fs::write(dir.join(name).join("SKILL.md"), "x").unwrap();
        }
        std::fs::create_dir_all(&home).unwrap();
        std::os::unix::fs::symlink(owner.join(".claude/skills"), home.join("skills")).unwrap();
        ensure_skills_dir(&home, &skill_sources(&owner)).unwrap();
        assert!(!std::fs::symlink_metadata(home.join("skills")).unwrap().file_type().is_symlink());
        assert_eq!(std::fs::read_link(home.join("skills/review")).unwrap(), owner.join(".claude/skills/review"), "the owner's own wins");
        assert_eq!(std::fs::read_link(home.join("skills/shared")).unwrap(), owner.join(".agents/skills/shared"));
        // docs/90 4.5: a skill only in ~/.codex/skills is Claude Code's too.
        assert_eq!(std::fs::read_link(home.join("skills/codex-only")).unwrap(), owner.join(".codex/skills/codex-only"));
        assert!(owner.join(".claude/skills/review/SKILL.md").is_file(), "nothing of the owner's moved");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn links_reach_the_owner_files_and_skip_what_is_absent() {
        let root = temp_root("links");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(owner.join(".claude").join("skills")).expect("owner skills");
        std::fs::create_dir_all(owner.join(".claude").join("plugins")).expect("owner plugins");
        std::fs::write(owner.join(".claude").join("settings.json"), "{\"model\":\"sonnet\"}")
            .expect("owner settings");
        // `CLAUDE.md`, `agents/` and `commands/` absent: linked nothing.

        let home = ensure_home(&owner, &state).expect("ensure");
        assert_eq!(home, state.join("claude-home"));
        // docs/90 4.1: plugins/ is Baaz's own folder, not a link.
        assert!(
            std::fs::symlink_metadata(home.join("plugins")).expect("made").file_type().is_dir(),
            "plugins is a real folder"
        );
        // docs/90 1.0: settings.json is Baaz's own copy, not a link.
        assert!(std::fs::symlink_metadata(home.join("settings.json")).expect("copied").file_type().is_file());
        // docs/85 16.2: skills/ is a real folder of per-skill links.
        assert!(!std::fs::symlink_metadata(home.join("skills")).expect("made").file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(home.join("settings.json")).expect("reads through"),
            "{\"model\":\"sonnet\"}"
        );
        for name in ["CLAUDE.md", "agents", "commands"] {
            assert!(
                std::fs::symlink_metadata(home.join(name)).is_err(),
                "absent source links nothing: {name}"
            );
        }
        // The owner's tree gained nothing.
        assert!(
            std::fs::symlink_metadata(owner.join(".claude").join("projects")).is_err(),
            "nothing is written inside the owner's home"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn link_creation_is_idempotent_and_never_overwrites_a_real_file() {
        let root = temp_root("idempotent");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(owner.join(".claude")).expect("owner claude dir");
        std::fs::write(owner.join(".claude").join("CLAUDE.md"), "owner rules").expect("owner CLAUDE.md");

        ensure_home(&owner, &state).expect("first ensure");
        ensure_home(&owner, &state).expect("second ensure is a no-op");
        let home = state.join("claude-home");
        assert!(std::fs::symlink_metadata(home.join("CLAUDE.md")).expect("meta").file_type().is_symlink());

        // A real file in the way of a link survives re-ensures.
        std::fs::remove_file(home.join("CLAUDE.md")).expect("unlink");
        std::fs::write(home.join("CLAUDE.md"), "mine").expect("a real file in the way");
        ensure_home(&owner, &state).expect("re-ensure");
        assert_eq!(
            std::fs::read_to_string(home.join("CLAUDE.md")).expect("reads"),
            "mine",
            "a real file is never overwritten"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// docs/90 1.0 (rule 32): the home's `settings.json` carries the whole
    /// of the owner's file — hooks, plugins, env, apiKeyHelper — as a copy;
    /// an old link is replaced; a CLI's write to it never reaches the owner;
    /// no link in the home points at a file a CLI writes.
    #[test]
    fn settings_json_is_a_copy_of_the_whole_owner_file() {
        let root = temp_root("settings-copy");
        let owner = root.join("owner-home");
        let state = root.join("state");
        let owner_settings = owner.join(".claude").join("settings.json");
        std::fs::create_dir_all(owner.join(".claude").join("plugins")).expect("owner plugins");
        let text = r#"{"hooks":{"SessionStart":[{"hooks":[{"type":"command","command":"~/bin/h.sh"}]}]},"enabledPlugins":{"x@m":true},"env":{"A":"1"},"apiKeyHelper":"~/bin/key.sh"}"#;
        std::fs::write(&owner_settings, text).expect("owner settings");
        // The shape a home had before 1.0: a link into the owner's file.
        let home = state.join("claude-home");
        std::fs::create_dir_all(&home).expect("home");
        std::os::unix::fs::symlink(&owner_settings, home.join("settings.json")).expect("old link");

        ensure_home(&owner, &state).expect("ensure");
        let copy = home.join("settings.json");
        assert!(std::fs::symlink_metadata(&copy).expect("meta").file_type().is_file(), "not a link");
        let parsed: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&copy).expect("copy")).expect("json");
        for key in ["hooks", "enabledPlugins", "env", "apiKeyHelper"] {
            assert!(parsed.get(key).is_some(), "the copy carries {key}");
        }
        std::fs::write(&copy, r#"{"enabledPlugins":{"marketing@m":true}}"#).expect("a CLI writes its home");
        assert_eq!(std::fs::read_to_string(&owner_settings).expect("owner"), text, "the owner's file is unchanged");
        ensure_home(&owner, &state).expect("next spawn");
        assert_eq!(std::fs::read_to_string(&copy).expect("copy"), text, "re-made from the owner's file");
        for entry in std::fs::read_dir(&home).expect("home").filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            assert!(!(is_link && COPIED_ENTRIES.contains(&name.as_str())), "{name} must not be a link");
        }
        assert_eq!(writable_owner_links(&home, &owner.join(".claude")), Vec::<PathBuf>::new());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Rule 32's link test: every link in `home` (not following one) that
    /// resolves to a file or folder a CLI writes in the owner's `~/.claude`
    /// — `settings.json`, the `plugins` folder itself or its two records.
    fn writable_owner_links(home: &Path, owner_config: &Path) -> Vec<PathBuf> {
        let writable: Vec<PathBuf> = ["settings.json", "plugins", "plugins/installed_plugins.json", "plugins/known_marketplaces.json"]
            .iter()
            .filter_map(|rel| std::fs::canonicalize(owner_config.join(rel)).ok())
            .collect();
        let mut found = Vec::new();
        let mut stack = vec![home.to_path_buf()];
        while let Some(dir) = stack.pop() {
            for entry in std::fs::read_dir(&dir).into_iter().flatten().filter_map(Result::ok) {
                let Ok(kind) = entry.file_type() else { continue };
                if kind.is_symlink() {
                    if std::fs::canonicalize(entry.path()).is_ok_and(|target| writable.contains(&target)) {
                        found.push(entry.path());
                    }
                } else if kind.is_dir() {
                    stack.push(entry.path());
                }
            }
        }
        found
    }

    /// A fixture owner `~/.claude/plugins` holding one plugin from one
    /// marketplace, recorded at the owner's own path, plus one recorded at
    /// a path inside `baaz_plugins` (installed while Baaz's home was the
    /// config dir, through the old link).
    fn seed_owner_plugins(owner_plugins: &Path, baaz_plugins: &Path) {
        for rel in ["cache/mkt/tiny/1.0.0/skills/tiny", "marketplaces/mkt/.claude-plugin", "cache/old/thing/2.0.0", "marketplaces/old"] {
            std::fs::create_dir_all(owner_plugins.join(rel)).expect("owner plugin dirs");
        }
        std::fs::write(owner_plugins.join("cache/mkt/tiny/1.0.0/skills/tiny/SKILL.md"), "---\nname: tiny\n---\n").expect("skill");
        let installed = serde_json::json!({"version": 2, "plugins": {
            "tiny@mkt": [{"scope": "user", "installPath": owner_plugins.join("cache/mkt/tiny/1.0.0"), "version": "1.0.0"}],
            "thing@old": [{"scope": "user", "installPath": baaz_plugins.join("cache/old/thing/2.0.0"), "version": "2.0.0"}],
            "escape@old": [{"scope": "user", "installPath": baaz_plugins.join("cache/../../escape"), "version": "1"}],
        }});
        let known = serde_json::json!({
            "mkt": {"source": {"source": "github", "repo": "a/mkt"}, "installLocation": owner_plugins.join("marketplaces/mkt")},
            "old": {"source": {"source": "github", "repo": "a/old"}, "installLocation": baaz_plugins.join("marketplaces/old")},
        });
        std::fs::write(owner_plugins.join("installed_plugins.json"), installed.to_string()).expect("installed");
        std::fs::write(owner_plugins.join("known_marketplaces.json"), known.to_string()).expect("known");
    }

    /// docs/90 4.1 (rule 32): the home's `plugins/` is Baaz's own folder.
    /// The old whole-folder link is replaced without touching the owner's
    /// folder; the owner's plugin reaches a Baaz session as the CLI's
    /// read-only seed; a CLI's write to Baaz's `installed_plugins.json`
    /// leaves the owner's unchanged; the owner's own records that point
    /// inside Baaz's folder keep resolving; any other link there goes; and
    /// the link test fails on a `plugins` link.
    #[test]
    fn plugins_is_baazs_own_folder_and_the_owners_plugins_still_load() {
        let root = temp_root("plugins-folder");
        let owner = root.join("owner-home");
        let state = root.join("state");
        let owner_config = owner.join(".claude");
        let owner_plugins = owner_config.join("plugins");
        let home = state.join("claude-home");
        let baaz_plugins = home.join("plugins");
        seed_owner_plugins(&owner_plugins, &baaz_plugins);
        let owner_installed = std::fs::read_to_string(owner_plugins.join("installed_plugins.json")).expect("owner record");
        // The shape a home had before 4.1: one link to the owner's folder.
        std::fs::create_dir_all(&home).expect("home");
        std::os::unix::fs::symlink(&owner_plugins, &baaz_plugins).expect("old link");
        // The link test catches exactly that link.
        assert_eq!(writable_owner_links(&home, &owner_config), vec![baaz_plugins.clone()]);

        ensure_home(&owner, &state).expect("ensure");
        assert!(std::fs::symlink_metadata(&baaz_plugins).expect("meta").file_type().is_dir(), "a real folder now");
        assert!(owner_plugins.join("cache/mkt/tiny/1.0.0/skills/tiny/SKILL.md").is_file(), "the owner's folder is untouched");
        assert_eq!(writable_owner_links(&home, &owner_config), Vec::<PathBuf>::new());

        // The owner's plugin is reached: the seed names their folder, which holds it.
        let (key, seed) = plugin_seed_env(&home, &owner_config).expect("a seed");
        assert_eq!(key, PLUGIN_SEED_ENV);
        assert!(Path::new(&seed).join("cache/mkt/tiny/1.0.0/skills/tiny/SKILL.md").is_file(), "{seed}");
        assert_eq!(plugin_seed_env(&owner_config, &owner_config), None, "never the owner's own dir as its own seed");
        assert_eq!(plugin_seed_env(&home, &root.join("no-owner")), None, "no owner folder, no seed");

        // The owner's records inside Baaz's folder resolve to their files; nothing else is linked.
        for rel in ["cache/old/thing/2.0.0", "marketplaces/old"] {
            assert_eq!(std::fs::read_link(baaz_plugins.join(rel)).expect(rel), owner_plugins.join(rel));
        }
        assert!(std::fs::symlink_metadata(baaz_plugins.join("cache/mkt")).is_err(), "the owner's own install is reached by the seed, not linked");
        assert!(std::fs::symlink_metadata(root.join("escape")).is_err(), "a `..` record links nothing");

        // An install in a Baaz session writes Baaz's folder, never the owner's.
        std::fs::write(baaz_plugins.join("installed_plugins.json"), r#"{"version":2,"plugins":{"marketing@m":[]}}"#).expect("CLI write");
        std::fs::create_dir_all(baaz_plugins.join("cache/m/marketing/1.0")).expect("Baaz's own install");
        std::os::unix::fs::symlink(owner_plugins.join("cache/mkt"), baaz_plugins.join("cache/stray")).expect("a stray link");
        ensure_home(&owner, &state).expect("next spawn");
        assert_eq!(std::fs::read_to_string(owner_plugins.join("installed_plugins.json")).expect("owner"), owner_installed);
        assert!(baaz_plugins.join("cache/m/marketing/1.0").is_dir(), "Baaz's own install stays");
        assert!(std::fs::symlink_metadata(baaz_plugins.join("cache/stray")).is_err(), "a link nobody recorded goes");
        assert!(owner_plugins.join("cache/mkt/tiny/1.0.0").is_dir(), "removing it left its target alone");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// F-165: a plugin and its marketplace the person removed from their own
    /// setup leave Baaz's records too, before the next session starts; what
    /// still has its files, and a file that is not JSON, stay as they are.
    #[test]
    fn an_uninstall_in_the_owners_setup_reaches_baazs_records() {
        let root = temp_root("plugins-uninstalled");
        let (owner, state) = (root.join("owner-home"), root.join("state"));
        let owner_plugins = owner.join(".claude").join("plugins");
        let baaz_plugins = state.join("claude-home").join("plugins");
        std::fs::create_dir_all(owner_plugins.join("marketplaces/kept")).expect("owner's marketplace");
        std::fs::create_dir_all(baaz_plugins.join("cache/kept/tool/1.0.0")).expect("a plugin with its files");
        let installed = serde_json::json!({"version": 2, "plugins": {
            "gone@mkt": [{"scope": "user", "installPath": baaz_plugins.join("cache/mkt/gone/1.0.0")}],
            "tool@kept": [{"scope": "user", "installPath": baaz_plugins.join("cache/kept/tool/1.0.0")}],
        }});
        let known = serde_json::json!({
            "mkt": {"installLocation": owner_plugins.join("marketplaces/mkt")},
            "kept": {"installLocation": owner_plugins.join("marketplaces/kept")},
        });
        std::fs::write(baaz_plugins.join("installed_plugins.json"), installed.to_string()).expect("installed");
        std::fs::write(baaz_plugins.join("known_marketplaces.json"), known.to_string()).expect("known");

        ensure_home(&owner, &state).expect("spawn");
        let read = |name: &str| -> serde_json::Value {
            serde_json::from_str(&std::fs::read_to_string(baaz_plugins.join(name)).expect(name)).expect("JSON")
        };
        let names = |value: &serde_json::Value| value.as_object().expect("object").keys().cloned().collect::<Vec<_>>();
        assert_eq!(names(&read("installed_plugins.json")["plugins"]), vec!["tool@kept"]);
        assert_eq!(read("installed_plugins.json")["version"], 2);
        assert_eq!(names(&read("known_marketplaces.json")), vec!["kept"]);

        std::fs::write(baaz_plugins.join("known_marketplaces.json"), "{half a fi").expect("torn");
        ensure_home(&owner, &state).expect("next spawn");
        assert_eq!(std::fs::read_to_string(baaz_plugins.join("known_marketplaces.json")).expect("torn"), "{half a fi");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_claude_child_env_names_the_home_and_blanks_secure_storage() {
        let home = PathBuf::from("/tmp/baaz-state/claude-home");
        let env = child_env(&home);
        assert!(
            env.contains(&(
                "CLAUDE_CONFIG_DIR".to_owned(),
                "/tmp/baaz-state/claude-home".to_owned()
            )),
            "the child writes to the Baaz home: {env:?}"
        );
        assert!(
            env.contains(&("CLAUDE_SECURESTORAGE_CONFIG_DIR".to_owned(), String::new())),
            "empty, not unset — the shared Keychain item: {env:?}"
        );
    }

    #[test]
    fn session_sources_lists_only_the_registered_id() {
        let root = temp_root("sources");
        let owner = root.join("owner-home");
        let slug = owner.join(".claude").join("projects").join("-work");
        std::fs::create_dir_all(&slug).expect("slug dir");
        std::fs::write(slug.join("sess-1.jsonl"), "{}\n").expect("registered transcript");
        std::fs::create_dir_all(slug.join("sess-1")).expect("companion dir");
        std::fs::write(slug.join("other.jsonl"), "{}\n").expect("unregistered transcript");

        let mut found = session_sources(&owner, "sess-1");
        found.sort_by(|a, b| a.rel.cmp(&b.rel));
        assert_eq!(found.len(), 2, "transcript plus companion: {found:?}");
        assert!(found.iter().any(|entry| entry.rel == *"projects/-work/sess-1.jsonl" && !entry.is_dir));
        assert!(found.iter().any(|entry| entry.rel == *"projects/-work/sess-1" && entry.is_dir));
        for entry in &found {
            assert_eq!(baaz_target(&root.join("state"), &entry.rel), root.join("state").join("claude-home").join(&entry.rel));
        }
        assert!(session_sources(&owner, "other-absent").is_empty(), "absent ids list nothing");
        // The unregistered file is never attributed to the registered id.
        assert!(!found.iter().any(|entry| entry.rel.to_string_lossy().contains("other")));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_sources_refuses_ids_that_could_escape_the_tree() {
        let root = temp_root("traversal");
        let owner = root.join("owner-home");
        std::fs::create_dir_all(owner.join(".claude").join("projects")).expect("projects dir");
        for hostile in ["../x", "a/b", "..", "", "a\\b"] {
            assert!(session_sources(&owner, hostile).is_empty(), "refused: {hostile:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_claude_child_env_carries_none_of_the_scrubbed_vars() {
        // The full child env is the scrubbed parent plus the two home
        // vars: compose both halves here and assert the whole.
        let parent = [
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"),
            ("CLAUDE_CODE_SESSION_ID", "s-1"),
            ("CLAUDE_AGENT_SDK_VERSION", "1"),
            ("CLAUDE_PID", "1"),
            ("CLAUDE_EFFORT", "high"),
            ("ANTHROPIC_BASE_URL", "http://desktop:2000"),
            ("ANTHROPIC_API_KEY", "owner-key"),
            ("PATH", "/usr/bin:/bin"),
        ];
        let entrypoint = true;
        let mut full: Vec<(String, String)> = parent
            .iter()
            .filter(|(name, _)| !provider::child_env::should_scrub(name, entrypoint))
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        full.extend(child_env(Path::new("/tmp/baaz-state/claude-home")));
        for (name, _) in &full {
            assert!(
                !provider::child_env::should_scrub(name, entrypoint),
                "no scrubbed var survives: {name}"
            );
        }
        let names: Vec<&str> = full.iter().map(|(name, _)| name.as_str()).collect();
        assert!(names.contains(&"CLAUDE_CONFIG_DIR"));
        assert!(names.contains(&"CLAUDE_SECURESTORAGE_CONFIG_DIR"));
        assert!(names.contains(&"ANTHROPIC_API_KEY"), "owner auth survives");
        assert!(names.contains(&"PATH"), "PATH survives");
    }

    #[test]
    fn legacy_resume_points_at_the_owner_home_until_consent_or_a_move() {
        let root = temp_root("legacy");
        let owner = root.join("owner-home");
        let state = root.join("state");
        let slug = owner.join(".claude").join("projects").join("-work");
        std::fs::create_dir_all(&slug).expect("slug dir");
        std::fs::write(slug.join("sess-legacy.jsonl"), "{}\n").expect("owner transcript");

        // Unmoved and unconsented: the owner's home.
        assert_eq!(
            legacy_home_for(&owner, &state, "sess-legacy", false),
            Some(owner.join(".claude")),
            "an unmoved session resumes where its transcript is"
        );
        // Consent admitted: no legacy home — the lazy move owns it now.
        assert_eq!(
            legacy_home_for(&owner, &state, "sess-legacy", true),
            None,
            "after consent the Baaz home answers"
        );
        // Unknown ids never route legacy.
        assert_eq!(legacy_home_for(&owner, &state, "sess-absent", false), None);
        // A session the move already half-carried resumes under the Baaz
        // home, where its transcript is — never a split read.
        let target =
            state.join("claude-home").join("projects").join("-work").join("sess-legacy.jsonl");
        std::fs::create_dir_all(target.parent().expect("parent")).expect("target parent");
        std::fs::write(&target, "{}\n").expect("moved transcript");
        assert_eq!(
            legacy_home_for(&owner, &state, "sess-legacy", false),
            None,
            "a moved transcript resumes under the Baaz home"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_pins_are_per_session_and_clearable() {
        let id = format!(
            "sess-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        );
        assert!(!is_legacy_resume(&id));
        pin_legacy_resume(&id);
        assert!(is_legacy_resume(&id), "the pinned child resumes legacy");
        assert!(!is_legacy_resume("some-other-session"), "pins never leak across sessions");
        clear_legacy_resume(&id);
        assert!(!is_legacy_resume(&id), "a landed move clears its pin");
        // An imported session's pin may name its owner home (docs/72): a
        // fixture home is reported, a bare pin names none.
        let fixture = std::env::temp_dir().join("baaz-import-fixture-owner");
        pin_legacy_resume_at(&id, &fixture);
        assert!(is_legacy_resume(&id), "a pin at a home is a legacy resume");
        assert_eq!(legacy_owner_home(&id), Some(fixture.clone()));
        pin_legacy_resume(&id);
        assert_eq!(legacy_owner_home(&id), None, "a bare pin names the real HOME");
        if let Some(real) = std::env::var_os("HOME").map(PathBuf::from) {
            pin_legacy_resume_at(&id, &real);
            assert_eq!(legacy_owner_home(&id), None, "a pin at the real HOME changes nothing");
        }
        pin_legacy_resume(&id);
        clear_legacy_resumes();
        assert!(!is_legacy_resume(&id), "consent clears every pin");
    }

    /// The CLI's spelling, from folder names in the owner's
    /// `~/.claude/projects` (listed read-only, 25 Nov 2026).
    #[test]
    fn the_slug_matches_the_clis_folder_names() {
        for (path, folder) in [
            ("/Users/me/Projects/harness", "-Users-latekaapi-Projects-harness"),
            ("/Users/me/Projects/sample1-v2", "-Users-latekaapi-Projects-sample1-v2"),
            (
                "/Users/me/Projects/sample2/.claude/worktrees/agitated-mirzakhani-535f89",
                "-Users-latekaapi-Projects-sample2--claude-worktrees-agitated-mirzakhani-535f89",
            ),
            (
                "/Users/me/Library/Application Support/Claude/scratch-workspaces/x",
                "-Users-latekaapi-Library-Application-Support-Claude-scratch-workspaces-x",
            ),
        ] {
            assert_eq!(project_slug(Path::new(path)), folder);
        }
    }

    /// This repo's slug is a folder the CLI made, when the machine running
    /// the test has one (a read-only listing; skipped elsewhere).
    #[test]
    fn this_repos_slug_is_a_real_cli_folder_when_present() {
        let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else { return };
        let projects = home.join(".claude").join("projects");
        let Ok(listing) = std::fs::read_dir(&projects) else { return };
        let names: Vec<String> = listing.flatten().map(|entry| entry.file_name().to_string_lossy().into_owned()).collect();
        let repo = project_root(Path::new(env!("CARGO_MANIFEST_DIR")));
        let slug = project_slug(&repo);
        if names.iter().any(|name| name.starts_with(&project_slug(&home))) && repo.ends_with("harness") {
            assert!(names.contains(&slug), "{slug} is one of the CLI's folders");
        }
    }

    #[test]
    fn root_subfolder_worktree_and_plain_folder_map_to_one_slug_each() {
        let root = temp_root("slug");
        let main = root.join("repo");
        std::fs::create_dir_all(main.join(".git").join("worktrees").join("wt1")).expect("main .git");
        std::fs::create_dir_all(main.join("src").join("deep")).expect("subfolder");
        std::fs::write(main.join(".git").join("worktrees").join("wt1").join("commondir"), "../..\n").expect("commondir");
        let worktree = root.join("worktrees").join("wt1");
        std::fs::create_dir_all(worktree.join("sub")).expect("worktree");
        std::fs::write(worktree.join(".git"), format!("gitdir: {}\n", main.join(".git/worktrees/wt1").display())).expect(".git file");
        let plain = root.join("plain").join("inner");
        std::fs::create_dir_all(&plain).expect("plain");
        let main = std::fs::canonicalize(&main).expect("canonical main");

        let owner = Path::new("/Users/o/.claude");
        let expect = owner.join("projects").join(project_slug(&main)).join("memory");
        assert_eq!(memory_dir(&main, owner, None), expect, "repo root");
        assert_eq!(memory_dir(&main.join("src/deep"), owner, None), expect, "subfolder");
        assert_eq!(memory_dir(&worktree, owner, None), expect, "a worktree maps to its main repo");
        assert_eq!(memory_dir(&worktree.join("sub"), owner, None), expect, "a worktree's subfolder too");
        assert_eq!(
            memory_dir(&plain, owner, None),
            owner.join("projects").join(project_slug(&plain)).join("memory"),
            "a folder outside git is its own"
        );
        // Redirected state (rule 25): inside the state dir, never ~/.claude.
        let state = Path::new("/tmp/baaz-check-state");
        let redirected = memory_dir(&worktree, owner, Some(state));
        assert_eq!(redirected, state.join("claude-memory").join(project_slug(&main)));
        assert!(!redirected.starts_with(owner));
        let _ = std::fs::remove_dir_all(&root);
    }
}

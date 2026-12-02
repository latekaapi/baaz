//! Baaz's own Codex home: `CODEX_HOME` for every app-server child.
//!
//! Baaz's app-server threads (`source=vscode`) are listed by Codex for Mac,
//! which enumerates its own `~/.codex` with no originator filter. Children
//! now run with `CODEX_HOME=<state dir>/codex-home`, so sessions, the state
//! db and logs all live under Baaz's own state dir.
//!
//! The home holds a copy of the owner's `config.toml`, symlinks to their
//! `auth.json` and `AGENTS.md`, a `skills/` folder of one link per skill
//! (the owner's `~/.codex/skills`, the shared `~/.agents/skills` and the
//! owner's `~/.claude/skills`), and
//! its own `plugins/`: config, login and skills keep working, while the
//! session stores stay private. Nothing linked here is a file Codex writes
//! (docs/90 4.2, rule 32): a skill or plugin install in a Baaz session lands
//! in Baaz's folders. `plugins/` starts empty and Codex fills it itself —
//! probed on 0.172.0 (docs/90-evidence/4.2), an empty folder lists the same
//! installed plugins as one linked to the owner's: local marketplaces are
//! installed into it from their source, remote ones come with the account. `config.toml` is a copy,
//! not a link (docs/90 1.0, rule 32), re-made from the owner's file at every
//! spawn: Codex writes its config itself (a project's `trust_level`, a
//! plugin marketplace), and through a link that write landed in the owner's
//! `~/.codex`. The project-trust tables Codex wrote into the copy are kept
//! across re-copies ([`merge_config`]); Baaz's own settings ride `-c`.
//! `auth.json` holds a rotating refresh
//! token, so a copy would fork the rotation and log the owner out — it is
//! a symlink, re-checked before each spawn (codex may rewrite it in place
//! by temp-file-plus-rename, quietly replacing the link with a private
//! copy). The `*.sqlite` files are never linked: two processes reaching
//! one db through a link and a real path can corrupt it (the `-wal` and
//! `-shm` sit beside the opened path).

use std::path::{Path, PathBuf};

/// The Baaz-owned Codex home's name under the state dir.
pub const HOME_DIR_NAME: &str = "codex-home";

/// Owner entries symlinked into the Baaz home when they exist. Notably no
/// `*.sqlite`: those stay private to each home (see the module docs).
/// `AGENTS.md` is the owner's global instructions file (docs/85 10.2): linked
/// when they have one, so a Baaz session reads what the terminal's `codex`
/// reads.
/// Not `skills` (one link per skill, [`skill_sources`]) and not `plugins`
/// (Baaz's own folder): Codex writes both (docs/90 4.2).
pub const LINKED_ENTRIES: &[&str] = &["auth.json", "AGENTS.md"];

/// The home's own plugin folder (docs/90 4.2): a real folder, never a link.
pub const PLUGINS_DIR: &str = "plugins";

/// Baaz's own execpolicy file in the home (docs/90 4.3): `rules/baaz.rules`,
/// beside the `default.rules` Codex writes an accepted amendment to.
pub const GUARD_RULES: &str = "rules/baaz.rules";

/// The command prefixes Baaz refuses a Codex agent (docs/90 4.3): the one
/// list every provider and Baaz's terminal tools refuse
/// ([`provider::shell_guard::OWNER_CONFIG_PREFIXES`], docs/90 4.10), as
/// execpolicy token prefixes. Each is one `prefix_rule`; an inner list is a
/// set of alternatives for that token.
pub const GUARD_PREFIXES: &[&[&[&str]]] = provider::shell_guard::OWNER_CONFIG_PREFIXES;

/// The text of [`GUARD_RULES`]: one `forbidden` `prefix_rule` per
/// [`GUARD_PREFIXES`] entry, justified with the refusal every provider
/// gives ([`provider::shell_guard::OWNER_CONFIG_REFUSAL`]). Probed on codex-cli
/// 0.172.0 (docs/90-evidence/4.3): a `forbidden` rule in the home's
/// `rules/` refuses the command with no approval asked in Full access
/// (`never` + `danger-full-access`) and in Ask, inside a `cd … &&` chain
/// and by absolute path too, and the agent is handed the justification.
pub fn guard_rules() -> String {
    let quote = |text: &str| format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""));
    let mut text = String::from("# Written by Baaz at every Codex spawn (docs/90 4.3); edits here are replaced.\n");
    for prefix in GUARD_PREFIXES {
        let tokens: Vec<String> = prefix
            .iter()
            .map(|choices| match choices {
                [one] => quote(one),
                many => format!("[{}]", many.iter().map(|choice| quote(choice)).collect::<Vec<_>>().join(", ")),
            })
            .collect();
        text.push_str(&format!(
            "prefix_rule(pattern=[{}], decision=\"forbidden\", justification={})\n",
            tokens.join(", "),
            quote(provider::shell_guard::OWNER_CONFIG_REFUSAL)
        ));
    }
    text
}

/// Keep [`GUARD_RULES`] as [`guard_rules`] says: written when absent or
/// different (a link there is replaced, never its target), left alone
/// when equal.
fn ensure_guard_rules(home: &Path) -> std::io::Result<()> {
    let path = home.join(GUARD_RULES);
    let want = guard_rules();
    let is_link = std::fs::symlink_metadata(&path).is_ok_and(|meta| meta.file_type().is_symlink());
    if !is_link && std::fs::read_to_string(&path).is_ok_and(|text| text == want) {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if is_link {
        std::fs::remove_file(&path)?;
    }
    provider::child_env::write_private_atomic(&path, want.as_bytes())
}

/// The skill folders whose skills the home's `skills/` links one by one,
/// first wins on a name two hold: the owner's own Codex skills, then the
/// shared `~/.agents/skills` (which Codex also reads itself; it lists a
/// skill reached both ways once, by its real path — probed 1 Dec 2026),
/// then the owner's Claude Code skills, so every skill of the person's
/// reaches Codex with no Share control (docs/90 4.5; the same link the
/// probe listed). Codex's own `.system` skills hold no top-level
/// `SKILL.md` and are never linked: Codex writes them into the home's
/// folder itself.
pub fn skill_sources(owner_home: &Path) -> Vec<PathBuf> {
    vec![owner_home_dir(owner_home).join("skills"), owner_home.join(".agents").join("skills"), owner_home.join(".claude").join("skills")]
}

/// Owner files the Baaz home holds as its own copy (docs/90 1.0).
pub const COPIED_ENTRIES: &[&str] = &["config.toml"];

/// The home's `config.toml`: the owner's text as it is, then every
/// `[projects."<path>"]` table the previous copy held that the owner's
/// text does not — the trust Codex itself recorded for a Baaz session's
/// folder (seen 30 Nov 2026: codex-cli 0.172.0 writes one per new folder),
/// kept so it is not asked for again. Nothing is kept when the owner's
/// file defines `projects` some other way (a `projects = …` line), where
/// an added table would not parse.
pub fn merge_config(owner: &str, previous: Option<&str>) -> String {
    let Some(previous) = previous else { return owner.to_owned() };
    let headers: std::collections::HashSet<&str> = owner.lines().map(str::trim).filter(|line| line.starts_with('[')).collect();
    if owner.lines().any(|line| line.trim_start().strip_prefix("projects").is_some_and(|rest| rest.trim_start().starts_with('='))) {
        return owner.to_owned();
    }
    let mut kept = String::new();
    let mut taking = false;
    for line in previous.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            taking = trimmed.starts_with("[projects.") && !trimmed.starts_with("[[") && !headers.contains(trimmed);
            if taking {
                kept.push('\n');
            }
        }
        if taking {
            kept.push_str(line);
            kept.push('\n');
        }
    }
    if kept.is_empty() {
        return owner.to_owned();
    }
    let mut merged = owner.to_owned();
    if !merged.is_empty() && !merged.ends_with('\n') {
        merged.push('\n');
    }
    merged.push_str(&kept);
    merged
}

/// The auth file: the one entry whose link is re-checked before each
/// spawn, because its token rotates.
pub const AUTH_FILE_NAME: &str = "auth.json";

/// `<state_dir>/codex-home`.
pub fn home_dir(state_dir: &Path) -> PathBuf {
    state_dir.join(HOME_DIR_NAME)
}

/// The default Baaz-owned home for this run: under
/// [`provider::child_env::state_dir`], so `BAAZ_STATE_DIR` redirects it.
/// Env-only: creates nothing.
pub fn default_home() -> PathBuf {
    home_dir(&provider::child_env::state_dir())
}

/// The owner's Codex root: `~/.codex` under `owner_home`.
pub fn owner_home_dir(owner_home: &Path) -> PathBuf {
    owner_home.join(".codex")
}

/// Ensure the Baaz home exists with its owner entries: creates
/// `<state_dir>/codex-home`, links every [`LINKED_ENTRIES`] entry whose
/// source exists in the owner's `~/.codex` and whose target is absent,
/// re-makes the [`COPIED_ENTRIES`] copies ([`merge_config`]), keeps
/// `skills/` a folder of per-skill links ([`skill_sources`]) and `plugins/`
/// Baaz's own folder (an old whole-folder link to the owner's is removed —
/// the link only, never what it points at), and writes Baaz's install
/// refusal ([`GUARD_RULES`]). Never
/// overwrites a real file of a linked entry, never writes inside the
/// owner's home. Returns the home path.
///
/// The per-spawn [`relink_auth`] check is separate: this only ever fills
/// in what is absent, so a rotated `auth.json` copy is left alone here
/// and repaired there, where the intent is explicit.
pub fn ensure_home(owner_home: &Path, state_dir: &Path) -> std::io::Result<PathBuf> {
    let home = home_dir(state_dir);
    let owner_root = owner_home_dir(owner_home);
    provider::child_env::ensure_linked_dir(&home, &owner_root, LINKED_ENTRIES)?;
    for name in COPIED_ENTRIES {
        provider::child_env::ensure_copied_file(&home, &owner_root, name, &merge_config)?;
    }
    provider::child_env::ensure_skill_links(&home.join("skills"), &skill_sources(owner_home))?;
    let plugins = home.join(PLUGINS_DIR);
    if std::fs::symlink_metadata(&plugins).is_ok_and(|meta| meta.file_type().is_symlink()) {
        std::fs::remove_file(&plugins)?;
    }
    std::fs::create_dir_all(&plugins)?;
    ensure_guard_rules(&home)?;
    Ok(home)
}

/// Re-check the `auth.json` link before a spawn: when the owner's
/// `auth.json` exists and the Baaz home's copy is absent, link it; when
/// the Baaz copy exists but is no longer a symlink, see
/// [`relink_auth_at`]. An existing symlink — even one pointing elsewhere
/// — is left alone. No owner `auth.json`, no work.
pub fn relink_auth(owner_home: &Path, state_dir: &Path) -> std::io::Result<()> {
    relink_auth_at(&owner_home_dir(owner_home).join(AUTH_FILE_NAME), &home_dir(state_dir))
}

/// Whether the Baaz home's real `auth.json` is newer than the owner's: a
/// token Codex rotated into the Baaz home after the owner's last write.
/// `false` on any metadata error — the move-aside path below preserves
/// both files, so doubt relinks rather than keeps.
fn baaz_auth_is_newer(owner_auth: &Path, dst: &Path) -> bool {
    let (Ok(owner_meta), Ok(dst_meta)) =
        (std::fs::metadata(owner_auth), std::fs::metadata(dst))
    else {
        return false;
    };
    let (Ok(owner_mtime), Ok(dst_mtime)) = (owner_meta.modified(), dst_meta.modified()) else {
        return false;
    };
    dst_mtime > owner_mtime
}

/// The aside name for a real `auth.json` the relink moves out of the way:
/// `auth.json.replaced-<unix secs>`, with a counter when the second ticks
/// collide. The token survives beside the new link, never deleted.
fn replaced_name(dst: &Path) -> PathBuf {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|elapsed| elapsed.as_secs())
        .unwrap_or(0);
    let base = format!("{AUTH_FILE_NAME}.replaced-{secs}");
    let mut candidate = dst.with_file_name(&base);
    let mut attempt = 1u32;
    while std::fs::symlink_metadata(&candidate).is_ok() {
        attempt += 1;
        candidate = dst.with_file_name(format!("{base}-{attempt}"));
    }
    candidate
}

/// Link `owner_auth` at `dst`, creating the home dir first. Unix-only:
/// provider homes need symlinks.
#[cfg(unix)]
fn link_owner_auth(owner_auth: &Path, home: &Path, dst: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(home)?;
    std::os::unix::fs::symlink(owner_auth, dst)
}

/// The re-check behind [`relink_auth`], against explicit paths so tests
/// drive it with temp dirs.
///
/// Never deletes a token: when the Baaz copy exists as a real file (Codex
/// replaced the link by rename on a token rotation), a copy NEWER than the
/// owner's is left in place — Baaz keeps using it — and logged once,
/// while an older-or-equal copy is renamed aside to
/// `auth.json.replaced-<unix>` and the link is restored. Either way both
/// tokens survive on disk.
fn relink_auth_at(owner_auth: &Path, home: &Path) -> std::io::Result<()> {
    if std::fs::symlink_metadata(owner_auth).is_err() {
        return Ok(());
    }
    let dst = home.join(AUTH_FILE_NAME);
    match std::fs::symlink_metadata(&dst) {
        Err(_) => {
            #[cfg(unix)]
            link_owner_auth(owner_auth, home, &dst)?;
            #[cfg(not(unix))]
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "provider homes need symlinks",
            ));
        }
        Ok(meta) if meta.file_type().is_symlink() => {}
        Ok(_) => {
            if baaz_auth_is_newer(owner_auth, &dst) {
                static KEEP_LOGGED: std::sync::Once = std::sync::Once::new();
                KEEP_LOGGED.call_once(|| {
                    eprintln!(
                        "baaz: keeping newer Baaz Codex auth at {}; the owner's token stays for the next rotation",
                        dst.display()
                    );
                });
                return Ok(());
            }
            let aside = replaced_name(&dst);
            std::fs::rename(&dst, &aside)?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(owner_auth, &dst)?;
            #[cfg(not(unix))]
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "provider homes need symlinks",
            ));
        }
    }
    Ok(())
}

/// One owner-side file the sessions migration (B4M) may move: its
/// absolute source plus its path relative to the Codex home. The target
/// keeps the same relative path under the Baaz home, so a moved rollout
/// resumes where the app-server expects it. Never a sqlite file: only
/// `sessions/` rollouts are ever listed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSource {
    /// Absolute owner-side path (`~/.codex/sessions/…`).
    pub source: PathBuf,
    /// Path relative to the Codex home (`sessions/YYYY/MM/DD/…`).
    pub rel: PathBuf,
}

/// Whether `session_id` is safe to match against file names: thread ids
/// are server-minted, and anything carrying a separator is refused rather
/// than walked — a hostile or corrupt id must never escape the sessions
/// tree.
fn id_is_safe(session_id: &str) -> bool {
    !session_id.is_empty()
        && !session_id.contains('/')
        && !session_id.contains('\\')
        && session_id != "."
        && session_id != ".."
}

/// Collect the rollout files whose name carries `session_id` under `dir`,
/// recursing into date directories. The rollout name ends in
/// `-<thread-id>.jsonl`, so the match keeps that `-` boundary: without it
/// an id that is a tail of another (`hread-1` of `thread-1`) would claim a
/// rollout that is not its own.
fn collect_rollouts(dir: &Path, session_id: &str, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let suffix = format!("-{session_id}.jsonl");
    for entry in entries.flatten() {
        let path = entry.path();
        if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            collect_rollouts(&path, session_id, out);
        } else if path
            .file_name()
            .is_some_and(|name| name.to_string_lossy().ends_with(suffix.as_str()))
        {
            out.push(path);
        }
    }
}

/// The owner-side Codex rollouts for one registered thread id: every
/// `sessions/**` file whose name ends in `-<id>.jsonl`. Unregistered
/// rollouts are never listed: only this id is matched. The owner's
/// `state_5.sqlite` is never touched — Baaz moves files, never the index.
/// Pure reads; creates nothing.
pub fn session_sources(owner_home: &Path, session_id: &str) -> Vec<SessionSource> {
    if !id_is_safe(session_id) {
        return Vec::new();
    }
    let root = owner_home_dir(owner_home);
    let sessions = root.join("sessions");
    let mut files = Vec::new();
    collect_rollouts(&sessions, session_id, &mut files);
    files
        .into_iter()
        .filter_map(|source| {
            let rel = source.strip_prefix(&root).ok()?.to_path_buf();
            Some(SessionSource { source, rel })
        })
        .filter(|entry| {
            std::fs::symlink_metadata(&entry.source).is_ok_and(|meta| meta.file_type().is_file())
        })
        .collect()
}

/// The Baaz-home target for a [`SessionSource`] relative path: the same
/// relative path under `<state_dir>/codex-home`.
pub fn baaz_target(state_dir: &Path, rel: &Path) -> PathBuf {
    home_dir(state_dir).join(rel)
}

/// The child environment addition for an app-server child rooted at
/// `home`: `CODEX_HOME` naming the Baaz home. Applied on top of the
/// [`provider::child_env`] scrub — never instead of it.
pub fn child_env(home: &Path) -> Vec<(String, String)> {
    vec![("CODEX_HOME".to_owned(), home.to_string_lossy().into_owned())]
}

// ---------------------------------------------------------- legacy resume

/// Threads pinned to resume from the owner's home instead of the Baaz
/// home: one entry per pre-consent resume the host admitted. The
/// [`RunningChild`](crate::child::RunningChild) session spawn already
/// reads the owner's home when its env carries no `CODEX_HOME` (see its
/// owner-home spawn), so a pin only has to withhold the override — the
/// scrub still applies. Level-triggered, not one-shot, so the host
/// clears each entry when the consented lazy move lands it (and all of
/// them when consent itself lands).
///
/// Each pin may carry the owner home it resumes from (P7 import:
/// [`pin_legacy_resume_at`]); a bare pin means the real `HOME`.
#[allow(clippy::type_complexity)]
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
/// move lands the thread's rollouts under the Baaz home.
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

/// Whether `session_id` should resume from the owner's home: its
/// rollouts still live only there (owner-side sources exist, no
/// Baaz-side target does — a thread the move already half-carried
/// resumes where its rollout is, under the Baaz home) and `consented`
/// is false. Pure over explicit dirs; the host passes its own consent
/// read, so this stays testable with temp dirs.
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
    Some(owner_home_dir(owner_home))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> PathBuf {
        let root = std::env::temp_dir().join(format!(
            "provider-codex-home-{name}-{}-{}",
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

    fn seed_owner(owner: &Path) {
        let codex = owner.join(".codex");
        std::fs::create_dir_all(codex.join("skills")).expect("owner skills");
        std::fs::create_dir_all(codex.join("plugins")).expect("owner plugins");
        std::fs::write(codex.join("config.toml"), "model = \"x\"\n").expect("owner config");
        std::fs::write(codex.join("auth.json"), "{\"token\":\"t\"}").expect("owner auth");
        std::fs::write(codex.join("AGENTS.md"), "Global rules.\n").expect("owner AGENTS.md");
        // A sqlite db the home must never link.
        std::fs::write(codex.join("state_5.sqlite"), "db").expect("owner db");
        std::fs::write(codex.join("state_5.sqlite-wal"), "wal").expect("owner wal");
    }

    #[test]
    fn the_home_lives_under_the_given_state_dir() {
        let state = PathBuf::from("/tmp/baaz-state");
        assert_eq!(home_dir(&state), PathBuf::from("/tmp/baaz-state/codex-home"));
    }

    #[test]
    fn links_reach_the_owner_files_and_never_the_sqlite_files() {
        let root = temp_root("links");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(&owner).expect("owner home");
        seed_owner(&owner);

        let home = ensure_home(&owner, &state).expect("ensure");
        assert_eq!(home, state.join("codex-home"));
        for name in LINKED_ENTRIES {
            let dst = home.join(name);
            assert!(
                std::fs::symlink_metadata(&dst).expect("linked").file_type().is_symlink(),
                "{name} is a link, not a copy"
            );
        }
        assert_eq!(
            std::fs::read_to_string(home.join("auth.json")).expect("reads through"),
            "{\"token\":\"t\"}"
        );
        // docs/85 10.2: the owner's global AGENTS.md reads through too.
        assert_eq!(std::fs::read_to_string(home.join("AGENTS.md")).expect("reads through"), "Global rules.\n");
        for name in ["state_5.sqlite", "state_5.sqlite-wal", "state_5.sqlite-shm", "sessions"] {
            assert!(
                std::fs::symlink_metadata(home.join(name)).is_err(),
                "never linked: {name}"
            );
        }
        // The owner's tree gained nothing.
        assert!(
            std::fs::symlink_metadata(owner.join(".codex").join("sessions")).is_err(),
            "nothing is written inside the owner's home"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Rule 32's link test for this home: every link (not following one)
    /// that resolves to something Codex writes in the owner's `~/.codex` —
    /// `config.toml`, or the `plugins` or `skills` folder itself.
    fn writable_owner_links(home: &Path, owner_codex: &Path) -> Vec<PathBuf> {
        let writable: Vec<PathBuf> =
            ["config.toml", "plugins", "skills"].iter().filter_map(|rel| std::fs::canonicalize(owner_codex.join(rel)).ok()).collect();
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
        found.sort();
        found
    }

    /// docs/90 4.2 (rule 32): with a fixture `~/.codex`, the home links
    /// nothing Codex writes — no `config.toml` or `plugins` link (an old one
    /// is replaced, its target untouched); `skills/` is Baaz's folder with
    /// one resolving link per skill of `~/.codex/skills`,
    /// `~/.agents/skills` and `~/.claude/skills` (Codex's `.system` left to
    /// Codex); a skill
    /// installed in the home stays out of the owner's; the copy keeps every
    /// key of the owner's config.
    #[test]
    fn the_home_links_nothing_codex_writes_and_every_skill_resolves() {
        let root = temp_root("no-writable-links");
        let owner = root.join("owner-home");
        let state = root.join("state");
        let codex = owner.join(".codex");
        seed_owner(&owner);
        let config = "model = \"gpt-x\"\n\n[features]\nmemories = true\n\n[mcp_servers.node]\ncommand = \"node\"\n\n[marketplaces.m]\nsource = \"a/b\"\n\n[plugins.\"p@m\"]\nenabled = true\n";
        std::fs::write(codex.join("config.toml"), config).expect("owner config");
        for (folder, name) in [(codex.join("skills"), "own"), (owner.join(".agents/skills"), "shared"), (owner.join(".agents/skills"), "own"), (owner.join(".claude/skills"), "claude-only"), (owner.join(".claude/skills"), "shared")] {
            std::fs::create_dir_all(folder.join(name)).expect("skill dir");
            std::fs::write(folder.join(name).join("SKILL.md"), format!("---\nname: {name}\n---\n")).expect("skill");
        }
        std::fs::create_dir_all(codex.join("skills/.system/imagegen")).expect("system skills");
        std::fs::create_dir_all(codex.join("plugins/cache/m/p/1.0")).expect("owner plugin");
        // The shape a home had before 4.2: whole-folder links.
        let home = state.join("codex-home");
        std::fs::create_dir_all(&home).expect("home");
        std::os::unix::fs::symlink(codex.join("skills"), home.join("skills")).expect("old skills link");
        std::os::unix::fs::symlink(codex.join("plugins"), home.join("plugins")).expect("old plugins link");
        assert_eq!(writable_owner_links(&home, &codex), vec![home.join("plugins"), home.join("skills")], "the test sees the old links");

        ensure_home(&owner, &state).expect("ensure");
        assert_eq!(writable_owner_links(&home, &codex), Vec::<PathBuf>::new());
        for name in ["skills", "plugins"] {
            assert!(std::fs::symlink_metadata(home.join(name)).expect(name).file_type().is_dir(), "{name} is a real folder");
        }
        assert!(codex.join("plugins/cache/m/p/1.0").is_dir() && codex.join("skills/own/SKILL.md").is_file(), "targets untouched");
        assert_eq!(std::fs::read_link(home.join("skills/own")).expect("own"), codex.join("skills/own"), "~/.codex/skills wins a shared name");
        assert_eq!(std::fs::read_link(home.join("skills/shared")).expect("shared"), owner.join(".agents/skills/shared"), "~/.agents/skills wins over ~/.claude/skills");
        // docs/90 4.5: a skill only in ~/.claude/skills is Codex's too.
        assert_eq!(std::fs::read_link(home.join("skills/claude-only")).expect("claude-only"), owner.join(".claude/skills/claude-only"));
        for name in ["own", "shared", "claude-only"] {
            assert!(home.join("skills").join(name).join("SKILL.md").is_file(), "{name} resolves");
        }
        assert!(std::fs::symlink_metadata(home.join("skills/.system")).is_err(), "Codex writes its own .system");
        // A skill Codex installs lands in Baaz's folder and survives the next spawn.
        std::fs::create_dir_all(home.join("skills/installed")).expect("an install");
        ensure_home(&owner, &state).expect("next spawn");
        assert!(home.join("skills/installed").is_dir());
        assert!(std::fs::symlink_metadata(codex.join("skills/installed")).is_err(), "not in the owner's skills");
        assert_eq!(std::fs::read_to_string(home.join("config.toml")).expect("copy"), config, "every key of the owner's file");
        assert!(!std::fs::symlink_metadata(home.join("config.toml")).expect("copy").file_type().is_symlink());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Whether `command` (split on spaces) starts with one of
    /// [`GUARD_PREFIXES`], the way execpolicy matches a prefix rule.
    fn guarded(command: &str) -> bool {
        let tokens: Vec<&str> = command.split_whitespace().collect();
        GUARD_PREFIXES.iter().any(|prefix| {
            prefix.len() <= tokens.len() && prefix.iter().zip(&tokens).all(|(choices, token)| choices.contains(token))
        })
    }

    /// docs/90 4.3: every Codex spawn's home holds Baaz's refusal of CLI
    /// plugin and MCP installs as `forbidden` execpolicy rules — the
    /// commands the probe saw refused are covered, reads like `codex mcp
    /// list` are not — with the one refusal wording; an edit or a link
    /// there is replaced at the next spawn.
    #[test]
    fn the_home_refuses_cli_plugin_and_mcp_installs() {
        for command in ["codex plugin marketplace add a/b", "codex plugin add x@y", "codex plugins list", "codex mcp add probe -- echo",
            "claude plugin install x", "claude plugins list", "claude mcp add s node", "claude mcp add-json s {}"] {
            assert!(guarded(command), "refused: {command}");
        }
        for command in ["codex mcp list", "claude mcp list", "echo claude plugin", "codex exec hi", "npm --version"] {
            assert!(!guarded(command), "allowed: {command}");
        }
        let root = temp_root("guard-rules");
        let owner = root.join("owner-home");
        let state = root.join("state");
        seed_owner(&owner);
        let home = ensure_home(&owner, &state).expect("ensure");
        let path = home.join(GUARD_RULES);
        let text = std::fs::read_to_string(&path).expect("rules written");
        assert_eq!(text, guard_rules());
        assert_eq!(text.matches("decision=\"forbidden\"").count(), GUARD_PREFIXES.len(), "{text}");
        assert!(text.contains("prefix_rule(pattern=[\"codex\", [\"plugin\", \"plugins\"]]"), "{text}");
        assert!(text.contains("prefix_rule(pattern=[\"codex\", \"mcp\", \"add\"]"), "{text}");
        assert!(text.contains(provider::shell_guard::OWNER_CONFIG_REFUSAL), "one wording on every provider");
        std::fs::write(&path, "prefix_rule(pattern=[\"x\"], decision=\"allow\")\n").expect("an edit");
        ensure_home(&owner, &state).expect("next spawn");
        assert_eq!(std::fs::read_to_string(&path).expect("rules"), guard_rules(), "restored");
        assert!(std::fs::symlink_metadata(owner.join(".codex/rules")).is_err(), "nothing written in the owner's home");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// docs/90 12.8: the rules stand where, and as, Codex was seen to read
    /// them. Both sides of this come from the 4.3 probe, not from the code
    /// above: codex-cli 0.172 run on a home whose `rules/baaz.rules` was the
    /// recorded file refused the installs. That a newer Codex still reads
    /// that folder rests on running the probe again
    /// (docs/90-evidence/4.3/codex_guard_probe.py); no test can tell.
    #[test]
    fn the_rules_are_where_and_as_the_probed_codex_read_them() {
        let probed = include_str!("../../../docs/90-evidence/4.3/baaz.rules");
        let root = temp_root("guard-rules-probed");
        let owner = root.join("owner-home");
        seed_owner(&owner);
        let home = ensure_home(&owner, &root.join("state")).expect("ensure");
        let text = std::fs::read_to_string(home.join("rules").join("baaz.rules")).expect("in the home's rules folder");
        // The rule itself; its wording to the agent may change.
        let rule = |line: &str| line.split(", justification=").next().unwrap_or_default().to_owned();
        let probed: Vec<String> = probed.lines().filter(|line| line.starts_with("prefix_rule(")).map(rule).collect();
        assert_eq!(probed.len(), 4, "the recorded file");
        let written: Vec<String> = text.lines().map(rule).collect();
        for line in &probed {
            assert!(written.contains(line), "Codex was seen refusing by {line}; the home has {written:#?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn link_creation_is_idempotent_and_never_overwrites_a_real_file() {
        let root = temp_root("idempotent");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(&owner).expect("owner home");
        seed_owner(&owner);

        ensure_home(&owner, &state).expect("first ensure");
        ensure_home(&owner, &state).expect("second ensure is a no-op");
        let home = state.join("codex-home");
        assert!(std::fs::symlink_metadata(home.join("AGENTS.md")).expect("meta").file_type().is_symlink());

        // A real file in the way of a link survives re-ensures.
        std::fs::remove_file(home.join("AGENTS.md")).expect("unlink");
        std::fs::write(home.join("AGENTS.md"), "mine").expect("a real file in the way");
        ensure_home(&owner, &state).expect("re-ensure");
        assert_eq!(std::fs::read_to_string(home.join("AGENTS.md")).expect("reads"), "mine", "a real file is never overwritten");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// docs/90 1.0 (rule 32): `config.toml` is a copy carrying the whole of
    /// the owner's file; an old link is replaced; Codex's own write lands
    /// in the copy, never the owner's file, and the trust it recorded
    /// survives the next spawn's re-copy; no link points at it.
    #[test]
    fn config_toml_is_a_copy_and_keeps_the_trust_codex_wrote() {
        let root = temp_root("config-copy");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(&owner).expect("owner home");
        seed_owner(&owner);
        let owner_config = owner.join(".codex").join("config.toml");
        let text = "model = \"gpt\"\n\n[mcp_servers.docs]\ncommand = \"docs-mcp\"\n\n[marketplaces.m]\nsource = \"x/y\"\n\n[memories]\nenabled = true\n\n[projects.\"/owner/repo\"]\ntrust_level = \"trusted\"\n";
        std::fs::write(&owner_config, text).expect("owner config");
        let home = state.join("codex-home");
        std::fs::create_dir_all(&home).expect("home");
        std::os::unix::fs::symlink(&owner_config, home.join("config.toml")).expect("old link");

        ensure_home(&owner, &state).expect("ensure");
        let copy = home.join("config.toml");
        assert!(std::fs::symlink_metadata(&copy).expect("meta").file_type().is_file(), "not a link");
        assert_eq!(std::fs::read_to_string(&copy).expect("copy"), text, "the whole owner file");

        // Codex records trust for a Baaz folder, and an agent adds a marketplace.
        let written = format!("{text}\n[projects.\"/Users/me/BaazAT/tally\"]\ntrust_level = \"trusted\"\n\n[marketplaces.examplepack]\nsource = \"a/b\"\n");
        std::fs::write(&copy, &written).expect("codex writes its home");
        assert_eq!(std::fs::read_to_string(&owner_config).expect("owner"), text, "the owner's file is unchanged");

        ensure_home(&owner, &state).expect("next spawn");
        let again = std::fs::read_to_string(&copy).expect("copy");
        assert!(again.starts_with(text), "the owner's text first, as it is");
        assert!(again.contains("[projects.\"/Users/me/BaazAT/tally\"]\ntrust_level = \"trusted\""), "Codex's trust is kept");
        assert!(!again.contains("examplepack"), "anything else Codex or an agent wrote is not");
        assert_eq!(again.matches("[projects.\"/owner/repo\"]").count(), 1, "the owner's own table is not doubled");
        for entry in std::fs::read_dir(&home).expect("home").filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            assert!(!(is_link && COPIED_ENTRIES.contains(&name.as_str())), "{name} must not be a link");
        }
        // A third spawn changes nothing.
        ensure_home(&owner, &state).expect("third spawn");
        assert_eq!(std::fs::read_to_string(&copy).expect("copy"), again, "stable");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn merge_keeps_nothing_when_the_owner_defines_projects_inline() {
        let owner = "projects = { \"/a\" = { trust_level = \"trusted\" } }\n";
        let previous = "[projects.\"/b\"]\ntrust_level = \"trusted\"\n";
        assert_eq!(merge_config(owner, Some(previous)), owner);
        assert_eq!(merge_config("model = \"x\"", None), "model = \"x\"");
    }

    #[test]
    fn the_auth_recheck_links_when_absent_and_leaves_links_alone() {
        let root = temp_root("relink");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(&owner).expect("owner home");
        seed_owner(&owner);

        // Absent: linked.
        relink_auth(&owner, &state).expect("relink creates");
        let dst = state.join("codex-home").join("auth.json");
        assert!(std::fs::symlink_metadata(&dst).expect("meta").file_type().is_symlink());

        // Still a link: untouched (even the target is not second-guessed).
        relink_auth(&owner, &state).expect("relink keeps");
        assert!(std::fs::symlink_metadata(&dst).expect("meta").file_type().is_symlink());

        // No owner auth: no work, no error.
        std::fs::remove_file(owner.join(".codex").join("auth.json")).expect("owner signed out");
        std::fs::remove_file(&dst).expect("unlink");
        relink_auth(&owner, &state).expect("no owner auth is fine");
        assert!(std::fs::symlink_metadata(&dst).is_err(), "nothing planted without a source");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Rewrite `path` until its mtime is strictly after `older`'s (or the
    /// deadline passes): filesystems with one-second granularity need the
    /// tick to turn over before "newer" is observable.
    fn make_newer_than(path: &Path, older: &Path) {
        let start = std::time::Instant::now();
        let body = std::fs::read(path).expect("read to rewrite");
        loop {
            std::fs::write(path, &body).expect("rewrite to bump the mtime");
            let (Ok(newer), Ok(base)) =
                (std::fs::metadata(path).and_then(|meta| meta.modified()),
                 std::fs::metadata(older).and_then(|meta| meta.modified()))
            else {
                panic!("mtimes must be readable");
            };
            if newer > base {
                return;
            }
            assert!(start.elapsed() < std::time::Duration::from_secs(30), "the clock never advanced");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
    }

    #[test]
    fn the_auth_recheck_keeps_a_newer_real_file() {
        let root = temp_root("relink-newer");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(&owner).expect("owner home");
        seed_owner(&owner);
        let owner_auth = owner.join(".codex").join("auth.json");
        let home = state.join("codex-home");
        std::fs::create_dir_all(&home).expect("baaz home");

        // Codex rotated the token into the Baaz home after the owner's
        // last write: the newest token stays where it is, as a real file.
        let dst = home.join("auth.json");
        std::fs::write(&dst, "{\"token\":\"rotated-newest\"}").expect("codex's rotated copy");
        make_newer_than(&dst, &owner_auth);
        relink_auth(&owner, &state).expect("relink keeps");
        assert!(
            std::fs::symlink_metadata(&dst).expect("meta").file_type().is_file(),
            "a newer real file is never replaced by a link"
        );
        assert_eq!(
            std::fs::read_to_string(&dst).expect("reads"),
            "{\"token\":\"rotated-newest\"}",
            "the newest token survives"
        );
        assert_eq!(
            std::fs::read_to_string(&owner_auth).expect("reads"),
            "{\"token\":\"t\"}",
            "the owner's token is untouched too"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_auth_recheck_moves_an_older_real_file_aside_and_relinks() {
        let root = temp_root("relink-older");
        let owner = root.join("owner-home");
        let state = root.join("state");
        std::fs::create_dir_all(&owner).expect("owner home");
        seed_owner(&owner);
        let owner_auth = owner.join(".codex").join("auth.json");
        let home = state.join("codex-home");
        std::fs::create_dir_all(&home).expect("baaz home");

        // A stale private copy predates the owner's current token: it is
        // renamed aside (never deleted) and the link is restored.
        let dst = home.join("auth.json");
        std::fs::write(&dst, "{\"token\":\"stale\"}").expect("a stale private copy");
        make_newer_than(&owner_auth, &dst);
        relink_auth(&owner, &state).expect("relink repairs");
        assert!(
            std::fs::symlink_metadata(&dst).expect("meta").file_type().is_symlink(),
            "the link is restored"
        );
        assert_eq!(
            std::fs::read_to_string(&dst).expect("reads through"),
            "{\"token\":\"t\"}",
            "the link reaches the owner's auth again"
        );
        let asides: Vec<_> = std::fs::read_dir(&home)
            .expect("read home")
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .filter(|name| name.to_string_lossy().starts_with("auth.json.replaced-"))
            .collect();
        assert_eq!(asides.len(), 1, "exactly one aside file: {asides:?}");
        assert_eq!(
            std::fs::read_to_string(home.join(&asides[0])).expect("reads"),
            "{\"token\":\"stale\"}",
            "the older token survives beside the link"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_sources_lists_only_the_registered_thread() {
        let root = temp_root("sources");
        let owner = root.join("owner-home");
        let day = owner.join(".codex").join("sessions").join("2026").join("10").join("02");
        std::fs::create_dir_all(&day).expect("date dir");
        std::fs::write(day.join("rollout-2026-10-02-aaa-thread-1.jsonl"), "{}\n")
            .expect("registered rollout");
        std::fs::write(day.join("rollout-2026-10-02-bbb-thread-9.jsonl"), "{}\n")
            .expect("unregistered rollout");
        // A sqlite db beside the rollouts is never a source.
        std::fs::write(owner.join(".codex").join("state_5.sqlite"), "db").expect("owner db");

        let found = session_sources(&owner, "thread-1");
        assert_eq!(found.len(), 1, "only the registered thread: {found:?}");
        assert_eq!(
            found[0].rel,
            PathBuf::from("sessions/2026/10/02/rollout-2026-10-02-aaa-thread-1.jsonl")
        );
        assert_eq!(
            baaz_target(&root.join("state"), &found[0].rel),
            root.join("state").join("codex-home").join(&found[0].rel),
            "the target keeps the same relative path under the Baaz home"
        );
        assert!(session_sources(&owner, "thread-absent").is_empty(), "absent ids list nothing");
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn session_sources_refuses_ids_that_could_escape_the_tree() {
        let root = temp_root("traversal");
        let owner = root.join("owner-home");
        std::fs::create_dir_all(owner.join(".codex").join("sessions")).expect("sessions dir");
        for hostile in ["../x", "a/b", "..", ""] {
            assert!(session_sources(&owner, hostile).is_empty(), "refused: {hostile:?}");
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_rollout_match_keeps_the_dash_boundary() {
        let root = temp_root("boundary");
        let owner = root.join("owner-home");
        let day = owner.join(".codex").join("sessions").join("2026").join("10").join("02");
        std::fs::create_dir_all(&day).expect("date dir");
        std::fs::write(day.join("rollout-2026-10-02-aaa-thread-1.jsonl"), "{}\n")
            .expect("registered rollout");

        assert_eq!(session_sources(&owner, "thread-1").len(), 1, "the full id still matches");
        assert!(
            session_sources(&owner, "hread-1").is_empty(),
            "an id that is only a dash-less tail of the thread id claims nothing"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_codex_child_env_names_the_home_and_nothing_scrubbed() {
        let home = PathBuf::from("/tmp/baaz-state/codex-home");
        let env = child_env(&home);
        assert_eq!(
            env,
            vec![("CODEX_HOME".to_owned(), "/tmp/baaz-state/codex-home".to_owned())],
            "one var, the Baaz home"
        );
        // Composed with the scrub, no scrubbed var survives.
        let parent = [
            ("CLAUDECODE", "1"),
            ("CLAUDE_CODE_ENTRYPOINT", "claude-desktop"),
            ("CLAUDE_AGENT_SDK_VERSION", "1"),
            ("CODEX_HOME", "/Users/a/.codex"),
            ("PATH", "/usr/bin:/bin"),
        ];
        let mut full: Vec<(String, String)> = parent
            .iter()
            .filter(|(name, _)| !provider::child_env::should_scrub(name, true))
            .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
            .collect();
        full.extend(env);
        // The explicit Baaz home overrides the inherited owner one: the
        // last write wins on a real `Command`.
        let homes: Vec<&str> =
            full.iter().filter(|(name, _)| name == "CODEX_HOME").map(|(_, v)| v.as_str()).collect();
        assert_eq!(homes.last(), Some(&"/tmp/baaz-state/codex-home"));
        for (name, _) in &full {
            assert!(
                !provider::child_env::should_scrub(name, true),
                "no scrubbed var survives: {name}"
            );
        }
    }

    #[test]
    fn legacy_resume_withholds_the_home_override_until_consent_or_a_move() {
        let root = temp_root("legacy");
        let owner = root.join("owner-home");
        let state = root.join("state");
        let day = owner.join(".codex").join("sessions").join("2026").join("10").join("02");
        std::fs::create_dir_all(&day).expect("date dir");
        std::fs::write(day.join("rollout-2026-10-02-aaa-thread-1.jsonl"), "{}\n")
            .expect("owner rollout");

        // Unmoved and unconsented: the owner's home, and a legacy child
        // carries no `CODEX_HOME` override — the scrub still applies.
        assert_eq!(
            legacy_home_for(&owner, &state, "thread-1", false),
            Some(owner.join(".codex")),
            "an unmoved thread resumes where its rollout is"
        );
        assert_eq!(
            legacy_home_for(&owner, &state, "thread-1", true),
            None,
            "after consent the Baaz home answers"
        );
        assert_eq!(legacy_home_for(&owner, &state, "thread-absent", false), None);
        // A thread the move already half-carried resumes under the Baaz
        // home, where its rollout is — never a split read.
        let target = state
            .join("codex-home")
            .join("sessions/2026/10/02/rollout-2026-10-02-aaa-thread-1.jsonl");
        std::fs::create_dir_all(target.parent().expect("parent")).expect("target parent");
        std::fs::write(&target, "{}\n").expect("moved rollout");
        assert_eq!(
            legacy_home_for(&owner, &state, "thread-1", false),
            None,
            "a moved rollout resumes under the Baaz home"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn legacy_pins_are_per_session_and_clearable() {
        let id = format!(
            "thread-pin-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        );
        assert!(!is_legacy_resume(&id));
        pin_legacy_resume(&id);
        assert!(is_legacy_resume(&id), "the pinned child resumes legacy");
        assert!(!is_legacy_resume("some-other-thread"), "pins never leak across sessions");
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
}

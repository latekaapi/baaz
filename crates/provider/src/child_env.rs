//! Child environment and provider home preparation.
use std::path::PathBuf;

pub use provider_runtime::launch_env::*;

static INSTALLED_STATE_DIR: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// `BAAZ_STATE_DIR` when it is set and non-empty.
pub fn state_dir_override() -> Option<PathBuf> {
    std::env::var_os("BAAZ_STATE_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from)
}

/// The default state location, independent of the process's chosen
/// directory: under the account's home, which only a build with the probe
/// takes from `HOME` ([`provider_runtime::account::home`]), so a copy started
/// with another `HOME` still finds the person's folder and its instance lock.
pub fn default_state_dir() -> PathBuf {
    provider_runtime::account::home(cfg!(feature = "probe")).join("Library").join("Application Support").join("baaz")
}

/// Publish the app's resolved directory before any adapter reads its home.
pub fn install_state_dir(path: PathBuf) {
    let _ = INSTALLED_STATE_DIR.set(path);
}

/// Resolve the state location and report whether the caller's fallback was used.
pub fn resolve_state_dir(fallback: impl FnOnce() -> PathBuf) -> (PathBuf, bool) {
    match INSTALLED_STATE_DIR.get().cloned().or_else(state_dir_override) {
        Some(path) => (path, false),
        None => (fallback(), true),
    }
}

/// Baaz's state directory. The app supplies its resolved location at startup.
/// Standalone adapters honour `BAAZ_STATE_DIR` and otherwise use the default.
pub fn state_dir() -> PathBuf {
    resolve_state_dir(default_state_dir).0
}

/// The folder browser chats start in, under Baaz's state dir. Not
/// `side-sessions`: a session there is taken for a throwaway side session.
/// Here, not in the core, because an adapter launches a browser chat
/// differently ([`is_browser_chat_dir`]).
pub const BROWSER_CHATS_DIR: &str = "browser-chats";

/// Whether `cwd` is a browser chat's folder. By its name, so a check run's
/// own state dir counts too, as the core's `is_side_workspace_root` reads it.
pub fn is_browser_chat_dir(cwd: &std::path::Path) -> bool {
    cwd.file_name().is_some_and(|name| name == BROWSER_CHATS_DIR)
}

/// Create `dir` and symlink each `names` entry from `owner_root/name` to
/// `dir/name` when the source exists and the target is absent. Idempotent:
/// a second run changes nothing. Never overwrites (an existing file, dir
/// or link stays), never copies, never writes inside `owner_root`.
pub fn ensure_linked_dir(dir: &PathBuf, owner_root: &std::path::Path, names: &[&str]) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    for name in names {
        let src = owner_root.join(name);
        if std::fs::symlink_metadata(&src).is_err() {
            continue;
        }
        let dst = dir.join(name);
        if std::fs::symlink_metadata(&dst).is_ok() {
            continue;
        }
        #[cfg(unix)]
        std::os::unix::fs::symlink(&src, &dst)?;
        #[cfg(not(unix))]
        {
            let _ = (&src, &dst);
            return Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "provider homes need symlinks",
            ));
        }
    }
    Ok(())
}

/// A provider home's `skills/`: a real folder
/// of one link per skill found in `sources` (a folder holding `SKILL.md`),
/// first source wins on a name both hold, so a skill install by the CLI
/// lands in Baaz's folder and never in a source. A whole-folder link Baaz
/// made before is replaced (the link only — never what it points at); a
/// link whose skill went away is removed; a real file or folder someone put
/// there (Codex's own `.system`, an install) is left.
pub fn ensure_skill_links(dir: &std::path::Path, sources: &[PathBuf]) -> std::io::Result<()> {
    if std::fs::symlink_metadata(dir).is_ok_and(|meta| meta.file_type().is_symlink()) {
        std::fs::remove_file(dir)?;
    }
    std::fs::create_dir_all(dir)?;
    let mut wanted: Vec<(String, PathBuf)> = Vec::new();
    for source in sources {
        let Ok(entries) = std::fs::read_dir(source) else { continue };
        let mut names: Vec<(String, PathBuf)> = entries
            .filter_map(Result::ok)
            .filter(|entry| entry.path().join("SKILL.md").is_file())
            .map(|entry| (entry.file_name().to_string_lossy().into_owned(), entry.path()))
            .collect();
        names.sort();
        for (name, path) in names {
            if !wanted.iter().any(|(held, _)| *held == name) {
                wanted.push((name, path));
            }
        }
    }
    sync_skill_links(dir, &wanted)
}

/// Make `dir` hold exactly one link per `wanted` skill: stale links go,
/// missing ones are made, a real file or folder someone put there stays.
pub fn sync_skill_links(dir: &std::path::Path, wanted: &[(String, PathBuf)]) -> std::io::Result<()> {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.filter_map(Result::ok) {
            let name = entry.file_name().to_string_lossy().into_owned();
            let is_link = entry.file_type().is_ok_and(|kind| kind.is_symlink());
            let target = std::fs::read_link(entry.path()).ok();
            let keep = wanted.iter().any(|(held, path)| *held == name && target.as_deref() == Some(path.as_path()));
            if is_link && !keep {
                std::fs::remove_file(entry.path())?;
            }
        }
    }
    for (name, path) in wanted {
        let link = dir.join(name);
        if std::fs::symlink_metadata(&link).is_err() {
            #[cfg(unix)]
            std::os::unix::fs::symlink(path, &link)?;
            #[cfg(not(unix))]
            return Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "provider homes need symlinks"));
        }
    }
    Ok(())
}

/// Make `dir/name` Baaz's own copy of the owner's `owner_root/name`: the text `merge(owner_text, previous_copy)` returns,
/// written atomically, owner-only (0600: a settings file may name an
/// `apiKeyHelper`, a config an MCP server's env). A symlink at the destination is
/// unlinked before writing, so the CLI's writes stay in Baaz's copy. Re-made on every call, so an edit the owner makes
/// reaches the next spawn; unchanged text is not rewritten. No owner file:
/// a link is removed and a real copy is left as it is. A file that is not
/// UTF-8 is copied byte for byte.
pub fn ensure_copied_file(
    dir: &std::path::Path,
    owner_root: &std::path::Path,
    name: &str,
    merge: &dyn Fn(&str, Option<&str>) -> String,
) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let dst = dir.join(name);
    let dst_is_link = std::fs::symlink_metadata(&dst).is_ok_and(|meta| meta.file_type().is_symlink());
    let Ok(owner) = std::fs::read(owner_root.join(name)) else {
        if dst_is_link {
            std::fs::remove_file(&dst)?;
        }
        return Ok(());
    };
    let previous = if dst_is_link { None } else { std::fs::read(&dst).ok() };
    let bytes = match String::from_utf8(owner) {
        Ok(text) => {
            let previous = previous.as_deref().and_then(|bytes| std::str::from_utf8(bytes).ok());
            merge(&text, previous).into_bytes()
        }
        Err(raw) => raw.into_bytes(),
    };
    if dst_is_link {
        std::fs::remove_file(&dst)?;
    } else if previous.as_deref() == Some(bytes.as_slice()) {
        return Ok(());
    }
    write_private_atomic(&dst, &bytes)
}

/// Write `bytes` to `path` through a sibling temporary file named for this
/// process and a counter (two writers never share one) and a rename, mode
/// 0600. The temporary is removed when the write fails.
pub fn write_private_atomic(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    #[cfg(unix)]
    use std::os::unix::fs::OpenOptionsExt as _;
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".tmp{}-{n}", std::process::id()));
    let temporary = PathBuf::from(name);
    let written = (|| {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        options.mode(0o600);
        let mut file = options.open(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        std::fs::rename(&temporary, path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

// There is deliberately no process-env guard here anymore: an earlier
// revision removed the scrubbed vars from the whole process around the
// spawn and restored them after, which raced concurrent `getenv` (UB on
// macOS) and let a concurrent spawn read a scrubbed entrypoint. Every
// spawn surface now carries its own per-`Command` removals
// (`scrub_command`, `scrubbed_removals`, `scrub_overrides_for`), so no
// shared state is ever touched. Stopping a child lives in
// `provider::runtime` (`ChildProcess::terminate`).

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_inheritance_goes() {
        for name in [
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_CODE_SESSION_ID",
            "CLAUDE_CODE_HOST_SESSION_ID",
            "CLAUDE_CODE_MESSAGING_SOCKET",
            "CLAUDE_AGENT_SDK_VERSION",
            "CLAUDE_PID",
            "CLAUDE_EFFORT",
        ] {
            assert!(should_scrub(name, false), "{name} scrubs without an entrypoint");
            assert!(should_scrub(name, true), "{name} scrubs with an entrypoint");
        }
    }

    #[test]
    fn the_base_url_goes_only_under_a_desktop_agent() {
        assert!(
            !should_scrub("ANTHROPIC_BASE_URL", false),
            "an owner-set value on a plain launch survives"
        );
        assert!(
            should_scrub("ANTHROPIC_BASE_URL", true),
            "the desktop's value goes with the entrypoint"
        );
    }

    #[test]
    fn owner_auth_and_neighbours_survive() {
        for name in [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_MODEL",
            "CODEX_HOME",
            "CLAUDE_CONFIG_DIR",
            "HOME",
            "PATH",
            "SHELL",
        ] {
            assert!(!should_scrub(name, false), "{name} survives");
            assert!(!should_scrub(name, true), "{name} survives even under an entrypoint");
        }
    }

    #[test]
    fn names_are_exact_or_prefixed_never_substring() {
        assert!(!should_scrub("MY_CLAUDECODE", false));
        assert!(!should_scrub("CLAUDE", false));
        assert!(!should_scrub("ANTHROPIC_BASE_URL_EXTRA", true));
    }

    /// Serialize the tests that touch the process environment: the
    /// runner executes tests on threads sharing one environment. The
    /// entrypoint flag itself is captured once per process
    /// ([`startup_had_entrypoint`]), so entrypoint-sensitive assertions
    /// drive the explicit-flag builders ([`removals_for`],
    /// [`scrubbed_removals_for`], [`scrub_overrides_for`]) and never the
    /// cached value.
    static ENV_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    struct SavedEnv {
        vars: Vec<(String, Option<std::ffi::OsString>)>,
    }

    impl SavedEnv {
        fn save(names: &[&str]) -> Self {
            Self { vars: names.iter().map(|name| ((*name).to_owned(), std::env::var_os(name))).collect() }
        }
    }

    impl Drop for SavedEnv {
        fn drop(&mut self) {
            for (name, value) in &self.vars {
                match value {
                    Some(value) => std::env::set_var(name, value),
                    None => std::env::remove_var(name),
                }
            }
        }
    }

    #[test]
    fn removals_name_only_what_the_flag_names() {
        let names = [
            "CLAUDECODE",
            "CLAUDE_CODE_ENTRYPOINT",
            "CLAUDE_AGENT_SDK_VERSION",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
            "PATH",
        ];
        assert_eq!(
            removals_for(names.iter().copied(), true),
            vec![
                "ANTHROPIC_BASE_URL",
                "CLAUDECODE",
                "CLAUDE_AGENT_SDK_VERSION",
                "CLAUDE_CODE_ENTRYPOINT",
            ]
            .into_iter()
            .map(str::to_owned)
            .collect::<Vec<_>>(),
            "sorted, entrypoint on"
        );
        assert_eq!(
            removals_for(names.iter().copied(), false),
            vec!["CLAUDECODE", "CLAUDE_AGENT_SDK_VERSION", "CLAUDE_CODE_ENTRYPOINT"]
                .into_iter()
                .map(str::to_owned)
                .collect::<Vec<_>>(),
            "the owner's base url survives a plain launch"
        );
    }

    #[test]
    fn overrides_blank_what_the_parent_carries() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _saved = SavedEnv::save(&[
            "CLAUDECODE",
            "CLAUDE_CODE_SESSION_ID",
            "ANTHROPIC_BASE_URL",
            "ANTHROPIC_API_KEY",
        ]);
        std::env::set_var("CLAUDECODE", "1");
        std::env::set_var("CLAUDE_CODE_SESSION_ID", "s-desktop");
        std::env::set_var("ANTHROPIC_BASE_URL", "http://desktop:2000");
        std::env::set_var("ANTHROPIC_API_KEY", "owner-key");

        // The entrypoint flag is process-cached, so the entrypoint-gated
        // var is asserted through the explicit-flag builder below; the
        // always-scrubbed vars hold under either flag.
        for entrypoint in [false, true] {
            let overrides = scrub_overrides_for(entrypoint);
            assert!(
                overrides.contains(&("CLAUDECODE".to_owned(), String::new())),
                "present scrubbed vars blank (entrypoint={entrypoint}): {overrides:?}"
            );
            assert!(
                overrides.contains(&("CLAUDE_CODE_SESSION_ID".to_owned(), String::new())),
                "the session id blanks (entrypoint={entrypoint}): {overrides:?}"
            );
            assert!(
                !overrides.iter().any(|(name, _)| name == "ANTHROPIC_API_KEY"),
                "owner auth never appears (entrypoint={entrypoint}): {overrides:?}"
            );
        }
        assert!(
            scrub_overrides_for(true)
                .contains(&("ANTHROPIC_BASE_URL".to_owned(), String::new())),
            "the desktop's base url blanks under an entrypoint"
        );
        assert!(
            !scrub_overrides_for(false).iter().any(|(name, _)| name == "ANTHROPIC_BASE_URL"),
            "without the entrypoint the owner's base url survives"
        );
    }

    #[test]
    fn the_command_builder_removes_without_touching_the_process_env() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _saved = SavedEnv::save(&["CLAUDECODE", "ANTHROPIC_API_KEY"]);
        std::env::set_var("CLAUDECODE", "1");
        std::env::set_var("ANTHROPIC_API_KEY", "owner-key");

        let mut command = std::process::Command::new("true");
        let removed = scrub_command(&mut command);
        assert!(removed.contains(&"CLAUDECODE".to_owned()), "the builder names it: {removed:?}");
        assert!(
            command.get_envs().any(|(name, value)| name == "CLAUDECODE" && value.is_none()),
            "the Command carries the removal"
        );
        assert!(
            !command.get_envs().any(|(name, _)| name == "ANTHROPIC_API_KEY"),
            "owner auth is neither set nor removed on the Command"
        );
        assert_eq!(
            std::env::var_os("CLAUDECODE"),
            Some(std::ffi::OsString::from("1")),
            "the process env is untouched"
        );
        assert_eq!(
            std::env::var_os("ANTHROPIC_API_KEY"),
            Some(std::ffi::OsString::from("owner-key")),
            "owner auth survives in the process env"
        );
    }

    #[test]
    fn concurrent_builds_never_mutate_the_process_env() {
        let _guard = ENV_LOCK.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        let _saved = SavedEnv::save(&["CLAUDECODE", "CLAUDE_CODE_ENTRYPOINT", "ANTHROPIC_API_KEY"]);
        std::env::set_var("CLAUDECODE", "1");
        std::env::set_var("CLAUDE_CODE_ENTRYPOINT", "claude-desktop");
        std::env::set_var("ANTHROPIC_API_KEY", "owner-key");

        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..50 {
                        let mut command = std::process::Command::new("true");
                        let removed = scrub_command(&mut command);
                        assert!(
                            removed.contains(&"CLAUDECODE".to_owned()),
                            "every build names the scrubbed var"
                        );
                        assert!(!scrubbed_removals().is_empty(), "removals are built per call");
                    }
                });
            }
        });
        assert_eq!(
            std::env::var_os("CLAUDECODE"),
            Some(std::ffi::OsString::from("1")),
            "concurrent builds left the process env alone"
        );
        assert_eq!(
            std::env::var_os("CLAUDE_CODE_ENTRYPOINT"),
            Some(std::ffi::OsString::from("claude-desktop")),
            "the entrypoint was never removed mid-flight"
        );
    }

    #[test]
    fn linked_dirs_create_links_only_when_absent() {
        let root = std::env::temp_dir().join(format!(
            "provider-child-env-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|elapsed| elapsed.as_nanos())
                .unwrap_or(0)
        ));
        let owner = root.join("owner");
        let home = root.join("home");
        std::fs::create_dir_all(owner.join("skills")).expect("owner skills");
        std::fs::write(owner.join("settings.json"), "{}").expect("owner settings");
        // `plugins/` absent on the owner side: never created, never linked.

        ensure_linked_dir(&home, &owner, &["settings.json", "skills", "plugins"]).expect("ensure");
        assert_eq!(
            std::fs::read_to_string(home.join("settings.json")).expect("reads through"),
            "{}",
            "the link reaches the owner's file"
        );
        assert!(std::fs::symlink_metadata(home.join("settings.json")).expect("meta").file_type().is_symlink());
        assert!(home.join("skills").is_dir(), "a linked dir reads as a dir");
        assert!(std::fs::symlink_metadata(home.join("plugins")).is_err(), "absent source links nothing");

        // Idempotent: a second run changes nothing, and a real file in the
        // way is never overwritten.
        std::fs::remove_file(home.join("settings.json")).expect("unlink");
        std::fs::write(home.join("settings.json"), "mine").expect("a real file in the way");
        ensure_linked_dir(&home, &owner, &["settings.json", "skills", "plugins"]).expect("re-ensure");
        assert_eq!(
            std::fs::read_to_string(home.join("settings.json")).expect("reads"),
            "mine",
            "a real file is never overwritten"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_copied_file_replaces_the_link_and_never_writes_the_owner() {
        let root = std::env::temp_dir().join(format!("provider-child-env-copy-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let owner = root.join("owner");
        let home = root.join("home");
        std::fs::create_dir_all(&owner).expect("owner");
        std::fs::create_dir_all(&home).expect("home");
        std::fs::write(owner.join("settings.json"), "{\"a\":1}").expect("owner settings");
        // The old shape: a link to the owner's file.
        std::os::unix::fs::symlink(owner.join("settings.json"), home.join("settings.json")).expect("old link");
        let keep = |owner: &str, _previous: Option<&str>| owner.to_owned();
        ensure_copied_file(&home, &owner, "settings.json", &keep).expect("copy");
        let meta = std::fs::symlink_metadata(home.join("settings.json")).expect("meta");
        assert!(meta.file_type().is_file(), "a real file now, not a link");
        use std::os::unix::fs::PermissionsExt as _;
        assert_eq!(meta.permissions().mode() & 0o777, 0o600, "owner-only");
        assert_eq!(std::fs::read_to_string(home.join("settings.json")).expect("copy"), "{\"a\":1}");
        // A CLI writing its home's file writes the copy, never the owner's.
        std::fs::write(home.join("settings.json"), "{\"enabledPlugins\":{}}").expect("cli write");
        assert_eq!(std::fs::read_to_string(owner.join("settings.json")).expect("owner"), "{\"a\":1}", "the owner file is untouched");
        // The next spawn re-makes it from the owner's text, handing the merge what the copy held.
        let seen = std::cell::RefCell::new(None);
        let record = |owner: &str, previous: Option<&str>| {
            *seen.borrow_mut() = previous.map(str::to_owned);
            owner.to_owned()
        };
        ensure_copied_file(&home, &owner, "settings.json", &record).expect("re-copy");
        assert_eq!(seen.borrow().as_deref(), Some("{\"enabledPlugins\":{}}"), "the merge sees the previous copy");
        assert_eq!(std::fs::read_to_string(home.join("settings.json")).expect("copy"), "{\"a\":1}");
        // No owner file: a link goes, a real copy stays.
        std::fs::remove_file(owner.join("settings.json")).expect("owner gone");
        ensure_copied_file(&home, &owner, "settings.json", &keep).expect("no source");
        assert!(home.join("settings.json").is_file(), "a real copy is left");
        let leftovers: Vec<_> = std::fs::read_dir(&home).expect("home").filter_map(Result::ok).filter(|e| e.file_name().to_string_lossy().contains(".tmp")).collect();
        assert!(leftovers.is_empty(), "no temporary left behind");
        let _ = std::fs::remove_dir_all(&root);
    }
}

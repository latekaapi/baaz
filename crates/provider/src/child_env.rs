//! The scrubbed environment every provider child spawns with.
//!
//! A Baaz launched from inside a Claude desktop agent session inherits that
//! session's env (`CLAUDE_CODE_ENTRYPOINT=claude-desktop`,
//! `CLAUDE_CODE_SESSION_ID`, the messaging socket, …) and — because every
//! spawn used to inherit everything but `PATH` — passed it on: Baaz's Claude
//! children stamped their transcripts as the desktop's own. Every child Baaz
//! spawns (claude, codex app-server, muse serve, probes, terminal PTY
//! shells) goes through this scrub.
//!
//! What goes:
//!
//! * `CLAUDECODE`, every `CLAUDE_CODE_*`, every `CLAUDE_AGENT_SDK_*`,
//!   `CLAUDE_PID`, `CLAUDE_EFFORT` — always;
//! * `ANTHROPIC_BASE_URL` — only when Baaz's own env had
//!   `CLAUDE_CODE_ENTRYPOINT` set, i.e. Baaz itself runs under a desktop
//!   agent and the inherited value is the desktop's, not the owner's. An
//!   owner-set value on a plain launch survives.
//!
//! [`should_scrub`] is the pure predicate — unit-tested here.
//! [`scrub_command`] applies it to a [`std::process::Command`] (which cannot
//! enumerate removals by prefix, so the parent env is read at apply time).
//! [`scrub_overrides`] covers the one spawn surface that cannot carry
//! removals: the terminal PTY (whose config only adds vars). `muse serve`
//! rides `provider_muse::client`'s `spawn_with_env` with [`scrubbed_removals`].
//!
//! Nothing here touches the process environment: the "launched under a
//! desktop agent" fact is captured once ([`startup_had_entrypoint`]) and
//! every child carries its own `env_remove`s. A concurrent spawn therefore
//! never observes a half-scrubbed process env.

use std::path::PathBuf;
use std::sync::OnceLock;

/// Whether `name` must be removed from a provider child's environment.
///
/// `parent_had_entrypoint` is whether Baaz's own env had
/// `CLAUDE_CODE_ENTRYPOINT` set — the only condition that also removes
/// `ANTHROPIC_BASE_URL`. Pure: tests drive this directly, never the
/// process env.
pub fn should_scrub(name: &str, parent_had_entrypoint: bool) -> bool {
    if name == "CLAUDECODE" || name == "CLAUDE_PID" || name == "CLAUDE_EFFORT" {
        return true;
    }
    if name.starts_with("CLAUDE_CODE_") || name.starts_with("CLAUDE_AGENT_SDK_") {
        return true;
    }
    if name == "ANTHROPIC_BASE_URL" {
        return parent_had_entrypoint;
    }
    false
}

/// Whether Baaz was launched under a desktop agent session, captured once
/// for the whole process: the first call reads `CLAUDE_CODE_ENTRYPOINT`
/// and every later call replays that answer. Call [`capture_startup_entrypoint`]
/// on the startup path (before any thread spawns) so the capture lands
/// early; even without that call the value is right, because nothing in
/// Baaz ever mutates these vars after launch — [`OnceLock`] only freezes
/// the answer against future writers.
///
/// An inherited `ANTHROPIC_BASE_URL` is the desktop's (and goes too) only
/// when this is true.
pub fn startup_had_entrypoint() -> bool {
    static STARTUP_ENTRYPOINT: OnceLock<bool> = OnceLock::new();
    *STARTUP_ENTRYPOINT.get_or_init(|| std::env::var_os("CLAUDE_CODE_ENTRYPOINT").is_some())
}

/// Capture the launch fact behind [`startup_had_entrypoint`] now, on the
/// startup path before any thread spawns. Idempotent: a second call (or
/// the lazy first [`startup_had_entrypoint`]) keeps the first answer.
pub fn capture_startup_entrypoint() {
    let _ = startup_had_entrypoint();
}

/// The scrubbed names among `names`, for an explicit entrypoint flag.
/// Pure: tests drive this directly with fixed name lists, never the
/// process env. Sorted, so builders produce deterministic removals.
pub fn removals_for<'a>(
    names: impl Iterator<Item = &'a str>,
    parent_had_entrypoint: bool,
) -> Vec<String> {
    let mut out: Vec<String> = names
        .filter(|name| should_scrub(name, parent_had_entrypoint))
        .map(str::to_owned)
        .collect();
    out.sort();
    out
}

/// Every scrubbed var present in this process's env, for an explicit
/// entrypoint flag. Reads the parent env (never writes it) so a
/// [`std::process::Command`] — which cannot enumerate removals by prefix
/// — can carry one `env_remove` per entry.
pub fn scrubbed_removals_for(parent_had_entrypoint: bool) -> Vec<String> {
    let mut names = Vec::new();
    for (key, _) in std::env::vars_os() {
        let Some(key) = key.to_str() else { continue };
        names.push(key.to_owned());
    }
    removals_for(names.iter().map(String::as_str), parent_had_entrypoint)
}

/// Every scrubbed var present in this process's env, with the entrypoint
/// captured at startup ([`startup_had_entrypoint`]). Hand these to a
/// `Command` as `env_remove`s, or to `provider_muse::client`'s `spawn_with_env`.
pub fn scrubbed_removals() -> Vec<String> {
    scrubbed_removals_for(startup_had_entrypoint())
}

/// Remove every scrubbed inherited var from `command`'s environment, with
/// the entrypoint captured at startup. `PATH` (and every other var) is
/// untouched, and so is this process's env: the removals live on the
/// child's `Command`, never as a process-global mutation. Returns the
/// removed names, so tests can assert a built `Command` carries them
/// (see [`std::process::Command::get_envs`]).
pub fn scrub_command(command: &mut std::process::Command) -> Vec<String> {
    let removed = scrubbed_removals();
    for name in &removed {
        command.env_remove(name);
    }
    removed
}

/// The scrub as explicit blank values, for the one spawn surface that can
/// only set, never remove: the terminal PTY config. One `(name, "")` per
/// scrubbed var present in this process's env, sorted by name. Empty is
/// falsy for the node CLIs that read these, so a blanked var behaves as
/// unset; the Baaz homes are deliberately absent here — PTY shells keep
/// the owner's own homes, only the inherited desktop vars go.
pub fn scrub_overrides() -> Vec<(String, String)> {
    scrub_overrides_for(startup_had_entrypoint())
}

/// [`scrub_overrides`] for an explicit entrypoint flag. The PTY tests
/// drive this directly; production uses the startup-captured flag.
pub fn scrub_overrides_for(parent_had_entrypoint: bool) -> Vec<(String, String)> {
    scrubbed_removals_for(parent_had_entrypoint)
        .into_iter()
        .map(|name| (name, String::new()))
        .collect()
}

/// `BAAZ_STATE_DIR` when it is set and not empty: the one reading of the
/// variable, shared with the app's store (`baaz::store::state_dir_override`)
/// so the two never disagree about where state lives.
pub fn state_dir_override() -> Option<PathBuf> {
    std::env::var_os("BAAZ_STATE_DIR").filter(|dir| !dir.is_empty()).map(PathBuf::from)
}

/// Baaz's own state dir: `BAAZ_STATE_DIR` when set non-empty, else
/// `~/Library/Application Support/baaz`. The Baaz-owned provider homes
/// (`claude-home`, `codex-home`) live directly under this.
pub fn state_dir() -> PathBuf {
    if let Some(dir) = state_dir_override() {
        return dir;
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join("Library").join("Application Support").join("baaz")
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

/// What an agent is told when Baaz refuses a CLI plugin install or an MCP
/// server add (docs/90 1.0 on Claude Code, 4.3 on Codex, 4.10 in Baaz's
/// terminal): one wording on every provider.
pub const OWNER_CONFIG_REFUSAL: &str = "Baaz does not let an agent install CLI plugins or add MCP servers: it would change the person's own Claude Code or Codex setup outside this app. To add a skill for every agent, use Baaz's skills_add tool with its repository or folder: the person ticks what they want on Baaz's sheet; an MCP server is added by the person in Baaz's Settings › MCP, for every agent. For anything else, say what you wanted to install and why, and ask the person.";

/// The one list of commands Baaz refuses an agent (docs/90 1.0, 4.3, 4.10):
/// the CLI commands that install a plugin or add an MCP server into a CLI's
/// own config (F-052, F-088, F-120), as token prefixes. Each entry is one
/// command; an inner list is a set of alternatives for that token
/// (`claude mcp add-json` is an add too). Only an entry's last token has
/// alternatives, so each entry is also one glob (`claude mcp add*`).
///
/// Read by Claude Code's deny rules (`argv::owner_config_commands`) and its
/// `PreToolUse` hook (`hook::before_command`, docs/90 11.8),
/// Codex's execpolicy rules (`home::guard_rules`) and Baaz's own terminal
/// tools ([`refuses_owner_config`]).
pub const OWNER_CONFIG_PREFIXES: &[&[&[&str]]] = &[
    &[&["codex"], &["plugin", "plugins"]],
    &[&["codex"], &["mcp"], &["add"]],
    &[&["claude"], &["plugin", "plugins"]],
    &[&["claude"], &["mcp"], &["add", "add-json", "add-from-claude-desktop"]],
];

/// Words that run the command after them (`env X=1 codex …`, `sudo codex
/// …`) or open a shell clause (`then codex …`): skipped to find the
/// program a segment runs.
const COMMAND_PREFIX_WORDS: &[&str] =
    &["env", "command", "exec", "eval", "builtin", "sudo", "nohup", "time", "xargs", "then", "do", "else", "elif", "if", "while", "until", "!"];

/// Whether a command line an agent would type into a shell runs one of
/// [`OWNER_CONFIG_PREFIXES`] (docs/90 4.10, F-120), wherever
/// [`runs_command`] finds it.
pub fn refuses_owner_config(script: &str) -> bool {
    runs_command(script, &|words| {
        OWNER_CONFIG_PREFIXES
            .iter()
            .any(|prefix| prefix.len() <= words.len() && prefix.iter().zip(words).all(|(choices, word)| choices.contains(word)))
    })
}

/// Why a push asks, on the card and to the agent (docs/90 11.8, F-125).
pub const PUSH_ASK: &str = "This sends work to a remote, where others can see it.";

/// Whether a command line sends work to a remote (docs/90 11.8, F-125):
/// what asks the person in Auto on every provider, and only Full access
/// runs unasked. `git push` behind any of git's own options (`git -C … -c
/// … push`), `git subtree push`, `jj git push`, and the GitHub and GitLab
/// CLIs' commands that push or merge (`gh pr create` / `merge`, `gh release
/// create`, `gh repo create` / `sync`, `glab mr create` / `merge`), wherever
/// [`runs_command`] finds them. A `--dry-run` sends nothing.
pub fn pushes_to_remote(script: &str) -> bool {
    /// The command's words after its own options; `valued` options take
    /// the next word with them.
    fn past_options<'a, 'b>(mut words: &'b [&'a str], valued: &[&str]) -> &'b [&'a str] {
        while let Some(word) = words.first().filter(|word| word.starts_with('-')) {
            words = &words[if valued.contains(word) { 2.min(words.len()) } else { 1 }..];
        }
        words
    }
    runs_command(script, &|words| {
        let Some((program, rest)) = words.split_first() else { return false };
        match *program {
            "git" => {
                let rest = past_options(rest, &["-C", "-c", "--git-dir", "--work-tree", "--namespace", "--super-prefix", "--config-env"]);
                match rest {
                    ["push", args @ ..] => !args.iter().any(|arg| matches!(*arg, "--dry-run" | "-n")),
                    ["subtree", args @ ..] => args.contains(&"push"),
                    _ => false,
                }
            }
            "jj" => matches!(past_options(rest, &["-R", "--repository"]), ["git", "push", ..]),
            "gh" | "glab" => {
                let rest = past_options(rest, &["-R", "--repo"]);
                matches!(rest, ["pr" | "mr", "create" | "merge", ..] | ["release", "create", ..] | ["repo", "create" | "sync", ..])
            }
            _ => false,
        }
    })
}

/// A segment's words, quotes taken off: a quoted part keeps its spaces, and
/// a quote the segment only closes (its opening was in the one before) ends
/// the word it is on.
fn shell_words(segment: &str) -> Vec<String> {
    let (mut words, mut word, mut quote) = (Vec::new(), String::new(), None);
    let mut chars = segment.chars();
    while let Some(c) = chars.next() {
        match quote {
            Some(open) if c == open => quote = None,
            Some(_) => word.push(c),
            None if c == '"' || c == '\'' => quote = Some(c),
            None if c == '\\' => word.extend(chars.next()),
            None if c.is_whitespace() => {
                if !word.is_empty() {
                    words.push(std::mem::take(&mut word));
                }
            }
            None => word.push(c),
        }
    }
    if !word.is_empty() {
        words.push(word);
    }
    words
}

/// Whether any command `script` runs, as its words from the program's bare
/// name on, is one `wanted` takes: anywhere in a chain (`cd … && …`, `;`,
/// `|`, `||`, `&`, a new line, `$( … )`, `{ …; }`), by absolute or relative
/// path (`/opt/homebrew/bin/codex plugin …`), behind variable assignments
/// or a wrapper (`env`, `sudo`, `nohup`, `timeout 60` …), quoted (`"codex"
/// plugin …`), or as the script of `sh`/`bash`/`zsh -c`. Prose that only
/// mentions a command (`echo claude plugin`, a heredoc line that starts
/// with another word) is not one. Leans to finding one: a separator inside
/// quotes still splits.
fn runs_command(script: &str, wanted: &dyn Fn(&[&str]) -> bool) -> bool {
    // A line the shell joins is one line.
    let script = script.replace("\\\n", " ");
    script
        .split(['\n', '\r', ';', '&', '|', '(', ')', '`', '{', '}'])
        .any(|segment| {
            let owned = shell_words(segment);
            let words: Vec<&str> = owned.iter().map(String::as_str).collect();
            let mut at = 0;
            while at < words.len() {
                let word = words[at];
                let assignment = word.split_once('=').is_some_and(|(name, _)| {
                    !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
                });
                if assignment || COMMAND_PREFIX_WORDS.contains(&word) || (at > 0 && word.starts_with('-') && COMMAND_PREFIX_WORDS.contains(&words[at - 1])) {
                    at += 1;
                } else if matches!(word, "timeout" | "gtimeout") {
                    // `timeout [options] <duration> <command>`.
                    at += 1;
                    while words.get(at).is_some_and(|word| word.starts_with('-')) {
                        at += 1;
                    }
                    at += 1;
                } else {
                    break;
                }
            }
            let words: Vec<&str> = words
                .get(at..)
                .unwrap_or_default()
                .iter()
                .enumerate()
                .map(|(index, word)| if index == 0 { word.rsplit('/').next().unwrap_or(word) } else { word })
                .collect();
            if let [shell, flag, script @ ..] = words.as_slice() {
                let shell_script = matches!(*shell, "sh" | "bash" | "zsh" | "dash") && flag.starts_with('-') && flag.contains('c');
                if shell_script && runs_command(&script.join(" "), wanted) {
                    return true;
                }
            }
            wanted(&words)
        })
}

/// A provider home's `skills/` (docs/85 16.2, docs/90 4.2): a real folder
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

/// Make `dir/name` Baaz's own copy of the owner's `owner_root/name` (docs/90
/// 1.0, rule 32): the text `merge(owner_text, previous_copy)` returns,
/// written atomically, owner-only (0600: a settings file may name an
/// `apiKeyHelper`, a config an MCP server's env). A link there — the way the
/// homes used to carry these files — is removed first (the link only, never
/// what it points at), so a CLI's own write lands in the copy and never in
/// the owner's file. Re-made on every call, so an edit the owner makes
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

    /// docs/90 4.10 (F-120): the one refusal list, matched the way an agent
    /// types a command into Baaz's terminal — inside chains, by path,
    /// behind wrappers and `sh -c` — while reads and prose pass.
    #[test]
    fn the_refusal_list_matches_install_commands_wherever_a_shell_runs_them() {
        for command in [
            "codex plugin add github",
            "codex plugins list",
            "codex plugin marketplace add a/b",
            "codex mcp add docs -- npx docs-mcp",
            "claude plugin install x@y",
            "claude plugins update",
            "claude mcp add s node",
            "claude mcp add-json s {}",
            "claude mcp add-from-claude-desktop",
            "cd /tmp && codex plugin add x@y",
            "cd /tmp&&codex plugin add x@y",
            "true; claude plugin install x",
            "false || codex mcp add a -- b",
            "echo y | claude plugin install x",
            "/opt/homebrew/bin/codex plugin add x@y",
            "cd ~ && ~/.local/bin/claude mcp add s node",
            "\"codex\" plugin add x",
            "CODEX_HOME=/tmp env -i codex plugin add x",
            "sudo claude plugin install x",
            "echo $(codex plugin list)",
            "zsh -lc 'codex mcp add a -- b'",
            "if true; then claude plugin install x; fi",
            "echo ok\ncodex plugin add x",
        ] {
            assert!(refuses_owner_config(command), "refused: {command}");
        }
        for command in [
            "codex mcp list",
            "claude mcp list",
            "echo claude plugin install",
            "codex exec hi",
            "npm --version",
            "ls ~/.claude/plugins",
            "git log --oneline -3",
            "cat > notes.md <<'EOF'\nAgents should not use claude plugin install here.\nEOF",
            "grep -r 'codex mcp' .",
        ] {
            assert!(!refuses_owner_config(command), "allowed: {command}");
        }
    }

    /// docs/90 11.8 (F-125): what sends work to a remote, in the spellings
    /// agents use; everything else git does passes.
    #[test]
    fn a_push_is_found_wherever_a_shell_runs_it() {
        for command in [
            "git push",
            "git push -u origin main",
            "git -C /work/repo push origin main",
            "git -c user.name=x --no-pager push",
            "git --git-dir=/r/.git --work-tree /r push --force",
            "git merge feat && git push origin main && git worktree remove ../wt",
            "cd /r; git status; git push",
            "/usr/bin/git push",
            "GIT_SSH_COMMAND='ssh -i k' git push",
            "timeout 60 git push",
            "git commit -m done \\\n  && git \\\n  push",
            "bash -lc 'git pull --rebase && git push'",
            "echo $(git push 2>&1)",
            "git subtree push --prefix=dist origin gh-pages",
            "gh pr create --fill",
            "gh -R me/repo pr merge 12 --squash",
            "gh release create v1",
            "glab mr merge 3",
            "jj git push",
        ] {
            assert!(pushes_to_remote(command), "asks: {command}");
        }
        for command in [
            "git status",
            "git pull --rebase",
            "git stash push -m wip",
            "git push --dry-run origin main",
            "git log --grep push",
            "echo git push",
            "gh pr view 12",
            "gh pr list",
            "grep -rn 'git push' docs",
            "npm run push",
        ] {
            assert!(!pushes_to_remote(command), "passes: {command}");
        }
    }
}

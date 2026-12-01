//! The MCP servers a person adds in Baaz (docs/90 4.6, D14, plan rule 32).
//!
//! Settings › MCP's "Add an MCP server" writes here; every session open
//! reads it ([`launch_list`]) and hands it to its provider through
//! [`provider::SessionSpawn::added_mcp`]. Nothing is written to a CLI's own
//! config. This cut: All projects only, stdio and URL-with-headers, added by
//! a person (no agent-facing tool).
//!
//! `<state>/mcp-servers.json` holds names only: each server's name, its
//! command and arguments or URL, and the *names* of its environment
//! variables or headers. Every value is a secret and lives in the Keychain
//! ([`Keychain`]: service `Baaz MCP servers`, account
//! `<server>/env/<KEY>` or `<server>/header/<Name>`), read when a session
//! opens and never written to a file. Tests and captures use
//! [`MemorySecrets`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use provider::added_mcp::{self, AddedMcp};

/// The store's file under the state dir.
pub const FILE: &str = "mcp-servers.json";

/// The Keychain service every value is kept under, for the person's own
/// state dir. Another state dir (a check build) gets its own service, so
/// its servers never read the person's values.
pub const KEYCHAIN_SERVICE: &str = "Baaz MCP servers";

/// One stored server: no values, only their names.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct StoredServer {
    /// Its name ([`added_mcp::valid_server_name`]).
    pub name: String,
    /// How it runs.
    #[serde(flatten)]
    pub transport: StoredTransport,
}

/// How a stored server runs.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum StoredTransport {
    /// A local command.
    Stdio {
        /// The program.
        command: String,
        /// Its arguments.
        #[serde(default)]
        args: Vec<String>,
        /// The names of its environment variables (values in the Keychain).
        #[serde(default)]
        env: Vec<String>,
    },
    /// A streamable-HTTP endpoint.
    Http {
        /// The URL.
        url: String,
        /// The names of its headers (values in the Keychain).
        #[serde(default)]
        headers: Vec<String>,
    },
}

impl StoredServer {
    /// The names its values are kept by: environment variables or headers.
    pub fn keys(&self) -> &[String] {
        match &self.transport {
            StoredTransport::Stdio { env, .. } => env,
            StoredTransport::Http { headers, .. } => headers,
        }
    }

    /// The Keychain account for one of its values.
    pub fn account(&self, key: &str) -> String {
        let kind = match self.transport {
            StoredTransport::Stdio { .. } => "env",
            StoredTransport::Http { .. } => "header",
        };
        format!("{}/{kind}/{key}", self.name)
    }

    /// The one-line summary Settings › MCP shows: the command line or the
    /// URL, then how many values it keeps (never a value).
    pub fn summary(&self) -> String {
        let (what, count, noun) = match &self.transport {
            StoredTransport::Stdio { command, args, env } => {
                let line = std::iter::once(command.as_str()).chain(args.iter().map(String::as_str)).collect::<Vec<_>>().join(" ");
                (line, env.len(), "variable")
            }
            StoredTransport::Http { url, headers } => (url.clone(), headers.len(), "header"),
        };
        match count {
            0 => what,
            1 => format!("{what} · 1 {noun} in your Keychain"),
            n => format!("{what} · {n} {noun}s in your Keychain"),
        }
    }
}

#[derive(Default, serde::Serialize, serde::Deserialize)]
struct StoreFile {
    #[serde(default)]
    servers: Vec<StoredServer>,
}

/// Where the store lives under `state_dir`.
pub fn path(state_dir: &Path) -> PathBuf {
    state_dir.join(FILE)
}

/// The stored servers, in the order they were added. A missing or
/// unreadable file holds none.
pub fn load(state_dir: &Path) -> Vec<StoredServer> {
    std::fs::read(path(state_dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<StoreFile>(&bytes).ok())
        .map(|file| file.servers)
        .unwrap_or_default()
}

fn write(state_dir: &Path, servers: &[StoredServer]) -> Result<(), String> {
    std::fs::create_dir_all(state_dir).map_err(|error| error.to_string())?;
    let text = serde_json::to_vec_pretty(&StoreFile { servers: servers.to_vec() }).map_err(|error| error.to_string())?;
    provider::child_env::write_private_atomic(&path(state_dir), &text).map_err(|error| error.to_string())
}

/// Where the values live.
pub trait SecretStore: Send + Sync {
    /// The value kept for `account`, if any.
    fn get(&self, account: &str) -> Option<String>;
    /// Keep `value` for `account`, replacing what was there.
    fn set(&self, account: &str, value: &str) -> Result<(), String>;
    /// Forget `account`. Forgetting one that is not there succeeds.
    fn delete(&self, account: &str) -> Result<(), String>;
}

/// Values in memory: tests and captures (whose state is throwaway and
/// must never reach the person's Keychain).
#[derive(Default)]
pub struct MemorySecrets(Mutex<HashMap<String, String>>);

impl SecretStore for MemorySecrets {
    fn get(&self, account: &str) -> Option<String> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).get(account).cloned()
    }
    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(account.to_owned(), value.to_owned());
        Ok(())
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(account);
        Ok(())
    }
}

/// The macOS login Keychain, through `/usr/bin/security`. A value is
/// written over its stdin (`security -i`), never on its argv; a read
/// prints only to Baaz's pipe. Items made by `security` stay readable by
/// it with no prompt, so a rebuilt (re-signed) Baaz never asks again.
/// Reads are cached for the process.
pub struct Keychain {
    service: String,
    cache: Mutex<HashMap<String, Option<String>>>,
}

impl Keychain {
    /// The Keychain under `service`.
    pub fn new(service: impl Into<String>) -> Self {
        Self { service: service.into(), cache: Mutex::new(HashMap::new()) }
    }

    fn quote(text: &str) -> String {
        format!("\"{}\"", text.replace('\\', "\\\\").replace('"', "\\\""))
    }

    fn run_stdin(&self, line: &str) -> Result<(), String> {
        use std::io::Write as _;
        let mut child = std::process::Command::new("/usr/bin/security")
            .arg("-i")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .map_err(|error| format!("could not run security: {error}"))?;
        if let Some(mut stdin) = child.stdin.take() {
            stdin.write_all(line.as_bytes()).and_then(|()| stdin.write_all(b"\n")).map_err(|error| error.to_string())?;
        }
        let out = child.wait_with_output().map_err(|error| error.to_string())?;
        let err = String::from_utf8_lossy(&out.stderr);
        if out.status.success() && err.trim().is_empty() {
            Ok(())
        } else {
            Err(format!("the Keychain refused: {}", err.trim()))
        }
    }
}

impl SecretStore for Keychain {
    fn get(&self, account: &str) -> Option<String> {
        let mut cache = self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(hit) = cache.get(account) {
            return hit.clone();
        }
        let value = std::process::Command::new("/usr/bin/security")
            .args(["find-generic-password", "-s", &self.service, "-a", account, "-w"])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()
            .filter(|out| out.status.success())
            .map(|out| String::from_utf8_lossy(&out.stdout).trim_end_matches('\n').to_owned());
        cache.insert(account.to_owned(), value.clone());
        value
    }

    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        if !added_mcp::valid_value(value) {
            return Err("a value cannot hold a line break".into());
        }
        let line = format!("add-generic-password -U -s {} -a {} -w {}", Self::quote(&self.service), Self::quote(account), Self::quote(value));
        self.run_stdin(&line)?;
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(account.to_owned(), Some(value.to_owned()));
        Ok(())
    }

    fn delete(&self, account: &str) -> Result<(), String> {
        let _ = std::process::Command::new("/usr/bin/security")
            .args(["delete-generic-password", "-s", &self.service, "-a", account])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status();
        self.cache.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(account.to_owned(), None);
        Ok(())
    }
}

/// The store the app uses: the Keychain for the person's state, under a
/// service named for a redirected state dir; memory for a capture (its
/// state is throwaway, and it must never touch the Keychain).
pub fn secret_store() -> &'static dyn SecretStore {
    static MEMORY: std::sync::OnceLock<MemorySecrets> = std::sync::OnceLock::new();
    static KEYCHAIN: std::sync::OnceLock<Keychain> = std::sync::OnceLock::new();
    if cfg!(test) || crate::runtime::state_isolated() {
        return MEMORY.get_or_init(MemorySecrets::default);
    }
    KEYCHAIN.get_or_init(|| {
        let state = crate::store::support_dir();
        let default = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support/baaz"));
        if default.as_deref() == Some(state.as_path()) {
            Keychain::new(KEYCHAIN_SERVICE)
        } else {
            Keychain::new(format!("{KEYCHAIN_SERVICE} ({})", state.display()))
        }
    })
}

/// What one open passes: every stored server with its values read from
/// `secrets`, each value its own child variable
/// ([`added_mcp::AddedValue::var`]). A value the store no longer holds is
/// passed empty (the server says what it misses).
pub fn launch_list(state_dir: &Path, secrets: &dyn SecretStore) -> AddedMcp {
    let servers = load(state_dir)
        .into_iter()
        .enumerate()
        .map(|(index, server)| {
            let values = server.keys().iter().map(|key| (key.clone(), secrets.get(&server.account(key)).unwrap_or_default())).collect();
            let transport = match &server.transport {
                StoredTransport::Stdio { command, args, .. } => added_mcp::StoredTransport::Stdio { command, args },
                StoredTransport::Http { url, .. } => added_mcp::StoredTransport::Http { url },
            };
            added_mcp::server(index, &server.name, transport, values)
        })
        .collect();
    AddedMcp { servers }
}

/// A server as the sheet hands it over: its fields and its values. A value
/// of `None` keeps the one already stored under that name (an edit that
/// left it untouched).
#[derive(Clone, PartialEq, Eq)]
pub struct Draft {
    /// Its name.
    pub name: String,
    /// How it runs, with the names of its values.
    pub transport: StoredTransport,
    /// One value per name in the transport's list, in order.
    pub values: Vec<Option<String>>,
}

impl std::fmt::Debug for Draft {
    /// Its fields, never its values.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let values: Vec<&str> = self.values.iter().map(|value| if value.is_some() { "<hidden>" } else { "<kept>" }).collect();
        f.debug_struct("Draft").field("name", &self.name).field("transport", &self.transport).field("values", &values).finish()
    }
}

/// Add `draft`, or replace the server named `replacing` with it: checked,
/// values into `secrets` first, then the file. A value left out
/// (`None`) keeps the stored one; a renamed server's values move; a name
/// the server no longer has is forgotten.
pub fn save(state_dir: &Path, secrets: &dyn SecretStore, draft: Draft, replacing: Option<&str>) -> Result<(), String> {
    check(&draft)?;
    let mut servers = load(state_dir);
    let old = replacing.and_then(|name| servers.iter().position(|server| server.name == name));
    if servers.iter().enumerate().any(|(at, server)| server.name.eq_ignore_ascii_case(&draft.name) && Some(at) != old) {
        return Err(format!("A server named {} is already added.", draft.name));
    }
    let server = StoredServer { name: draft.name.clone(), transport: draft.transport.clone() };
    let previous = old.map(|at| servers[at].clone());
    for (key, value) in server.keys().iter().zip(&draft.values) {
        let value = match value {
            Some(value) => value.clone(),
            None => previous.as_ref().filter(|old| old.keys().contains(key)).and_then(|old| secrets.get(&old.account(key))).unwrap_or_default(),
        };
        secrets.set(&server.account(key), &value)?;
    }
    if let Some(previous) = &previous {
        for key in previous.keys() {
            let account = previous.account(key);
            if !server.keys().iter().any(|kept| server.account(kept) == account) {
                let _ = secrets.delete(&account);
            }
        }
    }
    match old {
        Some(at) => servers[at] = server,
        None => servers.push(server),
    }
    write(state_dir, &servers)
}

/// Remove the server named `name` and forget its values.
pub fn remove(state_dir: &Path, secrets: &dyn SecretStore, name: &str) -> Result<(), String> {
    let mut servers = load(state_dir);
    let Some(at) = servers.iter().position(|server| server.name == name) else {
        return Err(format!("No server named {name}."));
    };
    let server = servers.remove(at);
    for key in server.keys() {
        let _ = secrets.delete(&server.account(key));
    }
    write(state_dir, &servers)
}

/// What is wrong with `draft`, in the sheet's words.
pub fn check(draft: &Draft) -> Result<(), String> {
    if !added_mcp::valid_server_name(&draft.name) {
        return Err("Name: letters, digits, - and _ only, and not baaz.".into());
    }
    let keys = match &draft.transport {
        StoredTransport::Stdio { command, env, .. } => {
            if command.trim().is_empty() {
                return Err("Command: say what to run.".into());
            }
            if let Some(bad) = env.iter().find(|key| !added_mcp::valid_env_key(key)) {
                return Err(format!("Environment: {bad} is not a variable name."));
            }
            env
        }
        StoredTransport::Http { url, headers } => {
            if !(url.starts_with("https://") || url.starts_with("http://")) || url.contains(char::is_whitespace) {
                return Err("URL: an http:// or https:// address.".into());
            }
            if let Some(bad) = headers.iter().find(|key| !added_mcp::valid_header_name(key)) {
                return Err(format!("Headers: {bad} is not a header name."));
            }
            headers
        }
    };
    if keys.len() != draft.values.len() {
        return Err("Every name needs a value.".into());
    }
    let mut seen = std::collections::HashSet::new();
    if let Some(twice) = keys.iter().find(|key| !seen.insert(key.to_ascii_lowercase())) {
        return Err(format!("{twice} is named twice."));
    }
    if draft.values.iter().flatten().any(|value| !added_mcp::valid_value(value)) {
        return Err("A value cannot hold a line break.".into());
    }
    Ok(())
}

/// The sheet's command line split as a shell would, without running one:
/// words separated by spaces; `"…"` and `'…'` keep spaces; `\` escapes the
/// next character outside single quotes. `(command, args)`.
pub fn split_command_line(line: &str) -> Result<(String, Vec<String>), String> {
    let mut words = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    let mut chars = line.trim().chars();
    while let Some(char) = chars.next() {
        match char {
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(inner) => word.push(inner),
                        None => return Err("Command: a ' is not closed.".into()),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => word.push(chars.next().ok_or("Command: a \" is not closed.")?),
                        Some(inner) => word.push(inner),
                        None => return Err("Command: a \" is not closed.".into()),
                    }
                }
            }
            '\\' => {
                in_word = true;
                if let Some(next) = chars.next() {
                    word.push(next);
                }
            }
            char if char.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut word));
                    in_word = false;
                }
            }
            char => {
                in_word = true;
                word.push(char);
            }
        }
    }
    if in_word {
        words.push(word);
    }
    let mut words = words.into_iter();
    let command = words.next().ok_or("Command: say what to run.")?;
    Ok((command, words.collect()))
}

/// The sheet's value lines (`KEY=value` for the environment, `Name: value`
/// for headers): one pair per non-blank line, split at the first `sep`,
/// the name trimmed and the value trimmed of surrounding spaces. A value
/// of exactly [`KEEP`] keeps the stored one (`None`).
pub fn parse_pairs(text: &str, sep: char) -> Result<(Vec<String>, Vec<Option<String>>), String> {
    let mut keys = Vec::new();
    let mut values = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let Some((key, value)) = line.split_once(sep) else {
            return Err(format!("“{line}” needs a {sep} between its name and its value."));
        };
        let value = value.trim();
        keys.push(key.trim().to_owned());
        values.push((value != KEEP).then(|| value.to_owned()));
    }
    Ok((keys, values))
}

/// What the sheet shows in place of a stored value when editing: leaving
/// it keeps the value.
pub const KEEP: &str = "••••••";

/// The sheet's value text for an edit of `server`: each name with [`KEEP`]
/// in place of its value (`=` or `: `).
pub fn edit_pairs(server: &StoredServer) -> String {
    let sep = match server.transport {
        StoredTransport::Stdio { .. } => "=",
        StoredTransport::Http { .. } => ": ",
    };
    server.keys().iter().map(|key| format!("{key}{sep}{KEEP}")).collect::<Vec<_>>().join("\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-mcp-store-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp");
        dir
    }

    fn stdio_draft(name: &str, token: Option<&str>) -> Draft {
        Draft {
            name: name.into(),
            transport: StoredTransport::Stdio { command: "python3".into(), args: vec!["echo_server.py".into()], env: vec!["API_TOKEN".into()] },
            values: vec![token.map(str::to_owned)],
        }
    }

    /// The Keychain stub: values go to the secret store, the file holds
    /// only their names; an edit that leaves a value keeps it; a rename
    /// moves it; remove forgets it.
    #[test]
    fn values_live_in_the_secret_store_and_never_in_the_file() {
        let state = temp("values");
        let secrets = MemorySecrets::default();
        save(&state, &secrets, stdio_draft("docs", Some("tok-123")), None).expect("added");
        let http = Draft {
            name: "web".into(),
            transport: StoredTransport::Http { url: "https://mcp.example.test/v1".into(), headers: vec!["Authorization".into()] },
            values: vec![Some("Bearer web-456".into())],
        };
        save(&state, &secrets, http, None).expect("added");
        let text = std::fs::read_to_string(path(&state)).expect("file");
        assert!(!text.contains("tok-123") && !text.contains("web-456"), "no value in the file: {text}");
        assert!(text.contains("API_TOKEN") && text.contains("Authorization"), "names are kept: {text}");
        assert_eq!(secrets.get("docs/env/API_TOKEN").as_deref(), Some("tok-123"));
        assert_eq!(secrets.get("web/header/Authorization").as_deref(), Some("Bearer web-456"));

        let launch = launch_list(&state, &secrets);
        assert_eq!(launch.child_env(), [("BAAZ_MCP_0_E0".to_owned(), "tok-123".to_owned()), ("BAAZ_MCP_1_H0".into(), "Bearer web-456".into())]);

        // An edit that keeps the value, renaming the server: the value moves.
        save(&state, &secrets, stdio_draft("docs2", None), Some("docs")).expect("edited");
        assert_eq!(secrets.get("docs2/env/API_TOKEN").as_deref(), Some("tok-123"), "kept through the rename");
        assert_eq!(secrets.get("docs/env/API_TOKEN"), None, "the old name's value is forgotten");
        assert_eq!(load(&state).iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["docs2", "web"], "edited in place");

        // A duplicate name is refused; remove forgets the values.
        assert!(save(&state, &secrets, stdio_draft("WEB", Some("x")), None).is_err());
        remove(&state, &secrets, "web").expect("removed");
        assert_eq!(secrets.get("web/header/Authorization"), None);
        assert_eq!(load(&state).len(), 1);
        let _ = std::fs::remove_dir_all(&state);
    }

    /// A value reaches `security -i` on its stdin as one quoted word, so a
    /// quote or backslash in it cannot end the word early.
    #[test]
    fn a_keychain_value_is_one_quoted_word() {
        assert_eq!(Keychain::quote(r#"a b"c\d"#), r#""a b\"c\\d""#);
    }

    #[test]
    fn the_sheet_text_parses_like_a_shell_line_and_value_lines() {
        assert_eq!(
            split_command_line(r#"npx -y "@scope/server name" 'a b' c\ d"#).expect("splits"),
            ("npx".to_owned(), vec!["-y".to_owned(), "@scope/server name".into(), "a b".into(), "c d".into()])
        );
        assert!(split_command_line("  ").is_err());
        assert!(split_command_line("npx 'open").is_err());
        let (keys, values) = parse_pairs("API_KEY=abc=def\n\n USER = me \nOLD=••••••", '=').expect("pairs");
        assert_eq!(keys, ["API_KEY", "USER", "OLD"]);
        assert_eq!(values, [Some("abc=def".to_owned()), Some("me".into()), None]);
        assert!(parse_pairs("nothing here", '=').is_err());
        let (keys, values) = parse_pairs("Authorization: Bearer x", ':').expect("headers");
        assert_eq!((keys[0].as_str(), values[0].as_deref()), ("Authorization", Some("Bearer x")));
    }

    #[test]
    fn a_draft_is_checked_before_anything_is_kept() {
        let bad = [
            Draft { name: "baaz".into(), ..stdio_draft("x", Some("v")) },
            Draft { name: "a b".into(), ..stdio_draft("x", Some("v")) },
            Draft { transport: StoredTransport::Stdio { command: "x".into(), args: vec![], env: vec!["1BAD".into()] }, ..stdio_draft("x", Some("v")) },
            Draft { transport: StoredTransport::Http { url: "ftp://x".into(), headers: vec![] }, values: vec![], ..stdio_draft("x", None) },
            Draft { values: vec![Some("a\nb".into())], ..stdio_draft("x", None) },
        ];
        let state = temp("check");
        let secrets = MemorySecrets::default();
        for draft in bad {
            assert!(save(&state, &secrets, draft.clone(), None).is_err(), "{draft:?}");
        }
        assert!(load(&state).is_empty() && secrets.get("x/env/API_TOKEN").is_none(), "nothing kept");
        let _ = std::fs::remove_dir_all(&state);
    }
}

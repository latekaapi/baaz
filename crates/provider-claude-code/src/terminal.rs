//! The terminal relay's Claude Code leg: one MCP config file per session.
//!
//! The adapter already speaks `--mcp-config <path> --strict-mcp-config`
//! ([`crate::argv`]); this module owns what that file contains for the
//! terminal route: the `mcp-bridge` relay as a stdio server named `baaz`,
//! pointed at the socket service for exactly one session. `--strict-mcp-config`
//! stays on every launch that carries the file, so a Baaz session sees
//! Baaz's tools and the servers the person added in Baaz (a third file,
//! `<session>-added.json`, docs/90 4.6: [`added_mcp_value`]) and nothing
//! else (docs/18-claude-code.md §4) — in particular never the operator's
//! own connectors.
//!
//! With Settings › MCP's "Use my own MCP servers" on, the strict flag goes
//! and a second file rides beside the bridge's: the person's own servers
//! from their `~/.claude.json` ([`own_mcp_servers`], `<session>-own.json`),
//! which Baaz's own Claude home would otherwise never see.
//!
//! Files live under `<support_dir>/mcp/<session>.json`, written atomically:
//! a crash mid-write leaves the previous config rather than half of the
//! next one. Session ids are UUIDs; anything shaped like a path is refused
//! rather than served.

use std::io;
use std::path::{Path, PathBuf};

/// The MCP server name the bridge registers under on every route.
pub const SERVER_NAME: &str = "baaz";

/// The bridge's argv tail for one session: `--terminal --socket <sock>
/// --session <id>`, exactly what `mcp-bridge --terminal` parses.
pub fn bridge_args(socket: &Path, session_id: &str) -> Vec<String> {
    vec![
        "--terminal".to_owned(),
        "--socket".to_owned(),
        socket.to_string_lossy().into_owned(),
        "--session".to_owned(),
        session_id.to_owned(),
    ]
}

/// The file's whole content: `{"mcpServers": {"baaz": {"type": "stdio",
/// "command": <bridge>, "args": [...], "env": {BAAZ_BRIDGE_TOKEN: …}}}}`
/// (the token: docs/85 10.0) — the shape the CLI's
/// `--mcp-config` accepts (see docs/18-claude-code.md §4).
pub fn mcp_config_value(bridge: &Path, socket: &Path, session_id: &str) -> serde_json::Value {
    serde_json::json!({
        "mcpServers": {
            SERVER_NAME: {
                "type": "stdio",
                "command": bridge.to_string_lossy(),
                "args": bridge_args(socket, session_id),
                "env": { provider::bridge_token::ENV: provider::bridge_token::token_for(session_id) },
            }
        }
    })
}

/// The person's own MCP servers a session in `workspace` loads when Settings ›
/// MCP's "Use my own MCP servers" is on, from the text of their
/// `~/.claude.json`: user scope (the top-level `mcpServers`, where `claude
/// mcp add -s user` writes) plus local scope for that folder
/// (`projects[<workspace>].mcpServers`, where a plain `claude mcp add` run
/// in it writes), the folder's winning a name both define as the CLI's own
/// precedence does — never one named `baaz`, which is Baaz's own. Baaz runs
/// Claude Code with its own `CLAUDE_CONFIG_DIR` ([`crate::home`]), whose
/// `.claude.json` is not that file, so these reach a session only through
/// [`write_own_mcp_config`]. Text that does not parse holds none.
pub fn own_mcp_servers(claude_json: &str, workspace: Option<&str>) -> serde_json::Map<String, serde_json::Value> {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(claude_json) else {
        return serde_json::Map::new();
    };
    let servers = |value: Option<&serde_json::Value>| value.and_then(|v| v.get("mcpServers")).and_then(|v| v.as_object()).cloned().unwrap_or_default();
    let mut out = servers(Some(&value));
    if let Some(folder) = workspace.map(|w| w.trim_end_matches('/')).filter(|w| !w.is_empty()) {
        out.extend(servers(value.get("projects").and_then(|p| p.get(folder))));
    }
    out.remove(SERVER_NAME);
    out
}

/// Write the person's own servers (`servers`, from [`own_mcp_servers`]) for
/// `session_id` into `dir` as `<session>-own.json`, `{"mcpServers": …}` —
/// a second `--mcp-config` beside the bridge's (the CLI takes several) —
/// and return its path. Atomic like [`write_mcp_config`]. Written fresh at
/// every launch, so a server the person added since loads on the next one.
pub fn write_own_mcp_config(dir: &Path, session_id: &str, servers: &serde_json::Map<String, serde_json::Value>) -> io::Result<PathBuf> {
    if session_id.is_empty() || session_id.contains('/') || session_id.contains('\\') || session_id.contains('\0') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing a session id that is a path"));
    }
    std::fs::create_dir_all(dir)?;
    let path = own_mcp_config_path(dir, session_id);
    let text = serde_json::to_string_pretty(&serde_json::json!({ "mcpServers": servers })).map_err(io::Error::other)?;
    // Owner-only, like the `~/.claude.json` it copies: a server's `env` and
    // `headers` often hold tokens. Unique temporary per write (docs/90 1.2).
    provider::child_env::write_private_atomic(&path, text.as_bytes())?;
    Ok(path)
}

/// Where [`write_mcp_config`] puts `session_id`'s bridge config in `dir`.
pub fn mcp_config_path(dir: &Path, session_id: &str) -> PathBuf {
    dir.join(format!("{session_id}.json"))
}

/// Every file this module keeps for `session_id` in `dir` (its bridge,
/// own-servers and added-servers configs), whether or not it is there:
/// what goes when the session leaves. None for an id that is a path.
pub fn session_files(dir: &Path, session_id: &str) -> Vec<PathBuf> {
    if session_id.is_empty() || session_id.contains(['/', '\\', '\0']) || session_id == "." || session_id == ".." {
        return Vec::new();
    }
    vec![mcp_config_path(dir, session_id), own_mcp_config_path(dir, session_id), added_mcp_config_path(dir, session_id)]
}

/// Where [`write_own_mcp_config`] puts `session_id`'s file in `dir`.
pub fn own_mcp_config_path(dir: &Path, session_id: &str) -> PathBuf {
    dir.join(format!("{session_id}-own.json"))
}

/// The file-name ending of the added servers' `--mcp-config` file.
pub const ADDED_SUFFIX: &str = "-added.json";

/// The added servers' `--mcp-config` content (docs/90 4.6):
/// `{"mcpServers": {<name>: …}}`, a stdio server as `type: stdio` with its
/// command, arguments and `env`, an HTTP one as `type: http` with its URL
/// and headers. The on-disk representation uses environment references and
/// keeps its stdio wrapper for readers of this file. A launch instead
/// supplies each server's own values through the private descriptor.
pub fn added_mcp_value(added: &provider::added_mcp::AddedMcp) -> serde_json::Value {
    added_config(added, true)
}

/// Resolve each server's own fields for the private input at spawn.
pub(crate) fn private_added_config(added: &provider::added_mcp::AddedMcp) -> serde_json::Value {
    added_config(added, false)
}

fn added_config(added: &provider::added_mcp::AddedMcp, references: bool) -> serde_json::Value {
    use provider::added_mcp::AddedTransport;
    let fields = |values: &[provider::added_mcp::AddedValue]| -> serde_json::Map<String, serde_json::Value> {
        values.iter().map(|value| {
            let text = if references { format!("${{{}}}", value.var) } else { value.value.clone() };
            (value.key.clone(), serde_json::Value::String(text))
        }).collect()
    };
    let carriers: Vec<&str> = added.values().map(|value| value.var.as_str()).collect();
    let script = format!("unset {}; exec \"$0\" \"$@\"", carriers.join(" "));
    let servers: serde_json::Map<String, serde_json::Value> = added
        .servers
        .iter()
        .map(|server| {
            let entry = match &server.transport {
                AddedTransport::Stdio { command, args, env } if references && !carriers.is_empty() => {
                    let argv: Vec<&str> = ["-c", script.as_str(), command.as_str()].into_iter().chain(args.iter().map(String::as_str)).collect();
                    serde_json::json!({ "type": "stdio", "command": "/bin/sh", "args": argv, "env": fields(env) })
                }
                AddedTransport::Stdio { command, args, env } => serde_json::json!({ "type": "stdio", "command": command, "args": args, "env": fields(env) }),
                AddedTransport::Http { url, headers } => serde_json::json!({ "type": "http", "url": url, "headers": fields(headers) }),
            };
            (server.name.clone(), entry)
        })
        .collect();
    serde_json::json!({ "mcpServers": servers })
}

/// Write [`added_mcp_value`] for `session_id` into `dir` as
/// `<session>-added.json` and return its path. Atomic like
/// [`write_mcp_config`]; rewritten at every spawn.
pub fn write_added_mcp_config(dir: &Path, session_id: &str, added: &provider::added_mcp::AddedMcp) -> io::Result<PathBuf> {
    if session_id.is_empty() || session_id.contains('/') || session_id.contains('\\') || session_id.contains('\0') {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing a session id that is a path"));
    }
    std::fs::create_dir_all(dir)?;
    let path = added_mcp_config_path(dir, session_id);
    let text = serde_json::to_string_pretty(&added_mcp_value(added)).map_err(io::Error::other)?;
    provider::child_env::write_private_atomic(&path, text.as_bytes())?;
    Ok(path)
}

/// Where [`write_added_mcp_config`] puts `session_id`'s file in `dir`.
pub fn added_mcp_config_path(dir: &Path, session_id: &str) -> PathBuf {
    dir.join(format!("{session_id}{ADDED_SUFFIX}"))
}

/// What Claude Code's sessions connect besides Baaz's own server, for
/// Settings › MCP (docs/82 8.8, 8.9), read from the files they load: the
/// person's own user-scope servers from `~/.claude.json` (what "Use my own
/// MCP servers" passes to every launch, [`own_mcp_servers`]), the servers
/// in Baaz's own Claude home's `.claude.json` (the file `CLAUDE_CONFIG_DIR`
/// points the CLI at, [`crate::home`]), and the plugins `settings.json`
/// turns on (linked from the person's `~/.claude`). `scripted` reads the
/// recorded `fixtures/claude-code/mcp-*.json` instead (a capture never
/// reads the person's files). An unreadable file lists nothing.
pub fn mcp_listing(scripted: bool) -> provider::McpListing {
    const CONFIG: &str = include_str!("../../../fixtures/claude-code/mcp-claude.json");
    const SETTINGS: &str = include_str!("../../../fixtures/claude-code/mcp-settings.json");
    let home = crate::home::default_home();
    let owner = std::env::var_os("HOME").map(PathBuf::from).map(|home| home.join(".claude.json"));
    let (config_path, settings_path) = (home.join(".claude.json"), home.join("settings.json"));
    let (owner_text, config, settings) = if scripted {
        (CONFIG.to_owned(), String::new(), SETTINGS.to_owned())
    } else {
        (
            owner.as_ref().and_then(|path| std::fs::read_to_string(path).ok()).unwrap_or_default(),
            std::fs::read_to_string(&config_path).unwrap_or_default(),
            std::fs::read_to_string(&settings_path).unwrap_or_default(),
        )
    };
    let sources = if scripted {
        vec![PathBuf::from("~/.claude.json"), PathBuf::from("~/.claude/settings.json")]
    } else {
        owner.into_iter().chain([config_path, settings_path]).collect()
    };
    provider::McpListing {
        sources,
        entries: listed_mcp(&[&owner_text, &config], &settings),
        unlisted: "Servers added for one folder load in that folder's sessions; a project's .mcp.json and connectors on your claude.ai account load too. None of these is listed.",
    }
}

/// [`mcp_listing`]'s entries from the files' text: the user-scope servers
/// of each `.claude.json` (never `baaz`, never a project's own; a name in
/// both once), then the plugins `enabledPlugins` sets true, each by name
/// (a JSON object has no order to keep). Text that does not parse lists
/// nothing.
pub fn listed_mcp(claude_jsons: &[&str], settings_json: &str) -> Vec<provider::ConfiguredMcp> {
    let keys = |text: &str, field: &str, keep: &dyn Fn(&serde_json::Value) -> bool| -> Vec<String> {
        serde_json::from_str::<serde_json::Value>(text)
            .ok()
            .and_then(|value| value.get(field).and_then(|v| v.as_object()).cloned())
            .map(|map| map.into_iter().filter(|(_, v)| keep(v)).map(|(k, _)| k).collect())
            .unwrap_or_default()
    };
    let mut servers: Vec<String> = claude_jsons.iter().flat_map(|text| keys(text, "mcpServers", &|_| true)).filter(|name| name != SERVER_NAME).collect();
    servers.sort();
    servers.dedup();
    let mut plugins = keys(settings_json, "enabledPlugins", &|v| v.as_bool() == Some(true));
    plugins.sort();
    servers
        .into_iter()
        .map(|name| provider::ConfiguredMcp { name, plugin: false })
        .chain(plugins.into_iter().map(|name| provider::ConfiguredMcp { name, plugin: true }))
        .collect()
}

/// Write the config file for `session_id` into `dir` (`<support_dir>/mcp`)
/// and return its path, for `--mcp-config`. Atomic: written beside itself
/// and renamed, so a crash leaves the previous config.
pub fn write_mcp_config(
    dir: &Path,
    session_id: &str,
    bridge: &Path,
    socket: &Path,
) -> io::Result<PathBuf> {
    if session_id.is_empty()
        || session_id.contains('/')
        || session_id.contains('\\')
        || session_id.contains('\0')
    {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "refusing a session id that is a path"));
    }
    std::fs::create_dir_all(dir)?;
    let path = mcp_config_path(dir, session_id);
    let text = serde_json::to_string_pretty(&mcp_config_value(bridge, socket, session_id))
        .map_err(io::Error::other)?;
    // docs/90 1.2 (F-020): the temporary is unique per write (pid and a
    // counter), so two writes of one session's config — two opens racing —
    // never rename each other's file away.
    provider::child_env::write_private_atomic(&path, text.as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a session leaves in the config folder is exactly what the three
    /// writers write for it, and an id that is a path names nothing.
    #[test]
    fn a_sessions_files_are_the_ones_its_writers_write() {
        let dir = std::env::temp_dir().join(format!("cc-session-files-{}", std::process::id()));
        let written = vec![
            write_mcp_config(&dir, "s-1", Path::new("/bridge"), Path::new("/sock")).expect("bridge config"),
            write_own_mcp_config(&dir, "s-1", &serde_json::Map::new()).expect("own config"),
            write_added_mcp_config(&dir, "s-1", &provider::added_mcp::AddedMcp::default()).expect("added config"),
        ];
        assert_eq!(session_files(&dir, "s-1"), written);
        assert!(session_files(&dir, "../s-1").is_empty());
        assert!(session_files(&dir, "").is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// docs/90 1.2 (F-020): two threads writing one session's config at
    /// once, 100 times each, both always succeed and the file parses.
    #[test]
    fn concurrent_writes_of_one_config_never_collide() {
        let dir = std::env::temp_dir().join(format!("cc-mcp-race-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let writers: Vec<_> = (0..2)
            .map(|n| {
                let dir = dir.clone();
                std::thread::spawn(move || {
                    for _ in 0..100 {
                        write_mcp_config(&dir, "sess-race", Path::new("/bin/bridge"), Path::new(&format!("/tmp/s{n}.sock"))).expect("every write succeeds");
                    }
                })
            })
            .collect();
        for writer in writers {
            writer.join().expect("writer");
        }
        let text = std::fs::read_to_string(dir.join("sess-race.json")).expect("written");
        let _: serde_json::Value = serde_json::from_str(&text).expect("parses");
        let left: Vec<_> = std::fs::read_dir(&dir).expect("dir").filter_map(Result::ok).filter(|e| e.file_name() != "sess-race.json").collect();
        assert!(left.is_empty(), "no temporaries left: {left:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Settings › MCP's Claude Code list: the recorded home's two
    /// user-scope servers (Baaz's own and a project's left out), then the
    /// one plugin turned on; the scripted read never touches the person's
    /// files.
    #[test]
    fn the_mcp_listing_reads_user_servers_and_plugins_turned_on() {
        let listing = mcp_listing(true);
        let names: Vec<(&str, bool)> = listing.entries.iter().map(|e| (e.name.as_str(), e.plugin)).collect();
        assert_eq!(names, [("filesystem", false), ("linear", false), ("figma@claude-plugins", true)]);
        assert_eq!(listing.sources.len(), 2);
        assert_eq!(listing.sources[0], PathBuf::from("~/.claude.json"), "the person's own file: what the launch passes");
        assert!(listed_mcp(&["", "x"], "not json").is_empty(), "unreadable files list nothing");
        // Both files' servers, a name in both once, never `baaz`.
        let both = listed_mcp(&[r#"{"mcpServers":{"a":{},"baaz":{}}}"#, r#"{"mcpServers":{"a":{},"b":{}}}"#], "{}");
        assert_eq!(both.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(), ["a", "b"]);
    }

    /// docs/82 8.9: the person's own servers for a launch — user scope plus
    /// the launch folder's local scope (which wins a shared name), never
    /// `baaz`, never another folder's; unreadable text holds none.
    #[test]
    fn own_servers_are_user_scope_plus_the_folders_local_scope() {
        const OWNER: &str = include_str!("../../../fixtures/claude-code/mcp-claude.json");
        let names = |map: &serde_json::Map<String, serde_json::Value>| {
            let mut names = map.keys().cloned().collect::<Vec<_>>();
            names.sort();
            names
        };
        assert_eq!(names(&own_mcp_servers(OWNER, None)), ["filesystem", "linear"]);
        assert_eq!(names(&own_mcp_servers(OWNER, Some("/work"))), ["filesystem", "linear", "local-only"]);
        assert_eq!(names(&own_mcp_servers(OWNER, Some("/work/"))), ["filesystem", "linear", "local-only"], "a trailing slash is the same folder");
        assert_eq!(names(&own_mcp_servers(OWNER, Some("/elsewhere"))), ["filesystem", "linear"]);
        let local_wins = own_mcp_servers(r#"{"mcpServers":{"x":{"url":"user"}},"projects":{"/w":{"mcpServers":{"x":{"url":"local"}}}}}"#, Some("/w"));
        assert_eq!(local_wins["x"]["url"], "local");
        assert!(own_mcp_servers("not json", Some("/work")).is_empty());
        // The file a launch carries: `{"mcpServers": …}`, beside the bridge's.
        let dir = std::env::temp_dir().join(format!("baaz-own-mcp-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = write_own_mcp_config(&dir, "s-1", &own_mcp_servers(OWNER, None)).expect("written");
        assert_eq!(path, own_mcp_config_path(&dir, "s-1"));
        let back: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).expect("read")).expect("json");
        assert_eq!(back["mcpServers"]["linear"]["type"], "http");
        assert!(back["mcpServers"].get("baaz").is_none());
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("meta").permissions().mode() & 0o777;
            assert_eq!(mode, 0o600, "the copy is owner-only, like ~/.claude.json");
        }
        assert!(write_own_mcp_config(&dir, "../x", &serde_json::Map::new()).is_err(), "a pathy id refuses");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn bridge() -> PathBuf {
        PathBuf::from("/Applications/Baaz.app/Contents/MacOS/mcp-bridge")
    }

    fn socket() -> PathBuf {
        PathBuf::from("/tmp/baaz/run/terminal-1.sock")
    }

    #[test]
    fn the_file_is_a_stdio_server_for_the_session() {
        let value = mcp_config_value(&bridge(), &socket(), "s-9");
        assert_eq!(
            value["mcpServers"]["baaz"]["env"]["BAAZ_BRIDGE_TOKEN"],
            serde_json::json!(provider::bridge_token::token_for("s-9")),
            "the token rides the env (docs/85 10.0)"
        );
        let server = &value["mcpServers"]["baaz"];
        assert_eq!(server["type"], "stdio");
        assert_eq!(server["command"], bridge().to_string_lossy().as_ref());
        let args: Vec<String> = serde_json::from_value(server["args"].clone()).expect("args");
        assert_eq!(
            args,
            vec!["--terminal", "--socket", "/tmp/baaz/run/terminal-1.sock", "--session", "s-9"]
        );
        assert_eq!(value.as_object().expect("object").len(), 1, "nothing but mcpServers");
    }

    #[test]
    fn the_file_round_trips_and_pathy_ids_refuse() {
        let dir = std::env::temp_dir().join(format!("cc-terminal-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = write_mcp_config(&dir, "s-9", &bridge(), &socket()).expect("writes");
        assert_eq!(path, dir.join("s-9.json"));
        let back: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).expect("reads")).expect("parses");
        assert_eq!(back, mcp_config_value(&bridge(), &socket(), "s-9"));
        assert!(write_mcp_config(&dir, "../escape", &bridge(), &socket()).is_err());
        assert!(write_mcp_config(&dir, "", &bridge(), &socket()).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}

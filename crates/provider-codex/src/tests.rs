use super::*;

/// docs/90 4.6: the servers the person added ride as one full-table
/// `-c mcp_servers.<name>={…}` each, last; every value only as a child
/// variable the table names (`env_vars`, `env_http_headers`), never on
/// the argv. The stdio server's shell line hands the fixture server
/// (no network) its value under its own name: run here exactly as Codex
/// would run it, from the table's own command and args.
/// an attached file and the typed words are two paragraphs.
#[test]
fn an_attached_files_text_never_runs_into_the_typed_words() {
    let text = |t: &str| SubmissionPart::Text(t.into());
    let (joined, _) = CodexAdapter::split_parts(&[text("--- file: a.txt ---\nlast line"), text("fix this")]);
    assert_eq!(joined, "--- file: a.txt ---\nlast line\n\nfix this");
    let image = SubmissionPart::Image { base64_data: "QUJD".into(), media_type: "image/png".into(), size: None };
    let (words, images) = CodexAdapter::split_parts(&[text("fix this"), image]);
    assert_eq!(words, "fix this");
    assert_eq!(images, ["data:image/png;base64,QUJD"]);
}

#[test]
fn shell_exclusions_survive_a_missing_owner_config() {
    let root = std::env::temp_dir().join(format!("codex-retained-policy-{}", std::process::id()));
    let owner = root.join("owner");
    let adapter = CodexAdapter::new("stand-in").with_home(owner.clone());
    adapter.set_state_dir(root.join("state"));
    let config = crate::home::owner_home_dir(&owner).join("config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "[shell_environment_policy]\nexclude = ['PAYROLL_*']\n").unwrap();
    adapter.prepare_home();
    std::fs::remove_file(config).unwrap();
    adapter.prepare_home();
    let args = adapter.spawn_args_for("retained");
    let policy = args.iter().find(|arg| arg.starts_with("shell_environment_policy.exclude=")).unwrap();
    assert!(policy.contains("PAYROLL_*"), "{policy}");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn shell_tools_exclude_mcp_credentials() {
    use provider::added_mcp::{server, AddedMcp, StoredTransport};
    let owner = std::env::temp_dir().join(format!("codex-shell-policy-{}", std::process::id()));
    let config = owner.join(".codex");
    std::fs::create_dir_all(&config).unwrap();
    std::fs::write(config.join("config.toml"), "[shell_environment_policy]\nexclude = ['OWNER_*']\n").unwrap();
    let adapter = CodexAdapter::new("codex-must-never-spawn").with_home(owner.clone());
    adapter.set_state_dir(owner.join("state"));
    adapter.prepare_home();
    adapter.set_terminal_relay(TerminalRelay { bridge: "/bridge".into(), socket: "/socket".into() });
    adapter.set_added_mcp(AddedMcp { servers: vec![
        server(3, "echo", StoredTransport::Stdio { command: "echo", args: &[] }, vec![("A".into(), "one".into()), ("B".into(), "two".into())]),
        server(5, "web", StoredTransport::Http { url: "https://example.test" }, vec![("Authorization".into(), "three".into())]),
    ] });
    let args = adapter.spawn_args_for("shell-policy");
    let policy = args.windows(2).filter(|pair| pair[0] == "-c")
        .find_map(|pair| pair[1].strip_prefix("shell_environment_policy.exclude=")).expect("shell exclude policy");
    let patterns: Vec<String> = serde_json::from_str(policy).expect("quoted glob list");
    assert!(patterns.iter().any(|p| p == "OWNER_*"));
    std::fs::remove_dir_all(owner).unwrap();
    for (name, _) in adapter.resume_env_for("shell-policy") {
        if name == provider::bridge_token::ENV || name.starts_with(provider::added_mcp::VAR_PREFIX) {
            assert!(patterns.iter().any(|p| p == &name || p.strip_suffix('*').is_some_and(|prefix| name.starts_with(prefix))), "missing {name}");
        }
    }
}

#[test]
fn added_servers_ride_as_overrides_and_their_values_only_as_child_variables() {
    use provider::added_mcp::{server, AddedMcp, StoredTransport};
    let root = std::env::temp_dir().join(format!("codex-added-mcp-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("root");
    let echo = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/mcp/echo_server.py");
    let dump = root.join("dump.ndjson");
    let echo_args = vec![echo.to_string_lossy().into_owned(), dump.to_string_lossy().into_owned()];
    let plain_args = vec!["-y".to_owned(), "pkg".to_owned()];
    let added = AddedMcp {
        servers: vec![
            server(0, "echo", StoredTransport::Stdio { command: "python3", args: &echo_args }, vec![("PROBE_TOKEN".into(), "codex-stdio-s3cret".into())]),
            server(1, "plain", StoredTransport::Stdio { command: "npx", args: &plain_args }, vec![]),
            server(2, "web", StoredTransport::Http { url: "https://mcp.example.test/v1" }, vec![("Authorization".into(), "Bearer codex-http-s3cret".into())]),
        ],
    };
    let adapter = CodexAdapter::new("codex-must-never-spawn");
    adapter.set_added_mcp(added);
    let script = r#"export PROBE_TOKEN="$BAAZ_MCP_0_E0"; exec "$0" "$@""#;
    for use_own in [false, true] {
        adapter.set_use_own_mcp(use_own);
        let args = adapter.spawn_args_for("s-1");
        assert!(!args.iter().any(|arg| arg.contains("s3cret")), "no value on the argv: {args:?}");
        let tables: Vec<&String> = args.iter().filter(|arg| arg.starts_with("mcp_servers.echo=") || arg.starts_with("mcp_servers.plain=") || arg.starts_with("mcp_servers.web=")).collect();
        assert_eq!(
            tables,
            [
                &format!(
                    "mcp_servers.echo={{command=\"/bin/sh\",args=[\"-c\",{},\"python3\",{},{}],env_vars=[\"BAAZ_MCP_0_E0\"]}}",
                    crate::terminal::toml_string(script),
                    crate::terminal::toml_string(&echo_args[0]),
                    crate::terminal::toml_string(&echo_args[1])
                ),
                &"mcp_servers.plain={command=\"npx\",args=[\"-y\",\"pkg\"]}".to_owned(),
                &"mcp_servers.web={url=\"https://mcp.example.test/v1\",env_http_headers={\"Authorization\"=\"BAAZ_MCP_2_H0\"}}".to_owned(),
            ],
            "use_own={use_own}"
        );
        assert_eq!(args.iter().rev().take(6).filter(|arg| arg.starts_with("mcp_servers.")).count(), 3, "the added tables come last: {args:?}");
    }
    let env = adapter.child_env();
    assert!(env.contains(&("BAAZ_MCP_0_E0".to_owned(), "codex-stdio-s3cret".to_owned())), "{env:?}");
    assert!(env.contains(&("BAAZ_MCP_2_H0".to_owned(), "Bearer codex-http-s3cret".to_owned())), "{env:?}");
    // The shell line, run as the table says, with only the child's
    // variable set: the server sees the value under its own name.
    let status = std::process::Command::new("/bin/sh")
        .args(["-c", script, "python3"])
        .args(&echo_args)
        .env("BAAZ_MCP_0_E0", "codex-stdio-s3cret")
        .stdin(std::process::Stdio::null())
        .status()
        .expect("sh runs");
    assert!(status.success());
    let seen = std::fs::read_to_string(&dump).expect("the fixture wrote its dump");
    assert!(seen.contains(r#""PROBE_TOKEN": "codex-stdio-s3cret""#), "{seen}");
    let _ = std::fs::remove_dir_all(&root);
}

/// docs/90 11.8: every child whose argv names the bridge has its
/// session's token in its environment — an open's, a resume's, an imported
/// resume's — and on no argv; without the relay there is none.
#[test]
fn the_bridge_token_reaches_the_child_by_environment_only() {
    let adapter = CodexAdapter::new("codex-must-never-spawn");
    adapter.set_state_dir(std::path::PathBuf::from("/tmp/baaz-state"));
    assert!(!adapter.resume_env_for("s-tok").iter().any(|(var, _)| var == "BAAZ_BRIDGE_TOKEN"), "no relay, no token");
    adapter.set_terminal_relay(TerminalRelay { bridge: "/b/mcp-bridge".into(), socket: "/s.sock".into() });
    let token = provider::bridge_token::token_for("s-tok");
    assert!(adapter.resume_env_for("s-tok").contains(&("BAAZ_BRIDGE_TOKEN".to_owned(), token.clone())));
    assert_eq!(adapter.bridge_env("s-tok"), Some(("BAAZ_BRIDGE_TOKEN".to_owned(), token.clone())), "what an open adds");
    let args = adapter.spawn_args_for("s-tok");
    assert!(!args.iter().any(|arg| arg.contains(&token)), "{args:?}");
    assert!(args.contains(&"mcp_servers.baaz.env_vars=[\"BAAZ_BRIDGE_TOKEN\"]".to_owned()), "{args:?}");
}

/// A-009: a child with the bridge has Baaz's `open` first on its `PATH`
/// and as `BROWSER`, with the variables the shim needs — the session's open
/// ticket, never its bridge token, for the shell — on an open and a resume;
/// without the relay it keeps the system's `open`.
#[test]
fn a_child_with_the_bridge_opens_pages_in_baaz() {
    let state = std::env::temp_dir().join(format!("codex-open-shim-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&state);
    let adapter = CodexAdapter::new("codex-must-never-spawn");
    adapter.set_state_dir(state.clone());
    assert!(adapter.open_env("s-open").is_empty(), "no relay, no shim");
    adapter.set_terminal_relay(TerminalRelay { bridge: "/b/mcp-bridge".into(), socket: "/s.sock".into() });
    let shim = state.join("bin").join("open");
    for env in [adapter.open_env("s-open"), adapter.resume_env_for("s-open")] {
        let get = |key: &str| env.iter().rev().find(|(name, _)| name == key).map(|(_, value)| value.clone()).unwrap_or_default();
        assert!(get("PATH").starts_with(&format!("{}:", state.join("bin").display())), "{env:?}");
        assert_eq!(get("BROWSER"), shim.display().to_string());
        assert_eq!(get(provider::open_shim::SESSION_ENV), "s-open");
        assert_eq!(get(provider::open_shim::SOCKET_ENV), "/s.sock");
        assert_eq!(get(provider::open_shim::BRIDGE_ENV), "/b/mcp-bridge");
        assert_eq!(get(provider::open_shim::TICKET_ENV), provider::bridge_token::open_ticket_for("s-open"));
    }
    assert!(shim.is_file(), "the script is written");
    let _ = std::fs::remove_dir_all(&state);
}

/// every Codex child gets the CLAUDE.md fallback exactly
/// once, on the argv, bridge or not.
#[test]
fn every_child_reads_claude_md_when_a_repo_has_no_agents_md() {
    let adapter = CodexAdapter::new("codex-must-never-spawn");
    for use_own in [false, true] {
        adapter.set_use_own_mcp(use_own);
        let args = adapter.spawn_args_for("s-1");
        assert_eq!(args.iter().filter(|arg| *arg == r#"project_doc_fallback_filenames=["CLAUDE.md"]"#).count(), 1, "{args:?}");
    }
}

/// docs/88 C.3/C.4: with the person's own servers off, one key turns
/// every plugin off — including one installed remotely that
/// `config.toml` never names (the fixture home below) — and no
/// per-plugin key is needed; with them on, plugins stay. Install
/// suggestions are off either way.
#[test]
fn plugins_go_off_by_one_key_and_suggestions_always() {
    let dir = std::env::temp_dir().join(format!("codex-plugins-off-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let owner = dir.join("owner").join(".codex");
    // A remotely installed plugin: on disk under plugins/cache, absent
    // from config.toml.
    std::fs::create_dir_all(owner.join("plugins/cache/openai-curated-remote/remote-only/1.0/skills/x")).expect("plugin dir");
    std::fs::write(owner.join("config.toml"), "[plugins.\"pdf@openai-primary-runtime\"]\nenabled = true\n").expect("config");
    let adapter = CodexAdapter::new(NO_CLI).with_home(dir.join("owner"));
    adapter.set_state_dir(dir.join("state"));
    adapter.set_use_own_mcp(false);
    let off = adapter.spawn_args_for("s-1");
    assert_eq!(off.iter().filter(|arg| *arg == "features.plugins=false").count(), 1, "{off:?}");
    assert!(!off.iter().any(|arg| arg.starts_with("plugins.")), "no per-plugin key: {off:?}");
    assert_eq!(off.iter().filter(|arg| *arg == "features.tool_suggest=false").count(), 1, "{off:?}");
    adapter.set_use_own_mcp(true);
    let own = adapter.spawn_args_for("s-1");
    assert!(!own.iter().any(|arg| arg.contains("features.plugins")), "own servers keep plugins: {own:?}");
    assert!(!own.iter().any(|arg| arg.starts_with("mcp_servers.")), "nor disable servers: {own:?}");
    assert_eq!(own.iter().filter(|arg| *arg == "features.tool_suggest=false").count(), 1, "{own:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

/// Baaz's note rides `thread/start` and every
/// `thread/resume` as the same bytes — the stored ones, even after this
/// build's wording changed — and a compaction sends nothing (Codex keeps
/// developer instructions through one: probed live 25 Nov 2026).
#[test]
fn the_note_rides_start_and_resume_byte_identical() {
    let dir = std::env::temp_dir().join(format!("codex-note-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let adapter = CodexAdapter::new("codex-must-never-spawn");
    adapter.set_state_dir(dir.clone());
    let note = adapter.compose_note();
    let start = child::thread_start_request(1, "/w", "m", None, Some(&note));
    provider::note::store(&dir, "thread-9", &note);
    let resume = child::thread_resume_request(2, "thread-9", None, Some(&adapter.note_for("thread-9")));
    assert_eq!(start["params"]["developerInstructions"], serde_json::json!(note));
    assert_eq!(resume["params"]["developerInstructions"], start["params"]["developerInstructions"], "byte-identical on resume");
    // A later build's wording never reaches a session opened before it.
    let stored = provider::note::stored_path(&dir, "thread-9").expect("a path");
    std::fs::write(&stored, "the wording it opened with").expect("write");
    assert_eq!(adapter.note_for("thread-9"), "the wording it opened with");
    let compact = child::thread_compact_request(3, "thread-9");
    assert!(compact["params"].get("developerInstructions").is_none(), "a compaction re-sends nothing");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The program an adapter that must never spawn is built with: a path
/// that cannot exist, so a regression that starts a child fails to
/// spawn instead of reaching the installed CLI (the no-real-CLI
/// ratchet, `provider/tests/no_real_cli.rs`).
const NO_CLI: &str = "/nonexistent/baaz-test/codex";
use crate::frame::decode_line;

fn rate_push() -> &'static str {
    r#"{"method":"account/rateLimits/updated","params":{"rateLimits":{"limitId":"codex","limitName":null,"primary":{"usedPercent":19,"windowDurationMins":10080,"resetsAt":1790588038},"secondary":null,"credits":{"hasCredits":false,"unlimited":false,"balance":"0"},"individualLimit":null,"planType":"prolite","rateLimitReachedType":null}}}"#
}

#[test]
fn read_account_is_false_until_a_push_is_seen() {
    // Fresh adapter: no push observed, so no login claimed. A hardcoded
    // `true` fails this test. No process is spawned.
    let adapter = CodexAdapter::new(NO_CLI);
    let ack = adapter.dispatch(Command::ReadAccount).expect("account reads");
    assert!(
        matches!(ack, Ack::Account { signed_in: false, label: None, .. }),
        "no push seen, no login claimed: {ack:?}"
    );
}

/// A scripted `codex app-server`: answers `--version`, the handshake,
/// one catalog page, `thread/start`, and the rate-limits read, logging
/// every client→server method it saw. Written to a temp dir so the
/// test spawns a real child over a real pipe — scripted RPC, no
/// network, no owner credential.
fn scripted_server() -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "baaz-codex-fake-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    std::fs::create_dir_all(&dir).expect("temp dir");
    let log = dir.join("methods.log");
    let script = dir.join("fake-codex");
    let body = r#"#!/usr/bin/env python3
import json, os, sys
if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("codex-cli 0.200.0")
    sys.exit(0)
log = os.environ["FAKE_CODEX_LOG"]
with open(log + ".env", "w") as out:
    out.write("|".join(os.environ.get(name, "") for name in
                       ("BAAZ_WORKTREE_PATH", "BAAZ_PROJECT_ROOT", "BAAZ_PORT", "BAAZ_PORT_COUNT")))
seen = []
def result_for(method):
    if method == "model/list":
        return {"data": [{"id": "gpt-test", "displayName": "GPT Test", "isDefault": True}],
                "nextCursor": None}
    if method == "thread/start":
        return {"thread": {"id": "thread-1", "sessionId": "sess-1"}}
    if method == "thread/resume":
        return {"thread": {"id": "thread-1", "sessionId": "sess-1", "turns": [
            {"id": "stored-turn", "status": "completed", "items": [
                {"type": "agentMessage", "id": "stored-message", "text": "already displayed"}]},
            {"id": "active-turn", "status": "inProgress", "items": []}]},
                "model": "gpt-test"}
    if method == "thread/fork":
        return {"thread": {"id": "fork-thread", "sessionId": "fork-sess", "cwd": "/w", "turns": []},
                "model": "gpt-test"}
    if method == "account/rateLimits/read":
        return {"planType": "prolite",
                "primary": {"usedPercent": 85, "windowDurationMins": 10080,
                            "resetsAt": 1790588038},
                "secondary": None}
    return {}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        frame = json.loads(line)
    except ValueError:
        continue
    method = frame.get("method")
    if method:
        seen.append(method)
    if "id" in frame and method:
        sys.stdout.write(json.dumps({"id": frame["id"], "result": result_for(method)}) + "\n")
        sys.stdout.flush()
with open(log, "w") as handle:
    handle.write("\n".join(seen))
"#;
    std::fs::write(&script, body).expect("fake server writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&script).expect("fake metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&script, perms).expect("fake executable");
    }
    (script, log)
}

/// The source adapter validates the branch and returns its arguments.
/// Its own app-server never forks (a fork made there stays its writer,
/// and the branch's lane could never resume it) — and the branch's
/// adapter forks on its own app-server as the first thing it does,
/// answering the fork's real session. Scripted server only.
#[test]
fn a_branch_is_forked_by_its_own_app_server() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (script, source_log) = scripted_server();
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let adapter = |log: &std::path::Path| {
        std::env::set_var("FAKE_CODEX_LOG", log);
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home.clone());
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        adapter
    };
    let source = adapter(&source_log);
    source
        .dispatch(Command::OpenSession { request_id: "r-open".into(), workspace: None, model: Some("gpt-test".into()), model_provider: None, mode: None, env: Vec::new() })
        .expect("the source opens");
    let boundary = |turn: &str| Command::ForkSession {
        request_id: "other-branch".into(), session_id: "sess-1".into(),
        through_turn: Some(turn.into()), metadata_only: false, mode: None, workspace: None,
    };
    assert!(source.dispatch(boundary("turn-1")).is_err(), "an empty source accepted a foreign turn");
    source.fold.lock().unwrap().apply_resume_turns("thread-1", &[serde_json::json!({
        "id":"turn-1", "status":"completed", "items":[]
    })]);
    assert!(source.dispatch(boundary("other")).is_err(), "history accepted a missing turn");
    let ack = source
        .dispatch(Command::ForkSession {
            request_id: "branch-req".into(),
            session_id: "sess-1".into(),
            through_turn: Some("turn-1".into()),
            metadata_only: false,
            mode: None,
            workspace: Some("/wt/branch".into()),
        })
        .expect("the branch is prepared");
    // The source returns the client id. The branch server assigns the real id.
    let (id, fork) = ack.into_fork().expect("prepared branch");
    assert_eq!(id, "branch-req");
    assert_eq!(fork.as_ref().unwrap().through_turn.as_deref(), Some("turn-1"));

    let branch_log = source_log.with_file_name("branch-methods.log");
    let branch = adapter(&branch_log);
    let ack = branch
        .dispatch(Command::ResumeSession { fork, request_id: "r-2".into(), session_id: "branch-req".into(), cursor: None, metadata_only: false, mode: None, workspace: None, env: Vec::new() })
        .expect("the branch forks on its own app-server");
    assert!(matches!(&ack, Ack::Session { session_id, .. } if session_id == "fork-sess"), "the fork's real session: {ack:?}");
    // Only `thread/fork` answers the fork's session ("fork-sess").
    source.shutdown();
    branch.shutdown();

    let resumed_log = source_log.with_file_name("resumed-methods.log");
    let resumed = adapter(&resumed_log);
    let events = resumed.events();
    let ack = resumed.dispatch(Command::ResumeSession {
        fork: None, request_id: "reopen".into(), session_id: "sess-1".into(),
        cursor: None, metadata_only: true, mode: None, workspace: None, env: Vec::new(),
    }).expect("the cached transcript reopens");
    assert!(matches!(ack, Ack::Session { session_id, .. } if session_id == "sess-1"));
    assert!(!events.try_iter().any(|event| matches!(event, ProviderEvent::Deltas { deltas, .. }
        if deltas.iter().any(|delta| matches!(delta, aui_protocol::Delta::TurnFinished { turn_id, .. } if turn_id == "stored-turn")))),
        "metadata-only resume replayed the transcript");
    assert!(resumed.dispatch(boundary("stored-turn")).is_ok(), "metadata-only resume lost a valid fork boundary");
    assert!(resumed.dispatch(boundary("active-turn")).is_err(), "an in-progress turn is not a fork boundary");
    resumed.shutdown();
}

/// A scripted `codex app-server` for the effort tests: a catalog whose
/// one model (`gpt-test`) defaults to `medium`, a `thread/resume` whose
/// answer reports `FAKE_CODEX_RESUME_EFFORT` on `FAKE_CODEX_MODEL`,
/// and `turn/start`. Every client frame is logged as it arrives.
fn scripted_effort_server() -> (std::path::PathBuf, std::path::PathBuf) {
    let (dir, _) = seed_executable("effort", "unused", "");
    let log = dir.join("frames.log");
    let body = r#"#!/usr/bin/env python3
import json, os, sys, threading
if len(sys.argv) > 1 and sys.argv[1] == "--version":
    print("codex-cli 0.200.0")
    sys.exit(0)
log = open(os.environ["FAKE_CODEX_LOG"], "a", buffering=1)
if os.environ.get("FAKE_CODEX_ENV_LOG"):
    with open(os.environ["FAKE_CODEX_ENV_LOG"], "w") as seen:
        seen.write(json.dumps({"codexHome": os.environ.get("CODEX_HOME"), "cwd": os.getcwd(),
                               "port": os.environ.get("BAAZ_PORT")}))
out = threading.Lock()
def write(answer):
    with out:
        sys.stdout.write(json.dumps(answer) + "\n")
        sys.stdout.flush()
rate_delay = float(os.environ.get("FAKE_CODEX_RATE_DELAY") or 0)
models_delay = float(os.environ.get("FAKE_CODEX_MODELS_DELAY") or 0)
def result_for(method):
    if method == "model/list":
        return {"data": [{"id": "gpt-test", "displayName": "GPT Test", "isDefault": True,
                          "defaultReasoningEffort": "medium"}], "nextCursor": None}
    if method == "thread/resume":
        return {"thread": {"id": "thread-1", "sessionId": "sess-1", "turns": [],
                           "cwd": os.environ.get("FAKE_CODEX_RESUME_CWD") or ""},
                "model": os.environ["FAKE_CODEX_MODEL"],
                "reasoningEffort": os.environ["FAKE_CODEX_RESUME_EFFORT"]}
    if method == "turn/start":
        return {"turn": {"id": "turn-%d" % frame["id"]}}
    if method == "thread/start":
        params = frame.get("params") or {}
        return {"thread": {"id": "thread-1", "sessionId": "sess-1"},
                "approvalPolicy": params.get("approvalPolicy"), "sandbox": params.get("sandbox")}
    return {}
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        frame = json.loads(line)
    except ValueError:
        continue
    log.write(line + "\n")
    method = frame.get("method")
    if "id" in frame and method:
        answer = {"id": frame["id"], "result": result_for(method)}
        if method == "thread/resume" and os.environ.get("FAKE_CODEX_RESUME_ERROR"):
            answer = {"id": frame["id"], "error": {"code": -32600, "message": os.environ["FAKE_CODEX_RESUME_ERROR"]}}
        # The account read is a network round trip in the real server; a
        # delay here answers it late without holding up later requests.
        delay = rate_delay if method == "account/rateLimits/read" else (
            models_delay if method == "model/list" else 0)
        if delay:
            # A daemon: the fake exits with its stdin, never on a pending answer.
            timer = threading.Timer(delay, write, args=(answer,))
            timer.daemon = True
            timer.start()
        else:
            write(answer)
        # FAKE_CODEX_ASK_ON_TURN: the turn asks to run a command and never
        # ends it (a code-mode run waiting on a sibling), docs/90 2.11.
        if method == "turn/start" and os.environ.get("FAKE_CODEX_ASK_ON_TURN"):
            turn = answer["result"]["turn"]["id"]
            write({"method": "turn/started", "params": {"threadId": "thread-1",
                   "turn": {"id": turn, "status": "inProgress", "items": []}}})
            write({"id": 900, "method": "item/commandExecution/requestApproval",
                   "params": {"threadId": "thread-1", "turnId": turn, "itemId": "exec-1",
                              "command": "cat notes.md", "cwd": "/w",
                              "availableDecisions": ["accept", "cancel"]}})
            if os.environ.get("FAKE_CODEX_ASK_ON_TURN") == "withdraw":
                write({"method": "serverRequest/resolved", "params": {"threadId": "thread-1", "requestId": 900}})
            # "deaf": the child stops reading its stdin (N-03), then asks
            # something this client cannot serve, so Baaz's automatic
            # answer and the person's answer both fail to reach it.
            if os.environ.get("FAKE_CODEX_ASK_ON_TURN") == "deaf":
                write({"method": "thread/started", "params": {"thread": {"id": "thread-1", "sessionId": "sess-1"}}})
                os.close(0)
                import time
                time.sleep(0.3)
                write({"id": 901, "method": "item/unknownThing/request", "params": {"threadId": "thread-1"}})
                time.sleep(30)
        # FAKE_CODEX_CUT_OFF: the turn says a few words and is stopped.
        if method == "turn/start" and os.environ.get("FAKE_CODEX_CUT_OFF"):
            turn = answer["result"]["turn"]["id"]
            write({"method": "turn/started", "params": {"threadId": "thread-1",
                   "turn": {"id": turn, "status": "inProgress", "items": []}}})
            for words in ("one two ", "three"):
                write({"method": "item/agentMessage/delta", "params": {"threadId": "thread-1", "turnId": turn,
                       "itemId": "msg-1", "delta": words}})
            write({"method": "turn/completed", "params": {"threadId": "thread-1",
                   "turn": {"id": turn, "status": "interrupted", "items": []}}})
"#;
    let script = seed_executable_in(&dir, "fake-codex", body);
    (script, log)
}

/// Resume against [`scripted_effort_server`], then two Default turns:
/// the frames the fake saw, and the levels the chip was told.
fn resume_then_default_turns(model: &str, resume_effort: &str) -> (Vec<serde_json::Value>, Vec<Option<String>>) {
    let (frames, told, _) = resume_then_default_turns_timed(model, resume_effort, None);
    (frames, told)
}

/// A resume whose rollout is gone ("no rollout found for thread id …",
/// the real app-server's words) is refused typed `HistoryMissing`, so
/// the host says it has no saved history for the session instead of
/// "Codex stopped before it could answer".
#[test]
fn a_resume_with_no_rollout_is_refused_as_missing_history() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
    std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
    std::env::set_var("FAKE_CODEX_RESUME_ERROR", "no rollout found for thread id 01a1490e-a2b6-7b03-b824-2647504326ee");
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    let error = adapter
        .dispatch(Command::ResumeSession {
            fork: None,
            request_id: "r-resume".into(),
            session_id: "01a1490e-a2b6-7b03-b824-2647504326ee".into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: None,
            env: Vec::new(),
        })
        .expect_err("a resume with no rollout is refused");
    std::env::remove_var("FAKE_CODEX_RESUME_ERROR");
    assert_eq!(error.hint(), provider::RefusalHint::HistoryMissing, "typed: {error:?}");
    adapter.shutdown();
}

/// docs/90 a Stop mid-reply hands the words it cut off back to the
/// thread as the assistant's, so "continue from where you stopped" can.
#[test]
fn a_stopped_reply_is_given_back_to_the_thread() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_CUT_OFF", "1");
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    adapter
        .dispatch(Command::OpenSession {
            request_id: "r-open".into(),
            workspace: Some(scratch.to_string_lossy().into_owned()),
            model: Some("gpt-test".into()),
            model_provider: None,
            mode: None,
            env: Vec::new(),
        })
        .expect("opens");
    adapter
        .dispatch(Command::SubmitInput {
            request_id: "r-turn".into(),
            session_id: "sess-1".into(),
            parts: vec![SubmissionPart::Text("count in words".into())],
            effort: None,
            display_text: None,
        })
        .expect("the turn starts");
    std::env::remove_var("FAKE_CODEX_CUT_OFF");
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    let given = loop {
        let seen = std::fs::read_to_string(&log).unwrap_or_default();
        let frames: Vec<serde_json::Value> = seen.lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        if let Some(frame) = method_frames(&frames, "thread/inject_items").first() {
            break (*frame).clone();
        }
        assert!(std::time::Instant::now() < deadline, "the words never came back: {seen}");
        std::thread::sleep(std::time::Duration::from_millis(50));
    };
    assert_eq!(given["params"]["threadId"], "thread-1");
    assert_eq!(
        given["params"]["items"],
        serde_json::json!([{"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "one two three"}]}])
    );
    adapter.shutdown();
}

/// docs/90 2.11: a Codex lane opened under the draft's Ask, then
/// Auto picked, then a message that sets a goal. `thread/goal/set` makes
/// Codex start a turn under the thread's held settings, so the pick must reach the thread before
/// the goal — and the `turn/start` still carries it.
#[test]
fn a_goal_set_after_a_mode_pick_starts_its_turn_in_the_picked_mode() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    adapter
        .dispatch(Command::OpenSession {
            request_id: "r-open".into(),
            workspace: Some(scratch.to_string_lossy().into_owned()),
            model: Some("gpt-test".into()),
            model_provider: None,
            mode: Some(PermissionMode::PromptUnmatched),
            env: Vec::new(),
        })
        .expect("opens under Ask");
    adapter
        .dispatch(Command::SelectApprovalMode {
            request_id: "r-mode".into(),
            session_id: "sess-1".into(),
            mode: PermissionMode::OnRequest,
        })
        .expect("Auto picked");
    adapter
        .dispatch(Command::SetGoal {
            request_id: "r-goal".into(),
            session_id: "sess-1".into(),
            objective: Some("every page has tests".into()),
            paused: false,
        })
        .expect("the goal is set");
    adapter
        .dispatch(Command::SubmitInput {
            request_id: "r-turn".into(),
            session_id: "sess-1".into(),
            parts: vec![SubmissionPart::Text("keep going until every page has tests".into())],
            display_text: None,
            effort: None,
        })
        .expect("the turn starts");
    drop(adapter);
    let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let method = |frame: &serde_json::Value| frame["method"].as_str().unwrap_or_default().to_owned();
    let goal_at = frames.iter().position(|frame| method(frame) == "thread/goal/set").expect("a goal was sent");
    let policy_before_goal = frames[..goal_at]
        .iter()
        .rev()
        .find_map(|frame| frame["params"]["approvalPolicy"].as_str().map(|policy| (method(frame), policy.to_owned())));
    assert_eq!(
        policy_before_goal.as_ref().map(|(_, policy)| policy.as_str()),
        Some("on-request"),
        "the goal's own turn starts under Auto, not the Ask the lane opened with: {policy_before_goal:?}"
    );
    let turn = frames.iter().find(|frame| method(frame) == "turn/start").expect("a turn/start");
    assert_eq!(turn["params"]["approvalPolicy"], "on-request", "the first turn/start carries the chip's mode");
}

/// docs/90 2.11: a pressed "This session" that reached Codex
/// takes the card's buttons at once — the adapter emits the Approving
/// face as it answers — though the command's item has not ended.
#[test]
fn a_press_that_reaches_codex_settles_the_card_before_the_item_ends() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_ASK_ON_TURN", "1");
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    let opened = adapter.dispatch(Command::OpenSession {
        request_id: "r-open".into(),
        workspace: Some(scratch.to_string_lossy().into_owned()),
        model: Some("gpt-test".into()),
        model_provider: None,
        mode: Some(PermissionMode::PromptUnmatched),
        env: Vec::new(),
    });
    let submitted = adapter.dispatch(Command::SubmitInput {
        request_id: "r-turn".into(),
        session_id: "sess-1".into(),
        parts: vec![SubmissionPart::Text("look around".into())],
        display_text: None,
        effort: None,
    });
    std::env::remove_var("FAKE_CODEX_ASK_ON_TURN");
    opened.expect("opens");
    submitted.expect("the turn starts");
    let events = adapter.events();
    let state_of = |event: &ProviderEvent| match event {
        ProviderEvent::Deltas { deltas, .. } => deltas.iter().find_map(|delta| match delta {
            aui_protocol::Delta::BlockAdded { block: aui_protocol::Block::Approval { state, .. }, .. }
            | aui_protocol::Delta::BlockUpdated { block: aui_protocol::Block::Approval { state, .. }, .. } => Some(state.clone()),
            _ => None,
        }),
        _ => None,
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    // The card goes up first, then the ask is parked answerable (and
    // tapped): wait for both, as a person's press does.
    let (mut carded, mut parked) = (false, false);
    while !(carded && parked) && std::time::Instant::now() < deadline {
        if let Ok(event) = events.recv_timeout(Duration::from_millis(100)) {
            carded |= state_of(&event) == Some(aui_protocol::ApprovalState::Pending);
            parked |= matches!(event, ProviderEvent::ApprovalRequested { .. });
        }
    }
    assert!(carded && parked, "the ask was carded and parked");
    adapter
        .dispatch(Command::DecideApproval {
            request_id: "r-decide".into(),
            session_id: "sess-1".into(),
            approval: "exec-1".into(),
            choice: "accept-for-session".into(),
            stage_token: None,
            feedback: None,
        })
        .expect("the press reaches Codex");
    let after: Vec<_> = events.try_iter().filter_map(|event| state_of(&event)).collect();
    assert_eq!(after, [aui_protocol::ApprovalState::Approving], "the press took the buttons at once");
    drop(adapter);
}

/// N-03: an answer that never reaches the agent is never reported as given.
/// The child stops reading its stdin with an approval waiting: Baaz's own
/// answer to its next request fails and the session's banner says so (a
/// `Notice`), and the person's press is refused with "did not receive your
/// answer", the request kept so the card can be answered again.
#[test]
fn an_answer_the_agent_never_receives_is_said_and_kept() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_ASK_ON_TURN", "deaf");
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    let opened = adapter.dispatch(Command::OpenSession {
        request_id: "r-open".into(),
        workspace: Some(scratch.to_string_lossy().into_owned()),
        model: Some("gpt-test".into()),
        model_provider: None,
        mode: Some(PermissionMode::PromptUnmatched),
        env: Vec::new(),
    });
    let submitted = adapter.dispatch(Command::SubmitInput {
        request_id: "r-turn".into(),
        session_id: "sess-1".into(),
        parts: vec![SubmissionPart::Text("look around".into())],
        display_text: None,
        effort: None,
    });
    std::env::remove_var("FAKE_CODEX_ASK_ON_TURN");
    opened.expect("opens");
    submitted.expect("the turn starts");
    let events = adapter.events();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let (mut parked, mut noticed) = (false, None);
    while !(parked && noticed.is_some()) && std::time::Instant::now() < deadline {
        if let Ok(event) = events.recv_timeout(Duration::from_millis(100)) {
            parked |= matches!(event, ProviderEvent::ApprovalRequested { .. });
            if let ProviderEvent::Notice { text, .. } = event {
                noticed = Some(text);
            }
        }
    }
    assert!(parked, "the ask was parked");
    let notice = noticed.expect("the failed automatic answer is said on the banner");
    assert!(notice.contains("did not receive"), "{notice}");
    let press = adapter.dispatch(Command::DecideApproval {
        request_id: "r-decide".into(),
        session_id: "sess-1".into(),
        approval: "exec-1".into(),
        choice: "accept".into(),
        stage_token: None,
        feedback: None,
    });
    let error = press.expect_err("an answer that never arrived is not accepted");
    assert!(error.title().contains("did not receive your answer"), "{error:?}");
    assert!(adapter.running().expect("still running").approval_kind("exec-1").is_some(), "the request is kept");
    drop(adapter);
}

/// docs/90 2.11b: an ask Codex settled itself (live: a stopped
/// subagent's) is not answerable any more — a late press is told so,
/// never written to a request Codex no longer holds ("could not find
/// callback for Integer(3)"), and its card already reads withdrawn.
#[test]
fn a_press_on_an_ask_codex_withdrew_is_refused_not_lost() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_ASK_ON_TURN", "withdraw");
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    let opened = adapter.dispatch(Command::OpenSession {
        request_id: "r-open".into(),
        workspace: Some(scratch.to_string_lossy().into_owned()),
        model: Some("gpt-test".into()),
        model_provider: None,
        mode: Some(PermissionMode::PromptUnmatched),
        env: Vec::new(),
    });
    let submitted = adapter.dispatch(Command::SubmitInput {
        request_id: "r-turn".into(),
        session_id: "sess-1".into(),
        parts: vec![SubmissionPart::Text("look around".into())],
        display_text: None,
        effort: None,
    });
    std::env::remove_var("FAKE_CODEX_ASK_ON_TURN");
    opened.expect("opens");
    submitted.expect("the turn starts");
    let events = adapter.events();
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    let mut withdrawn = false;
    while !withdrawn && std::time::Instant::now() < deadline {
        if let Ok(ProviderEvent::Deltas { deltas, .. }) = events.recv_timeout(Duration::from_millis(100)) {
            withdrawn |= deltas.iter().any(|delta| matches!(delta,
                aui_protocol::Delta::BlockUpdated { block: aui_protocol::Block::Approval { state: aui_protocol::ApprovalState::Cancelled { .. }, .. }, .. }));
        }
    }
    assert!(withdrawn, "the card reads withdrawn");
    let press = adapter.dispatch(Command::DecideApproval {
        request_id: "r-decide".into(),
        session_id: "sess-1".into(),
        approval: "exec-1".into(),
        choice: "accept".into(),
        stage_token: None,
        feedback: None,
    });
    assert!(press.as_ref().is_err_and(|error| error.is_unknown_approval()), "a late press is refused as gone: {press:?}");
    drop(adapter);
}

/// docs/90 a thread whose own folder is gone (its worktree landed
/// and was removed) moves to the folder the host keeps the session in
/// with its next turn, once; one whose folder is there never moves.
#[test]
fn a_thread_whose_folder_is_gone_moves_with_its_next_turn() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    for gone in [true, false] {
        let (script, log) = scripted_effort_server();
        let scratch = script.parent().expect("temp dir").join("homes");
        let (project, recorded) = (scratch.join("project"), scratch.join("worktree"));
        std::fs::create_dir_all(&project).expect("project");
        if !gone {
            std::fs::create_dir_all(&recorded).expect("worktree");
        }
        std::env::set_var("FAKE_CODEX_LOG", &log);
        std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
        std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
        std::env::set_var("FAKE_CODEX_RESUME_CWD", &recorded);
        let owner_home = scratch.join("owner-home");
        std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
        let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
        adapter.set_state_dir(scratch.join("state"));
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
        adapter
            .dispatch(Command::ResumeSession {
                fork: None,
                request_id: "r-resume".into(),
                session_id: "sess-1".into(),
                cursor: None,
                metadata_only: false,
                mode: None,
                workspace: Some(project.to_string_lossy().into_owned()),
                env: Vec::new(),
            })
            .expect("resumes");
        for turn in ["t-1", "t-2"] {
            adapter
                .dispatch(Command::SubmitInput {
                    request_id: turn.into(),
                    session_id: "sess-1".into(),
                    parts: vec![SubmissionPart::Text("hi".into())],
                    display_text: None,
                    effort: None,
                })
                .expect("turn starts");
        }
        drop(adapter);
        std::env::remove_var("FAKE_CODEX_RESUME_CWD");
        let frames: Vec<serde_json::Value> =
            std::fs::read_to_string(&log).unwrap_or_default().lines().filter_map(|line| serde_json::from_str(line).ok()).collect();
        let cwds: Vec<_> = method_frames(&frames, "turn/start").iter().map(|frame| frame["params"]["cwd"].as_str().map(str::to_owned)).collect();
        let moved = gone.then(|| project.to_string_lossy().into_owned());
        assert_eq!(cwds, [moved, None], "gone: {gone}");
    }
}

/// [`resume_then_default_turns`] plus how long the resume's ack took.
fn resume_then_default_turns_timed(
    model: &str,
    resume_effort: &str,
    models_delay: Option<&str>,
) -> (Vec<serde_json::Value>, Vec<Option<String>>, Duration) {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // Under the lock: the env is the process's, and every fake reads it.
    match models_delay {
        Some(delay) => std::env::set_var("FAKE_CODEX_MODELS_DELAY", delay),
        None => std::env::remove_var("FAKE_CODEX_MODELS_DELAY"),
    }
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_MODEL", model);
    std::env::set_var("FAKE_CODEX_RESUME_EFFORT", resume_effort);
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    let at = std::time::Instant::now();
    adapter
        .dispatch(Command::ResumeSession {
            fork: None,
            request_id: "r-resume".into(),
            session_id: "sess-1".into(),
            cursor: None,
            metadata_only: false,
            mode: None,
            workspace: None,
            env: Vec::new(),
        })
        .expect("resumes");
    let resumed_in = at.elapsed();
    for turn in ["t-1", "t-2"] {
        adapter
            .dispatch(Command::SubmitInput {
                request_id: turn.into(),
                session_id: "sess-1".into(),
                parts: vec![SubmissionPart::Text("hi".into())],
                display_text: None,
                effort: None,
            })
            .expect("turn starts");
    }
    let events = adapter.events();
    let mut told = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let ProviderEvent::EffortInForce { effort, .. } = event {
            told.push(effort);
        }
    }
    drop(adapter);
    let frames = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    (frames, told, resumed_in)
}

fn method_frames<'a>(frames: &'a [serde_json::Value], method: &str) -> Vec<&'a serde_json::Value> {
    frames.iter().filter(|frame| frame["method"] == method).collect()
}

/// docs/88 C.6: a turn re-sends neither a mode nor an effort the
/// thread already holds. The resume answers `OnRequest` at the model's
/// default (`medium`); a pick of that mode and that level leaves both
/// turns' `turn/start` with only `threadId`, `model` and `input`. A real
/// change rides once, and the turn after it is bare again.
#[test]
fn an_unchanged_turn_carries_only_thread_model_and_input() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
    std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    adapter
        .dispatch(Command::ResumeSession {
            fork: None,
            request_id: "r-resume".into(),
            session_id: "sess-1".into(),
            cursor: None,
            metadata_only: false,
            mode: Some(PermissionMode::OnRequest),
            workspace: None,
            env: Vec::new(),
        })
        .expect("resumes");
    let pick = |mode| {
        adapter
            .dispatch(Command::SelectApprovalMode { request_id: "m".into(), session_id: "sess-1".into(), mode })
            .expect("mode admitted");
    };
    let turn = |id: &str, effort: &str| {
        adapter
            .dispatch(Command::SubmitInput {
                request_id: id.into(),
                session_id: "sess-1".into(),
                parts: vec![SubmissionPart::Text("hi".into())],
                display_text: None,
                effort: Some(effort.into()),
            })
            .expect("turn starts");
    };
    pick(PermissionMode::OnRequest);
    turn("t-1", "medium");
    turn("t-2", "medium");
    pick(PermissionMode::AllowAll);
    turn("t-3", "high");
    turn("t-4", "high");
    drop(adapter);
    let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let turns = method_frames(&frames, "turn/start");
    assert_eq!(turns.len(), 4);
    let keys = |frame: &serde_json::Value| {
        let mut keys: Vec<String> = frame["params"].as_object().expect("params").keys().cloned().collect();
        keys.sort();
        keys
    };
    let bare = vec!["input".to_owned(), "model".to_owned(), "threadId".to_owned()];
    assert_eq!(keys(turns[0]), bare, "a pick the thread holds is not re-sent: {}", turns[0]);
    assert_eq!(keys(turns[1]), bare, "{}", turns[1]);
    assert_eq!(turns[2]["params"]["effort"], "high", "a change rides: {}", turns[2]);
    assert_eq!(turns[2]["params"]["approvalPolicy"], "never", "{}", turns[2]);
    assert_eq!(keys(turns[3]), bare, "the turn after a change is bare again: {}", turns[3]);
}

/// A resumed thread still at an earlier session's level reads that
/// level on the chip, and a Default turn resets it to the model's
/// default — once; the catalog is read once.
#[test]
fn a_resumed_thread_at_another_level_shows_it_and_resets_on_default() {
    let (frames, told) = resume_then_default_turns("gpt-test", "high");
    assert_eq!(told, vec![Some("high".to_owned())], "the chip reads the standing level");
    let turns = method_frames(&frames, "turn/start");
    assert_eq!(turns.len(), 2);
    assert_eq!(turns[0]["params"]["effort"], "medium", "Default resets to the model's default");
    assert!(turns[1]["params"].get("effort").is_none(), "nothing stands after the reset");
    assert_eq!(method_frames(&frames, "model/list").len(), 1, "resolved once");
}

/// A model the catalog does not list (an alias) has no level to reset
/// to: the catalog is still read once, never per turn, and the chip
/// reads the level actually in force instead of Default.
#[test]
fn an_alias_with_no_default_shows_the_level_in_force_and_never_refetches() {
    let (frames, told) = resume_then_default_turns("gpt-alias", "high");
    assert_eq!(told, vec![Some("high".to_owned()); 3], "on resume, then each Default turn");
    let turns = method_frames(&frames, "turn/start");
    assert!(turns.iter().all(|turn| turn["params"].get("effort").is_none()), "never a guessed level");
    assert_eq!(method_frames(&frames, "model/list").len(), 1, "resolved once, not per turn");
}

/// A cold `model/list` (3.4 s measured 2026-10-18) never holds a
/// resume's ack; a Default turn sent at once waits for the lookup, so
/// the chip and the reset are exactly what a synchronous read gave.
#[test]
fn a_slow_catalog_never_holds_the_resume_and_the_reset_still_lands() {
    let (frames, told, resumed_in) = resume_then_default_turns_timed("gpt-test", "high", Some("2"));
    assert!(resumed_in < Duration::from_millis(1_500), "the ack waited {resumed_in:?} on a 2 s catalog");
    assert_eq!(told, vec![Some("high".to_owned())], "the chip reads the standing level");
    let turns = method_frames(&frames, "turn/start");
    assert_eq!(turns[0]["params"]["effort"], "medium", "Default resets to the model's default");
    assert!(turns[1]["params"].get("effort").is_none(), "nothing stands after the reset");
    assert_eq!(method_frames(&frames, "model/list").len(), 1, "resolved once");
}

/// A resume acks on `thread/resume`, never on the account read after
/// it: that read is a network round trip (2.3–6.3 s measured
/// 2026-10-18) and a reopened session painted nothing until it landed.
#[test]
fn a_resume_never_waits_for_the_account_read() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (script, log) = scripted_effort_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
    std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
    std::env::set_var("FAKE_CODEX_RATE_DELAY", "3");
    let scratch = script.parent().expect("temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home);
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    let at = std::time::Instant::now();
    let ack = adapter.dispatch(Command::ResumeSession {
        fork: None,
        request_id: "r-resume".into(),
        session_id: "sess-1".into(),
        cursor: None,
        metadata_only: false,
        mode: None,
        workspace: None,
        env: Vec::new(),
    });
    let took = at.elapsed();
    std::env::remove_var("FAKE_CODEX_RATE_DELAY");
    assert!(matches!(ack, Ok(Ack::Session { .. })), "resumed: {ack:?}");
    assert!(took < Duration::from_millis(2_000), "the ack waited {took:?} for a 3 s account read");
    // Wait for the detached read to appear in the fake server log.
    let reads = || {
        let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        method_frames(&frames, "account/rateLimits/read").len()
    };
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while reads() == 0 && std::time::Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(reads(), 1, "the read was still sent");
    drop(adapter);
}

/// A resumed thread at its model's default needs nothing said.
#[test]
fn a_resumed_thread_at_the_default_level_says_nothing() {
    let (frames, told) = resume_then_default_turns("gpt-test", "medium");
    assert!(told.is_empty(), "{told:?}");
    assert!(method_frames(&frames, "turn/start").iter().all(|turn| turn["params"].get("effort").is_none()));
}

/// The fake finds its method log through one process-global variable,
/// so the connect test holds this while its child is alive — two
/// fakes at once would cross their logs.
static FAKE_SERVER_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Seed an executable fake binary in a fresh temp dir.
fn seed_executable(tag: &str, name: &str, body: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!(
        "baaz-codex-shebang-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    ));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    (dir.clone(), seed_executable_in(&dir, name, body))
}

/// Seed an executable fake binary in `dir`.
fn seed_executable_in(
    dir: &std::path::Path,
    name: &str,
    body: &str,
) -> std::path::PathBuf {
    let path = dir.join(name);
    std::fs::write(&path, body).expect("fake writes");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mut perms = std::fs::metadata(&path).expect("fake metadata").permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&path, perms).expect("fake executable");
    }
    path
}

#[test]
fn version_probe_succeeds_through_an_env_shebang() {
    // A `codex` whose shebang is `#!/usr/bin/env fakenode`, with the
    // `fakenode` next to it printing a floor-clearing version: the
    // Dock case, where the process `PATH` names almost nothing.
    let (dir, _) = seed_executable("ok", "fakenode", "#!/bin/sh\necho 'codex-cli 0.150.0'\n");
    let codex = seed_executable_in(&dir, "codex", "#!/usr/bin/env fakenode\n# fake codex\n");
    // With a Dock-like `PATH` on the spawn itself the shebang cannot
    // resolve: this proves the fixture needs the child's repaired
    // `PATH`, set on the spawn's own env, never the test process's.
    let bare = std::process::Command::new(&codex)
        .arg("--version")
        .env("PATH", "/usr/bin:/bin")
        .output()
        .expect("bare spawn runs");
    assert!(!bare.status.success(), "without PATH repair the shebang fails");
    // The adapter repairs the child's `PATH` itself, so its probe
    // succeeds with the process environment untouched.
    let mut adapter = CodexAdapter::new(&codex.to_string_lossy());
    let handshake =
        adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("repaired PATH probes");
    assert!(handshake.agent_version.contains("0.150.0"), "version: {handshake:?}");
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn a_failed_version_is_never_below_the_floor() {
    // The Dock failure verbatim: exit 127, `env: node` on stderr, empty
    // stdout. The old code compared that stderr against the floor and
    // refused with "… is below the floor …".
    let (dir, codex) = seed_executable(
        "fail",
        "codex",
        "#!/bin/sh\necho 'env: node: No such file or directory' >&2\nexit 127\n",
    );
    let mut adapter = CodexAdapter::new(&codex.to_string_lossy());
    let error = adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect_err("127 fails");
    match error {
        ProviderError::Unavailable { reason } => {
            assert!(reason.contains("--version failed"), "honest failure: {reason}");
            assert!(reason.contains("env: node: No such file or directory"), "stderr kept: {reason}");
            assert!(!reason.contains("below the floor"), "never a floor refusal: {reason}");
        }
        other => panic!("a spawn failure is unavailable, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn an_unparseable_version_is_never_below_the_floor() {
    // Exit 0 but no version on stdout: nothing to compare against the
    // floor, so the probe says what it could not read.
    let (dir, codex) =
        seed_executable("garbage", "codex", "#!/bin/sh\necho 'not a version'\nexit 0\n");
    let mut adapter = CodexAdapter::new(&codex.to_string_lossy());
    let error = adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect_err("garbage fails");
    match error {
        ProviderError::Unavailable { reason } => {
            assert!(reason.contains("could not read codex version"), "honest failure: {reason}");
            assert!(!reason.contains("below the floor"), "never a floor refusal: {reason}");
        }
        other => panic!("an unreadable version is unavailable, got {other:?}"),
    }
    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn open_session_reads_rate_limits_on_connect() {
    // Against the scripted server above: opening a lane sends
    // `account/rateLimits/read` and folds the answer, so the usage
    // card has a reading before the first push. Without the
    // connect-time read the method never appears in the log and the
    // report stays `None`.
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (script, log) = scripted_server();
    std::env::set_var("FAKE_CODEX_LOG", &log);
    // The open below spawns for real (scripted RPC) and upkeeps the
    // Baaz home first: pin both the owner home and the state dir at
    // temp dirs, so the spawn touches nothing real.
    let scratch = script.parent().expect("fake lives in a temp dir").join("homes");
    let owner_home = scratch.join("owner-home");
    let state_dir = scratch.join("state");
    std::fs::create_dir_all(owner_home.join(".codex")).expect("temp owner home");
    let mut adapter =
        CodexAdapter::new(&script.to_string_lossy()).with_home(owner_home.clone());
    adapter.set_state_dir(state_dir.clone());
    adapter
        .connect(&ConnectInfo::new("baaz", "0.0.0"))
        .expect("fake version clears the floor");
    let ack = adapter
        .dispatch(Command::OpenSession {
            request_id: "r-open".into(),
            workspace: None,
            model: Some("gpt-test".into()),
            model_provider: None,
            mode: None,
            // a worktree session's variables.
            env: vec![
                ("BAAZ_WORKTREE_PATH".to_owned(), "/w/s-1".to_owned()),
                ("BAAZ_PROJECT_ROOT".to_owned(), "/p".to_owned()),
                ("BAAZ_PORT".to_owned(), "41010".to_owned()),
                ("BAAZ_PORT_COUNT".to_owned(), "10".to_owned()),
            ],
        })
        .expect("fake handshake opens");
    assert!(matches!(ack, Ack::Session { .. }), "opened: {ack:?}");
    let mut env_seen = log.clone().into_os_string();
    env_seen.push(".env");
    assert_eq!(
        std::fs::read_to_string(&env_seen).expect("the child recorded its env"),
        "/w/s-1|/p|41010|10",
        "the session's variables reach its child"
    );
    // The spawn upkept the Baaz home under the pinned temp state
    // dir — and the child env names it, never the owner's home.
    assert_eq!(adapter.resolved_home(), state_dir.join("codex-home"));
    assert!(state_dir.join("codex-home").is_dir(), "the spawn ensures the Baaz home");
    assert_eq!(
        adapter.child_env().last(),
        Some(&(
            "CODEX_HOME".to_owned(),
            state_dir.join("codex-home").to_string_lossy().into_owned()
        )),
        "the child writes to the Baaz home"
    );
    // The folded answer behind `read_usage`: plan plus a weekly
    // window at 85% — the shape the account menu's card renders, not
    // a label string.
    // The read is detached from the open (it is a network round trip
    // the ack must not wait for), so it lands shortly after.
    let mut report = adapter.read_usage();
    for _ in 0..200 {
        if report.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
        report = adapter.read_usage();
    }
    let report = report.expect("a reading was folded");
    assert_eq!(report.plan.as_deref(), Some("prolite"));
    assert_eq!(report.windows.len(), 1);
    assert_eq!(report.windows[0].label, "Weekly");
    assert!((report.windows[0].used_fraction - 0.85).abs() < 1e-9);
    assert_eq!(report.windows[0].resets_at, Some(1790588038));
    // The report above can only come from the answer to
    // `account/rateLimits/read` (the scripted server pushes no limits
    // unprompted), so the connect-time read is proven by the fold.
    drop(adapter);
    let _ = log;
}

#[test]
fn a_pinned_state_dir_redirects_the_codex_home() {
    // No spawn, no filesystem: the pin only redirects resolution.
    let adapter = CodexAdapter::new("codex-must-never-spawn");
    adapter.set_state_dir(std::path::PathBuf::from("/tmp/baaz-state"));
    assert_eq!(
        adapter.resolved_home(),
        std::path::PathBuf::from("/tmp/baaz-state/codex-home")
    );
    assert_eq!(
        adapter.child_env(),
        vec![("CODEX_HOME".to_owned(), "/tmp/baaz-state/codex-home".to_owned())],
        "the child writes to the Baaz home, nothing else"
    );
}

/// THE 2026-10-30 IMPORT REOPEN, Codex's side: an imported thread
/// pinned on its owner home (docs/72) starts its app-server — a real
/// spawn, of the fake — with `CODEX_HOME` = that home's `.codex`, and
/// `thread/resume` names the thread alone: no `cwd` override, so the
/// thread runs in the folder its rollout records (probed:
/// `fixtures/codex/resume.jsonl` answers the stored cwd).
#[test]
fn an_imported_resume_spawns_under_the_owner_codex_home() {
    let _guard = FAKE_SERVER_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::env::remove_var("FAKE_CODEX_MODELS_DELAY");
    std::env::remove_var("FAKE_CODEX_RESUME_ERROR");
    let (script, log) = scripted_effort_server();
    let seen = log.with_file_name("env.json");
    std::env::set_var("FAKE_CODEX_LOG", &log);
    std::env::set_var("FAKE_CODEX_ENV_LOG", &seen);
    std::env::set_var("FAKE_CODEX_MODEL", "gpt-test");
    std::env::set_var("FAKE_CODEX_RESUME_EFFORT", "medium");
    let scratch = script.parent().expect("temp dir").join("homes");
    let fixture = scratch.join("fixture-owner");
    std::fs::create_dir_all(fixture.join(".codex")).expect("fixture owner home");
    let id = format!("imported-thread-{}", std::process::id());
    let mut adapter = CodexAdapter::new(&script.to_string_lossy()).with_home(scratch.join("owner-home"));
    adapter.set_state_dir(scratch.join("state"));
    adapter.connect(&ConnectInfo::new("baaz", "0.0.0")).expect("fake connects");
    crate::home::set_import_home(&id, Some(&fixture));
    let ack = adapter.dispatch(Command::ResumeSession {
        fork: None,
        request_id: "r-resume".into(),
        session_id: id.clone(),
        cursor: None,
        metadata_only: false,
        mode: None,
        workspace: None,
        // a worktree session's variables survive a restart.
        env: vec![("BAAZ_PORT".to_owned(), "41030".to_owned())],
    });
    crate::home::set_import_home(&id, None);
    std::env::remove_var("FAKE_CODEX_ENV_LOG");
    drop(adapter);
    assert!(matches!(ack, Ok(Ack::Session { .. })), "resumed: {ack:?}");
    let env: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&seen).expect("the fake recorded its env")).expect("json");
    assert_eq!(
        env["codexHome"].as_str(),
        Some(fixture.join(".codex").to_string_lossy().as_ref()),
        "the app-server reads the owner home's rollouts"
    );
    assert_eq!(env["port"].as_str(), Some("41030"), "and gets the session's variables");
    let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect();
    let resumed = method_frames(&frames, "thread/resume");
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0]["params"]["threadId"].as_str(), Some(id.as_str()));
    assert!(resumed[0]["params"].get("cwd").is_none(), "the thread keeps its own folder: {}", resumed[0]);
}

#[test]
fn an_owner_import_withholds_codex_home_for_that_thread_only() {
    let id = format!(
        "thread-env-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_nanos())
            .unwrap_or(0)
    );
    let adapter = CodexAdapter::new("codex-must-never-spawn");
    adapter.set_state_dir(std::path::PathBuf::from("/tmp/baaz-state"));
    // No pin: the Baaz home override rides.
    assert_eq!(
        adapter.resume_env_for("some-other-thread"),
        vec![("CODEX_HOME".to_owned(), "/tmp/baaz-state/codex-home".to_owned())],
        "the child writes to the Baaz home"
    );
    // Pinned: no override — the child keeps the owner's real home.
    crate::home::set_import_home(&id, Some(std::path::Path::new(&std::env::var_os("HOME").unwrap())));
    assert!(
        adapter.resume_env_for(&id).is_empty(),
        "an imported child carries no CODEX_HOME"
    );
    assert!(
        !adapter.resume_env_for("some-other-thread").is_empty(),
        "the pin never leaks across sessions"
    );
    // Pinned at another owner home (an imported thread from a fixture,
    // docs/72): the child reads that home's `.codex`.
    crate::home::set_import_home(&id, Some(std::path::Path::new("/tmp/baaz-import-fixture-owner")));
    assert_eq!(
        adapter.resume_env_for(&id),
        vec![("CODEX_HOME".to_owned(), "/tmp/baaz-import-fixture-owner/.codex".to_owned())],
    );
    crate::home::set_import_home(&id, None);
    assert!(
        !adapter.resume_env_for(&id).is_empty(),
        "a cleared pin resumes Baaz-homed"
    );
}

#[test]
fn read_account_is_true_after_a_push() {
    // A rate-limits push from the live child is authenticated traffic
    // observed first-hand: signed in, with the meter label.
    let adapter = CodexAdapter::new(NO_CLI);
    let frame = decode_line(rate_push()).expect("push decodes");
    adapter.fold.lock().expect("fold mutex").apply(&frame);
    let ack = adapter.dispatch(Command::ReadAccount).expect("account reads");
    match ack {
        Ack::Account { signed_in: true, label: Some(label), .. } => {
            assert!(label.contains("19%"), "live meter label: {label}");
        }
        other => panic!("expected signed-in account with a label, got {other:?}"),
    }
}

#[test]
fn session_commands_without_a_child_are_unavailable_not_ok() {
    // No spawn: without a child every session command refuses, so no
    // test can accidentally spend the owner's money.
    let adapter = CodexAdapter::new(NO_CLI);
    let ack = adapter.dispatch(Command::SubmitInput {
        request_id: "r".into(),
        session_id: "s".into(),
        parts: vec![SubmissionPart::Text("hi".into())],
        display_text: None,
        effort: None,
    });
    assert!(
        matches!(ack, Err(ProviderError::Unavailable { .. })),
        "no child, no admission: {ack:?}"
    );
    let ack = adapter.dispatch(Command::DecideApproval {
        request_id: "r".into(),
        session_id: "s".into(),
        approval: "exec-0".into(),
        choice: "accept".into(),
        stage_token: None,
        feedback: None,
    });
    assert!(
        matches!(ack, Err(ProviderError::Unavailable { .. })),
        "no child, no decision: {ack:?}"
    );
}

#[test]
fn unknown_approval_choices_are_rejected() {
    // The `approved` trap at the dispatch edge: only the typed tokens
    // decide; anything else is refused, never misdelivered.
    use ApprovalKind as K;
    for kind in [K::Command, K::FileChange] {
        assert!(CodexAdapter::decide(kind, "accept").is_ok());
        assert!(CodexAdapter::decide(kind, "accept-for-session").is_ok());
        assert!(CodexAdapter::decide(kind, "decline").is_ok());
        assert!(CodexAdapter::decide(kind, "cancel").is_ok());
        assert!(
            CodexAdapter::decide(kind, "approved").is_err(),
            "`approved` is the silent refusal"
        );
        assert!(CodexAdapter::decide(kind, "yes").is_err());
    }
    // Amendments pair with command execution only: the file-change
    // lane refuses the JSON the command lane accepts.
    let amendment = r#"{"acceptWithExecpolicyAmendment":{"execpolicy_amendment":["/bin/zsh"]}}"#;
    assert!(CodexAdapter::decide(K::Command, amendment).is_ok());
    assert!(CodexAdapter::decide(K::FileChange, amendment).is_err());
    let network = r#"{"applyNetworkPolicyAmendment":{"network_policy_amendment":{"host":"example.com","action":"allow"}}}"#;
    assert!(CodexAdapter::decide(K::Command, network).is_ok());
    assert!(CodexAdapter::decide(K::FileChange, network).is_err());
    // Permissions take only their JSON answer shape: plain tokens —
    // even `accept` — are refused on this lane.
    assert!(CodexAdapter::decide(K::Permissions, "accept").is_err());
    assert!(CodexAdapter::decide(K::Permissions, "decline").is_err());
    let grant = r#"{"permissions":{"network":{"enabled":true}},"scope":"session"}"#;
    assert!(CodexAdapter::decide(K::Permissions, grant).is_ok());
    assert!(CodexAdapter::decide(K::Permissions, r#"{"scope":"turn"}"#).is_err());
    // An unknown lane is never answered blind.
    assert!(CodexAdapter::decide(K::Unknown, "accept").is_err());
}

#[test]
fn elicitation_choices_decide_their_wire_actions() {
    // The three answers the elicitation lane takes ride `DecideApproval`
    // verbatim to the `{action, content?}` shape; anything else —
    // notably `accept-for-session` in either spelling — is refused,
    // never answered as a silent one-shot the schema cannot carry.
    use ApprovalKind as K;
    use child::{ApprovalAnswer, McpElicitationAction as A};
    assert_eq!(
        CodexAdapter::decide(K::McpElicitation, "accept"),
        Ok(ApprovalAnswer::McpElicitation(A::Accept))
    );
    assert_eq!(
        CodexAdapter::decide(K::McpElicitation, "decline"),
        Ok(ApprovalAnswer::McpElicitation(A::Decline))
    );
    assert_eq!(
        CodexAdapter::decide(K::McpElicitation, "cancel"),
        Ok(ApprovalAnswer::McpElicitation(A::Cancel))
    );
    for refused in ["accept-for-session", "acceptForSession", "approved", ""] {
        assert!(
            CodexAdapter::decide(K::McpElicitation, refused).is_err(),
            "{refused:?} must not decide an elicitation"
        );
    }
}

#[test]
fn no_test_spawns_a_child() {
    // Pin the hard rule structurally: every dispatch above refused before
    // any spawn, and this adapter holds no child after them.
    let adapter = CodexAdapter::new(NO_CLI);
    assert!(adapter.child.lock().expect("child mutex").is_none());
}

/// A mid-session pick is admitted, shown, and carried by the next
/// `turn/start` as its override — never refused as unsupported.
#[test]
fn a_mode_pick_is_admitted_for_the_next_turn() {
    let adapter = CodexAdapter::new(NO_CLI);
    *adapter.session_id.lock().expect("session mutex") = Some("s".into());
    let pick = || {
        adapter
            .dispatch(Command::SelectApprovalMode {
                request_id: "r".into(),
                session_id: "s".into(),
                mode: PermissionMode::DenyUnmatched,
            })
            .expect("a pick lands")
    };
    assert_eq!(pick(), Ack::FromNextTurn, "and the answer says so (docs/90 11.5)");
    assert_eq!(
        *adapter.pending_turn_mode.lock().expect("mode mutex"),
        Some(PermissionMode::DenyUnmatched)
    );
    let events: Vec<_> = adapter.events().try_iter().collect();
    assert_eq!(
        events,
        vec![ProviderEvent::ApprovalModeChanged {
            session_id: "s".into(),
            mode: PermissionMode::DenyUnmatched,
        }]
    );
    // No child: the turn cannot start, so the override waits for the
    // next one rather than being lost.
    let ack = adapter.dispatch(Command::SubmitInput {
        request_id: "r".into(),
        session_id: "s".into(),
        parts: vec![SubmissionPart::Text("hi".into())],
        display_text: None,
        effort: None,
    });
    assert!(ack.is_err());
    assert_eq!(
        *adapter.pending_turn_mode.lock().expect("mode mutex"),
        Some(PermissionMode::DenyUnmatched),
        "kept for the next turn"
    );
    // The mode the thread already runs in waits for nothing.
    *adapter.thread_mode.lock().expect("mode mutex") = Some(PermissionMode::DenyUnmatched);
    assert_eq!(pick(), Ack::Accepted);
}

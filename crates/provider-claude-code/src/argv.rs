//! Session argv: `OpenSession`, `ResumeSession` and `ForkSession` as
//! argument vectors, tested without running anything.
//!
//! One long-lived child per session (doc §1):
//!
//! ```text
//! claude --print --input-format stream-json --output-format stream-json
//!        --verbose [--model <id>] [--mcp-config <path> --strict-mcp-config]
//!        [--session-id <uuid> | --resume <uuid> [--fork-session]]
//! ```
//!
//! `--strict-mcp-config` rides every session (doc §4): without it the
//! session inherits the operator's unrelated connectors (Z5 — the stage-3
//! probe found five leaking). The opt-in strips it back off (see
//! [`without_strict_mcp`]).
//! User turns go to stdin as NDJSON ([`user_input_line`]); the prompt is
//! never passed positionally (a variadic flag would eat it — doc §1).

use aui_protocol::PermissionMode;

/// How permission decisions reach the child (addendum 2026-09-24):
/// `--permission-prompts host` routes every tool approval to the host, and
/// `--permission-prompt-tool stdio` — a sentinel, not a tool name — delivers
/// each `can_use_tool` request over the same stream-json control channel the
/// adapter already reads, answered with a `control_response`. Both flags are
/// required together: `host` alone auto-denies without ever asking.
///
/// How to start one child: its argv, its working directory, and the session
/// id both sides agree on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionLaunch {
    /// Arguments after the program name.
    pub argv: Vec<String>,
    /// Working directory for the child, from `OpenSession.workspace`.
    /// `None` means inherit.
    pub cwd: Option<String>,
    /// The session id Baaz and Claude Code share.
    pub session_id: String,
    /// The model flag, when one was requested.
    pub model: Option<String>,
    /// The effort flag, when one was requested.
    pub effort: Option<String>,
    /// The `--permission-mode` flag, when one was requested (see
    /// [`with_permission_mode`]).
    pub permission_mode: Option<PermissionMode>,
    /// Variables the child gets on top of its own environment: the
    /// session's `OpenSession.env`, carried onto every relaunch of it.
    pub env: Vec<(String, String)>,
}

/// The `--permission-mode` spelling for each neutral approval mode.
/// `claude --help` (2.1.276) lists `acceptEdits, auto, bypassPermissions,
/// manual, dontAsk, plan`; `manual` is the asking mode the CLI reports
/// back as `default` (probed live 2026-10-16).
pub fn claude_permission_mode(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::AllowAll => "bypassPermissions",
        PermissionMode::OnRequest => "auto",
        PermissionMode::PromptUnmatched => "manual",
        PermissionMode::DenyUnmatched => "dontAsk",
    }
}

/// The neutral mode behind a mode the CLI reports (`system/init` and
/// `system/status` `permissionMode`, `initialize`'s
/// `current_permission_mode`, `set_permission_mode`'s `mode`). `default`
/// and `manual` are one mode. `acceptEdits` still asks for anything but
/// edits, so it reads as Auto. An unknown spelling folds to nothing rather
/// than a guess.
///
/// `plan` folds to nothing too, so the chip keeps the mode Baaz set: plan
/// mode is not Read-only's equal. It *asks* before a write rather than
/// refusing it, and an owner allow rule is matched before its write check
/// (2.1.276 source), so reading it as Read-only would claim a guarantee
/// that only [`read_only_settings`] gives. Baaz never requests `plan`;
/// when the model enters it from Read-only, the deny layer is still in
/// force and the chip rightly stays Read-only.
pub fn permission_mode_from_claude(wire: &str) -> Option<PermissionMode> {
    match wire {
        "bypassPermissions" => Some(PermissionMode::AllowAll),
        "auto" | "acceptEdits" => Some(PermissionMode::OnRequest),
        "default" | "manual" => Some(PermissionMode::PromptUnmatched),
        "dontAsk" => Some(PermissionMode::DenyUnmatched),
        _ => None,
    }
}

/// The tools Read-only denies outright: every built-in that writes or
/// runs a shell, and Baaz's own MCP tools that act (the bridge's reading
/// tools — `terminal_list/read/screen`, `browser_navigate/snapshot/read/
/// screenshot` — stay usable).
///
/// `dontAsk` alone is not Read-only: it refuses only what no rule allows,
/// so an owner allow rule (`Bash(muse exec:*)` in the symlinked
/// `~/.claude/settings.json`) still ran. A deny rule is checked before any
/// allow rule, whatever its source — the 2.1.276 permission check returns
/// on a whole-tool or content deny before it consults allow rules — so
/// these hold against every owner rule. Bash is denied whole rather than
/// sandboxed: the settings sandbox (`sandbox.enabled` with
/// `filesystem.denyWrite`) is accepted by the CLI, but its write block
/// could not be shown without running a turn, and the CLI itself warns
/// that a live sandbox change "may not be fenced until the settings
/// change is picked up".
///
/// Enumerated from the 2.1.276 binary's own tool table (2026-10-16), not
/// from memory: every tool it flags `enablesCodeExecution` (Bash,
/// PowerShell, Monitor, AppifactRepl, Workflow, CronCreate, RemoteTrigger,
/// the two self-hosted-runner actions), the JavaScript `REPL`, and every
/// tool that writes a file, a worktree or remote state (Edit, MultiEdit,
/// Write, NotebookEdit, EnterWorktree, ExitWorktree, memory_write, the
/// Artifact tools, DesignSync, ClaudeDesign, SendFile,
/// ShareOnboardingGuide). The old names the CLI keeps as aliases
/// (`KillShell`/`BashOutput` → `TaskStop`/`TaskOutput`) only stop or read
/// a background task, so they stay. `Agent` (`Task`) stays too: a deny
/// rule is the session's, so a subagent meets the same list.
pub const READ_ONLY_DENIED_TOOLS: [&str; 25] = [
    // Runs commands or code.
    "Bash",
    "PowerShell",
    "Monitor",
    "REPL",
    "AppifactRepl",
    "Workflow",
    "CronCreate",
    "RemoteTrigger",
    "self_hosted_runner_spawn_local",
    "self_hosted_runner_requeue_session",
    // Writes files or a worktree.
    "Edit",
    "MultiEdit",
    "Write",
    "NotebookEdit",
    "EnterWorktree",
    "ExitWorktree",
    "memory_write",
    // Writes remote state.
    "Artifact",
    "ArtifactData",
    "ArtifactComments",
    "DesignSync",
    "ClaudeDesign",
    "SendFile",
    "ShareOnboardingGuide",
    "SendFeedback",
];

/// The Baaz bridge tools Read-only denies (served as
/// `mcp__baaz__<tool>`): every act and consent tool in the one table
/// ([`mcp_bridge::classes`], docs/90 2.1) — those that type, run, open,
/// close, save, change the repository or start, steer, stop or merge work.
pub fn read_only_denied_bridge_tools() -> Vec<&'static str> {
    mcp_bridge::classes::names_answering(PermissionMode::DenyUnmatched, mcp_bridge::classes::ToolAnswer::Refuse).collect()
}

/// A Baaz bridge tool as a permission rule: `mcp__baaz__<tool>`.
pub fn bridge_rule(tool: &str) -> String {
    format!("mcp__{}__{tool}", crate::terminal::SERVER_NAME)
}

/// The bridge tools `mode` lets run with no card (docs/90 2.3, D3, D5), as
/// allow rules: every read in every mode but the network reads in Ask; act
/// tools in Auto and Full access; consent tools outside Read-only (Baaz's
/// own card asks). Claude Code does not skip a prompt for `readOnlyHint`,
/// and `dontAsk` refuses what no rule allows, so these rules are what lets
/// a Read-only worker call `report`. A deny is checked before any allow,
/// so Read-only's denies still win over these.
pub fn bridge_allows(mode: PermissionMode) -> Vec<String> {
    mcp_bridge::classes::names_answering(mode, mcp_bridge::classes::ToolAnswer::Allow).map(bridge_rule).collect()
}

/// The allow rules right in every mode a child can reach live — allowed
/// everywhere, or allowed everywhere but Read-only, whose deny wins: every
/// plain read and every consent tool. Only these may ride `--settings` on
/// every launch ([`bridge_allow_settings`]): a rule there cannot be taken
/// back live (see [`read_only_settings`]), so an act tool's allow, which
/// Ask must not hold, rides the live layer ([`mode_settings`]).
pub fn standing_bridge_allows() -> Vec<String> {
    use PermissionMode::*;
    mcp_bridge::classes::TOOL_TABLE
        .iter()
        .filter(|entry| {
            [AllowAll, OnRequest, PromptUnmatched, DenyUnmatched].iter().all(|mode| match entry.answer(*mode) {
                mcp_bridge::classes::ToolAnswer::Allow => true,
                mcp_bridge::classes::ToolAnswer::Refuse => *mode == DenyUnmatched,
                mcp_bridge::classes::ToolAnswer::Ask => false,
            })
        })
        .map(|entry| bridge_rule(entry.name))
        .collect()
}

/// [`standing_bridge_allows`] as the `--settings` keys every Baaz-homed
/// child carries.
pub fn bridge_allow_settings() -> serde_json::Map<String, serde_json::Value> {
    let mut settings = serde_json::Map::new();
    settings.insert("permissions".into(), serde_json::json!({"allow": standing_bridge_allows()}));
    settings
}

/// The live (`apply_flag_settings`) layer for `mode` (docs/90 2.3): its
/// Baaz-tool allow rules ([`bridge_allows`]) and, in Read-only, the deny
/// layer with `mcp_denies` ([`read_only_settings_with`]). Allow and deny
/// ride together in the one `permissions` key, because an apply replaces
/// the layer's whole key; it is re-sent on every live mode change, so a
/// move from Auto to Ask takes the act tools' allows back off.
pub fn mode_settings(mode: PermissionMode, mcp_denies: &[String]) -> serde_json::Value {
    if mode == PermissionMode::DenyUnmatched {
        return read_only_settings_with(mcp_denies);
    }
    serde_json::json!({
        "permissions": {"allow": bridge_allows(mode)},
        "disableSkillShellExecution": null,
    })
}

/// The settings layer that makes Read-only read-only: `permissions.deny`
/// for [`READ_ONLY_DENIED_TOOLS`] and [`read_only_denied_bridge_tools`],
/// plus `disableSkillShellExecution` so a skill's inline shell cannot run
/// around the Bash deny, and `permissions.allow` for the Baaz tools
/// Read-only still runs ([`bridge_allows`]: the reads, the network reads,
/// and a worker's `report` / `escalate`; docs/90 2.3, D5). It rides `--settings` on every Read-only launch
/// (see [`with_permission_mode`]) and `apply_flag_settings` on a live
/// switch into Read-only.
///
/// The two carriers are different layers (probed 2026-10-16 with
/// `list_permission_rules`/`get_settings`): an `apply_flag_settings`
/// replaces its own earlier keys — `{"permissions": null}` drops the deny
/// rules it set, and an `effortLevel` apply leaves them standing — but it
/// cannot remove rules that rode `--settings`. So a child launched
/// Read-only leaves it by relaunching, and one switched in live leaves it
/// live with the layer of the mode it moves to ([`mode_settings`]).
pub fn read_only_settings() -> serde_json::Value {
    read_only_settings_with(&[])
}

/// [`read_only_settings`] plus `mcp_denies` — the owner's own MCP tools
/// that can act ([`read_only_mcp_denies`]) — on the same deny list. This is
/// the shape every live (`apply_flag_settings`) Read-only layer takes: an
/// apply replaces the layer's whole `permissions` key, so the base rules
/// ride along with every refresh of the MCP ones.
pub fn read_only_settings_with(mcp_denies: &[String]) -> serde_json::Value {
    let mut deny: Vec<String> = READ_ONLY_DENIED_TOOLS.iter().map(|tool| (*tool).to_owned()).collect();
    deny.extend(read_only_denied_bridge_tools().into_iter().map(bridge_rule));
    deny.extend(mcp_denies.iter().cloned());
    serde_json::json!({
        "permissions": {"allow": bridge_allows(PermissionMode::DenyUnmatched), "deny": deny},
        "disableSkillShellExecution": true,
    })
}

/// One MCP server as the CLI's `mcp_status` control request reports it
/// (2.1.276 `McpServerStatus`, probed 2026-10-17 against a scratch stdio
/// server): `tools` is present only once the server connected, each tool
/// carrying the MCP annotations folded to `readOnly`/`destructive`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpServerStatus {
    /// The server name as configured (not yet normalized for a rule).
    pub name: String,
    /// `connected`, `pending`, `failed`, `needs-auth` or `disabled`.
    pub status: String,
    /// The tools a connected server serves; `None` when the answer named
    /// none (any status but `connected`).
    pub tools: Option<Vec<McpToolStatus>>,
}

/// One tool of an [`McpServerStatus`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpToolStatus {
    /// The tool name as the server serves it.
    pub name: String,
    /// Whether the server marked it `readOnlyHint: true` (the CLI reports
    /// it as `annotations.readOnly`).
    pub read_only: bool,
}

/// A server or tool name as the CLI spells it inside an `mcp__…` tool
/// name and permission rule (2.1.276 `normalizeNameForMCP`): every
/// character outside `[A-Za-z0-9_-]` becomes `_`, and a `claude.ai `
/// connector name also collapses runs of `_` and trims them at the ends.
pub fn mcp_rule_segment(name: &str) -> String {
    let mut segment: String = name
        .chars()
        .map(|char| if char.is_ascii_alphanumeric() || char == '_' || char == '-' { char } else { '_' })
        .collect();
    if name.starts_with("claude.ai ") {
        let mut collapsed = String::with_capacity(segment.len());
        for char in segment.chars() {
            if !(char == '_' && collapsed.ends_with('_')) {
                collapsed.push(char);
            }
        }
        segment = collapsed.trim_matches('_').to_owned();
    }
    segment
}

/// The deny rules Read-only adds for the owner's own MCP servers: every
/// tool a connected server did NOT mark `readOnlyHint: true`
/// (`mcp__<server>__<tool>`), and every server whose tools are not known
/// yet — pending, failed, needing auth — whole (`mcp__<server>`, which the
/// CLI matches against every tool of that server). Baaz's own bridge is
/// left to [`read_only_denied_bridge_tools`]. A deny is checked before any
/// allow rule, whatever its source (see [`READ_ONLY_DENIED_TOOLS`]), so an
/// owner allow rule on one of these no longer runs it in Read-only.
///
/// The annotation is the server's own claim: a server that marks an
/// acting tool read-only is believed, exactly as Codex and Muse believe it.
pub fn read_only_mcp_denies(servers: &[McpServerStatus]) -> Vec<String> {
    let mut denies = Vec::new();
    for server in servers {
        if server.name == crate::terminal::SERVER_NAME {
            continue;
        }
        let segment = mcp_rule_segment(&server.name);
        if segment.is_empty() {
            continue;
        }
        match (&server.tools, server.status.as_str()) {
            (Some(tools), "connected") => denies.extend(
                tools
                    .iter()
                    .filter(|tool| !tool.read_only)
                    .map(|tool| format!("mcp__{segment}__{}", mcp_rule_segment(&tool.name))),
            ),
            _ => denies.push(format!("mcp__{segment}")),
        }
    }
    denies.sort();
    denies.dedup();
    denies
}

/// The `apply_flag_settings` payload that takes [`read_only_settings`]
/// back off a child it was applied to live, for Ask: Ask's own layer
/// ([`mode_settings`]) — it replaces the applied layer's `permissions`
/// (deny gone, Ask's allows only), and `null` removes
/// `disableSkillShellExecution` (the owner's own settings underneath stand).
pub fn read_only_settings_cleared() -> serde_json::Value {
    mode_settings(PermissionMode::PromptUnmatched, &[])
}

/// Add `--permission-mode <mode>` to a built launch, replacing any the
/// launch already carried; `None` leaves the launch as built (the CLI's
/// own default). `bypassPermissions` needs no extra flag at launch — a
/// child spawned in it starts there (probed live 2026-10-16) — but only
/// such a child may switch INTO it later over the control channel; any
/// other refuses "the session was not launched with
/// --dangerously-skip-permissions", which is why a mid-session pick of
/// Full access relaunches instead.
///
/// Read-only also carries `--settings <read_only_settings>`, and every
/// other mode strips it: the deny layer follows the mode through every
/// open, resume, fork and relaunch built here.
pub fn with_permission_mode(mut launch: SessionLaunch, mode: Option<PermissionMode>) -> SessionLaunch {
    let Some(mode) = mode else { return launch };
    if let Some(at) = launch.argv.iter().position(|arg| arg == "--permission-mode") {
        launch.argv.drain(at..(at + 2).min(launch.argv.len()));
    }
    // Take the Read-only keys out of whatever `--settings` carries (it may
    // hold the session's other keys too: [`with_settings`]).
    let mut layer = take_settings(&mut launch);
    for key in read_only_settings().as_object().expect("an object").keys() {
        layer.remove(key);
    }
    launch.argv.push("--permission-mode".into());
    launch.argv.push(claude_permission_mode(mode).to_owned());
    if mode == PermissionMode::DenyUnmatched {
        layer.extend(read_only_settings().as_object().expect("an object").clone());
    }
    put_settings(&mut launch, layer);
    launch.permission_mode = Some(mode);
    launch
}

/// Remove `--settings <json>` from `launch` and return its object (empty
/// when there was none, or it did not parse as an object).
fn take_settings(launch: &mut SessionLaunch) -> serde_json::Map<String, serde_json::Value> {
    let Some(at) = launch.argv.iter().position(|arg| arg == "--settings") else { return Default::default() };
    let value = launch.argv.get(at + 1).cloned().unwrap_or_default();
    launch.argv.drain(at..(at + 2).min(launch.argv.len()));
    match serde_json::from_str::<serde_json::Value>(&value) {
        Ok(serde_json::Value::Object(map)) => map,
        _ => Default::default(),
    }
}

/// Put `layer` back as the one `--settings <json>`; an empty layer carries
/// no flag.
fn put_settings(launch: &mut SessionLaunch, layer: serde_json::Map<String, serde_json::Value>) {
    if layer.is_empty() {
        return;
    }
    launch.argv.push("--settings".into());
    launch.argv.push(serde_json::Value::Object(layer).to_string());
}

/// Merge `extra` into the launch's one `--settings` layer (the CLI reads a
/// single `--settings`, so every key Baaz sets at launch rides the same
/// JSON object): the session-wide keys — `autoMemoryDirectory` (docs/85
/// 10.1) — beside the Read-only layer when there is one, merged by
/// [`merge_settings`] (a scalar in `extra` wins; objects such as `hooks`
/// and `permissions` merge; arrays such as `permissions.deny` join).
pub fn with_settings(mut launch: SessionLaunch, extra: serde_json::Map<String, serde_json::Value>) -> SessionLaunch {
    if extra.is_empty() {
        return launch;
    }
    let mut layer = take_settings(&mut launch);
    merge_settings(&mut layer, extra);
    put_settings(&mut launch, layer);
    launch
}

/// Merge `extra` into `layer`: two objects merge key by key, two arrays
/// join without repeating an entry (so a deny list or a hook list from two
/// sources both stand, and merging the same keys twice changes nothing),
/// anything else in `extra` replaces what `layer` held.
pub fn merge_settings(layer: &mut serde_json::Map<String, serde_json::Value>, extra: serde_json::Map<String, serde_json::Value>) {
    for (key, value) in extra {
        match (layer.get_mut(&key), value) {
            (Some(serde_json::Value::Object(held)), serde_json::Value::Object(more)) => merge_settings(held, more),
            (Some(serde_json::Value::Array(held)), serde_json::Value::Array(more)) => {
                for item in more {
                    if !held.contains(&item) {
                        held.push(item);
                    }
                }
            }
            (_, value) => {
                layer.insert(key, value);
            }
        }
    }
}

/// docs/90 6.2 (F-090, research Gap 11): Claude Code's own cross-session
/// inbox refuses, so a Claude session in Baaz is reached only through Baaz's
/// `session_send` — drawn as the "Message from <session>" row — never by a
/// peer's `SendMessage`, which arrives as an `isSynthetic` line that starts a
/// turn and draws nothing. Probed on claude 2.1.276 (docs/90-evidence/6.2):
/// the key is honoured from the `--settings` layer (`flagSettings`), and a
/// peer's message is refused with a notice to its sender. `SendMessage`
/// itself stays: subagents and teammates use it.
pub fn inbound_refuse_settings() -> serde_json::Map<String, serde_json::Value> {
    let mut settings = serde_json::Map::new();
    settings.insert("crossSessionInbound".into(), serde_json::Value::String("refuse".into()));
    settings
}

/// The `SessionStart` hook that puts Baaz's PATH order back after the
/// owner's own hooks (docs/90 4.9, F-064): it appends
/// `export PATH='<path>':"$PATH"` to `$CLAUDE_ENV_FILE`, so the Bash tool
/// sees `path` (the same login order every provider child gets) first and
/// keeps whatever a hook added after it. Probed on claude 2.1.276
/// (docs/90-evidence/4.9): each `SessionStart` hook gets its own env file,
/// numbered user settings first and the `--settings` layer after, and they
/// are sourced in that order — so this one is the last writer, and the
/// user's hook that put Homebrew before nvm still runs.
pub fn path_order_settings(path: &std::ffi::OsStr) -> serde_json::Map<String, serde_json::Value> {
    let quote = |text: &str| format!("'{}'", text.replace('\'', r"'\''"));
    let line = format!("export PATH={}:\"$PATH\"", quote(&path.to_string_lossy()));
    let command = format!("if [ -n \"$CLAUDE_ENV_FILE\" ]; then printf '%s\\n' {} >> \"$CLAUDE_ENV_FILE\"; fi", quote(&line));
    let mut settings = serde_json::Map::new();
    settings.insert(
        "hooks".into(),
        serde_json::json!({"SessionStart": [{"hooks": [{"type": "command", "command": command}]}]}),
    );
    settings
}

/// The CLI commands that install a plugin or add an MCP server into a
/// CLI's own config (docs/90 1.0, F-052, F-088): Claude Code's and
/// Codex's, bare or by path, as `Bash(…)` globs — one bare and one `*/`
/// glob per entry of the one list every provider and Baaz's terminal tools
/// refuse ([`provider::child_env::OWNER_CONFIG_PREFIXES`], docs/90 4.10):
/// `claude plugin*`, `*/claude plugin*`, `claude mcp add*` …. A Baaz
/// session never runs them: since docs/90 4.1–4.3 an install would land in
/// Baaz's own homes rather than the owner's, but it would still change what
/// every Baaz session loads, and a plugin or server is the person's to add.
pub fn owner_config_commands() -> Vec<String> {
    let common = |choices: &[&str]| -> String {
        let first = choices[0];
        let len = choices.iter().map(|choice| first.chars().zip(choice.chars()).take_while(|(a, b)| a == b).count()).min().unwrap_or(0);
        first[..len].to_owned()
    };
    let mut commands = Vec::new();
    for prefix in provider::child_env::OWNER_CONFIG_PREFIXES {
        let words: Vec<String> = prefix.iter().map(|choices| common(choices)).collect();
        let glob = format!("{}*", words.join(" "));
        commands.push(glob.clone());
        commands.push(format!("*/{glob}"));
    }
    commands
}

/// What the agent is told when one of [`owner_config_commands`] is refused.
pub const OWNER_CONFIG_REFUSAL: &str = provider::child_env::OWNER_CONFIG_REFUSAL;

/// What the guard hook looks for in the call it is handed (its stdin, the
/// CLI's JSON): one of [`owner_config_commands`]' words where a command
/// starts — the start of the command string (`"`), a path (`/`), or after
/// `;`, `&`, `|` or `(` — never in prose a command carries (a heredoc's
/// "use claude plugin install …"). POSIX ERE, no single quote (it rides a
/// single-quoted shell word).
pub const OWNER_CONFIG_PATTERN: &str = "(^|[\"/;&|(])[[:space:]]*(claude|codex)[[:space:]]+(plugins?|mcp[[:space:]]+add)";

/// The settings layer that refuses [`owner_config_commands`] (docs/90 1.0,
/// rule 32), probed on claude 2.1.276 (`docs/90-evidence/1.0/`) under
/// `--dangerously-skip-permissions` too: a `permissions.deny` rule per
/// command, which refuses it inside a `&&` chain and by absolute path as
/// well, and a `PreToolUse` hook per command (filtered with the hook's
/// `if`, so it runs only for those calls) that answers `deny` with
/// [`OWNER_CONFIG_REFUSAL`], so the agent learns why. The hook checks the
/// call itself before it answers ([`OWNER_CONFIG_PATTERN`]): the CLI runs
/// an `if`-filtered hook for a command it cannot parse — Gate 1 live, a
/// `cd …/Application\ Support/… && cat …` was refused — and the deny
/// rules alone decide those.
pub fn owner_config_guard_settings() -> serde_json::Map<String, serde_json::Value> {
    let deny: Vec<String> = owner_config_commands().iter().map(|command| format!("Bash({command})")).collect();
    let answer = serde_json::json!({"hookSpecificOutput": {
        "hookEventName": "PreToolUse",
        "permissionDecision": "deny",
        "permissionDecisionReason": OWNER_CONFIG_REFUSAL,
    }})
    .to_string();
    let command = format!(
        "grep -Eq '{OWNER_CONFIG_PATTERN}' && printf '%s' '{}'; exit 0",
        answer.replace('\'', r"'\''")
    );
    let hooks: Vec<serde_json::Value> = deny
        .iter()
        .map(|rule| serde_json::json!({"type": "command", "if": rule, "command": command}))
        .collect();
    let mut settings = serde_json::Map::new();
    settings.insert("permissions".into(), serde_json::json!({"deny": deny}));
    settings.insert("hooks".into(), serde_json::json!({"PreToolUse": [{"matcher": "Bash", "hooks": hooks}]}));
    settings
}

/// Set the launch's `--append-system-prompt` to `note` (docs/85 10.5):
/// Baaz's note, added after the vendor's prompt — never `--system-prompt`,
/// which would replace it. One flag, whatever the launch carried.
pub fn with_appended_note(mut launch: SessionLaunch, note: &str) -> SessionLaunch {
    if let Some(at) = launch.argv.iter().position(|arg| arg == "--append-system-prompt") {
        launch.argv.drain(at..(at + 2).min(launch.argv.len()));
    }
    if !note.is_empty() {
        launch.argv.push("--append-system-prompt".into());
        launch.argv.push(note.to_owned());
    }
    launch
}

/// Where the inline Bash output stops (docs/85 10.6): the CLI's own default
/// is ~30k characters, the setting takes 4,000–128,000; longer output is
/// saved to a file with a preview, which the agent reads on demand.
pub const BASH_OUTPUT_MAX_CHARS: u64 = 12_000;

/// The settings every child carries to spend fewer tokens on tool output
/// (docs/85 10.6). Rides the launch's one `--settings` layer.
pub fn token_settings() -> serde_json::Map<String, serde_json::Value> {
    let mut map = serde_json::Map::new();
    map.insert("bashOutputMaxChars".into(), serde_json::Value::from(BASH_OUTPUT_MAX_CHARS));
    map
}

/// Built-in tools Baaz leaves out (docs/85 10.6): `NotebookEdit`, whose
/// definition costs tokens every turn and which Baaz's sessions never need.
/// WebFetch and WebSearch stay until the bench (17.2) decides, except in a
/// browser chat ([`BROWSER_CHAT_DISALLOWED_TOOLS`]).
pub const DISALLOWED_TOOLS: &[&str] = &["NotebookEdit"];

/// What a browser chat also goes without: fetching and searching out of the
/// person's sight. Its pages are Baaz's tabs, which the person watches and
/// which ask nothing to read. Asking in the prompt was not enough (owner
/// 2026-11-29: a Haiku chat fetched five addresses, and each asked to be
/// allowed).
pub const BROWSER_CHAT_DISALLOWED_TOOLS: &[&str] = &["WebFetch", "WebSearch"];

/// `--disallowedTools <tools>` on the launch, once: [`DISALLOWED_TOOLS`],
/// and in a browser chat's folder [`BROWSER_CHAT_DISALLOWED_TOOLS`] too.
pub fn with_token_flags(mut launch: SessionLaunch) -> SessionLaunch {
    if let Some(at) = launch.argv.iter().position(|arg| arg == "--disallowedTools") {
        launch.argv.drain(at..(at + 2).min(launch.argv.len()));
    }
    let browser_chat = launch.cwd.as_deref().is_some_and(|cwd| provider::child_env::is_browser_chat_dir(std::path::Path::new(cwd)));
    let mut tools = DISALLOWED_TOOLS.to_vec();
    if browser_chat {
        tools.extend_from_slice(BROWSER_CHAT_DISALLOWED_TOOLS);
    }
    launch.argv.push("--disallowedTools".into());
    launch.argv.push(tools.join(","));
    launch
}

/// Add `dir` with `--add-dir` (docs/85 16.2: the repo's `.agents/skills`
/// links). The flag is variadic, so it is pushed before
/// [`with_token_flags`] puts `--disallowedTools` after it: nothing that is
/// not a path can follow it. One `--add-dir` per launch, whatever the
/// launch carried.
pub fn with_add_dir(mut launch: SessionLaunch, dir: &std::path::Path) -> SessionLaunch {
    if let Some(at) = launch.argv.iter().position(|arg| arg == "--add-dir") {
        launch.argv.drain(at..(at + 2).min(launch.argv.len()));
    }
    launch.argv.push("--add-dir".into());
    launch.argv.push(dir.to_string_lossy().into_owned());
    launch
}

/// The env that asks for the one-hour prompt cache: set only for an account
/// that bills by API key (a subscription's main conversation has it already).
pub const PROMPT_CACHE_TTL_ENV: &str = "CLAUDE_CODE_PROMPT_CACHE_TTL";

/// The first CLI version that reads AGENTS.md through its built-in plugin
/// (docs/85 10.2).
pub const AGENTS_MD_VERSION: &str = "2.1.277";

/// The first claude with its own idle compaction (`idleCompaction`,
/// "compacts long conversations idle on the 1 h cache", reported for
/// 2.1.290; absent from the probed 2.1.276 — docs/85 12.1). From here Baaz
/// turns it on and runs no timer of its own for Claude.
pub const IDLE_COMPACTION_VERSION: &str = "2.1.290";

/// Whether claude `version` compacts idle sessions itself
/// ([`IDLE_COMPACTION_VERSION`]). Unknown or unparseable reads as no.
pub fn compacts_idle_itself(version: Option<&str>) -> bool {
    version.is_some_and(|version| provider::version::compare_versions(version, IDLE_COMPACTION_VERSION) != std::cmp::Ordering::Less)
}

/// The line that compacts: `/compact`, with the focus after it when one is
/// given (docs/85 12.1: what the summary must keep).
pub fn compact_text(focus: Option<&str>) -> String {
    match focus.map(str::trim).filter(|focus| !focus.is_empty()) {
        Some(focus) => format!("/compact {}", focus.replace(['\n', '\r'], " ")),
        None => "/compact".to_owned(),
    }
}

/// The setting that turns claude's own idle compaction on.
pub fn idle_compaction_settings() -> serde_json::Map<String, serde_json::Value> {
    let mut settings = serde_json::Map::new();
    settings.insert("idleCompaction".into(), serde_json::Value::Bool(true));
    settings
}

/// The settings that make claude ≥ [`AGENTS_MD_VERSION`] read a repo's
/// AGENTS.md beside CLAUDE.md. Rides the launch's one `--settings` layer.
pub fn agents_md_settings() -> serde_json::Map<String, serde_json::Value> {
    let value = serde_json::json!({
        "pluginConfigs": {"cc-plugin-agents-md@builtin": {"options": {"instructionFiles": "claude-md-and-agents-md"}}}
    });
    value.as_object().expect("an object").clone()
}

/// A repo's AGENTS.md as a section of Baaz's note, for a CLI that does
/// not read it itself (docs/85 10.2). Cut at 32 KB.
pub fn agents_md_section(text: &str) -> String {
    const LIMIT: usize = 32 * 1024;
    let mut text = text.trim().to_owned();
    if text.len() > LIMIT {
        let mut cut = LIMIT;
        while !text.is_char_boundary(cut) {
            cut -= 1;
        }
        text.truncate(cut);
    }
    format!("The repository's AGENTS.md (its instructions for agents):\n\n{text}")
}

/// The `--settings` value on a launch, parsed (`None` without one).
pub fn settings_on(launch: &SessionLaunch) -> Option<serde_json::Value> {
    let at = launch.argv.iter().position(|arg| arg == "--settings")?;
    serde_json::from_str(launch.argv.get(at + 1)?).ok()
}

/// Whether a built launch carries the Read-only deny layer on `--settings`
/// — a layer the child can only shed by relaunching.
pub fn carries_read_only_settings(launch: &SessionLaunch) -> bool {
    let Some(settings) = settings_on(launch) else { return false };
    read_only_settings().as_object().expect("an object").iter().all(|(key, value)| settings.get(key) == Some(value))
}

/// The flags every session child carries.
pub fn base_argv() -> Vec<String> {
    [
        "--print",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
        // Permission routing (addendum 2026-09-24). Each flag takes exactly
        // one value — no variadic trap here — but they stay in this fixed
        // order with the rest of the lane so probes and argv agree.
        "--permission-prompts",
        "host",
        "--permission-prompt-tool",
        "stdio",
        // The prompt echo (W4b, live probe 2026-09-26): without this the
        // child never re-emits the submitted text and the transcript has
        // no user bubble — the turn shows the tool card and reply but not
        // what the person sent. The fold renders the echo as `Turn::User`.
        // Resume and fork keep the flag on purpose (W4d, live probe
        // 2026-09-26, `resume-replay.jsonl`): a resumed child emits only
        // the NEW turn's echo — no history replay — and a flagless resume
        // emits no echo at all, so the post-resume turn would lose its
        // bubble. History collisions are handled by uuid, not by dropping
        // the flag: see `ClaudeFold::mark_user_echo_seen`.
        "--replay-user-messages",
        // The answer's text streams as it is written (`stream_event` deltas);
        // without this a long single answer shows nothing until it is whole.
        "--include-partial-messages",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}

fn with_model(mut argv: Vec<String>, model: Option<&str>) -> Vec<String> {
    if let Some(model) = model {
        argv.push("--model".into());
        argv.push(model.to_owned());
    }
    argv
}

/// The effort levels the installed CLI accepts (`claude --help`):
/// `--effort <level>`, one of these five. At launch it rides `--effort`;
/// mid-session it changes live over the control channel
/// (`apply_flag_settings{effortLevel}`, and `null` for Default — see the
/// adapter's `SubmitInput` arm), with no relaunch. Only a level the child
/// was launched with clears by relaunching (docs/85 10.3).
pub const CLAUDE_EFFORT_LEVELS: [&str; 5] = ["low", "medium", "high", "xhigh", "max"];

fn with_effort(mut argv: Vec<String>, effort: Option<&str>) -> Vec<String> {
    if let Some(effort) = effort.filter(|effort| !effort.is_empty()) {
        argv.push("--effort".into());
        argv.push(effort.to_owned());
    }
    argv
}

fn with_mcp(mut argv: Vec<String>, mcp_config: Option<&str>) -> Vec<String> {
    if let Some(path) = mcp_config {
        argv.push("--mcp-config".into());
        argv.push(path.to_owned());
    }
    // Doc §4: without this the session sees the operator's connectors —
    // so it rides EVERY session, even when no bridge config named one
    // (Z5: the stage-3 probe found five leaking connectors). `claude
    // --help` lists `--strict-mcp-config` as a standalone boolean flag
    // ("Only use MCP servers from --mcp-config, ignoring all other MCP
    // configurations") with no required `--mcp-config` beside it, so no
    // empty config is passed: strict alone means no servers at all. The
    // opt-in strips it back off (see [`without_strict_mcp`]).
    argv.push("--strict-mcp-config".into());
    argv
}

/// Drop every `--strict-mcp-config` from a built launch: the Settings ›
/// MCP "Use my own MCP servers" opt-in, applied by the adapter when
/// `use_own_mcp` is set. The `--mcp-config` bridge file (when one rode
/// the launch) stays — the session gains the owner's servers beside
/// Baaz's, exactly as it would without Baaz's scoping.
pub fn without_strict_mcp(mut launch: SessionLaunch) -> SessionLaunch {
    launch.argv.retain(|arg| arg != "--strict-mcp-config");
    launch
}

/// Open a new session. `--session-id` carries the caller-chosen id, so a
/// Baaz session id and a Claude Code session id are the same string and
/// `ReadSession` needs no map (doc §3). The request id doubles as that id:
/// retrying with the same id re-addrs the same session rather than opening
/// twice.
pub fn argv_for_open(
    request_id: &str,
    workspace: Option<&str>,
    model: Option<&str>,
    mcp_config: Option<&str>,
    effort: Option<&str>,
) -> SessionLaunch {
    let mut argv = base_argv();
    argv.push("--session-id".into());
    argv.push(request_id.to_owned());
    argv = with_model(argv, model);
    argv = with_effort(argv, effort);
    argv = with_mcp(argv, mcp_config);
    SessionLaunch {
        argv,
        cwd: workspace.map(str::to_owned),
        session_id: request_id.to_owned(),
        model: model.map(str::to_owned),
        effort: effort.filter(|effort| !effort.is_empty()).map(str::to_owned),
        permission_mode: None,
        env: Vec::new(),
    }
}

/// Re-attach to a stored session. `--resume` keeps the same id (doc §3).
/// `effort` re-applies the level: the adapter's `SubmitInput` arm builds
/// this shape when the picked effort differs from the running child's, so
/// the next turn relaunches with `--resume <id> --effort <new>`.
pub fn argv_for_resume(
    session_id: &str,
    model: Option<&str>,
    mcp_config: Option<&str>,
    effort: Option<&str>,
) -> SessionLaunch {
    let mut argv = base_argv();
    argv.push("--resume".into());
    argv.push(session_id.to_owned());
    argv = with_model(argv, model);
    argv = with_effort(argv, effort);
    argv = with_mcp(argv, mcp_config);
    SessionLaunch {
        argv,
        cwd: None,
        session_id: session_id.to_owned(),
        model: model.map(str::to_owned),
        effort: effort.filter(|effort| !effort.is_empty()).map(str::to_owned),
        permission_mode: None,
        env: Vec::new(),
    }
}

/// Branch a session. `--resume` plus `--fork-session` forks it, and the
/// `--session-id <request_id>` beside them names the branch: probed live
/// 26 Nov 2026 (claude 2.1.276), the branch's transcript lands under that
/// id. [`with_resume_at`] cuts it at a turn.
pub fn argv_for_fork(
    request_id: &str,
    session_id: &str,
    model: Option<&str>,
    mcp_config: Option<&str>,
    effort: Option<&str>,
) -> SessionLaunch {
    let mut argv = base_argv();
    argv.push("--resume".into());
    argv.push(session_id.to_owned());
    argv.push("--fork-session".into());
    argv.push("--session-id".into());
    argv.push(request_id.to_owned());
    argv = with_model(argv, model);
    argv = with_effort(argv, effort);
    argv = with_mcp(argv, mcp_config);
    SessionLaunch {
        argv,
        cwd: None,
        session_id: request_id.to_owned(),
        model: model.map(str::to_owned),
        effort: effort.filter(|effort| !effort.is_empty()).map(str::to_owned),
        permission_mode: None,
        env: Vec::new(),
    }
}

/// Cut a fork at the transcript row `uuid` (`--resume-session-at`, a
/// hidden print-mode flag; probed live 26 Nov 2026): the branch holds the
/// conversation through that row and nothing after it, and the source's
/// transcript is untouched (docs/85 16.3).
pub fn with_resume_at(mut launch: SessionLaunch, uuid: &str) -> SessionLaunch {
    launch.argv.push("--resume-session-at".into());
    launch.argv.push(uuid.to_owned());
    launch
}

/// A `--resume` relaunch of a session the CLI never stored, as the fresh
/// open it still is: `--session-id <id>` in `--resume`'s place, run in
/// `cwd` so the transcript lands under the workspace's own slug. The CLI
/// writes nothing until the first turn, so a session relaunched before it
/// (a mode pick out of a launched Read-only, an effort clear) has no
/// transcript, and `--resume` exits at once with "No conversation found
/// with session ID" (2.1.276, reproduced live 2026-10-17). Any other
/// launch is returned as built.
pub fn as_fresh_open(mut launch: SessionLaunch, cwd: Option<&str>) -> SessionLaunch {
    let Some(at) = launch.argv.iter().position(|arg| arg == "--resume") else { return launch };
    if launch.argv.iter().any(|arg| arg == "--fork-session" || arg == "--session-id") {
        return launch;
    }
    launch.argv[at] = "--session-id".into();
    if launch.cwd.is_none() {
        launch.cwd = cwd.map(str::to_owned);
    }
    launch
}

/// docs/90 10.5 (F-061): a `--resume <branch>` relaunch of a branch that
/// has saved nothing yet, as the fork it still is — `--resume <source>
/// --fork-session --session-id <branch>`, cut at `cut` — keeping every other
/// flag the relaunch carries (a new effort, model or mode). Opened fresh
/// instead ([`as_fresh_open`]) it was an empty conversation under the
/// branch's name. Any other launch is returned as built.
pub fn as_fork_again(mut launch: SessionLaunch, source: &str, cut: Option<&str>, cwd: Option<&str>) -> SessionLaunch {
    let Some(at) = launch.argv.iter().position(|arg| arg == "--resume") else { return launch };
    if launch.argv.iter().any(|arg| arg == "--fork-session" || arg == "--session-id") || at + 1 >= launch.argv.len() {
        return launch;
    }
    let branch = std::mem::replace(&mut launch.argv[at + 1], source.to_owned());
    launch.argv.splice(at + 2..at + 2, ["--fork-session".to_owned(), "--session-id".to_owned(), branch]);
    if let Some(cut) = cut {
        launch = with_resume_at(launch, cut);
    }
    if launch.cwd.is_none() {
        launch.cwd = cwd.map(str::to_owned);
    }
    launch
}

/// Whether `model` cannot run in Claude Code's `auto` permission mode:
/// its catalog row says so (`supportsAutoMode` absent where the answer
/// names it), or — no row to ask, as before the child's `initialize`
/// answer lands — it is a Haiku, the one family 2.1.276's catalog lists
/// without it. A row that says it can, or a model nothing says about,
/// keeps Auto.
pub fn model_lacks_auto(model: &str, row: Option<&crate::frame::CatalogModel>) -> bool {
    match row.and_then(|row| row.supports_auto_mode) {
        Some(supported) => !supported,
        None => crate::frame::normalize_model_id(model).starts_with("haiku"),
    }
}

/// One text-only user turn as NDJSON for the child's stdin (doc §1
/// input frame). Text parts join in order; use [`user_content_line`] when
/// the turn carries images.
pub fn user_input_line(text: &str) -> String {
    user_content_line(text, &[], None)
}

/// One user turn carrying text plus image parts, as NDJSON for the
/// child's stdin. Probed live 2026-09-26 (`fixtures/claude-code/image.jsonl`):
/// an `image` content part with a base64 `source` is accepted and echoed
/// back by `--replay-user-messages` with its media type and length.
///
/// `uuid`, when given, rides the line's top-level `uuid`: the CLI's echo
/// repeats it (probed live 2026-10-16, claude 2.1.276), which is how the
/// fold pairs each line with the turn that answers it.
pub fn user_content_line(text: &str, images: &[ImageInput], uuid: Option<&str>) -> String {
    let mut content = vec![serde_json::json!({"type": "text", "text": text})];
    for image in images {
        content.push(serde_json::json!({
            "type": "image",
            "source": {
                "type": "base64",
                "media_type": image.media_type,
                "data": image.base64_data,
            },
        }));
    }
    let mut line = serde_json::json!({
        "type": "user",
        "message": {"role": "user", "content": content},
    });
    if let Some(uuid) = uuid {
        line["uuid"] = serde_json::Value::String(uuid.to_owned());
    }
    line.to_string()
}

/// A fresh random (version 4) uuid for one stdin line. Hashed from the
/// standard library's per-instance random keys, so the crate needs no
/// uuid dependency; uniqueness within a session is all it must give.
pub fn line_uuid() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|age| age.as_nanos())
        .unwrap_or(0);
    let half = |salt: u8| {
        let mut hasher = std::collections::hash_map::RandomState::new().build_hasher();
        hasher.write_u128(nanos);
        hasher.write_u8(salt);
        hasher.finish()
    };
    let bits = (u128::from(half(0)) << 64) | u128::from(half(1));
    // Version 4, RFC 4122 variant.
    let bits = (bits & !(0xF << 76)) | (0x4 << 76);
    let bits = (bits & !(0x3 << 62)) | (0x2 << 62);
    let hex = format!("{bits:032x}");
    format!("{}-{}-{}-{}-{}", &hex[0..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..32])
}

/// One image part of an outgoing user turn: base64 bytes plus their media
/// type, exactly what the seam's `SubmissionPart::Image` carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImageInput {
    /// Base64-encoded bytes.
    pub base64_data: String,
    /// e.g. `"image/png"`.
    pub media_type: String,
}

#[cfg(test)]
mod tests {

    /// docs/85 12.1: claude ≥ 2.1.290 compacts idle sessions itself and
    /// gets `idleCompaction`; 2.1.276 (installed) does not; unknown is no.
    #[test]
    fn idle_compaction_is_claudes_own_from_2_1_290() {
        assert!(!compacts_idle_itself(Some("2.1.276 (Claude Code)")));
        assert!(!compacts_idle_itself(Some("2.1.289")));
        assert!(compacts_idle_itself(Some("2.1.290 (Claude Code)")));
        assert!(compacts_idle_itself(Some("2.2.0")));
        assert!(!compacts_idle_itself(None));
        assert!(!compacts_idle_itself(Some("garbage")));
        assert_eq!(idle_compaction_settings()["idleCompaction"], serde_json::json!(true));
    }

    #[test]
    fn the_compact_line_carries_its_focus_on_one_line() {
        assert_eq!(compact_text(None), "/compact");
        assert_eq!(compact_text(Some("  ")), "/compact");
        assert_eq!(compact_text(Some("Keep it.\nAll of it.")), "/compact Keep it. All of it.");
    }

    use super::*;

    fn tool(name: &str, read_only: bool) -> McpToolStatus {
        McpToolStatus { name: name.into(), read_only }
    }

    #[test]
    fn read_only_denies_the_owners_acting_mcp_tools_and_unknown_servers() {
        let servers = vec![
            McpServerStatus {
                name: "probe".into(),
                status: "connected".into(),
                tools: Some(vec![tool("peek", true), tool("poke", false), tool("zap", false)]),
            },
            McpServerStatus { name: "claude.ai Gmail".into(), status: "needs-auth".into(), tools: None },
            McpServerStatus { name: "slow.server".into(), status: "pending".into(), tools: None },
            // Baaz's own bridge rides its own list.
            McpServerStatus {
                name: crate::terminal::SERVER_NAME.into(),
                status: "connected".into(),
                tools: Some(vec![tool("terminal_run", false)]),
            },
            McpServerStatus { name: "quiet".into(), status: "connected".into(), tools: Some(Vec::new()) },
        ];
        assert_eq!(
            read_only_mcp_denies(&servers),
            vec!["mcp__claude_ai_Gmail", "mcp__probe__poke", "mcp__probe__zap", "mcp__slow_server"],
        );
    }

    #[test]
    fn mcp_rule_segments_match_the_clis_normalization() {
        assert_eq!(mcp_rule_segment("my-server_1"), "my-server_1");
        assert_eq!(mcp_rule_segment("plugin:foo:bar"), "plugin_foo_bar");
        assert_eq!(mcp_rule_segment("claude.ai  Google Drive"), "claude_ai_Google_Drive");
        assert_eq!(mcp_rule_segment("a.b  c"), "a_b__c", "only claude.ai names collapse");
    }

    #[test]
    fn the_live_layer_keeps_the_base_rules_beside_the_mcp_ones() {
        assert_eq!(read_only_settings_with(&[]), read_only_settings());
        let layer = read_only_settings_with(&["mcp__probe__poke".to_owned()]);
        let deny: Vec<&str> =
            layer["permissions"]["deny"].as_array().expect("deny").iter().filter_map(|rule| rule.as_str()).collect();
        assert!(deny.contains(&"Bash") && deny.contains(&"mcp__baaz__terminal_run"), "{deny:?}");
        assert_eq!(deny.last(), Some(&"mcp__probe__poke"));
        assert_eq!(layer["disableSkillShellExecution"], true);
    }

    #[test]
    fn the_chip_seed_never_reaches_the_argv() {
        // X4: the chip's display seed (env, `claude` settings, the last
        // reported model) is view-only. A session the person never picked
        // a model for opens with no `--model` flag on every launch shape,
        // letting the CLI resolve its own default exactly as before; only
        // an explicit pick adds the flag.
        for argv in [
            argv_for_open("req-1", Some("/work"), None, None, None).argv,
            argv_for_resume("sess-9", None, None, None).argv,
            argv_for_fork("branch-2", "sess-9", None, None, None).argv,
        ] {
            assert!(
                !argv.iter().any(|arg| arg == "--model"),
                "no model flag without a pick: {argv:?}"
            );
        }
        let picked = argv_for_open("req-1", Some("/work"), Some("opus"), None, None);
        let position = picked.argv.iter().position(|arg| arg == "--model").expect("--model");
        assert_eq!(picked.argv.get(position + 1).map(String::as_str), Some("opus"));
        assert_eq!(picked.model.as_deref(), Some("opus"));
    }

    #[test]
    fn open_chooses_the_session_id() {
        let launch = argv_for_open("req-1", Some("/work"), Some("haiku"), None, None);
        assert!(launch.argv.contains(&"--session-id".to_owned()));
        assert!(launch.argv.contains(&"req-1".to_owned()));
        assert!(!launch.argv.iter().any(|arg| arg == "--resume"));
        assert_eq!(launch.session_id, "req-1");
        assert_eq!(launch.cwd.as_deref(), Some("/work"));
    }

    #[test]
    fn effort_rides_the_launch_flag_when_set_and_nowhere_when_not() {
        // `claude --help` lists `--effort <level>`; every launch shape
        // carries it when an effort is set and omits it when none is, so
        // the default session spawns exactly today's argv.
        for launch in [
            argv_for_open("req-1", Some("/work"), Some("haiku"), None, Some("high")),
            argv_for_resume("sess-9", None, None, Some("high")),
            argv_for_fork("branch-2", "sess-9", None, None, Some("high")),
        ] {
            let position =
                launch.argv.iter().position(|arg| arg == "--effort").expect("effort flag");
            assert_eq!(launch.argv.get(position + 1).map(String::as_str), Some("high"));
            assert_eq!(launch.effort.as_deref(), Some("high"));
        }
        for argv in [
            argv_for_open("req-1", Some("/work"), Some("haiku"), None, None).argv,
            argv_for_resume("sess-9", None, None, None).argv,
            argv_for_fork("branch-2", "sess-9", None, None, None).argv,
            base_argv(),
        ] {
            assert!(
                !argv.iter().any(|arg| arg == "--effort"),
                "no effort flag without a level: {argv:?}"
            );
        }
    }

    #[test]
    fn the_menu_lists_what_the_cli_accepts() {
        assert_eq!(CLAUDE_EFFORT_LEVELS, ["low", "medium", "high", "xhigh", "max"]);
    }

    #[test]
    fn resume_keeps_the_id_and_fork_adds_the_flag() {
        let resume = argv_for_resume("sess-9", None, None, None);
        assert!(resume.argv.contains(&"--resume".to_owned()));
        assert!(resume.argv.contains(&"sess-9".to_owned()));
        assert!(!resume.argv.iter().any(|arg| arg == "--fork-session"));

        let fork = argv_for_fork("branch-2", "sess-9", None, None, None);
        assert!(fork.argv.contains(&"--resume".to_owned()));
        assert!(fork.argv.contains(&"--fork-session".to_owned()));
    }

    #[test]
    fn strict_rides_every_session_with_or_without_a_bridge() {
        // Z5: the stage-3 probe found five leaking owner connectors, so
        // strict no longer waits for a bridge config — and `claude --help`
        // lists it as a standalone flag, so no empty `--mcp-config` rides
        // beside it when there is no bridge.
        let launch = argv_for_open("req-1", None, None, Some("/tmp/mcp.json"), None);
        let argv = launch.argv;
        assert!(argv.contains(&"--mcp-config".to_owned()));
        assert!(argv.contains(&"--strict-mcp-config".to_owned()));
        for argv in [
            argv_for_open("req-1", None, None, None, None).argv,
            argv_for_resume("sess-9", None, None, None).argv,
            argv_for_fork("branch-2", "sess-9", None, None, None).argv,
        ] {
            assert!(
                argv.contains(&"--strict-mcp-config".to_owned()),
                "strict without a bridge too: {argv:?}"
            );
            assert!(
                !argv.iter().any(|arg| arg == "--mcp-config"),
                "but no config flag without a file: {argv:?}"
            );
        }
    }

    #[test]
    fn the_opt_in_drops_strict_and_keeps_the_bridge() {
        let launch = argv_for_open("req-1", None, None, Some("/tmp/mcp.json"), None);
        let stripped = without_strict_mcp(launch);
        assert!(stripped.argv.contains(&"--mcp-config".to_owned()));
        assert!(stripped.argv.contains(&"/tmp/mcp.json".to_owned()));
        assert!(
            !stripped.argv.iter().any(|arg| arg == "--strict-mcp-config"),
            "opted in means no strict: {:?}",
            stripped.argv
        );
        // Idempotent: stripping twice is stripping once.
        let twice = without_strict_mcp(stripped);
        assert!(!twice.argv.iter().any(|arg| arg == "--strict-mcp-config"));
    }

    #[test]
    fn base_lane_is_one_long_lived_stream_json_child() {
        let argv = base_argv();
        for flag in [
            "--print",
            "--input-format",
            "stream-json",
            "--output-format",
            "--verbose",
        ] {
            assert!(argv.contains(&flag.to_owned()), "missing {flag}");
        }
        // Permission routing (addendum 2026-09-24): both flags, each with
        // exactly one value, in lane order. `host` alone auto-denies, so a
        // missing `stdio` sentinel is a silent tool refusal, not a parse
        // error — assert the pair, not one half.
        let prompts = argv.iter().position(|arg| arg == "--permission-prompts");
        let tool = argv.iter().position(|arg| arg == "--permission-prompt-tool");
        let (prompts, tool) = (prompts.expect("host flag"), tool.expect("stdio flag"));
        assert_eq!(argv.get(prompts + 1).map(String::as_str), Some("host"));
        assert_eq!(argv.get(tool + 1).map(String::as_str), Some("stdio"));
        assert!(prompts < tool, "ordering discipline: prompts before prompt-tool");
        // Every launcher shares the lane, so open/resume/fork all route
        // permissions to the host.
        assert!(argv_for_open("req-1", None, None, None, None).argv.contains(&"stdio".to_owned()));
        assert!(argv_for_resume("sess-9", None, None, None).argv.contains(&"stdio".to_owned()));
        assert!(argv_for_fork("branch-2", "sess-9", None, None, None).argv.contains(&"stdio".to_owned()));
    }

    #[test]
    fn user_turns_are_single_ndjson_lines() {
        let line = user_input_line("Say A1");
        assert!(!line.contains('\n'));
        let value: serde_json::Value = serde_json::from_str(&line).expect("one JSON object");
        assert_eq!(value.get("type").and_then(|t| t.as_str()), Some("user"));
    }

    #[test]
    fn base_lane_replays_user_messages() {
        // Defect 1: without this flag the child never re-emits the
        // submitted text and the transcript has no user bubble. That
        // holds for resume too — a flagless resume emits no echo at all
        // (probed live: the R4 turn answered with no user frame) — so
        // resume and fork keep the flag; history collisions are handled
        // by echo uuid, not by dropping it.
        assert!(
            base_argv().contains(&"--replay-user-messages".to_owned()),
            "every launcher echoes the prompt"
        );
        for argv in [
            argv_for_open("req-1", None, None, None, None).argv,
            argv_for_resume("sess-9", None, None, None).argv,
            argv_for_fork("branch-2", "sess-9", None, None, None).argv,
        ] {
            assert!(
                argv.contains(&"--replay-user-messages".to_owned()),
                "open/resume/fork all echo: {argv:?}"
            );
        }
    }

    #[test]
    fn image_turns_carry_base64_source_parts() {
        // Probed live (`fixtures/claude-code/image.jsonl`): the `image`
        // part with a base64 `source` is what the CLI accepts.
        let line = user_content_line("see this", &[ImageInput {
            base64_data: "aGVsbG8=".into(),
            media_type: "image/png".into(),
        }], None);
        assert!(!line.contains('\n'));
        let value: serde_json::Value = serde_json::from_str(&line).expect("one JSON object");
        let content = value
            .get("message")
            .and_then(|message| message.get("content"))
            .and_then(serde_json::Value::as_array)
            .expect("content array");
        assert_eq!(content.len(), 2);
        assert_eq!(
            content[1].get("type").and_then(serde_json::Value::as_str),
            Some("image")
        );
        let source = content[1].get("source").expect("image source");
        assert_eq!(
            source.get("media_type").and_then(serde_json::Value::as_str),
            Some("image/png")
        );
        assert_eq!(
            source.get("data").and_then(serde_json::Value::as_str),
            Some("aGVsbG8=")
        );
        // And the text-only spelling is unchanged: one text part.
        let plain: serde_json::Value =
            serde_json::from_str(&user_input_line("Say A1")).expect("one JSON object");
        assert_eq!(
            plain
                .get("message")
                .and_then(|message| message.get("content"))
                .and_then(serde_json::Value::as_array)
                .map(Vec::len),
            Some(1)
        );
    }

    #[test]
    fn each_mode_rides_every_launch_shape_and_none_rides_none() {
        let cases = [
            (PermissionMode::AllowAll, "bypassPermissions"),
            (PermissionMode::OnRequest, "auto"),
            (PermissionMode::PromptUnmatched, "manual"),
            (PermissionMode::DenyUnmatched, "dontAsk"),
        ];
        for (mode, wire) in cases {
            for launch in [
                argv_for_open("req-1", Some("/work"), None, None, None),
                argv_for_resume("sess-9", None, None, None),
                argv_for_fork("branch-2", "sess-9", None, None, None),
            ] {
                let launch = with_permission_mode(launch, Some(mode));
                let at = launch.argv.iter().position(|arg| arg == "--permission-mode").expect("flag");
                assert_eq!(launch.argv.get(at + 1).map(String::as_str), Some(wire));
                assert_eq!(launch.permission_mode, Some(mode));
                // No extra allow flag: a Full access launch starts there
                // on `--permission-mode` alone (probed live 2026-10-16).
                assert!(!launch.argv.iter().any(|arg| arg.contains("dangerously")), "{:?}", launch.argv);
            }
            // What the CLI reports back folds to the same mode.
            assert_eq!(permission_mode_from_claude(wire), Some(mode));
        }
        let bare = with_permission_mode(argv_for_open("req-1", None, None, None, None), None);
        assert!(!bare.argv.iter().any(|arg| arg == "--permission-mode"), "no mode, no flag");
        assert_eq!(bare.permission_mode, None);
    }

    /// The `--settings` value on a launch, parsed.
    fn settings_of(launch: &SessionLaunch) -> Option<serde_json::Value> {
        let at = launch.argv.iter().position(|arg| arg == "--settings")?;
        Some(serde_json::from_str(launch.argv.get(at + 1)?).expect("settings JSON"))
    }

    #[test]
    fn read_only_carries_the_deny_layer_on_every_launch_shape_and_no_other_mode_does() {
        for launch in [
            argv_for_open("req-1", Some("/work"), None, None, None),
            argv_for_resume("sess-9", None, None, None),
            argv_for_fork("branch-2", "sess-9", None, None, None),
        ] {
            let read_only = with_permission_mode(launch.clone(), Some(PermissionMode::DenyUnmatched));
            let settings = settings_of(&read_only).expect("Read-only rides --settings");
            let deny: Vec<&str> = settings["permissions"]["deny"]
                .as_array()
                .expect("deny list")
                .iter()
                .filter_map(serde_json::Value::as_str)
                .collect();
            for tool in ["Bash", "Edit", "MultiEdit", "Write", "NotebookEdit", "PowerShell"] {
                assert!(deny.contains(&tool), "{tool} denied: {deny:?}");
            }
            for tool in ["terminal_run", "terminal_send", "terminal_open", "terminal_close", "browser_act", "browser_run", "browser_emulate", "browser_upload", "browser_ask"] {
                assert!(deny.contains(&format!("mcp__baaz__{tool}").as_str()), "{tool} denied: {deny:?}");
            }
            // The reading bridge tools stay usable.
            for tool in ["terminal_list", "terminal_read", "terminal_screen", "browser_read", "browser_screenshot"] {
                assert!(!deny.contains(&format!("mcp__baaz__{tool}").as_str()), "{tool} stays allowed");
            }
            assert_eq!(settings["disableSkillShellExecution"], true);
            // docs/90 2.3: the allow list names only Baaz's reads (network
            // reads included) and a worker's finish tools: report is
            // allowed, terminal_run is denied, and no acting tool is both.
            let allow: Vec<&str> = settings["permissions"]["allow"].as_array().expect("allow list").iter().filter_map(serde_json::Value::as_str).collect();
            for tool in ["report", "escalate", "task_status", "task_wait", "agents_available", "session_search", "session_read", "code_find", "terminal_read", "browser_snapshot", "browser_navigate"] {
                assert!(allow.contains(&format!("mcp__baaz__{tool}").as_str()), "{tool} allowed: {allow:?}");
            }
            assert!(deny.contains(&"mcp__baaz__terminal_run") && !allow.contains(&"mcp__baaz__terminal_run"));
            assert!(allow.iter().all(|rule| rule.starts_with("mcp__baaz__") && !deny.contains(rule)), "{allow:?}");
            assert!(carries_read_only_settings(&read_only));
            // Still `dontAsk`, so whatever no rule names is refused unasked.
            let at = read_only.argv.iter().position(|arg| arg == "--permission-mode").expect("flag");
            assert_eq!(read_only.argv[at + 1], "dontAsk");
            for mode in [PermissionMode::AllowAll, PermissionMode::OnRequest, PermissionMode::PromptUnmatched] {
                let other = with_permission_mode(launch.clone(), Some(mode));
                assert_eq!(settings_of(&other), None, "{mode:?} carries no deny layer");
                assert!(!carries_read_only_settings(&other));
            }
        }
    }

    #[test]
    fn leaving_read_only_strips_the_layer_and_reentering_adds_it_once() {
        let launch = with_permission_mode(
            argv_for_resume("sess-9", None, None, None),
            Some(PermissionMode::DenyUnmatched),
        );
        let left = with_permission_mode(launch, Some(PermissionMode::PromptUnmatched));
        assert!(!left.argv.iter().any(|arg| arg == "--settings"), "{:?}", left.argv);
        let back = with_permission_mode(left, Some(PermissionMode::DenyUnmatched));
        let back = with_permission_mode(back, Some(PermissionMode::DenyUnmatched));
        assert_eq!(back.argv.iter().filter(|arg| *arg == "--settings").count(), 1, "{:?}", back.argv);
    }

    /// The live clear sets exactly the keys the layer sets: Ask's
    /// `permissions` (its allows, no deny) replaces Read-only's, and
    /// `disableSkillShellExecution` is nulled.
    #[test]
    fn the_live_clear_nulls_exactly_the_keys_the_layer_sets() {
        let layer = read_only_settings();
        let cleared = read_only_settings_cleared();
        let keys = |value: &serde_json::Value| {
            let mut keys: Vec<String> = value.as_object().expect("object").keys().cloned().collect();
            keys.sort();
            keys
        };
        assert_eq!(keys(&layer), keys(&cleared));
        assert!(cleared["disableSkillShellExecution"].is_null());
        assert!(cleared["permissions"].get("deny").is_none(), "{cleared}");
        assert_eq!(cleared["permissions"]["allow"], serde_json::json!(bridge_allows(PermissionMode::PromptUnmatched)));
    }

    /// docs/90 2.3, per mode: what Claude may run of Baaz's tools with no
    /// card. Reads in every mode, network reads everywhere but Ask, acts in
    /// Auto and Full access, consent tools outside Read-only (where the
    /// deny wins). Only the mode-free allows ride `--settings`: an allow
    /// there cannot be taken back live.
    #[test]
    fn baaz_tools_are_allowed_by_class_per_mode() {
        use PermissionMode::*;
        let allows = |mode| bridge_allows(mode);
        let rule = |tool: &str| bridge_rule(tool);
        for mode in [AllowAll, OnRequest, PromptUnmatched, DenyUnmatched] {
            assert!(allows(mode).contains(&rule("session_search")), "{mode:?}: a read");
            assert!(allows(mode).contains(&rule("report")), "{mode:?}: a finish tool");
        }
        for (mode, act, network, consent) in [
            (AllowAll, true, true, true),
            (OnRequest, true, true, true),
            (PromptUnmatched, false, false, true),
            (DenyUnmatched, false, true, false),
        ] {
            assert_eq!(allows(mode).contains(&rule("terminal_run")), act, "{mode:?}: act");
            assert_eq!(allows(mode).contains(&rule("browser_navigate")), network, "{mode:?}: network read");
            assert_eq!(allows(mode).contains(&rule("changes_revert")), consent, "{mode:?}: consent");
        }
        let standing = standing_bridge_allows();
        assert!(standing.contains(&rule("report")) && standing.contains(&rule("changes_revert")));
        assert!(!standing.contains(&rule("terminal_run")) && !standing.contains(&rule("browser_navigate")), "mode-bound allows never ride --settings");
        assert!(read_only_denied_bridge_tools().contains(&"changes_revert"), "the consent allow loses to Read-only's deny");
        assert_eq!(mode_settings(OnRequest, &[])["permissions"]["allow"], serde_json::json!(allows(OnRequest)));
        assert!(mode_settings(OnRequest, &[])["permissions"].get("deny").is_none());
        assert_eq!(mode_settings(DenyUnmatched, &[]), read_only_settings());
        // Every launch's argv per mode: only Read-only carries a layer of
        // its own here; the standing allows join at spawn (with_session_settings).
        for mode in [AllowAll, OnRequest, PromptUnmatched] {
            assert_eq!(settings_of(&with_permission_mode(argv_for_resume("s", None, None, None), Some(mode))), None, "{mode:?}");
        }
    }

    #[test]
    fn a_new_mode_replaces_the_old_flag() {
        let launch = with_permission_mode(
            argv_for_resume("sess-9", None, None, None),
            Some(PermissionMode::OnRequest),
        );
        let launch = with_permission_mode(launch, Some(PermissionMode::AllowAll));
        let flags: Vec<_> = launch.argv.iter().filter(|arg| *arg == "--permission-mode").collect();
        assert_eq!(flags.len(), 1, "one flag: {:?}", launch.argv);
        assert!(launch.argv.contains(&"bypassPermissions".to_owned()));
        assert!(!launch.argv.contains(&"auto".to_owned()));
    }

    #[test]
    fn reported_spellings_fold_to_the_closest_mode() {
        // The CLI reports the asking mode as `default` even when launched
        // with `manual` (probed live 2026-10-16).
        assert_eq!(permission_mode_from_claude("default"), Some(PermissionMode::PromptUnmatched));
        assert_eq!(permission_mode_from_claude("acceptEdits"), Some(PermissionMode::OnRequest));
        // Plan asks rather than refuses, and matches allow rules first: it
        // folds to nothing so the chip never claims Read-only for it.
        assert_eq!(permission_mode_from_claude("plan"), None);
        assert_eq!(permission_mode_from_claude("someday"), None, "unknown folds to nothing");
    }

    /// A relaunch of a session the CLI never stored opens it fresh under
    /// the same id, in the workspace; resume, fork and open launches that
    /// are not `--resume` relaunches pass through untouched.
    /// docs/90 10.5: a branch with nothing saved relaunches as its fork,
    /// cut where it was, with the relaunch's other flags kept.
    #[test]
    fn an_unsaved_branch_relaunches_as_its_fork() {
        let resume = SessionLaunch {
            argv: vec!["claude".into(), "--resume".into(), "branch-1".into(), "--effort".into(), "high".into()],
            cwd: None,
            session_id: "branch-1".into(),
            model: None,
            effort: Some("high".into()),
            permission_mode: None,
            env: Vec::new(),
        };
        let again = as_fork_again(resume.clone(), "source-1", Some("cut-uuid"), Some("/w"));
        assert_eq!(
            again.argv,
            ["claude", "--resume", "source-1", "--fork-session", "--session-id", "branch-1", "--effort", "high", "--resume-session-at", "cut-uuid"]
        );
        assert_eq!(again.cwd.as_deref(), Some("/w"));
        assert_eq!(as_fork_again(again.clone(), "source-1", None, None), again, "a fork launch stays as built");
    }

    #[test]
    fn a_never_stored_resume_relaunches_as_a_fresh_open() {
        let resume = with_permission_mode(
            argv_for_resume("sess-9", Some("haiku"), Some("/m.json"), None),
            Some(PermissionMode::PromptUnmatched),
        );
        let fresh = as_fresh_open(resume, Some("/work"));
        assert!(!fresh.argv.contains(&"--resume".to_owned()), "{:?}", fresh.argv);
        let at = fresh.argv.iter().position(|arg| arg == "--session-id").expect("--session-id");
        assert_eq!(fresh.argv[at + 1], "sess-9");
        assert_eq!(fresh.cwd.as_deref(), Some("/work"));
        assert_eq!(fresh.session_id, "sess-9");
        for (flag, value) in [("--model", "haiku"), ("--mcp-config", "/m.json"), ("--permission-mode", "manual")] {
            let at = fresh.argv.iter().position(|arg| arg == flag).expect(flag);
            assert_eq!(fresh.argv[at + 1], value, "{flag} survives");
        }
        let open = argv_for_open("req-1", Some("/w"), None, None, None);
        assert_eq!(as_fresh_open(open.clone(), Some("/elsewhere")), open);
        let fork = argv_for_fork("branch-2", "sess-9", None, None, None);
        assert_eq!(as_fresh_open(fork.clone(), Some("/w")), fork);
    }

    /// Auto is off for a model whose row says so, and for a Haiku before
    /// any row is known; a row's own word wins over the family.
    #[test]
    fn haiku_and_rows_without_auto_lack_auto() {
        let row = |supports: Option<bool>| crate::frame::CatalogModel {
            value: "haiku".into(),
            resolved_model: None,
            display_name: "Haiku".into(),
            description: None,
            efforts: Vec::new(),
            supports_auto_mode: supports,
        };
        assert!(model_lacks_auto("haiku", None));
        assert!(model_lacks_auto("claude-haiku-4-5-20251001", None));
        assert!(!model_lacks_auto("sonnet", None));
        assert!(!model_lacks_auto("claude-opus-5[1m]", None));
        assert!(model_lacks_auto("sonnet", Some(&row(Some(false)))));
        assert!(!model_lacks_auto("haiku", Some(&row(Some(true)))));
        assert!(model_lacks_auto("haiku", Some(&row(None))), "an answer silent on auto falls back to the family");
    }

    /// A browser chat launches without WebFetch and WebSearch; any other
    /// session keeps them (owner 2026-11-29).
    #[test]
    fn a_browser_chat_goes_without_fetch_and_search() {
        let tools = |cwd: Option<&str>| {
            let mut launch = argv_for_resume("sess-9", None, None, None);
            launch.cwd = cwd.map(str::to_owned);
            let launch = with_token_flags(with_token_flags(launch));
            assert_eq!(launch.argv.iter().filter(|arg| *arg == "--disallowedTools").count(), 1);
            let at = launch.argv.iter().position(|arg| arg == "--disallowedTools").expect("the flag");
            launch.argv[at + 1].clone()
        };
        assert_eq!(tools(Some("/Users/me/Library/Application Support/baaz/browser-chats")), "NotebookEdit,WebFetch,WebSearch");
        assert_eq!(tools(Some("/Users/me/Projects/app")), "NotebookEdit");
        assert_eq!(tools(Some("/Users/me/Projects/browser-chats-old")), "NotebookEdit");
        assert_eq!(tools(None), "NotebookEdit");
    }

    /// docs/85 16.2: one `--add-dir`, and a flag after it (it is variadic).
    #[test]
    fn the_repo_skills_folder_rides_on_one_add_dir_with_a_flag_after_it() {
        let launch = argv_for_resume("sess-9", None, None, None);
        let once = with_add_dir(launch, std::path::Path::new("/s/a"));
        let twice = with_token_flags(with_add_dir(once, std::path::Path::new("/s/b")));
        let at = twice.argv.iter().position(|arg| arg == "--add-dir").expect("the flag");
        assert_eq!(twice.argv.iter().filter(|arg| *arg == "--add-dir").count(), 1);
        assert_eq!(twice.argv[at + 1], "/s/b");
        assert!(twice.argv[at + 2].starts_with("--"), "a flag follows the folder: {:?}", twice.argv);
    }
}

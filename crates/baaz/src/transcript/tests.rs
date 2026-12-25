use super::*;

fn assistant(blocks: Vec<Block>, reasoning_tokens: u64) -> Turn {
    Turn::Assistant {
        id: "turn-1".to_owned(),
        blocks,
        meta: TurnMeta {
            model: "muse-spark-1.3-contributor".to_owned(),
            duration_ms: 17_339,
            tokens_in: 58_527,
            tokens_out: 625,
            reasoning_tokens,
            cost_usd: 0.0,
            ..TurnMeta::default()
        },
        timestamp: None,
    }
}

fn text_block() -> Block {
    Block::Text { text: "done".to_owned(), streaming: false }
}

fn thinking_block() -> Block {
    Block::Thinking {
        text: "hmm".to_owned(),
        elapsed_ms: 0,
        summary: None,
        state: ThinkingState::Done,
    }
}

/// A provider's own card for a push says it is a push (B-07).
#[test]
fn a_push_card_says_it_is_a_push_on_any_provider() {
    use provider::shell_guard::Push;
    let told = format!("Bash: {}", Push::Plain.reason());
    assert_eq!(super::why_it_asks("toolu_1", &told, "").as_deref(), Some(Push::Plain.reason()));
    assert_eq!(super::why_it_asks("toolu_1", Push::Force.reason(), "").as_deref(), Some(Push::Force.reason()));
    assert_eq!(super::why_it_asks("toolu_1", "the model says it is safe", "ls"), None);
    assert_eq!(super::why_it_asks("codex-1", "", "git commit -m x && git push").as_deref(), Some(Push::Plain.reason()));
    assert_eq!(super::why_it_asks("codex-1", "", "git push -f").as_deref(), Some("This replaces or deletes work on a remote."));
}

#[test]
fn display_path_without_a_workspace_still_abbreviates_home() {
    // Review finding: an empty root made every path "inside".
    assert_eq!(display_path("/Users/ada/notes/a.md", "", "/Users/ada"), "~/notes/a.md");
    assert_eq!(display_path("/Users/ada/notes/a.md", "/", "/Users/ada"), "~/notes/a.md");
    assert_eq!(display_path("/etc/hosts", "", "/Users/ada"), "/etc/hosts");
}

/// One list row per block, plus the bubble: the virtual list's item
/// count is the sum of these over the cached turns. Billed reasoning
/// with no reasoning block adds no row of its own:
/// the count rides the library's hover footer.
#[test]
fn rows_are_blocks_only() {
    let user = Turn::User { id: "u".to_owned(), text: "hi".to_owned(), attachments: vec![], mentions: vec![], timestamp: None };
    assert_eq!(turn_rows(&user), 1);
    assert_eq!(turn_rows(&assistant(vec![text_block(), text_block(), text_block()], 0)), 3);
    assert_eq!(turn_rows(&assistant(vec![text_block()], 419)), 1);
}

#[test]
fn turn_ages_are_just_now_under_a_minute() {
    let now = 1_800_000_000_000;
    assert_eq!(crate::clock::relative_time(now, now, crate::clock::AgeStyle::Transcript), "just now");
    assert_eq!(crate::clock::relative_time(now - 59_000, now, crate::clock::AgeStyle::Transcript), "just now");
    // A stamp from the future reads as now, never negative.
    assert_eq!(crate::clock::relative_time(now + 60_000, now, crate::clock::AgeStyle::Transcript), "just now");
}

#[test]
fn turn_ages_count_minutes_then_hours() {
    let now = 1_800_000_000_000;
    assert_eq!(crate::clock::relative_time(now - 60_000, now, crate::clock::AgeStyle::Transcript), "1 minute ago");
    assert_eq!(crate::clock::relative_time(now - 59 * 60_000, now, crate::clock::AgeStyle::Transcript), "59 minutes ago");
    assert_eq!(crate::clock::relative_time(now - 3_600_000, now, crate::clock::AgeStyle::Transcript), "1 hour ago");
    assert_eq!(crate::clock::relative_time(now - 23 * 3_600_000, now, crate::clock::AgeStyle::Transcript), "23 hours ago");
}

#[test]
fn turn_ages_say_yesterday_for_the_second_day() {
    let now = 1_800_000_000_000;
    assert_eq!(crate::clock::relative_time(now - 86_400_000, now, crate::clock::AgeStyle::Transcript), "yesterday");
    assert_eq!(crate::clock::relative_time(now - 47 * 3_600_000, now, crate::clock::AgeStyle::Transcript), "yesterday");
}

#[test]
fn turn_ages_fall_back_to_the_calendar_date() {
    use chrono::{Datelike, TimeZone};
    let now = chrono::Local::now().timestamp_millis().max(0) as u64;
    let sent = now - 5 * 86_400_000;
    let date = chrono::Local.timestamp_millis_opt(sent as i64).single().expect("representable");
    let expected = if date.year() == chrono::Local::now().year() {
        date.format("%b %-d").to_string()
    } else {
        date.format("%b %-d, %Y").to_string()
    };
    assert_eq!(crate::clock::relative_time(sent, now, crate::clock::AgeStyle::Transcript), expected);
}

#[test]
fn an_untimed_turn_has_no_age_caption() {
    assert_eq!(turn_age(None, 1_800_000_000_000), None);
    assert_eq!(turn_age(Some(1_800_000_000_000), 1_800_000_000_000).as_deref(), Some("just now"));
}

/// Q2 (Q2b: renamed so the gate filter `transcript` matches the test
/// name as well as its module): a Claude Code wire id never reaches
/// the footer raw — the footer reads the humanised label, while other
/// lanes' ids pass through untouched.
#[test]
fn transcript_footer_humanises_a_claude_code_wire_id() {
    assert_eq!(footer_model_label("claude-haiku-4-5-20251001"), "Haiku 4.5");
    assert_eq!(footer_model_label("claude-opus-5[1m]"), "Opus 5 · 1M");
    assert_eq!(
        footer_model_label("muse-spark-1.3-contributor"),
        "muse-spark-1.3-contributor"
    );
}

fn shell_call(verb: &str, target: &str) -> ToolCall {
    ToolCall {
        id: "call-1".to_owned(),
        kind: ToolKind::Shell,
        verb: verb.to_owned(),
        target: target.to_owned(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: None,
        body: ToolBody::Shell { output_lines: vec!["ok".to_owned()], exit_code: Some(0), live: false },
        diff_stat: None,
    }
}

/// X2: an all-addition diff with `lines` rows, shaped like the folds'
/// Write cards (Codex `fileChange` adds, Claude Code Write content).
fn write_call(lines: usize) -> ToolCall {
    let diff = Diff {
        path: "index.html".to_owned(),
        hunks: vec![Hunk {
            header: format!("@@ -0,0 +1,{lines} @@"),
            lines: (1..=lines)
                .map(|n| DiffLine {
                    kind: DiffKind::Add,
                    old_no: None,
                    new_no: Some(n as u32),
                    text: format!("<p>line {n}</p>"),
                })
                .collect(),
        }],
        added: lines as u32,
        removed: 0,
    };
    ToolCall {
        id: "call-write".to_owned(),
        kind: ToolKind::Write,
        verb: "Wrote".to_owned(),
        target: "index.html".to_owned(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: None,
        body: ToolBody::Edit { diff },
        diff_stat: None,
    }
}

/// The diff out of a test edit card.
fn edit_diff(call: &ToolCall) -> Diff {
    match &call.body {
        ToolBody::Edit { diff } => diff.clone(),
        _ => panic!("test helper builds an edit card"),
    }
}

/// X2: the owner's 233-line HTML write starts closed — the wall of
/// numbered HTML that prompted this task.
#[test]
fn a_233_line_write_starts_closed() {
    assert!(!default_open(&write_call(233)));
}

/// X2: a 5-line edit keeps today's open default, and so does the
/// boundary itself — only *more than* 12 changed lines folds.
#[test]
fn small_edits_start_open() {
    let mut edit = write_call(5);
    edit.kind = ToolKind::Edit;
    edit.verb = "Edited".to_owned();
    assert!(default_open(&edit));
    assert!(default_open(&write_call(12)));
    assert!(!default_open(&write_call(13)));
}

/// X2: context rows are not changes — a big context with a small edit
/// still starts open.
#[test]
fn context_rows_do_not_fold_a_card() {
    let mut call = write_call(5);
    if let ToolBody::Edit { diff } = &mut call.body {
        for line in &mut diff.hunks[0].lines {
            line.kind = DiffKind::Context;
        }
    }
    assert!(default_open(&call));
}

/// X2: non-edit cards always keep the open default.
#[test]
fn shell_cards_start_open() {
    assert!(default_open(&shell_call("Ran", "npm test")));
}

/// 11.7: an edit a sub-agent made is the session's, and the cache
/// key moves when the sub-agent makes another.
#[test]
fn session_edits_descend_into_sub_agents() {
    let edit = |target: &str| Block::ToolCall {
        id: format!("e-{target}"),
        kind: ToolKind::Edit,
        verb: "Edited".to_owned(),
        target: target.to_owned(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: None,
        body: ToolBody::None,
        diff_stat: None,
    };
    let agent = |files: &[&str]| Block::ToolCall {
        id: "c-agent".to_owned(),
        kind: ToolKind::SubAgent,
        verb: "Ran agent".to_owned(),
        target: "a task".to_owned(),
        status: aui_protocol::ToolStatus::Running,
        duration_ms: None,
        body: ToolBody::SubAgent { turns: vec![assistant(files.iter().map(|f| edit(f)).collect(), 0)] },
        diff_stat: None,
    };
    let one = vec![assistant(vec![edit("a.rs"), agent(&["src/b.rs"]), edit("c.rs")], 0)];
    assert_eq!(session_edited_paths(&one), vec!["a.rs", "src/b.rs", "c.rs"]);
    let two = vec![assistant(vec![edit("a.rs"), agent(&["src/b.rs", "src/d.rs"]), edit("c.rs")], 0)];
    assert_ne!(edited_paths_cache_key(&one), edited_paths_cache_key(&two));
}

/// A turn of reads and edits names its files; a command, a patch
/// of several files or an agent with no calls of its own may have touched
/// any.
#[test]
fn a_turn_that_only_reads_and_edits_names_its_files() {
    let call = |kind: ToolKind, target: &str, files: u64, body: ToolBody| Block::ToolCall {
        id: target.to_owned(),
        kind,
        verb: String::new(),
        target: target.to_owned(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: None,
        body,
        diff_stat: Some(aui::protocol::DiffStat { added: 1, removed: 0, files }),
    };
    let edit = |target: &str, files| call(ToolKind::Edit, target, files, ToolBody::None);
    let named = |blocks: Vec<Block>| turn_calls(&[assistant(blocks, 0)]).into_values().next().expect("one turn");
    let read = call(ToolKind::Read, "b.rs", 0, ToolBody::None);
    assert_eq!(named(vec![read.clone(), edit("a.rs", 1)]), Some(vec!["a.rs".to_owned()]));
    assert_eq!(named(vec![read]), Some(Vec::new()));
    assert_eq!(named(vec![edit("a.rs", 2)]), None);
    assert_eq!(named(vec![edit("a.rs", 1), call(ToolKind::Shell, "make", 0, ToolBody::None)]), None);
    let agent = |turns| call(ToolKind::SubAgent, "look", 0, ToolBody::SubAgent { turns });
    assert_eq!(named(vec![agent(Vec::new())]), None);
    assert_eq!(named(vec![agent(vec![assistant(vec![edit("c.rs", 1)], 0)])]), Some(vec!["c.rs".to_owned()]));
    assert_eq!(named(vec![call(ToolKind::Mcp { server: "x".into(), tool: "y".into() }, "y", 0, ToolBody::None)]), None);
}

/// B8b: the session's edited files in edit order — two Edit blocks plus
/// a grouped edit, with reads, shell calls and blanks filtered out and
/// repeats keeping their first position.
#[test]
fn session_edits_list_edited_files_in_edit_order() {
    fn edit_call(target: &str) -> ToolCall {
        let mut call = write_call(3);
        call.kind = ToolKind::Edit;
        call.verb = "Edited".to_owned();
        call.target = target.to_owned();
        call
    }
    let mut read = write_call(3);
    read.kind = ToolKind::Read;
    read.target = "notes.md".to_owned();
    let mut blank = write_call(3);
    blank.kind = ToolKind::Edit;
    blank.target = "   ".to_owned();
    let repeat = edit_call("src/b.rs");
    let turns = vec![
        assistant(
            vec![
                Block::ToolCall {
                    id: "c-read".to_owned(),
                    kind: read.kind.clone(),
                    verb: read.verb.clone(),
                    target: read.target.clone(),
                    status: aui_protocol::ToolStatus::Success,
                    duration_ms: None,
                    body: ToolBody::None,
                    diff_stat: None,
                },
                Block::ToolCall {
                    id: "c-1".to_owned(),
                    kind: ToolKind::Edit,
                    verb: "Edited".to_owned(),
                    target: "src/b.rs".to_owned(),
                    status: aui_protocol::ToolStatus::Success,
                    duration_ms: None,
                    body: ToolBody::None,
                    diff_stat: None,
                },
            ],
            0,
        ),
        assistant(
            vec![
                Block::ToolGroup {
                    calls: vec![edit_call("src/a.rs"), shell_call("Ran", "cargo test")],
                    summary: "edited".to_owned(),
                    state: ActivityState::Done,
                },
                Block::ToolCall {
                    id: "c-blank".to_owned(),
                    kind: ToolKind::Edit,
                    verb: "Edited".to_owned(),
                    target: "   ".to_owned(),
                    status: aui_protocol::ToolStatus::Success,
                    duration_ms: None,
                    body: ToolBody::None,
                    diff_stat: None,
                },
                Block::ToolCall {
                    id: "c-repeat".to_owned(),
                    kind: repeat.kind.clone(),
                    verb: repeat.verb.clone(),
                    target: repeat.target.clone(),
                    status: aui_protocol::ToolStatus::Success,
                    duration_ms: None,
                    body: ToolBody::None,
                    diff_stat: None,
                },
            ],
            0,
        ),
    ];
    assert_eq!(session_edited_paths(&turns), vec!["src/b.rs".to_owned(), "src/a.rs".to_owned()]);
    assert!(session_edited_paths(&[]).is_empty());
}

#[test]
fn the_edits_cache_key_is_turns_then_last_blocks() {
    // B8c: the Changes pane caches the edit list on (turn count, last
    // turn's block count) — O(1), no block scan.
    assert_eq!(edited_paths_cache_key(&[]), (0, 0));
    let one = vec![assistant(vec![text_block()], 0)];
    assert_eq!(edited_paths_cache_key(&one), (1, 1));
    let two = vec![assistant(vec![text_block()], 0), assistant(vec![text_block(), text_block()], 0)];
    assert_eq!(edited_paths_cache_key(&two), (2, 2));
    // A user turn last carries no blocks.
    let user = Turn::User {
        id: "u-1".to_owned(),
        text: "hi".to_owned(),
        attachments: Vec::new(),
        mentions: Vec::new(),
        timestamp: None,
    };
    let mixed = vec![assistant(vec![text_block(), text_block(), text_block()], 0), user];
    assert_eq!(edited_paths_cache_key(&mixed), (2, 0));
}

/// X2: an opened big diff draws the first 40 rows of the first hunk
/// plus a final `… N more lines` row counting its dropped rows.
#[test]
fn opened_big_diffs_show_forty_rows_and_a_count() {
    let shown = display_diff(&edit_diff(&write_call(233)), DIFF_DISPLAY_CAP);
    assert_eq!(shown.hunks.len(), 1);
    assert_eq!(shown.hunks[0].lines.len(), DIFF_DISPLAY_CAP + 1);
    assert_eq!(shown.hunks[0].lines[DIFF_DISPLAY_CAP].text, "… 193 more lines");
    // The chip counts still describe the whole change.
    assert_eq!((shown.added, shown.removed), (233, 0));
}

/// X2 review: every hunk after the first survives — a small edit in
/// two places keeps both, and a long first hunk is cut without taking
/// the later ones with it.
#[test]
fn later_hunks_are_never_dropped() {
    let mut two = edit_diff(&write_call(3));
    let mut second = two.hunks[0].clone();
    second.header = "@@ -20,0 +20,3 @@".to_owned();
    two.hunks.push(second.clone());
    assert_eq!(display_diff(&two, DIFF_DISPLAY_CAP), two);

    let mut long = edit_diff(&write_call(100));
    long.hunks.push(second);
    let shown = display_diff(&long, DIFF_DISPLAY_CAP);
    assert_eq!(shown.hunks.len(), 2);
    assert_eq!(shown.hunks[0].lines[DIFF_DISPLAY_CAP].text, "… 60 more lines");
    assert_eq!(shown.hunks[1].lines.len(), 3);
}

/// X2: short diffs pass through untouched — no count row appended.
#[test]
fn short_diffs_pass_through_unchanged() {
    let diff = edit_diff(&write_call(5));
    assert_eq!(display_diff(&diff, DIFF_DISPLAY_CAP), diff);
}

/// X2: a heredoc command's header is its first line only — the whole
/// script is no longer the card's title.
#[test]
fn a_heredoc_header_is_its_first_line_only() {
    let command = "cat > /tmp/x.html <<'EOF'\n<html>\n<body>\nEOF";
    assert_eq!(
        display_target(&shell_call("Ran", command), "/ws", "/home/u"),
        "cat > /tmp/x.html <<'EOF'"
    );
}

/// Lines that are commands of their own are all named.
#[test]
fn a_header_names_every_command_of_several_lines() {
    let shown = |command: &str| display_target(&shell_call("Ran", command), "/ws", "/home/u");
    assert_eq!(shown("ls -la\nnpm run build\ncurl -sS http://localhost/"), "ls -la; npm run build; curl -sS http://localhost/");
    assert_eq!(shown("cd app\npython3 -c 'import os\nprint(1)'"), "cd app; python3 -c 'import os");
    assert_eq!(shown("npm test \\\n  --watch"), "npm test \\");
}

/// X2: a long first line caps at ~160 chars with `…`.
#[test]
fn long_commands_cap_with_an_ellipsis() {
    let command = "x".repeat(200);
    let shown = display_target(&shell_call("Ran", &command), "/ws", "/home/u");
    assert_eq!(shown.chars().count(), COMMAND_TARGET_CHARS + 1);
    assert!(shown.ends_with('…'));
}

/// X2: a short single-line command shows whole, and relative
/// non-shell targets are never touched.
#[test]
fn short_commands_and_non_shell_targets_show_whole() {
    assert_eq!(display_target(&shell_call("Ran", "npm test"), "/ws", "/home/u"), "npm test");
    let write = write_call(5);
    assert_eq!(display_target(&write, "/ws", "/home/u"), "index.html");
}

/// Z6b: an absolute path inside the workspace reads relative to it.
#[test]
fn inside_the_workspace_reads_relative() {
    assert_eq!(
        display_path("/ws/crates/baaz/src/app.rs", "/ws", "/home/u"),
        "crates/baaz/src/app.rs"
    );
}

/// Z6b: an absolute path outside the workspace stays absolute, with
/// `$HOME` abbreviated to `~`.
#[test]
fn outside_the_workspace_stays_absolute_with_home_abbreviated() {
    assert_eq!(display_path("/home/u/other/file.rs", "/ws", "/home/u"), "~/other/file.rs");
    assert_eq!(display_path("/etc/passwd", "/ws", "/home/u"), "/etc/passwd");
    assert_eq!(display_path("/home/u", "/ws", "/home/u"), "~");
}

/// Z6b: the workspace root itself has no relative remainder, and a
/// sibling directory sharing a string prefix is outside.
#[test]
fn the_root_itself_and_a_shared_prefix_sibling_stay_absolute() {
    assert_eq!(display_path("/a/harness", "/a/harness", "/home/u"), "/a/harness");
    assert_eq!(
        display_path("/a/harness-int/x.rs", "/a/harness", "/home/u"),
        "/a/harness-int/x.rs"
    );
}

/// Z6b: file cards show the shortened path while the block keeps the
/// full target for reveals.
#[test]
fn file_card_headers_shorten_but_keep_the_full_target() {
    let mut read = shell_call("Read", "/ws/src/main.rs");
    read.kind = ToolKind::Read;
    assert_eq!(display_target(&read, "/ws", "/home/u"), "src/main.rs");
    assert_eq!(read.target, "/ws/src/main.rs");
    let mut read = shell_call("Read", "/home/u/notes/todo.md");
    read.kind = ToolKind::Read;
    assert_eq!(display_target(&read, "/ws", "/home/u"), "~/notes/todo.md");
}

/// W7b, provider-free since the pending question says
/// what is asked and fits the tool, the same on every provider; a tool
/// the table does not name asks by its body kind. Drop a verb arm and
/// its line here names the fallback instead.
#[test]
fn approval_titles_say_what_is_asked_and_fit_the_tool() {
    use aui_protocol::ApprovalBodyKind as K;
    assert_eq!(approval_title(K::Command, "Bash"), "Run this command?");
    assert_eq!(approval_title(K::Command, "bash"), "Run this command?", "Muse's tool names ask the same");
    assert_eq!(approval_title(K::FileWrite, "Write"), "Write this file?");
    assert_eq!(approval_title(K::FileWrite, "write_file"), "Write this file?");
    assert_eq!(approval_title(K::FileWrite, "Edit"), "Edit this file?");
    assert_eq!(approval_title(K::FileWrite, "MultiEdit"), "Edit this file?");
    assert_eq!(approval_title(K::Other, "WebFetch"), "Fetch this URL?");
    assert_eq!(approval_title(K::Other, "WebSearch"), "Search the web?");
    assert_eq!(approval_title(K::Other, "Permissions"), "Change permissions?");
    assert_eq!(approval_title(K::Other, "mcp__docs__find_page"), "Use find page from docs?");
    assert_eq!(approval_title(K::Other, "baaz/browser_act"), "Click or type on a web page?");
    assert_eq!(approval_subtitle(K::Other, "mcp__baaz__task_land", "/ws/acme"), "The agent wants to bring in an agent's work in acme");
    assert_eq!(approval_title(K::Command, "mcp__baaz__terminal_run"), "Run this command in the terminal?");
    assert_eq!(approval_title(K::Command, "terminal_run"), "Run this command in the terminal?");
    assert_eq!(approval_title(K::Command, "baaz__terminal_run"), "Run this command?");
    assert_eq!(approval_title(K::Command, "mcp__other__terminal_run"), "Run this command?");
    assert_eq!(approval_title(K::Other, "session_send"), "Message another session?");
    let titles = HashMap::from([("s-2".to_owned(), "Tide times".to_owned())]);
    let shown = |tool: &str, command: &str, state: aui_protocol::ApprovalState| approval_shown(tool, command, &state, &titles);
    let send = "baaz \u{b7} session_send\nsession: s-2\ntext: hello";
    assert_eq!(shown("baaz/session_send", send, aui_protocol::ApprovalState::Pending), "session: Tide times\ntext: hello");
    assert_eq!(shown("baaz/session_send", send, aui_protocol::ApprovalState::Denied), "message another session \u{b7} Tide times");
    let watch = "baaz \u{b7} session_watch\nsessions: [\"s-2\",\"s-9\"]\nnotify: true";
    assert_eq!(shown("baaz/session_watch", watch, aui_protocol::ApprovalState::Pending), "sessions: Tide times, s-9\nnotify: true");
    assert_eq!(shown("Bash", "ls -l", aui_protocol::ApprovalState::Denied), "ls -l");
    assert_eq!(shown("mcp__docs__find", "docs \u{b7} find\nq: x", aui_protocol::ApprovalState::Pending), "docs \u{b7} find\nq: x");
    assert_eq!(approval_subtitle(K::Other, "session_send", "/ws/acme"), "The agent wants to message another session");
    for id in crate::providers::ProviderId::all() {
        assert!(!approval_title(K::Command, "Bash").contains(id.label()), "no provider asks by name");
        assert!(!approval_subtitle(K::Command, "Bash", "/ws/acme").contains(id.label()));
    }
    assert_eq!(approval_subtitle(K::Command, "Bash", "/ws/acme"), "The agent wants to run a shell command in acme");
    assert_eq!(approval_subtitle(K::Other, "mcp__baaz__tool_search", "/ws/acme"), "The agent wants to use one of Baaz's tools in acme");
}

/// D51: a terminal card is a shell card with the terminal verb — only
/// it gets "Open terminal" and the mirror. Its tab parses off the
/// target's strict `· t<digits>` suffix; anything else is no tab
/// rather than a wrong one.
#[test]
fn terminal_cards_are_detected_and_their_tabs_parsed() {
    use aui_protocol::{ToolBody, ToolStatus};
    let shell = |verb: &str, target: &str| ToolCall {
        id: "i-1".into(),
        kind: ToolKind::Shell,
        verb: verb.into(),
        target: target.into(),
        status: ToolStatus::Success,
        duration_ms: None,
        body: ToolBody::Shell { output_lines: Vec::new(), exit_code: Some(0), live: false },
        diff_stat: None,
    };
    let ran = shell(TERMINAL_RAN_VERB, "echo hi · t1");
    assert!(is_terminal_card(&ran));
    assert_eq!(terminal_tab_id(&ran.target), Some("t1".to_owned()));
    assert_eq!(terminal_command(&ran.target), "echo hi");
    let running = shell(TERMINAL_RUNNING_VERB, "sleep 30");
    assert!(is_terminal_card(&running));
    assert_eq!(terminal_tab_id(&running.target), None, "no tab yet");
    assert_eq!(terminal_command(&running.target), "sleep 30");
    // A command that merely ends in something tab-like is not a tab:
    // the suffix must be exactly `· t<digits>`.
    let tricky = shell(TERMINAL_RAN_VERB, "echo · t1x");
    assert_eq!(terminal_tab_id(&tricky.target), None);
    assert_eq!(terminal_command(&tricky.target), "echo · t1x");
    let plain = shell("Ran", "echo hi · t1");
    assert!(!is_terminal_card(&plain), "an ordinary shell card is not a terminal card");
    let read = ToolCall { kind: ToolKind::Read, ..shell(TERMINAL_RAN_VERB, "x") };
    assert!(!is_terminal_card(&read), "the verb alone never marks the card");
}

fn quiet_folds() -> Folds {
    Folds {
        terminal_asks: Default::default(),
        branchable: false,
        first_message: None,
        branches: Rc::new(HashMap::new()),
        branches_share_folder: false,
        toggled: Rc::new(HashSet::new()),
        toggle: Rc::new(|_: String, _: &mut Window, _: &mut App| {}),
        plan: None,
        cards: None,
        titles: Rc::new(HashMap::new()),
        full_output: Rc::new(HashMap::new()),
        show_full_output: None,
        open_output: None,
        at_rest: true,
        now_ms: 0,
        copied: Rc::new(HashSet::new()),
        link: None,
        assistant_action: None,
        user_action: None,
        span_held: Rc::new(HashMap::new()),
        span_event: None,
        tool_group: None,
        terminal_mirror: Rc::new(HashMap::new()),
        terminal_live: false,
        skill_scopes: Rc::new(HashMap::new()),
        open_skill: None,
        handoff: None,
        handoff_back: None,
        open_source: None,
        workspace_root: "/ws".to_owned(),
        fold_finished_turns: true,
        open_turn_diff: None,
        sent: Rc::new(HashMap::new()),
        open_attachment: None,
        scroll_to_turn: None,
        span_flash: None,
        tool_starts: Rc::new(HashMap::new()),
        undo_turn: None,
        undone: Rc::new(HashMap::new()),
        find_marks: Rc::new(HashMap::new()),
    }
}

/// docs/90 5.4: a message the person did not write draws as
/// one row naming its sender — its first line, a link to the sending
/// session once opened — with no Edit and no Branch; the person's own
/// words keep their bubble and its actions.
#[gpui::test]
fn a_message_the_person_did_not_write_draws_as_one_row_without_edit_or_branch(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let folds = |open: Option<&str>| {
        let mut folds = quiet_folds();
        folds.branchable = true;
        folds.user_action = Some(Rc::new(|_: String, _: String, _: UserTurnAction, _: &mut Window, _: &mut App| {}));
        folds.handoff = Some(HandoffCards { open: Rc::new(|_: String, _: &mut Window, _: &mut App| {}), cancel: Rc::new(|_: String, _: &mut Window, _: &mut App| {}) });
        folds.toggled = Rc::new(open.map(|key| HashSet::from([key.to_owned()])).unwrap_or_default());
        folds
    };
    let user = |id: &str, text: String| Turn::User { id: id.into(), text, attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
    struct RowProbe {
        turn: Turn,
        folds: Folds,
    }
    impl gpui::Render for RowProbe {
        fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            v_flex().w(px(720.)).child(turn_row(&self.turn, 0, true, &self.folds, window, cx))
        }
    }
    let mut draw = |turn: Turn, open: Option<&'static str>| -> Vec<String> {
        aui::data::arm_ax_probe(true);
        let probe = RowProbe { turn, folds: folds(open) };
        vc.draw(gpui::point(px(0.), px(0.)), gpui::size(px(720.), px(400.)), move |_, cx| cx.new(|_| probe).into_any_element());
        vc.run_until_parked();
        let labels = aui::data::take_ax_labels();
        aui::data::arm_ax_probe(false);
        labels
    };
    let mine = |labels: &[String]| labels.iter().any(|l| l == "Edit and resend from here") && labels.iter().any(|l| l == "Branch from here");
    let person = draw(user("u-0", "Build habit packs".into()), None);
    assert!(mine(&person), "the person's bubble keeps Edit and Branch: {person:?}");
    for (text, who) in [
        (baaz_core::origin::from_lead("s-lead", "Also make sure packs import from a URL.\nKeep JSON."), "From your lead"),
        (baaz_core::origin::from_baaz("Baaz checked your work and it is not done yet"), "From Baaz"),
        (baaz_core::origin::from_session("Deploy", "s-deploy", "The go-ahead arrived."), "Message from Deploy"),
    ] {
        let labels = draw(user("u-1", text.clone()), None);
        assert!(!labels.iter().any(|l| l == "Edit and resend from here" || l == "Branch from here" || l == "Copy message"), "{who}: no bubble actions: {labels:?}");
        let first = baaz_core::origin::first_line(baaz_core::origin::words(&text));
        assert!(labels.contains(&format!("{who}: {first}. Show the whole message.")), "{who}: one row naming its sender: {labels:?}");
    }
    // Opened, the row links to the session that sent it.
    let opened = draw(user("u-1", baaz_core::origin::from_lead("s-lead", "Also URLs.")), Some("u-1:origin"));
    assert!(opened.iter().any(|l| l == "Open your lead"), "{opened:?}");
    let baaz = draw(user("u-1", baaz_core::origin::from_baaz("You have been quiet.")), Some("u-1:origin"));
    assert!(!baaz.iter().any(|l| l.starts_with("Open ")), "Baaz is no session to open: {baaz:?}");
}

/// docs/90 10.2: a Page note sent with words typed in the
/// composer draws both on its card — the batch, then the words; a batch
/// sent alone draws no words row.
#[gpui::test]
fn a_pinned_note_sent_with_composer_text_shows_both_on_its_card(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let batch = crate::sent::SentAnnotations {
        screenshot: None,
        size: (800.0, 600.0),
        address: "localhost/index.html".into(),
        notes: vec![crate::sent::SentNote { index: 1, at: (10.0, 10.0), selector: "svg".into(), note: "wider".into() }],
    };
    let block = "Browser annotations — file:///tmp/index.html\n1. svg — wider";
    struct RowProbe {
        turn: Turn,
        folds: Folds,
    }
    impl gpui::Render for RowProbe {
        fn render(&mut self, window: &mut Window, cx: &mut gpui::Context<Self>) -> impl IntoElement {
            v_flex().w(px(720.)).child(turn_row(&self.turn, 0, true, &self.folds, window, cx))
        }
    }
    let mut draw = |text: String| -> (bool, bool) {
        let mut folds = quiet_folds();
        let item = crate::sent::SentItem { text: text.clone(), annotations: Some(batch.clone()), turn_id: "u-0".into(), ..Default::default() };
        folds.sent = Rc::new(HashMap::from([("u-0".to_owned(), item)]));
        let turn = Turn::User { id: "u-0".into(), text, attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
        let probe = RowProbe { turn, folds };
        vc.draw(gpui::point(px(0.), px(0.)), gpui::size(px(720.), px(600.)), move |_, cx| cx.new(|_| probe).into_any_element());
        vc.run_until_parked();
        (vc.debug_bounds("user-annotation-batch").is_some(), vc.debug_bounds("user-annotation-words").is_some())
    };
    assert_eq!(draw(format!("{block}\n\nAlso raise the footer's contrast.")), (true, true), "the batch and the person's words");
    assert_eq!(draw(format!("{block} And the footer.")), (true, true), "words typed at the note's end (F-228)");
    assert_eq!(draw(block.to_owned()), (true, false), "a batch alone draws no words row");
}

fn thinking_id() -> ElementId {
    ElementId::from(SharedString::from("thought"))
}

#[test]
fn skill_loads_are_named_but_other_reads_are_not() {
    use aui_protocol::{ToolBody, ToolStatus};
    let load = ToolCall {
        id: "i-1".into(),
        kind: ToolKind::Read,
        verb: "Loaded skill".into(),
        target: "bundled:plan".into(),
        status: ToolStatus::Success,
        duration_ms: None,
        body: ToolBody::None,
        diff_stat: None,
    };
    assert_eq!(skill_load_name(&load), Some("bundled:plan"));
    let read = ToolCall { verb: "Read".into(), target: "notes.md".into(), ..load.clone() };
    assert_eq!(skill_load_name(&read), None);
    let blank = ToolCall { target: "  ".into(), ..load.clone() };
    assert_eq!(skill_load_name(&blank), None);
}

/// W7b: a trace with no text earns no card — redacted (signature-only)
/// thinking must never become an empty "Thought for 0.0 s" shell. A
/// real trace still cards. Unwire the guard and the empty lines card.
#[test]
fn empty_thinking_earns_no_card() {
    let folds = quiet_folds();
    assert!(
        thinking_card(thinking_id(), "t:0", "", 0, None, ThinkingState::Done, &folds).is_none(),
        "empty text cards nothing"
    );
    assert!(
        thinking_card(thinking_id(), "t:0", "   \n  ", 0, None, ThinkingState::Done, &folds)
            .is_none(),
        "whitespace-only text cards nothing"
    );
    assert!(
        thinking_card(thinking_id(), "t:0", "hmm", 0, None, ThinkingState::Done, &folds).is_some(),
        "a real trace still cards"
    );
}

/// B12: a read call, a search call, a shell call and a write, shaped
/// like the three lanes' folds mint them.
fn read_call(target: &str) -> Block {
    Block::ToolCall {
        id: format!("read:{target}"),
        kind: ToolKind::Read,
        verb: "Read".to_owned(),
        target: target.to_owned(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: Some(120),
        body: ToolBody::Read { lines: 42, output_lines: Vec::new() },
        diff_stat: None,
    }
}

/// docs/90 6.8: the tool-start map is shared with each frame's `Folds`,
/// so a refresh that finds no new or gone call must not write it (a
/// write copies the whole map while a frame holds it — the per-frame
/// copy that grew with the session). A new call is stamped once; a
/// call that left the transcript is dropped by the full refresh.
#[test]
fn tool_starts_are_written_only_when_a_call_is_new_or_gone() {
    let turn = |calls: &[&str]| {
        Rc::new(Turn::Assistant {
            id: "turn-starts".to_owned(),
            blocks: calls.iter().map(|target| read_call(target)).collect(),
            meta: TurnMeta::default(),
            timestamp: None,
        })
    };
    let mut starts = Rc::new(HashMap::new());
    note_tool_starts(&[turn(&["a.rs"])], &mut starts, 10);
    assert_eq!(starts.get("read:a.rs"), Some(&10));
    let frame = Rc::clone(&starts);
    note_tool_starts(&[turn(&["a.rs"])], &mut starts, 20);
    refresh_tool_starts(&[turn(&["a.rs"])], &mut starts, 20);
    assert!(Rc::ptr_eq(&frame, &starts), "nothing new or gone: the frame's map is not copied");
    note_tool_starts(&[turn(&["a.rs", "b.rs"])], &mut starts, 30);
    assert!(!Rc::ptr_eq(&frame, &starts), "a new call is written");
    assert_eq!((starts.get("read:a.rs"), starts.get("read:b.rs")), (Some(&10), Some(&30)), "first seen, kept");
    assert_eq!(frame.len(), 1, "the frame's snapshot is untouched");
    refresh_tool_starts(&[turn(&["b.rs"])], &mut starts, 40);
    assert_eq!(starts.keys().collect::<Vec<_>>(), vec!["read:b.rs"], "a gone call is dropped");
}

fn search_call(target: &str) -> Block {
    Block::ToolCall {
        id: format!("search:{target}"),
        kind: ToolKind::Search,
        verb: "Searched".to_owned(),
        target: target.to_owned(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: Some(80),
        body: ToolBody::Search { hits: Vec::new() },
        diff_stat: None,
    }
}

fn failed_call() -> Block {
    let mut call = shell_call("Ran", "exit 1");
    call.status = aui_protocol::ToolStatus::Error;
    Block::tool_call(call)
}

/// A failure closes when the agent goes on in words, and a call
/// after those words does not open it again.
#[test]
fn a_failed_card_closes_once() {
    let words = || Block::Text { text: "Trying the other way.".to_owned(), streaming: false };
    let blank = Block::Text { text: " ".to_owned(), streaming: true };
    assert!(!words_follow(&[words(), failed_call()], 1));
    assert!(!words_follow(&[failed_call(), failed_call(), blank], 0));
    assert!(words_follow(&[failed_call(), words()], 0));
    assert!(words_follow(&[failed_call(), words(), read_call("a.rs")], 0));
}

fn mixed_turn() -> Turn {
    Turn::Assistant {
        id: "turn-fold".to_owned(),
        blocks: vec![
            Block::Text { text: "Let me check the layout.".to_owned(), streaming: false },
            read_call("crates/baaz/src/app.rs"),
            search_call("fold_finished_turns"),
            Block::tool_call(shell_call("Ran", "cargo test")),
            Block::ToolCall {
                id: "call-write".to_owned(),
                kind: ToolKind::Write,
                verb: "Wrote".to_owned(),
                target: "index.html".to_owned(),
                status: aui_protocol::ToolStatus::Success,
                duration_ms: Some(40),
                body: ToolBody::Edit { diff: edit_diff(&write_call(5)) },
                diff_stat: Some(aui_protocol::DiffStat { added: 5, removed: 0, files: 1 }),
            },
            thinking_block(),
            Block::Text { text: "Done — folded rows are quiet.".to_owned(), streaming: false },
        ],
        meta: TurnMeta {
            model: "m".to_owned(),
            duration_ms: 134_000,
            tokens_in: 0,
            tokens_out: 0,
            reasoning_tokens: 0,
            cost_usd: 0.0,
            ..TurnMeta::default()
        },
        timestamp: None,
    }
}

fn empty_toggled() -> HashSet<String> {
    HashSet::new()
}

/// B12: a mixed turn folds to one header row plus the final answer:
/// tool cards, thinking and interim prose hide; the summary counts
/// the work and the chip carries the diff.
#[test]
fn fold_row_counts_and_summary_for_a_mixed_turn() {
    let turn = mixed_turn();
    let plan = fold_plan(&turn).expect("a turn with tool activity folds");
    assert_eq!((plan.reads, plan.edits, plan.commands), (1, 1, 1));
    assert_eq!(plan.elapsed_ms, 134_000);
    assert_eq!((plan.diff_added, plan.diff_removed), (5, 0));
    // Interim prose (0), four tool cards (1-4), thinking (5) fold;
    // the final answer (6) stays out.
    assert_eq!(plan.folded, vec![0, 1, 2, 3, 4, 5]);
    assert!(plan.visible.is_empty());
    assert_eq!(plan.answer, Some(6));
    // Closed: header + answer. Open: header + all seven blocks.
    assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 2);
    let mut open = HashSet::new();
    open.insert(fold_key("turn-fold"));
    assert_eq!(turn_mapped_rows(&turn, true, &open, true), 8);
    // Off: every block keeps its row.
    assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), false), 7);
}

/// A-041: Claude Code writes its accepted plan to a file in its own home,
/// outside the session's folder; the fold row counted it ("edited 2").
/// Only files in the session's folder count, and only their lines.
#[test]
fn the_fold_counts_only_edits_in_the_sessions_folder() {
    let write = |id: &str, target: &str, added: u64| Block::ToolCall {
        id: id.to_owned(),
        kind: ToolKind::Write,
        verb: "Wrote".to_owned(),
        target: target.to_owned(),
        status: ToolStatus::Success,
        duration_ms: Some(4),
        body: ToolBody::None,
        diff_stat: Some(aui_protocol::DiffStat { added, removed: 0, files: 1 }),
    };
    let Turn::Assistant { id, mut blocks, meta, timestamp } = mixed_turn() else { unreachable!() };
    let answer = blocks.pop().expect("the answer");
    blocks.push(write("plan", "/Users/me/state/claude-home/plans/plan-adding-a-sub.md", 9));
    blocks.push(write("inside", "/ws/src/lib.rs", 3));
    blocks.push(write("neighbour", "/ws-other/notes.md", 2));
    blocks.push(answer);
    let turn = Turn::Assistant { id, blocks, meta, timestamp };
    let plan = fold_plan(&turn).expect("folds");
    assert_eq!(plan.work_in("/ws"), (2, 8, 0), "index.html (+5) and /ws/src/lib.rs (+3); the plan file and a sibling folder do not count");
    assert_eq!(plan.work_in("/ws/"), (2, 8, 0), "a trailing slash on the folder changes nothing");
    assert_eq!(plan.work_in(""), (plan.edits, plan.diff_added, plan.diff_removed), "no folder known: everything counts");
}

/// docs/90 the person's own `!` line shows what it printed, alone
/// or beside the agent's work, and is not counted as the agent's.
#[test]
fn a_persons_shell_line_never_folds() {
    let line = || Block::ToolCall {
        id: "baaz-shell-1".to_owned(),
        kind: ToolKind::Shell,
        verb: "$".to_owned(),
        target: "ls".to_owned(),
        status: ToolStatus::Success,
        duration_ms: Some(8),
        body: ToolBody::Shell { output_lines: vec!["brief.md".into()], exit_code: Some(0), live: false },
        diff_stat: None,
    };
    let turn = |blocks| Turn::Assistant { id: "turn-line".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None };
    assert!(fold_plan(&turn(vec![line()])).is_none(), "no fold row over the person's own line");
    let plan = fold_plan(&turn(vec![read_call("a.rs"), line()])).expect("the agent's read folds");
    assert_eq!((plan.folded, plan.visible, plan.commands), (vec![0], vec![1], 0));
}

/// B12: the final answer is outside the fold: the closed mapping
/// addresses the header then the answer block, in that order.
#[test]
fn final_answer_stays_outside_the_fold() {
    let turn = mixed_turn();
    let toggled = empty_toggled();
    assert!(matches!(turn_slot_at(&turn, true, &toggled, true, 0), Some(TurnSlot::FoldHeader)));
    assert!(matches!(
        turn_slot_at(&turn, true, &toggled, true, 1),
        Some(TurnSlot::Block(6))
    ));
}

/// B12: kept-visible kinds stay out of the fold: a failed call, a
/// denied approval, an answered question, a todo list and a marker.
#[test]
fn kept_visible_kinds_stay_visible() {
    assert!(!approval_folds(&ApprovalState::Denied));
    assert!(!approval_folds(&ApprovalState::Pending));
    assert!(approval_folds(&ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 9 }));
    let turn = Turn::Assistant {
        id: "turn-kept".to_owned(),
        blocks: vec![
            read_call("a.rs"),
            failed_call(),
            Block::Question {
                id: "q".to_owned(),
                header: String::new(),
                prompt: "Which?".to_owned(),
                subtitle: String::new(),
                options: Vec::new(),
                multi: false,
                allow_other: false,
                answer: Some(Answer { selected: vec![], other: None }),
                timeout_ms: None,
            },
            Block::Todo {
                items: vec![aui_protocol::TodoItem {
                    label: "x".to_owned(),
                    state: aui_protocol::TodoState::Done,
                    elapsed_ms: None,
                }],
            },
            Block::Marker { kind: MarkerKind::ContextCompacted, text: "compacted".to_owned() },
            Block::Text { text: "answer".to_owned(), streaming: false },
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.folded, vec![0]);
    assert_eq!(plan.visible, vec![1, 2, 3, 4]);
    assert_eq!(plan.answer, Some(5));
    assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 6);
}

/// docs/90 6.5: Claude's own Write of a note in the project's
/// shared memory folder is a memory outcome, kept out of the fold like
/// memory_save's row; a Write anywhere else folds.
#[test]
fn a_native_memory_write_stays_out_of_the_fold() {
    let write = |target: &str| Block::ToolCall {
        id: format!("write:{target}"),
        kind: ToolKind::Write,
        verb: "Write".to_owned(),
        target: target.to_owned(),
        status: aui_protocol::ToolStatus::Success,
        duration_ms: Some(12),
        body: ToolBody::None,
        diff_stat: None,
    };
    let turn = Turn::Assistant {
        id: "turn-memory".to_owned(),
        blocks: vec![
            read_call("a.rs"),
            write("/Users/x/.claude/projects/-Users-x-notes/memory/writing-conventions.md"),
            write("/Users/x/notes/docs/writing-conventions.md"),
            write("/Users/x/.claude/projects/-Users-x-notes/memory/MEMORY.md"),
            Block::Text { text: "Saved.".to_owned(), streaming: false },
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.visible, vec![1], "the note write is the outcome");
    assert_eq!(plan.folded, vec![0, 2, 3], "the index and other files fold");
}

/// docs/90 a subagent that outlives its turn stays in view while
/// it works, and folds away when it is done.
#[test]
fn a_subagent_at_work_stays_out_of_the_fold() {
    let agent = |status| Block::ToolCall {
        id: "agent".to_owned(),
        kind: ToolKind::SubAgent,
        verb: "Delegating".to_owned(),
        target: "Review src".to_owned(),
        status,
        duration_ms: None,
        body: ToolBody::SubAgent { turns: Vec::new() },
        diff_stat: None,
    };
    let turn = |status| assistant(vec![agent(status), Block::Text { text: "Three agents run.".to_owned(), streaming: false }], 0);
    let none = HashSet::new();
    let plan = |status| fold_plan_cached(&turn(status), true, &none).expect("folds");
    assert_eq!(plan(aui_protocol::ToolStatus::Running).visible, vec![0]);
    assert_eq!(plan(aui_protocol::ToolStatus::Success).folded, vec![0]);
}

/// docs/90 a worker's reported answer is read in its chat; one it
/// also wrote out as its message folds with the work.
#[test]
fn a_workers_report_stands_as_its_words() {
    let report = |tool: &str, params: Vec<(String, String)>, status| Block::ToolCall {
        id: "report".to_owned(),
        kind: ToolKind::Mcp { server: "baaz".to_owned(), tool: tool.to_owned() },
        verb: "baaz".to_owned(),
        target: String::new(),
        status,
        duration_ms: None,
        body: ToolBody::Mcp { params, result_json: "{}".to_owned() },
        diff_stat: None,
    };
    let answer = "Start at $99 a month for five seats, then ask ten agencies what they would pay.";
    let direct = || vec![("result".to_owned(), answer.to_owned())];
    let by_name = vec![("call".to_owned(), "report".to_owned()), ("arguments".to_owned(), serde_json::json!({"result": answer}).to_string())];
    let words = |text: &str| Block::Text { text: text.to_owned(), streaming: false };
    let ok = aui_protocol::ToolStatus::Success;
    for call in [report("report", direct(), ok), report("tool_run", by_name, ok)] {
        let blocks = vec![read_call("a.rs"), call, words("Reported.")];
        assert_eq!(shown_report(&blocks, 1).as_deref(), Some(answer));
        let plan = fold_plan(&assistant(blocks, 0)).expect("tool activity folds");
        assert_eq!((plan.visible, plan.folded, plan.answer), (vec![1], vec![0], Some(2)));
    }
    let wrote_it = vec![read_call("a.rs"), report("report", direct(), ok), words(answer)];
    assert_eq!(fold_plan(&assistant(wrote_it, 0)).expect("folds").folded, vec![0, 1]);
    assert_eq!(shown_report(&[report("report", direct(), aui_protocol::ToolStatus::Running)], 0), None, "not while it is sent");
    // 101b item 31: a command that failed on the way to it is work, not how
    // the run ended; one that failed after it is.
    let mut failed = shell_call("Ran", "npm run build");
    failed.status = aui_protocol::ToolStatus::Error;
    let failed = || Block::tool_call(failed.clone());
    let plan = fold_plan(&assistant(vec![failed(), report("report", direct(), ok), failed(), words(answer)], 0)).expect("folds");
    assert_eq!((plan.folded, plan.visible), (vec![0, 1], vec![2]));
    // The same in a group with one that went well.
    let mut lint = shell_call("Ran", "npm run lint");
    lint.status = aui_protocol::ToolStatus::Error;
    let group = || Block::ToolGroup { calls: vec![shell_call("Ran", "ls"), lint.clone()], summary: "Ran 2 commands".into(), state: aui_protocol::ActivityState::Done };
    let plan = fold_plan(&assistant(vec![group(), report("report", direct(), ok), group(), words(answer)], 0)).expect("folds");
    assert_eq!((plan.folded, plan.visible), (vec![0, 1], vec![2]));
    // The same command run again in the same group went well.
    let (mut first, mut again) = (lint.clone(), lint.clone());
    (first.id, again.id, again.status) = ("lint-1".into(), "lint-2".into(), aui_protocol::ToolStatus::Success);
    let group = Block::ToolGroup { calls: vec![first, again], summary: "Ran 2 commands".into(), state: aui_protocol::ActivityState::Done };
    let plan = fold_plan(&assistant(vec![group, words(answer)], 0)).expect("folds");
    assert_eq!(plan.folded, vec![0]);
}

/// B12: a turn with no tool activity gets no fold row — a fold must
/// hide something.
#[test]
fn a_turn_with_no_tool_activity_gets_no_fold() {
    let turn = assistant(vec![text_block(), thinking_block()], 0);
    assert!(fold_plan(&turn).is_none());
    let user = Turn::User {
        id: "u".to_owned(),
        text: "hi".to_owned(),
        attachments: vec![],
        mentions: vec![],
        timestamp: None,
    };
    assert!(fold_plan(&user).is_none());
}

/// B12: a live run of quiet calls collapses to one row naming the
/// current call with "+N earlier"; an edit breaks the run. B12fix: a
/// lone quiet call earns the live row too, and the elapsed shown is
/// the run's own measured time.
#[test]
fn live_run_collapses_to_one_row_with_the_right_verb_target() {
    let turn = Turn::Assistant {
        id: "turn-live".to_owned(),
        blocks: vec![
            read_call("a.rs"),
            read_call("b.rs"),
            search_call("fold"),
            Block::Text { text: "Meanwhile…".to_owned(), streaming: false },
            read_call("c.rs"),
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let runs = live_runs(&turn, 0, &HashMap::new());
    assert_eq!(runs.len(), 2);
    assert_eq!(runs[0].blocks, vec![0, 1, 2]);
    // Q1: every member finished, so the row reads past tense —
    // never a "Searching" spinner for settled work.
    assert_eq!(runs[0].verb, "Searched");
    assert!(!runs[0].running);
    assert_eq!(runs[0].target, "fold");
    assert_eq!(runs[0].earlier, 2);
    // The elapsed is the run's own measured time (120 + 120 + 80),
    // not the turn's age.
    assert_eq!(runs[0].elapsed_ms, 320);
    // The lone trailing read earns its own live row.
    assert_eq!(runs[1].blocks, vec![4]);
    assert_eq!(runs[1].earlier, 0);
    assert_eq!(runs[1].elapsed_ms, 120);
    // Five blocks collapse to run + prose + run: 3 rows.
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 3);
    assert!(matches!(
        turn_slot_at(&turn, false, &empty_toggled(), true, 0),
        Some(TurnSlot::LiveRun(_))
    ));
    assert!(matches!(
        turn_slot_at(&turn, false, &empty_toggled(), true, 2),
        Some(TurnSlot::LiveRun(_))
    ));
    // An edit keeps its own card and never joins a run.
    let mut edit = write_call(3);
    edit.kind = ToolKind::Edit;
    let turn = Turn::Assistant {
        id: "turn-live-edit".to_owned(),
        blocks: vec![read_call("a.rs"), read_call("b.rs"), Block::ToolCall {
            id: "e".to_owned(),
            kind: ToolKind::Edit,
            verb: "Edited".to_owned(),
            target: "a.rs".to_owned(),
            status: aui_protocol::ToolStatus::Success,
            duration_ms: None,
            body: ToolBody::Edit { diff: edit_diff(&edit) },
            diff_stat: None,
        }],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let runs = live_runs(&turn, 0, &HashMap::new());
    assert_eq!(runs.len(), 1);
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
}

#[test]
fn a_child_exit_records_the_interrupted_reply_and_leaves_recovery_to_the_banner() {
    assert_eq!(STORED_CHILD_EXITS, [("codex-child-exited", ProviderId::Codex), ("claude-child-exited", ProviderId::ClaudeCode)]);
    for (kind, provider) in STORED_CHILD_EXITS {
        let title = format!("{} stopped unexpectedly", provider.label());
        let card = |retryable| Block::Error { title: title.clone(), detail: "process exited".into(), retryable };
        assert_eq!(compact_exit(&card(false)), Some(("This reply was interrupted", "process exited")));
        assert_eq!(generic_header(kind, "error").0, "This reply was interrupted");
        assert!(compact_exit(&card(true)).is_none(), "a retryable error keeps its own card");
    }
    let other = Block::Error { title: "Build stopped unexpectedly".into(), detail: "exit 1".into(), retryable: false };
    assert!(compact_exit(&other).is_none());
}

/// Stored and newly emitted child-loss cards share their preview and placement.
#[test]
fn a_dead_childs_card_reads_in_words_not_identifiers() {
    assert_eq!(
        generic_header("codex-child-exited", "error"),
        ("This reply was interrupted", ""),
        "no codex-child-exited / error in the transcript"
    );
    assert_eq!(
        generic_header("claude-child-exited", "error"),
        ("This reply was interrupted", "")
    );
    for (kind, provider) in STORED_CHILD_EXITS {
        let card = Block::Error { title: format!("{} stopped unexpectedly", provider.label()), detail: "fixture exit".into(), retryable: false };
        assert_eq!(compact_exit(&card), Some((generic_header(kind, "error").0, "fixture exit")));
        let turn = Turn::Assistant {
            id: "lost".into(), blocks: vec![read_call("log"), card], meta: TurnMeta::default(), timestamp: None,
        };
        let plan = fold_plan(&turn).expect("folded work");
        assert_eq!(plan.folded, vec![0, 1], "the child-loss preview stays with the work");
        assert!(plan.visible.is_empty());
    }
    assert_eq!(generic_header("webSearch", "completed"), ("webSearch", "completed"), "other cards keep theirs");
}

#[test]
fn generic_cards_start_collapsed_with_a_working_toggle() {
    let folds = quiet_folds();
    assert!(!folds.open("turn-1:9", false));
    let mut toggled = HashSet::new();
    toggled.insert("turn-1:9".to_owned());
    let folds = Folds { toggled: Rc::new(toggled), ..quiet_folds() };
    assert!(folds.open("turn-1:9", false));
}

/// B12: the fold carries the turn's real elapsed time, not a frozen
/// zero — the header reads what the turn cost.
#[test]
fn thinking_and_fold_elapsed_are_real() {
    let turn = mixed_turn();
    let plan = fold_plan(&turn).expect("folds");
    assert_eq!(plan.elapsed_ms, 134_000);
    assert_eq!(aui::transcript::turn_fold_elapsed(134_000), "2m 14s");
}

/// B12fix: a turn ending on a tool has no separate answer — the last
/// Text stays visible in its original position, before the ending
/// failure, and the closed mapping keeps that order.
#[test]
fn no_answer_when_the_turn_ends_on_a_tool() {
    let turn = Turn::Assistant {
        id: "turn-tail-tool".to_owned(),
        blocks: vec![
            Block::Text { text: "Trying a build.".to_owned(), streaming: false },
            read_call("a.rs"),
            failed_call(),
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.answer, None);
    assert_eq!(plan.folded, vec![1]);
    assert_eq!(plan.visible, vec![0, 2]);
    // Header, then the prose where the turn put it, then the failure.
    assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 3);
    assert!(matches!(
        turn_slot_at(&turn, true, &empty_toggled(), true, 1),
        Some(TurnSlot::Block(0))
    ));
    assert!(matches!(
        turn_slot_at(&turn, true, &empty_toggled(), true, 2),
        Some(TurnSlot::Block(2))
    ));
}

/// B12fix: a recovered failure folds — the retry is the visible
/// outcome — while an unrecovered one stays visible.
#[test]
fn recovered_failures_fold_while_unrecovered_stay() {
    let mut retry_failed = shell_call("Ran", "make");
    retry_failed.status = aui_protocol::ToolStatus::Error;
    let retry_ok = shell_call("Ran", "make");
    let mut other_failed = shell_call("Ran", "lint");
    other_failed.status = aui_protocol::ToolStatus::Error;
    let turn = Turn::Assistant {
        id: "turn-recovered".to_owned(),
        blocks: vec![
            Block::tool_call(retry_failed),
            Block::tool_call(retry_ok),
            Block::tool_call(other_failed),
            Block::Text { text: "Lint still red.".to_owned(), streaming: false },
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.folded, vec![0, 1]);
    assert_eq!(plan.visible, vec![2]);
    assert_eq!(plan.answer, Some(3));
}

/// docs/90 a fetch a site refused folds once the agent read
/// another page; with nothing read after it, it stays.
#[test]
fn a_refused_fetch_folds_once_another_page_was_read() {
    let page = |tool: &str, target: &str, status: aui_protocol::ToolStatus| {
        let mut call = shell_call("Ran", target);
        call.kind = ToolKind::Mcp { server: "baaz".into(), tool: tool.into() };
        call.status = status;
        Block::tool_call(call)
    };
    let turn = |blocks: Vec<Block>| Turn::Assistant { id: "turn-fetch".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None };
    let refused = || page("browser_fetch", "https://a.example", aui_protocol::ToolStatus::Error);
    let said = || Block::Text { text: "Done.".to_owned(), streaming: false };
    let plan = fold_plan(&turn(vec![refused(), page("browser_read", "https://b.example", aui_protocol::ToolStatus::Success), said()])).expect("folds");
    assert_eq!((plan.folded, plan.visible), (vec![0, 1], vec![]));
    let plan = fold_plan(&turn(vec![refused(), page("browser_click", "Next", aui_protocol::ToolStatus::Success), said()])).expect("folds");
    assert_eq!(plan.visible, vec![0]);
}

/// A turn that took twelve screenshots stood three screens of them above
/// its answer: the last three stay out, the others fold.
#[test]
fn only_a_turns_last_screenshots_stay_out_of_its_fold() {
    let shot = |n: usize| {
        let mut call = shell_call("Took a screenshot", "");
        call.body = ToolBody::Browser { action: "Took a screenshot".into(), screenshot: Some(format!("/tmp/{n}.png")), caption: None };
        Block::tool_call(call)
    };
    let turn = |shots: usize| {
        let mut blocks: Vec<Block> = (0..shots).map(shot).collect();
        blocks.push(Block::Text { text: "Done.".to_owned(), streaming: false });
        Turn::Assistant { id: "turn-shots".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None }
    };
    let plan = fold_plan(&turn(5)).expect("folds");
    assert_eq!((plan.folded, plan.visible), (vec![0, 1], vec![2, 3, 4]));
    assert_eq!(fold_plan(&turn(3)).expect("folds").visible, vec![0, 1, 2]);
}

/// docs/90 a look that found nothing folds once the agent went on;
/// a command that does more, or cannot be read through, does not.
#[test]
fn a_look_that_found_nothing_folds_once_the_agent_went_on() {
    for command in ["cat brief.md; ls research; ls AGENTS.md ../AGENTS.md", "rg -n 'a|b > c' src | head -20", "cat x 2>/dev/null && git status --short", "sed -n 1,40p a.rs"] {
        assert!(looks_around(&shell_call("Ran", command)), "{command}");
    }
    for command in ["cat a > b", "ls; rm -rf x", "cargo test | tail", "git push", "sed -i s/a/b/ x", "echo $(rm x)", "ls \"$(rm x)\"", "cat 'open", ""] {
        assert!(!looks_around(&shell_call("Ran", command)), "{command}");
    }
    let mut missed = shell_call("Ran", "ls AGENTS.md");
    missed.status = aui_protocol::ToolStatus::Error;
    let turn = |blocks| Turn::Assistant { id: "turn-look".to_owned(), blocks, meta: TurnMeta::default(), timestamp: None };
    let went_on = fold_plan(&turn(vec![Block::tool_call(missed.clone()), Block::tool_call(shell_call("Ran", "make"))])).expect("folds");
    assert!(went_on.visible.is_empty(), "{:?}", went_on.visible);
    assert_eq!(fold_plan(&turn(vec![Block::tool_call(missed)])).expect("folds").visible, vec![0], "the last thing it did");
}

/// B12fix: a ToolGroup with one failure folds behind its header —
/// keeping it out would show every successful call beside the one
/// that failed.
#[test]
fn a_tool_group_with_an_unrecovered_failure_stays_visible() {
    let mut failed = shell_call("Ran", "make");
    failed.status = aui_protocol::ToolStatus::Error;
    let turn = Turn::Assistant {
        id: "turn-group-fail".to_owned(),
        blocks: vec![
            Block::ToolGroup {
                calls: vec![shell_call("Ran", "setup"), failed, shell_call("Ran", "teardown")],
                summary: "Ran 3 commands".into(),
                state: aui_protocol::ActivityState::Failed,
            },
            Block::Text { text: "The middle step failed.".to_owned(), streaming: false },
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert!(plan.folded.is_empty(), "the failed group is not hidden in the fold");
    assert_eq!(plan.visible, vec![0]);
    assert_eq!(plan.answer, Some(1));
}

/// B12fix: an empty Thinking block takes no row — closed, open, live
/// or settled.
#[test]
fn an_empty_thinking_block_takes_no_row() {
    let empty = Block::Thinking {
        text: "  ".to_owned(),
        elapsed_ms: 0,
        summary: None,
        state: ThinkingState::Done,
    };
    let turn = Turn::Assistant {
        id: "turn-empty-think".to_owned(),
        blocks: vec![
            read_call("a.rs"),
            empty,
            Block::Text { text: "Done.".to_owned(), streaming: false },
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.folded, vec![0]);
    assert!(plan.visible.is_empty());
    assert_eq!(plan.answer, Some(2));
    // Closed: header + answer. Open: header + read + answer — the
    // empty trace is addressed nowhere.
    assert_eq!(turn_mapped_rows(&turn, true, &empty_toggled(), true), 2);
    let mut open = HashSet::new();
    open.insert(fold_key("turn-empty-think"));
    assert_eq!(turn_mapped_rows(&turn, true, &open, true), 3);
    assert!(matches!(
        turn_slot_at(&turn, true, &open, true, 1),
        Some(TurnSlot::Block(0))
    ));
    assert!(matches!(
        turn_slot_at(&turn, true, &open, true, 2),
        Some(TurnSlot::Block(2))
    ));
    // Live: the empty trace breaks no run and takes no row.
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
}

/// B12fix: finished fast commands join the live run; only a command
/// still RUNNING past 2 s keeps its own card.
#[test]
fn finished_fast_commands_join_the_run() {
    let mut fast = shell_call("Ran", "make");
    fast.duration_ms = Some(900);
    let mut slow_running = shell_call("Run", "sleep 30");
    slow_running.status = aui_protocol::ToolStatus::Running;
    slow_running.duration_ms = Some(5_000);
    let turn = Turn::Assistant {
        id: "turn-shell-join".to_owned(),
        blocks: vec![read_call("a.rs"), Block::tool_call(fast), Block::tool_call(slow_running)],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let runs = live_runs(&turn, 0, &HashMap::new());
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].blocks, vec![0, 1]);
    // Q1: the finished members read past tense with their measured
    // total (120 + 900) — a finished shell never reads "Running".
    assert_eq!(runs[0].verb, "Ran");
    assert!(!runs[0].running);
    assert_eq!(runs[0].elapsed_ms, 1020);
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
}

/// Q1: a finished shell call never produces a "Running" verb or a
/// live (spinning) row: it reads past tense with its measured total.
#[test]
fn a_finished_shell_call_never_reads_running() {
    let mut done = shell_call("Ran", "cargo test");
    done.duration_ms = Some(7_000);
    let turn = Turn::Assistant {
        id: "turn-shell-done".to_owned(),
        blocks: vec![Block::tool_call(done)],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let runs = live_runs(&turn, 5_000, &HashMap::new());
    assert_eq!(runs.len(), 1);
    assert_eq!(runs[0].verb, "Ran");
    assert_eq!(runs[0].target, "cargo test");
    assert!(!runs[0].running, "nothing in flight: no spinner, no tick");
    assert_eq!(runs[0].elapsed_ms, 7_000);
}

/// Q1b: a run with anything still in flight ticks from the run's
/// FIRST member start — never measured durations plus the turn age
/// (a 60 s-old turn with a finished 10 s read and a running grep
/// read 70 s before this fix), and never more than the turn's age.
#[test]
fn a_live_run_ticks_from_its_first_member_start() {
    let mut read = read_call("a.rs");
    if let Block::ToolCall { id, duration_ms, .. } = &mut read {
        *id = "read-1".to_owned();
        *duration_ms = Some(10_000);
    } else {
        panic!("a read card");
    }
    let mut flying = search_call("pattern");
    if let Block::ToolCall { id, status, duration_ms, .. } = &mut flying {
        *id = "grep-1".to_owned();
        *status = aui_protocol::ToolStatus::Running;
        *duration_ms = None;
    } else {
        panic!("a search card");
    }
    let turn = Turn::Assistant {
        id: "turn-run-start".to_owned(),
        blocks: vec![read, flying],
        meta: TurnMeta::default(),
        timestamp: Some(1_000),
    };
    // The turn is 60 s old; the run's first member started at 2 s.
    let mut starts = HashMap::new();
    starts.insert("read-1".to_owned(), 2_000);
    let runs = live_runs(&turn, 61_000, &starts);
    assert_eq!(runs.len(), 1);
    assert!(runs[0].running, "in flight: the row spins and ticks");
    assert_eq!(runs[0].elapsed_ms, 59_000, "now minus the first member start");
    assert!(runs[0].elapsed_ms <= 60_000, "never more than the turn's age");
    // No start known: the turn timestamp is the fallback — the turn's
    // age, still never the measured total on top of it.
    let runs = live_runs(&turn, 61_000, &HashMap::new());
    assert_eq!(runs[0].elapsed_ms, 60_000);
}

/// docs/90 two calls that ran side by side took the time they
/// took together, not the sum; the gap before a later one is not counted.
#[test]
fn a_finished_run_counts_calls_side_by_side_once() {
    let call = |name: &str, took: u64| {
        let mut read = read_call(name);
        if let Block::ToolCall { id, duration_ms, .. } = &mut read {
            (*id, *duration_ms) = (name.to_owned(), Some(took));
        }
        read
    };
    let turn = assistant(vec![call("a", 60_000), call("b", 50_000), call("c", 5_000)], 0);
    let starts = HashMap::from([("a".to_owned(), 1_000), ("b".to_owned(), 2_000), ("c".to_owned(), 90_000)]);
    assert_eq!(live_runs(&turn, 100_000, &starts)[0].elapsed_ms, 65_000);
    assert_eq!(live_runs(&turn, 100_000, &HashMap::new())[0].elapsed_ms, 115_000, "with no starts known");
}

/// Q1b: an approved command renders exactly one visible item — the
/// approval card — in the live slots: no second run row and no
/// separate tool card either way round the wire orders them. The
/// terminal face's backticked shape covers the call all the same.
#[test]
fn an_approved_command_is_only_its_approval_card() {
    fn approval_card(id: &str, tool: &str, command: &str) -> Block {
        Block::approval(
            id,
            tool,
            command,
            "run the suite",
            "/tmp",
            Vec::new(),
            aui_protocol::ApprovalScope::ThisCommand,
            ApprovalState::Pending,
            None,
        )
    }
    fn flying(target: &str) -> Block {
        let mut call = shell_call("Run", target);
        call.id = format!("call:{target}");
        call.status = aui_protocol::ToolStatus::Running;
        call.duration_ms = None;
        Block::tool_call(call)
    }
    // Approval first, then the call it gates.
    let turn = Turn::Assistant {
        id: "turn-approved".to_owned(),
        blocks: vec![approval_card("req-1", "Bash", "cargo test"), flying("cargo test")],
        meta: TurnMeta::default(),
        timestamp: Some(1_000),
    };
    assert!(live_runs(&turn, 8_000, &HashMap::new()).is_empty(), "the card is the row");
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 1);
    assert!(matches!(
        turn_slot_at(&turn, false, &empty_toggled(), true, 0),
        Some(TurnSlot::Block(0))
    ));
    // Live wire order: the `tool_use` cards before its `can_use_tool`.
    let turn = Turn::Assistant {
        id: "turn-approved-live-order".to_owned(),
        blocks: vec![flying("cargo test"), approval_card("req-1", "Bash", "cargo test")],
        meta: TurnMeta::default(),
        timestamp: Some(1_000),
    };
    assert!(live_runs(&turn, 8_000, &HashMap::new()).is_empty(), "the card is the row");
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 1);
    assert!(matches!(
        turn_slot_at(&turn, false, &empty_toggled(), true, 0),
        Some(TurnSlot::Block(1))
    ));
    // The terminal face wraps the same command in backticks; it
    // covers the call all the same.
    let mut terminal = shell_call("Running in terminal", "echo hi");
    terminal.id = "call:echo hi".to_owned();
    terminal.status = aui_protocol::ToolStatus::Running;
    terminal.duration_ms = None;
    let turn = Turn::Assistant {
        id: "turn-approved-terminal".to_owned(),
        blocks: vec![
            approval_card("req-2", "mcp__baaz__terminal_run", "echo hi"),
            Block::tool_call(terminal),
        ],
        meta: TurnMeta::default(),
        timestamp: Some(1_000),
    };
    assert!(live_runs(&turn, 8_000, &HashMap::new()).is_empty(), "the terminal card is the row");
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 1);
}

/// docs/90 2.10, from Claude's own control frames through the
/// Claude fold: two Bash calls at once. Both parked → a card each, in
/// arrival order, and no row besides (each card is its call's row).
/// Only the first parked (the second queued behind the person's
/// answer) → the first's card, and the second's row reads "Waiting to
/// run", not spinning — never "Running … 19 s".
#[test]
fn every_call_waiting_on_the_person_reads_waiting_beside_its_card() {
    use provider_claude_code::{fold::ClaudeFold, frame::decode_line};
    let tool_use = |id: &str, command: &str| {
        serde_json::json!({
            "type": "assistant",
            "message": {"id": "msg-two", "content": [{
                "type": "tool_use", "id": id, "name": "Bash",
                "input": {"command": command, "description": command},
            }]},
            "session_id": "s", "uuid": format!("u-{id}"), "parent_tool_use_id": null,
        })
        .to_string()
    };
    let ask = |request: &str, id: &str, command: &str| {
        serde_json::json!({
            "type": "control_request", "request_id": request,
            "request": {"subtype": "can_use_tool", "tool_name": "Bash",
                        "input": {"command": command, "description": command},
                        "permission_suggestions": [], "tool_use_id": id},
        })
        .to_string()
    };
    let turn_of = |lines: &[String]| {
        let mut fold = ClaudeFold::new();
        fold.set_live(true);
        let mut session = aui_protocol::Session::new("s", aui_protocol::Provider::Claude, "m", "/tmp");
        for line in lines {
            for delta in fold.apply(&decode_line(line).expect("decodes")) {
                session.apply(delta);
            }
        }
        session.turns.last().cloned().expect("a turn")
    };
    let cards = |turn: &Turn| -> Vec<String> {
        turn.blocks()
            .iter()
            .filter_map(|block| match block {
                Block::Approval { id, state: ApprovalState::Pending, .. } => Some(id.clone()),
                _ => None,
            })
            .collect()
    };
    let calls = [("toolu_a", "cat plugins.json"), ("toolu_b", "git fetch")];
    let mut lines: Vec<String> = calls.iter().map(|(id, command)| tool_use(id, command)).collect();
    lines.push(ask("req_a", "toolu_a", "cat plugins.json"));
    // Only the first parked.
    let turn = turn_of(&lines);
    assert_eq!(cards(&turn), ["req_a"]);
    let runs = live_runs(&turn, 20_000, &HashMap::new());
    assert_eq!(runs.len(), 1, "the queued call's own row: {:?}", runs.iter().map(|r| &r.verb).collect::<Vec<_>>());
    assert_eq!((runs[0].verb.as_str(), runs[0].target.as_str()), ("Waiting to run", "git fetch"));
    assert!(!runs[0].running, "a waiting row does not spin or tick");
    assert!(runs[0].waiting, "nor does it wear the done check (F-108)");
    // Both parked: a card each, in arrival order, and no other row.
    lines.push(ask("req_b", "toolu_b", "git fetch"));
    let turn = turn_of(&lines);
    assert_eq!(cards(&turn), ["req_a", "req_b"]);
    assert!(live_runs(&turn, 20_000, &HashMap::new()).is_empty(), "each card is its call's row");
}

/// Q1b: approval coverage is 1:1 — one approval hides one call. A
/// later re-run of the same command matches no unconsumed approval,
/// so it keeps its own row, either way round the wire orders them.
/// A hidden call splits no run: quiet calls around one read as one run.
#[test]
fn a_second_run_of_the_same_command_still_shows() {
    fn approval_card(id: &str, command: &str) -> Block {
        Block::approval(
            id,
            "Bash",
            command,
            "run the suite",
            "/tmp",
            Vec::new(),
            aui_protocol::ApprovalScope::ThisCommand,
            ApprovalState::Pending,
            None,
        )
    }
    fn flying(id: &str, target: &str) -> Block {
        let mut call = shell_call("Run", target);
        call.id = id.to_owned();
        call.status = aui_protocol::ToolStatus::Running;
        call.duration_ms = None;
        Block::tool_call(call)
    }
    // Live wire order: first run, its approval, then the re-run.
    let turn = Turn::Assistant {
        id: "turn-rerun".to_owned(),
        blocks: vec![flying("c-1", "cargo test"), approval_card("req-1", "cargo test"), flying("c-2", "cargo test")],
        meta: TurnMeta::default(),
        timestamp: Some(1_000),
    };
    if let Turn::Assistant { blocks, .. } = &turn {
        assert_eq!(covered_blocks(blocks), HashSet::from([0]));
    } else {
        panic!("an assistant turn");
    }
    // The approval card stands, the re-run reads as its own live row.
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
    assert!(matches!(
        turn_slot_at(&turn, false, &empty_toggled(), true, 0),
        Some(TurnSlot::Block(1))
    ));
    assert!(matches!(
        turn_slot_at(&turn, false, &empty_toggled(), true, 1),
        Some(TurnSlot::LiveRun(_))
    ));
    // Approval first: it covers the first matching call after it —
    // the re-run still shows.
    let turn = Turn::Assistant {
        id: "turn-rerun-approval-first".to_owned(),
        blocks: vec![approval_card("req-1", "cargo test"), flying("c-1", "cargo test"), flying("c-2", "cargo test")],
        meta: TurnMeta::default(),
        timestamp: Some(1_000),
    };
    if let Turn::Assistant { blocks, .. } = &turn {
        assert_eq!(covered_blocks(blocks), HashSet::from([1]));
    } else {
        panic!("an assistant turn");
    }
    assert_eq!(turn_mapped_rows(&turn, false, &empty_toggled(), true), 2);
    // The hidden call splits no run: the quiet reads around one flow
    // as a single run past the trailing approval card.
    let turn = Turn::Assistant {
        id: "turn-hidden-no-split".to_owned(),
        blocks: vec![
            read_call("a.rs"),
            flying("c-1", "make"),
            search_call("fold"),
            approval_card("req-1", "make"),
        ],
        meta: TurnMeta::default(),
        timestamp: Some(1_000),
    };
    let runs = live_runs(&turn, 8_000, &HashMap::new());
    assert_eq!(runs.len(), 1, "one run flows around the hidden call");
    assert_eq!(runs[0].blocks, vec![0, 2]);
}

/// An edit and the card that asked for it are one row: the card
/// while it stands, the changed lines once allowed, the refusal when
/// denied. A read Codex asked about is joined by its item.
#[test]
fn an_edit_or_a_read_and_its_card_are_one_row() {
    let card = |id: &str, command: &str, kind, state| {
        let mut card = Block::approval(id, "Edit", command, "", "/w", Vec::new(), aui_protocol::ApprovalScope::ThisCommand, state, None);
        let Block::Approval { body_kind, .. } = &mut card else { unreachable!() };
        *body_kind = kind;
        card
    };
    let edit = |id: &str| {
        let mut call = shell_call("Edit", "calc.py");
        call.id = id.to_owned();
        call.kind = ToolKind::Edit;
        Block::tool_call(call)
    };
    let file = aui_protocol::ApprovalBodyKind::FileWrite;
    let allowed = ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 1 };
    for (state, hidden) in [(ApprovalState::Pending, 0), (ApprovalState::Denied, 0), (allowed.clone(), 1)] {
        let blocks = [edit("c-1"), card("req-9", "/w/calc.py", file, state)];
        assert_eq!(covered_blocks(&blocks), HashSet::from([hidden]));
    }
    let other = [edit("c-1"), card("req-9", "/w/other_calc.py", file, allowed.clone())];
    assert!(covered_blocks(&other).is_empty(), "another file's card");
    let mut read = read_call("/w/calc.py").as_tool_call().expect("a call");
    read.id = "item-3".into();
    let blocks = [Block::tool_call(read), card("item-3", "nl -ba calc.py", aui_protocol::ApprovalBodyKind::Command, allowed)];
    assert_eq!(covered_blocks(&blocks), HashSet::from([0]));
    let mut run = shell_call("Use", "browser_run");
    run.kind = ToolKind::Mcp { server: "baaz".into(), tool: "browser_run".into() };
    for (named, hidden) in [("baaz/browser_run", Some(1)), ("mcp__baaz__browser_run", Some(1)), ("baaz/my_browser_run", None)] {
        let mut asked = card("req-4", "tab: 9", aui_protocol::ApprovalBodyKind::Other, ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 1 });
        let Block::Approval { tool, .. } = &mut asked else { unreachable!() };
        *tool = named.into();
        assert_eq!(covered_blocks(&[Block::tool_call(run.clone()), asked]), hidden.into_iter().collect::<HashSet<_>>(), "{named}");
    }
}

/// Q1c: every row the count promises resolves, and no row past it
/// does — in each settled state.
fn assert_slots_match_count(turn: &Turn, settled: bool, toggled: &HashSet<String>, fold_enabled: bool) {
    let n = turn_mapped_rows(turn, settled, toggled, fold_enabled);
    for row in 0..n {
        assert!(
            turn_slot_at(turn, settled, toggled, fold_enabled, row).is_some(),
            "row {row} of {n} resolves"
        );
    }
    assert!(
        turn_slot_at(turn, settled, toggled, fold_enabled, n).is_none(),
        "no row past the count"
    );
}

/// Q1c: a denied command settles to exactly one visible item — the
/// approval card — folded, expanded, and with folding off. The
/// covered call takes no row or card anywhere, and the header does not
/// count it: it never ran ("ran 1 command" for a denial).
#[test]
fn a_denied_command_settles_to_only_its_approval_card() {
    let mut denied = shell_call("Denied", "echo hi");
    denied.status = aui_protocol::ToolStatus::Cancelled;
    let turn = Turn::Assistant {
        id: "turn-denied".to_owned(),
        blocks: vec![
            Block::tool_call(denied),
            Block::approval(
                "req-1",
                "Bash",
                "echo hi",
                "run the suite",
                "/tmp",
                Vec::new(),
                aui_protocol::ApprovalScope::ThisCommand,
                ApprovalState::Denied,
                None,
            ),
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.commands, 0, "a denied command never ran, so it is not counted");
    assert!(plan.folded.is_empty(), "the covered call folds nowhere");
    assert_eq!(plan.visible, vec![1], "only the denial stays visible");
    // Folded: header + the approval card.
    let closed = empty_toggled();
    assert_eq!(turn_mapped_rows(&turn, true, &closed, true), 2);
    assert!(matches!(turn_slot_at(&turn, true, &closed, true, 0), Some(TurnSlot::FoldHeader)));
    assert!(matches!(turn_slot_at(&turn, true, &closed, true, 1), Some(TurnSlot::Block(1))));
    assert_slots_match_count(&turn, true, &closed, true);
    // Expanded: header + the approval card — no second card.
    let mut open = HashSet::new();
    open.insert(fold_key("turn-denied"));
    assert_eq!(turn_mapped_rows(&turn, true, &open, true), 2);
    assert!(matches!(turn_slot_at(&turn, true, &open, true, 1), Some(TurnSlot::Block(1))));
    assert_slots_match_count(&turn, true, &open, true);
    // Folding off: just the approval card.
    let off = empty_toggled();
    assert_eq!(turn_mapped_rows(&turn, true, &off, false), 1);
    assert!(matches!(turn_slot_at(&turn, true, &off, false, 0), Some(TurnSlot::Block(1))));
    assert_slots_match_count(&turn, true, &off, false);
}

/// Live 2026-10-17: the header counts only work that happened. A
/// Write the Read-only mode refused and a command denied before it ran
/// count nothing; a command that ran and exited non-zero still ran.
#[test]
fn the_fold_header_counts_only_work_that_ran() {
    let mut refused = write_call(2);
    refused.status = aui_protocol::ToolStatus::Error;
    let mut denied = shell_call("Denied", "echo hi");
    denied.status = aui_protocol::ToolStatus::Error;
    denied.body = ToolBody::Shell { output_lines: Vec::new(), exit_code: None, live: false };
    let mut failed = shell_call("Ran", "false");
    failed.status = aui_protocol::ToolStatus::Error;
    failed.body = ToolBody::Shell { output_lines: Vec::new(), exit_code: Some(1), live: false };
    let turn = Turn::Assistant {
        id: "turn-refused".to_owned(),
        blocks: vec![Block::tool_call(refused), Block::tool_call(denied), Block::tool_call(failed)],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.edits, 0, "a refused Write edited nothing");
    assert_eq!(plan.commands, 1, "only the command that ran counts");
    let typed = Turn::Assistant {
        id: "turn-typed".to_owned(),
        blocks: vec![Block::tool_call(shell_call(TERMINAL_RAN_VERB, "npm init · t2")), Block::tool_call(shell_call("Typed in the terminal", "0.1.0")), Block::tool_call(shell_call("Read the terminal", ""))],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    assert_eq!(fold_plan(&typed).expect("folds").commands, 1, "answering its prompts ran none");
}

/// Q1c: an approved command settles the same way — the approval card
/// stands for the run everywhere, while the header still counts it.
#[test]
fn an_approved_command_settles_to_only_its_approval_card() {
    let turn = Turn::Assistant {
        id: "turn-allowed".to_owned(),
        blocks: vec![
            Block::tool_call(shell_call("Ran", "cargo test")),
            Block::approval(
                "req-1",
                "Bash",
                "cargo test",
                "run the suite",
                "/tmp",
                Vec::new(),
                aui_protocol::ApprovalScope::ThisCommand,
                ApprovalState::AllowedOnce { exit_code: 0, duration_ms: 9 },
                None,
            ),
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.commands, 1, "the run command still counts");
    assert_eq!(plan.folded, vec![1], "the approval folds, the call takes no row");
    assert!(plan.visible.is_empty());
    // Folded: just the header.
    let closed = empty_toggled();
    assert_eq!(turn_mapped_rows(&turn, true, &closed, true), 1);
    assert_slots_match_count(&turn, true, &closed, true);
    // Expanded: header + the approval card — no "Ran" card beside it.
    let mut open = HashSet::new();
    open.insert(fold_key("turn-allowed"));
    assert_eq!(turn_mapped_rows(&turn, true, &open, true), 2);
    assert!(matches!(turn_slot_at(&turn, true, &open, true, 1), Some(TurnSlot::Block(1))));
    assert_slots_match_count(&turn, true, &open, true);
    // Folding off: just the approval card.
    let off = empty_toggled();
    assert_eq!(turn_mapped_rows(&turn, true, &off, false), 1);
    assert!(matches!(turn_slot_at(&turn, true, &off, false, 0), Some(TurnSlot::Block(1))));
    assert_slots_match_count(&turn, true, &off, false);
}

/// An approved command that then FAILED keeps its approval card out of
/// the closed fold: the call itself is hidden (the card stands for it),
/// so folding the card too would make the failure vanish.
#[test]
fn an_approved_command_that_failed_keeps_its_card_visible() {
    let mut call = shell_call("Ran", "cargo test");
    call.status = aui_protocol::ToolStatus::Error;
    let turn = Turn::Assistant {
        id: "turn-allowed-failed".to_owned(),
        blocks: vec![
            Block::tool_call(call),
            Block::approval(
                "req-1",
                "Bash",
                "cargo test",
                "run the suite",
                "/tmp",
                Vec::new(),
                aui_protocol::ApprovalScope::ThisCommand,
                ApprovalState::AllowedOnce { exit_code: 1, duration_ms: 9 },
                None,
            ),
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let plan = fold_plan(&turn).expect("tool activity folds");
    assert_eq!(plan.visible, vec![1], "the failed command's card stays on screen");
    assert!(plan.folded.is_empty());
    assert_slots_match_count(&turn, true, &empty_toggled(), true);
}

/// B12fix: Artifact tools read as a one-line summary, never the
/// generic dump.
#[test]
fn artifact_tools_read_as_a_one_line_summary() {
    assert_eq!(artifact_summary_text("My Launch Post"), "Artifact · published My Launch Post");
    assert_eq!(
        artifact_summary_text("https://example.com/a\nsecond line"),
        "Artifact · published https://example.com/a"
    );
    assert_eq!(artifact_summary_text("   "), "Artifact · quickstart");
    assert_eq!(artifact_summary_text(""), "Artifact · quickstart");
}

/// B12fix: the cached plan agrees with a fresh walk and re-plans when
/// a call settles in place (same block count, new failure).
#[test]
fn the_cached_fold_plan_agrees_and_notices_updates() {
    let turn = Turn::Assistant {
        id: "turn-cache-probe".to_owned(),
        blocks: vec![
            Block::tool_call(shell_call("Ran", "make")),
            Block::Text { text: "Green.".to_owned(), streaming: false },
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let toggled = empty_toggled();
    let first = fold_plan_cached(&turn, true, &toggled).expect("folds");
    let fresh = fold_plan(&turn).expect("folds");
    assert_eq!(first.folded, fresh.folded);
    assert_eq!(first.visible, fresh.visible);
    assert_eq!(first.answer, fresh.answer);
    // The same call failing in place re-plans: it turns visible.
    let mut failed = shell_call("Ran", "make");
    failed.status = aui_protocol::ToolStatus::Error;
    let updated = Turn::Assistant {
        id: "turn-cache-probe".to_owned(),
        blocks: vec![
            Block::tool_call(failed),
            Block::Text { text: "Green.".to_owned(), streaming: false },
        ],
        meta: TurnMeta::default(),
        timestamp: None,
    };
    let second = fold_plan_cached(&updated, true, &toggled).expect("folds");
    assert_eq!(second.visible, vec![0]);
    assert!(second.folded.is_empty());
}

/// A-003: "File: `tally-explainer.html`" links when the agent's file is in
/// the session folder, and a name that is not there stays plain code.
#[test]
fn a_file_name_in_code_links_only_when_the_file_exists() {
    let root = std::env::temp_dir().join(format!("baaz-code-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("root");
    std::fs::write(root.join("tally-explainer.html"), "<p>hi</p>").expect("file");
    let probe = super::code_link_probe(&root.to_string_lossy()).expect("a probe for a session folder");
    assert_eq!(probe("tally-explainer.html").as_deref(), Some("tally-explainer.html"));
    assert_eq!(probe("missing.html"), None, "no dead links");
    assert!(super::code_link_probe("").is_none(), "no folder, no probe");
    let _ = std::fs::remove_dir_all(&root);
}

/// A-033: a turn's text blocks held one span under the turn id, so a span
/// over one block's `p0` tinted its sibling's `p0` too while ⌘C copied only
/// the dragged block. Each block owns its span; the turn is recoverable.
#[test]
fn each_text_block_holds_its_own_span() {
    let first = text_span_owner("t-1", &block_key("t-1", 0));
    let second = text_span_owner("t-1", &block_key("t-1", 2));
    assert_ne!(first, second, "sibling blocks never share a span");
    assert_eq!(output_owner_turn(&first), "t-1");
    assert_eq!(output_owner_turn(&second), "t-1");
    assert_eq!(output_owner_turn("t-1"), "t-1");
}

/// A-049: "tell me the file names" was answered in a block before the last
/// tool call; the reply closed on one short line, and the fold hid the
/// names. A short answer keeps the substantive prose before it visible;
/// one line of narration still folds.
#[test]
fn a_short_answer_keeps_the_prose_that_answered_beside_it() {
    let text = |t: &str| Block::Text { text: t.to_owned(), streaming: false };
    let turn = Turn::Assistant { id: "t-names".to_owned(), meta: TurnMeta::default(), timestamp: None, blocks: vec![
        text("I'll create the two files."),
        read_call("notes.md"),
        text("Created **notes2.md** and **data2.csv** in the project folder: the notes file has three headings and the CSV has a header row and two data rows."),
        read_call("git diff"),
        text("Both files are untracked, nothing staged or committed."),
    ] };
    let plan = fold_plan(&turn).expect("folds");
    assert_eq!(plan.answer, Some(4));
    assert_eq!(plan.visible, vec![2], "the names stay on screen");
    assert_eq!(plan.folded, vec![0, 1, 3], "the narration and the tools fold");
}

/// A-032 (9 Dec audit, rest): a read's path in its card's header opens
/// like a path link in prose — in a lone card and in an open step group —
/// with the path the call read (not the shortened one drawn); a command's
/// header stays text.
#[gpui::test]
fn a_read_cards_path_opens_like_a_link(cx: &mut gpui::TestAppContext) {
    use aui::transcript::LinkTarget;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let read = |id: &str| ToolCall {
        id: id.into(),
        kind: ToolKind::Read,
        verb: "Read".into(),
        target: "/ws/src/tally.py".into(),
        status: ToolStatus::Success,
        duration_ms: None,
        body: ToolBody::Read { lines: 2, output_lines: vec!["a".into(), "b".into()] },
        diff_stat: None,
    };
    let shell = ToolCall { kind: ToolKind::Shell, verb: "Ran".into(), target: "ls".into(), body: ToolBody::Shell { output_lines: Vec::new(), exit_code: Some(0), live: false }, ..read("c-0") };
    struct Host {
        group: bool,
        folds: Folds,
        shell: ToolCall,
        read: ToolCall,
    }
    impl gpui::Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut gpui::Context<Self>) -> impl IntoElement {
            let card = if self.group {
                let block = Block::ToolGroup { calls: vec![self.shell.clone(), self.read.clone()], summary: "Read 1 file".into(), state: aui_protocol::ActivityState::Done };
                tool_group_card(ElementId::from(SharedString::from("g")), "t:0", &block, &self.folds)
            } else {
                tool_call_card("t:0", "t", ElementId::from(SharedString::from("c")), &self.read, true, &self.folds)
            };
            v_flex().w(px(720.)).child(card)
        }
    }
    for group in [false, true] {
        let opened = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let got = opened.clone();
        let folds = Folds {
            toggled: Rc::new(HashSet::from(["t:0".to_owned()])),
            link: Some(Rc::new(move |target: LinkTarget, _: &mut Window, _: &mut App| {
                if let LinkTarget::Path(path) = target {
                    got.borrow_mut().push(path);
                }
            })),
            ..quiet_folds()
        };
        let (shell, read) = (shell.clone(), read("c-1"));
        let (_host, vc) = cx.add_window_view(move |_, _| Host { group, folds, shell, read });
        vc.run_until_parked();
        let target = vc.debug_bounds("tool-card-target").unwrap_or_else(|| panic!("group={group}: the read's path is a link"));
        vc.simulate_click(target.center(), gpui::Modifiers::none());
        assert_eq!(*opened.borrow(), vec!["/ws/src/tally.py".to_owned()], "group={group}");
    }
}

/// A desktop screenshot pruned after a day says so in its card; one still
/// on disk, a browser shot, and a call still running are left alone.
#[test]
fn a_pruned_desktop_shot_says_it_was_removed() {
    use aui_protocol::{ToolBody, ToolStatus};
    let dir = std::env::temp_dir().join(format!("baaz-pruned-shot-{}", std::process::id()));
    let runs = dir.join("desktop-runs").join("s1");
    std::fs::create_dir_all(&runs).unwrap();
    let kept = runs.join("run-001-001.jpg");
    std::fs::write(&kept, b"jpg").unwrap();
    let body = |path: &std::path::Path| ToolBody::Browser { action: String::new(), screenshot: Some(path.display().to_string()), caption: None };
    let caption = |body: &ToolBody| match body {
        ToolBody::Browser { caption, .. } => caption.clone(),
        _ => None,
    };
    let mut gone = body(&runs.join("run-001-002.jpg"));
    crate::pruned_shot::note_a_pruned_shot(&mut gone, ToolStatus::Success);
    assert_eq!(caption(&gone).as_deref(), Some(crate::pruned_shot::SHOT_REMOVED));
    let mut there = body(&kept);
    crate::pruned_shot::note_a_pruned_shot(&mut there, ToolStatus::Success);
    assert_eq!(caption(&there), None);
    let mut browser = body(&dir.join("shots").join("shot-1.png"));
    crate::pruned_shot::note_a_pruned_shot(&mut browser, ToolStatus::Success);
    assert_eq!(caption(&browser), None);
    let mut running = body(&runs.join("run-001-003.jpg"));
    crate::pruned_shot::note_a_pruned_shot(&mut running, ToolStatus::Running);
    assert_eq!(caption(&running), None);
    std::fs::remove_dir_all(&dir).ok();
}

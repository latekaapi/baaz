//! Golden JSON for every `baaz-remote/1` message (spec §1.1): one file per
//! message under `remote/protocol/golden/`, read back by the TypeScript side.
//! Each file must decode to the sample and re-encode byte-identical.
//!
//! The files are written only with `BAAZ_REMOTE_WRITE_GOLDEN=1`, never by a
//! plain test run, so a missing or stale file fails.

use std::path::PathBuf;

use baaz_remote::wire::*;
use serde::{de::DeserializeOwned, Serialize};

fn golden_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../remote/protocol/golden")
}

fn row() -> Row {
    Row {
        id: "s-1".into(),
        title: "Fix the flaky upload test".into(),
        project_id: Some("p-1".into()),
        provider: "codex".into(),
        state: RowState::NeedsYou,
        need: Some(Need::Approval),
        last_ask: Some("Run the upload tests".into()),
        updated: 1_765_800_000_000,
        pinned: false,
        archived: false,
        branch: Some("fix/upload".into()),
        turns: 14,
        readable: true,
        unread: true,
    }
}

fn project() -> Project {
    Project { id: "p-1".into(), name: "app".into(), folder: "app".into(), sessions: 3, needs_you: 1, updated: 1_765_800_000_000 }
}

fn header() -> SessHeader {
    SessHeader {
        title: "Fix the flaky upload test".into(),
        provider: "codex".into(),
        model: "gpt-5".into(),
        mode: "on_request".into(),
        plan: false,
        cwd_name: "app".into(),
        branch: Some("main".into()),
        busy: true,
        controls: Some(Box::new(Controls {
            models: vec![Choice { id: "gpt-5".into(), label: "GPT-5".into() }, Choice { id: "gpt-5-mini".into(), label: "GPT-5 mini".into() }],
            model: Some("gpt-5".into()),
            efforts: vec!["low".into(), "medium".into(), "high".into()],
            effort: Some("medium".into()),
            modes: vec![Choice { id: "onRequest".into(), label: "Auto".into() }, Choice { id: "promptUnmatched".into(), label: "Ask".into() }],
            mode: Some("onRequest".into()),
            plan: None,
        })),
    }
}

fn ask() -> Ask {
    Ask {
        id: "a-1".into(),
        kind: AskKind::Approval,
        headline: "Run a command".into(),
        detail: "cargo test -p upload".into(),
        options: vec![
            AskOption { answer: Answer::Once, choice: "allow_once".into() },
            AskOption { answer: Answer::Deny, choice: "deny".into() },
        ],
        choices: vec![],
        multi: false,
    }
}

fn turn() -> WireTurn {
    let tool = WireTool { verb: "Run".into(), title: "cargo test".into(), status: ToolState::Success, output_tail: "ok".into() };
    WireTurn {
        id: "t-2".into(),
        role: Role::Assistant,
        at: Some(1_765_800_000_000),
        finished: false,
        failed: false,
        truncated: false,
        blocks: vec![
            WireBlock::Text { text: "Running the tests.".into() },
            WireBlock::Thinking { text: "The upload test races.".into() },
            WireBlock::Tool(tool.clone()),
            WireBlock::ToolGroup { summary: "Read 2 files".into(), tools: vec![tool] },
            WireBlock::Approval { id: "a-1".into(), headline: "Run a command".into(), detail: "cargo test".into(), state: CardState::Pending },
            WireBlock::Question { id: "q-1".into(), prompt: "Which?".into(), choices: vec!["A".into(), "B".into()], multi: false, answered: false },
            WireBlock::Plan { id: "pl-1".into(), items: vec!["Read".into(), "Fix".into()], state: "proposed".into() },
            WireBlock::Todo { items: vec![WireTodo { label: "Fix".into(), state: "running".into() }] },
            WireBlock::Error { title: "Failed".into(), detail: "exit 1".into() },
            WireBlock::Marker { text: "Context compacted".into() },
            WireBlock::FileChanges { files: vec![WireFileChange { path: "src/a.rs".into(), kind: "modified".into(), plus: 3, minus: 1 }] },
            WireBlock::Goal { objective: "Green tests".into(), status: "active".into() },
            WireBlock::Generic { title: "Web search".into() },
        ],
    }
}

fn cmd(op: Op) -> PhoneMsg {
    PhoneMsg::Cmd(Cmd { cmd_id: "c-1".into(), issued_at: 1_765_800_000_000, op })
}

fn m2p() -> Vec<(&'static str, MacMsg)> {
    vec![
        ("m2p-hello", MacMsg::Hello(MacHello {
            proto: PROTO.into(),
            min: 1,
            max: 1,
            mac: MacInfo { name: "Studio".into(), baaz_version: "0.1.0".into() },
            stream_epoch: 7,
            list_seq: 3,
            now: 1_765_800_000_000,
            features: vec!["browse".into(), "older".into()],
        })),
        ("m2p-list_snapshot", MacMsg::ListSnapshot(ListSnapshot {
            stream_epoch: 7,
            seq: 3,
            part: 0,
            parts: 1,
            rows: vec![row()],
            projects: vec![project()],
            providers: vec![ProviderInfo { id: "codex".into(), label: "Codex".into(), enabled: true, caps: vec!["plan".into(), "stop".into(), "models".into()],
                models: vec![Choice { id: "gpt-5".into(), label: "GPT-5".into() }],
                efforts: vec!["low".into(), "high".into()],
                modes: vec![Choice { id: "onRequest".into(), label: "Auto".into() }],
            }],
        })),
        ("m2p-list_delta", MacMsg::ListDelta(ListDelta {
            stream_epoch: 7,
            seq: 4,
            ops: vec![ListOp::RowUpsert { row: row() }, ListOp::RowRemoved { id: "s-0".into() }, ListOp::Projects { projects: vec![project()] }],
        })),
        ("m2p-list_delta-providers", MacMsg::ListDelta(ListDelta {
            stream_epoch: 7,
            seq: 5,
            ops: vec![ListOp::Providers {
                providers: vec![ProviderInfo {
                    id: "codex".into(),
                    label: "Codex".into(),
                    enabled: true,
                    caps: vec!["plan".into(), "stop".into(), "models".into()],
                    models: vec![Choice { id: "gpt-5".into(), label: "GPT-5".into() }],
                    efforts: vec!["low".into(), "high".into()],
                    modes: vec![Choice { id: "onRequest".into(), label: "Auto".into() }],
                }],
            }],
        })),
        ("m2p-sess_snapshot", MacMsg::SessSnapshot(SessSnapshot {
            sid: "s-1".into(),
            stream_epoch: 7,
            sseq: 1,
            header: header(),
            turns: vec![turn()],
            part: 0,
            parts: 1,
            asks: vec![ask()],
            first: 4,
        })),
        ("m2p-sess_delta", MacMsg::SessDelta(SessDelta {
            sid: "s-1".into(),
            stream_epoch: 7,
            sseq: 2,
            ops: vec![
                SessOp::TurnUpsert { turn: turn(), index: Some(4) },
                SessOp::TurnRemoved { id: "t-0".into() },
                SessOp::Header(header()),
                SessOp::Asks { asks: vec![ask()] },
            ],
        })),
        ("m2p-diff_files", MacMsg::DiffFiles(DiffFiles {
            req: "c-2".into(),
            files: vec![DiffEntry { path: "src/a.rs".into(), kind: "modified".into(), plus: 3, minus: 1 }],
        })),
        ("m2p-diff_file", MacMsg::DiffFile(DiffFile {
            req: "c-3".into(),
            path: "src/a.rs".into(),
            hunks: vec![DiffHunk {
                header: "@@ -1,2 +1,2 @@".into(),
                lines: vec![
                    DiffLine { k: " ".into(), text: "fn a() {".into() },
                    DiffLine { k: "-".into(), text: "    1".into() },
                    DiffLine { k: "+".into(), text: "    2".into() },
                ],
            }],
        })),
        ("m2p-ack", MacMsg::Ack(Ack { cmd_id: "c-1".into(), ok: true, result: Some(serde_json::json!({"sid": "s-9"})) })),
        ("m2p-error", MacMsg::Error(WireError { cmd_id: Some("c-1".into()), code: ErrorCode::AskSettled, message: "Answered on the Mac".into() })),
        ("m2p-sess_older", MacMsg::SessOlder(SessOlder { req: "o-1".into(), sid: "s-1".into(), first: 3, turns: vec![turn()] })),
        ("m2p-browse_page", MacMsg::BrowsePage(BrowsePage {
            req: "b-1".into(),
            rows: vec![Row { archived: true, ..row() }],
            next: Some(Cursor { updated: 1_700_000_000_000, id: "s-1".into() }),
            total: Some(120),
        })),
    ]
}

fn p2m() -> Vec<(&'static str, PhoneMsg)> {
    vec![
        ("p2m-hello", PhoneMsg::Hello(PhoneHello {
            proto: PROTO.into(),
            min: 1,
            max: 1,
            device: DeviceInfo { name: "Pixel".into(), build: "6ffb56a7748e9dac0fe3a2687fc325201ceaad2769157d07b3cd385d0a35b274".into() },
            have: HaveList { list: Some(Have { epoch: 7, seq: 3 }) },
        })),
        ("p2m-subscribe", PhoneMsg::Subscribe(Subscribe { sid: "s-1".into(), have: Some(SessHave { epoch: 7, sseq: 1 }), tail: Some(30) })),
        ("p2m-unsubscribe", PhoneMsg::Unsubscribe(Unsubscribe { sid: "s-1".into() })),
        ("p2m-cmd-send", cmd(Op::Send { sid: "s-1".into(), text: "Also run clippy".into() })),
        ("p2m-cmd-decide", cmd(Op::Decide { sid: "s-1".into(), ask_id: "a-1".into(), choice: "allow_once".into() })),
        ("p2m-cmd-answer", cmd(Op::Answer { sid: "s-1".into(), ask_id: "q-1".into(), selected: vec![1] })),
        ("p2m-cmd-plan", cmd(Op::Plan { sid: "s-1".into(), ask_id: "pl-1".into(), action: PlanAction::Accept })),
        ("p2m-cmd-stop", cmd(Op::Stop { sid: "s-1".into() })),
        ("p2m-cmd-new_session", cmd(Op::NewSession {
            project_id: "p-1".into(),
            provider: "codex".into(),
            model: None,
            prompt: "Run ls and stop".into(),
            effort: Some("low".into()),
            mode: Some("promptUnmatched".into()),
        })),
        ("p2m-cmd-diff_files", cmd(Op::DiffFiles { sid: "s-1".into(), turn_id: Some("t-2".into()) })),
        ("p2m-cmd-diff_file", cmd(Op::DiffFile { sid: "s-1".into(), turn_id: None, path: "src/a.rs".into() })),
        ("p2m-push_sub", PhoneMsg::PushSub(PushSub {
            endpoint: "https://fcm.googleapis.com/fcm/send/x".into(),
            p256dh: "BPub".into(),
            auth: "YXV0aA".into(),
        })),
        ("p2m-bye", PhoneMsg::Bye(Bye {})),
        ("p2m-older", PhoneMsg::Older(Older { req: "o-1".into(), sid: "s-1".into(), before: 4, limit: 30 })),
        ("p2m-cmd-set_model", cmd(Op::SetModel { sid: "s-1".into(), model: "gpt-5-mini".into() })),
        ("p2m-cmd-set_effort", cmd(Op::SetEffort { sid: "s-1".into(), effort: "high".into() })),
        ("p2m-cmd-set_mode", cmd(Op::SetMode { sid: "s-1".into(), mode: "promptUnmatched".into() })),
        ("p2m-cmd-set_plan", cmd(Op::SetPlan { sid: "s-1".into(), on: true })),
        ("p2m-cmd-rename", cmd(Op::Rename { sid: "s-1".into(), name: "Upload test".into() })),
        ("p2m-cmd-archive", cmd(Op::Archive { sid: "s-1".into() })),
        ("p2m-cmd-unarchive", cmd(Op::Unarchive { sid: "s-1".into() })),
        ("p2m-cmd-move", cmd(Op::Move { sid: "s-1".into(), project_id: "p-2".into() })),
        ("p2m-browse", PhoneMsg::Browse(Browse {
            req: "b-2".into(),
            project_id: Some("p-1".into()),
            archived: false,
            query: None,
            after: Some(Cursor { updated: 1_700_000_000_000, id: "s-1".into() }),
            limit: 50,
        })),
    ]
}

fn check<T: Serialize + DeserializeOwned + PartialEq + std::fmt::Debug>(name: &str, value: &T, write: bool, missing: &mut Vec<String>) {
    let path = golden_dir().join(format!("{name}.json"));
    let encoded = serde_json::to_string_pretty(value).unwrap() + "\n";
    if write {
        std::fs::create_dir_all(golden_dir()).unwrap();
        std::fs::write(&path, &encoded).unwrap();
    }
    let Ok(on_disk) = std::fs::read_to_string(&path) else {
        missing.push(format!("missing golden: {name}.json"));
        return;
    };
    let back: T = serde_json::from_str(&on_disk).unwrap_or_else(|e| panic!("{name}.json does not decode: {e}"));
    assert_eq!(&back, value, "{name}.json decodes to something else");
    assert_eq!(on_disk, encoded, "{name}.json does not re-encode byte-identical");
}

#[test]
fn golden_files_round_trip() {
    let write = std::env::var("BAAZ_REMOTE_WRITE_GOLDEN").as_deref() == Ok("1");
    let mut missing = Vec::new();
    for (name, msg) in m2p() {
        check(name, &msg, write, &mut missing);
    }
    for (name, msg) in p2m() {
        check(name, &msg, write, &mut missing);
    }
    assert!(missing.is_empty(), "{}", missing.join("\n"));
    // No stray file: every golden is a message this build writes.
    let names: std::collections::HashSet<String> =
        m2p().into_iter().map(|(n, _)| n.to_owned()).chain(p2m().into_iter().map(|(n, _)| n.to_owned())).collect();
    for entry in std::fs::read_dir(golden_dir()).unwrap() {
        let file = entry.unwrap().file_name().into_string().unwrap();
        let stem = file.trim_end_matches(".json");
        assert!(names.contains(stem), "stray golden file {file}");
    }
}

/// Additive-only: an unknown `t`, op, block kind or field never fails to decode.
#[test]
fn unknown_tags_and_fields_decode() {
    let m: MacMsg = serde_json::from_str(r#"{"t":"from_the_future","x":1}"#).unwrap();
    assert_eq!(m, MacMsg::Unknown);
    let p: PhoneMsg = serde_json::from_str(r#"{"t":"cmd","cmd_id":"c","issued_at":1,"op":"teleport","sid":"s"}"#).unwrap();
    assert!(matches!(p, PhoneMsg::Cmd(Cmd { op: Op::Unsupported, .. })));
    let b: WireBlock = serde_json::from_str(r#"{"kind":"hologram","title":"Depth","depth":3}"#).unwrap();
    assert_eq!(b, WireBlock::Generic { title: "Depth".into() });
    let r: Row = serde_json::from_str(r#"{"id":"s","state":"levitating","new_field":true}"#).unwrap();
    assert_eq!(r.state, RowState::Idle);
    assert_eq!(negotiate(1, 1), Some(1));
    assert_eq!(negotiate(2, 3), None);
}

/// Every enum a newer Mac or phone may extend decodes an unknown value to its
/// fallback instead of failing the whole message.
#[test]
fn unknown_enum_values_fall_back() {
    let row: Row = serde_json::from_str(r#"{"id":"s","need":"telepathy"}"#).unwrap();
    assert_eq!(row.need, Some(Need::Other));
    let turn: WireTurn = serde_json::from_str(r#"{"id":"t","role":"narrator","blocks":[{"kind":"tool","status":"levitating"},{"kind":"approval","id":"a","headline":"h","detail":"d","state":"pondering"}]}"#).unwrap();
    assert_eq!(turn.role, Role::Assistant);
    assert!(matches!(&turn.blocks[0], WireBlock::Tool(t) if t.status == ToolState::Running));
    assert!(matches!(&turn.blocks[1], WireBlock::Approval { state: CardState::Cancelled, .. }), "an unknown card state is never actionable");
    let ask: Ask = serde_json::from_str(r#"{"id":"a","kind":"riddle","options":[{"answer":"forever"}]}"#).unwrap();
    assert_eq!((ask.kind, ask.options[0].answer), (AskKind::Other, Answer::Other));
    let cmd: PhoneMsg = serde_json::from_str(r#"{"t":"cmd","cmd_id":"c","issued_at":1,"op":"plan","sid":"s","ask_id":"p","action":"defer"}"#).unwrap();
    assert!(matches!(cmd, PhoneMsg::Cmd(Cmd { op: Op::Plan { action: PlanAction::Unknown, .. }, .. })), "the command still has its id to answer");
}

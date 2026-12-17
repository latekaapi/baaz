//! Command checks, one test per refusal (spec §1.1 "Rules"): the Mac is the
//! source of truth, commands are deduplicated by id, stale ones refused, and
//! capability-gated ops follow the provider.

use std::collections::HashMap;

use baaz_remote::command::{CommandGate, MacView, SessionFacts, Verdict, DEDUPE, FUTURE_SKEW, PAST_WINDOW};
use baaz_remote::wire::*;

const NOW: u64 = 1_765_800_000_000;

struct Mac {
    sessions: HashMap<&'static str, (Vec<&'static str>, Vec<Ask>)>,
}

impl MacView for Mac {
    fn session(&self, sid: &str) -> Option<SessionFacts> {
        self.sessions.get(sid).map(|(caps, asks)| SessionFacts { caps: caps.iter().map(|c| c.to_string()).collect(), asks: asks.clone(), ..SessionFacts::default() })
    }
    fn project_folder_exists(&self, project_id: &str) -> Option<bool> {
        match project_id {
            "p-1" => Some(true),
            "p-gone" => Some(false),
            _ => None,
        }
    }
    fn provider(&self, id: &str) -> Option<ProviderInfo> {
        (id == "codex" || id == "off").then(|| ProviderInfo { id: id.into(), label: id.into(), enabled: id == "codex", caps: vec![], ..ProviderInfo::default() })
    }
}

fn approval() -> Ask {
    Ask {
        id: "a-1".into(),
        kind: AskKind::Approval,
        options: vec![AskOption { answer: Answer::Once, choice: "yes".into() }, AskOption { answer: Answer::Deny, choice: "no".into() }],
        ..Ask::default()
    }
}

fn question() -> Ask {
    Ask { id: "q-1".into(), kind: AskKind::Question, choices: vec![AskChoice { label: "A".into() }, AskChoice { label: "B".into() }], ..Ask::default() }
}

fn mac() -> Mac {
    let mut sessions = HashMap::new();
    sessions.insert("s-1", (vec!["stop", "plan"], vec![approval(), question()]));
    sessions.insert("s-noplan", (vec![], vec![]));
    Mac { sessions }
}

fn cmd(id: &str, issued_at: u64, op: Op) -> Cmd {
    Cmd { cmd_id: id.into(), issued_at, op }
}

fn code(v: Verdict) -> Option<ErrorCode> {
    match v {
        Verdict::Refuse(e) => Some(e.code),
        _ => None,
    }
}

fn decide(choice: &str) -> Op {
    Op::Decide { sid: "s-1".into(), ask_id: "a-1".into(), choice: choice.into() }
}

#[test]
fn valid_commands_run() {
    let mut g = CommandGate::default();
    let m = mac();
    assert_eq!(g.check(&cmd("1", NOW, decide("yes")), NOW, &m), Verdict::Run);
    assert_eq!(g.check(&cmd("2", NOW, Op::Answer { sid: "s-1".into(), ask_id: "q-1".into(), selected: vec![1] }), NOW, &m), Verdict::Run);
    assert_eq!(g.check(&cmd("3", NOW, Op::Stop { sid: "s-1".into() }), NOW, &m), Verdict::Run);
    assert_eq!(g.check(&cmd("4", NOW, Op::Send { sid: "s-1".into(), text: "hi".into() }), NOW, &m), Verdict::Run);
    let new = Op::NewSession { project_id: "p-1".into(), provider: "codex".into(), model: None, prompt: "ls".into(), effort: None, mode: None };
    assert_eq!(g.check(&cmd("5", NOW, new), NOW, &m), Verdict::Run);
}

#[test]
fn duplicate_replays_the_first_reply() {
    let mut g = CommandGate::default();
    let m = mac();
    assert_eq!(g.check(&cmd("c", NOW, decide("yes")), NOW, &m), Verdict::Run);
    let ack = MacMsg::Ack(Ack { cmd_id: "c".into(), ok: true, result: None });
    g.record("c", ack.clone());
    assert_eq!(g.check(&cmd("c", NOW + 5, decide("yes")), NOW + 5, &m), Verdict::Replay(Box::new(ack)));
    // A reused id in flight (checked, not yet answered) is refused, never run twice.
    assert_eq!(g.check(&cmd("d", NOW, decide("yes")), NOW, &m), Verdict::Run);
    assert_eq!(code(g.check(&cmd("d", NOW, decide("yes")), NOW, &m)), Some(ErrorCode::Duplicate));
}

#[test]
fn dedupe_remembers_the_last_1024() {
    let mut g = CommandGate::default();
    let m = mac();
    for i in 0..=DEDUPE {
        let id = i.to_string();
        g.check(&cmd(&id, NOW, Op::Send { sid: "s-1".into(), text: "x".into() }), NOW, &m);
        g.record(&id, MacMsg::Ack(Ack { cmd_id: id.clone(), ok: true, result: None }));
    }
    // "0" fell out; the newest is still remembered.
    assert_eq!(g.check(&cmd("0", NOW, Op::Send { sid: "s-1".into(), text: "x".into() }), NOW, &m), Verdict::Run);
    assert!(matches!(g.check(&cmd(&DEDUPE.to_string(), NOW, Op::Stop { sid: "s-1".into() }), NOW, &m), Verdict::Replay(_)));
}

#[test]
fn stale_command() {
    let mut g = CommandGate::default();
    let m = mac();
    assert_eq!(code(g.check(&cmd("old", NOW - PAST_WINDOW - 1, decide("yes")), NOW, &m)), Some(ErrorCode::StaleCommand));
    assert_eq!(code(g.check(&cmd("new", NOW + FUTURE_SKEW + 1, decide("yes")), NOW, &m)), Some(ErrorCode::StaleCommand));
    assert_eq!(g.check(&cmd("edge", NOW - PAST_WINDOW, decide("yes")), NOW, &m), Verdict::Run);
    assert_eq!(PAST_WINDOW, 10 * 60 * 1000);
    assert_eq!(FUTURE_SKEW, 2 * 60 * 1000);
}

#[test]
fn ask_settled() {
    let mut g = CommandGate::default();
    let m = mac();
    let gone = Op::Decide { sid: "s-1".into(), ask_id: "a-0".into(), choice: "yes".into() };
    let e = g.check(&cmd("1", NOW, gone), NOW, &m);
    assert!(matches!(&e, Verdict::Refuse(w) if w.code == ErrorCode::AskSettled && w.message == "Answered on the Mac" && w.cmd_id.as_deref() == Some("1")), "{e:?}");
    let plan = Op::Plan { sid: "s-1".into(), ask_id: "pl-0".into(), action: PlanAction::Accept };
    assert_eq!(code(g.check(&cmd("2", NOW, plan), NOW, &m)), Some(ErrorCode::AskSettled));
}

#[test]
fn unknown_session() {
    let mut g = CommandGate::default();
    assert_eq!(code(g.check(&cmd("1", NOW, Op::Send { sid: "nope".into(), text: "x".into() }), NOW, &mac())), Some(ErrorCode::UnknownSession));
}

#[test]
fn unsupported() {
    let mut g = CommandGate::default();
    let m = mac();
    assert_eq!(code(g.check(&cmd("1", NOW, Op::Unsupported), NOW, &m)), Some(ErrorCode::Unsupported));
    assert_eq!(code(g.check(&cmd("2", NOW, Op::Stop { sid: "s-noplan".into() }), NOW, &m)), Some(ErrorCode::Unsupported), "stop not in caps");
    let plan = Op::Plan { sid: "s-noplan".into(), ask_id: "pl".into(), action: PlanAction::Reject };
    assert_eq!(code(g.check(&cmd("3", NOW, plan), NOW, &m)), Some(ErrorCode::Unsupported), "plan not in caps");
    let off = Op::NewSession { project_id: "p-1".into(), provider: "off".into(), model: None, prompt: "x".into(), effort: None, mode: None };
    assert_eq!(code(g.check(&cmd("4", NOW, off), NOW, &m)), Some(ErrorCode::Unsupported), "disabled provider");
}

#[test]
fn folder_gone() {
    let mut g = CommandGate::default();
    let new = Op::NewSession { project_id: "p-gone".into(), provider: "codex".into(), model: None, prompt: "x".into(), effort: None, mode: None };
    assert_eq!(code(g.check(&cmd("1", NOW, new), NOW, &mac())), Some(ErrorCode::FolderGone));
}

#[test]
fn bad_request() {
    let mut g = CommandGate::default();
    let m = mac();
    assert_eq!(code(g.check(&cmd("1", NOW, decide("always")), NOW, &m)), Some(ErrorCode::BadRequest), "a choice the card does not offer");
    let wrong_kind = Op::Answer { sid: "s-1".into(), ask_id: "a-1".into(), selected: vec![0] };
    assert_eq!(code(g.check(&cmd("2", NOW, wrong_kind), NOW, &m)), Some(ErrorCode::BadRequest), "answering an approval");
    let out_of_range = Op::Answer { sid: "s-1".into(), ask_id: "q-1".into(), selected: vec![5] };
    assert_eq!(code(g.check(&cmd("3", NOW, out_of_range), NOW, &m)), Some(ErrorCode::BadRequest));
    let none = Op::Answer { sid: "s-1".into(), ask_id: "q-1".into(), selected: vec![0, 1] };
    assert_eq!(code(g.check(&cmd("4", NOW, none), NOW, &m)), Some(ErrorCode::BadRequest), "two choices on a single-choice question");
    let unknown_project = Op::NewSession { project_id: "p-x".into(), provider: "codex".into(), model: None, prompt: "x".into(), effort: None, mode: None };
    assert_eq!(code(g.check(&cmd("5", NOW, unknown_project), NOW, &m)), Some(ErrorCode::BadRequest));
    let empty = Op::Send { sid: "s-1".into(), text: "  ".into() };
    assert_eq!(code(g.check(&cmd("6", NOW, empty), NOW, &m)), Some(ErrorCode::BadRequest));
}

#[test]
fn issued_at_from_the_phone_cannot_overflow() {
    let mut g = CommandGate::default();
    assert_eq!(code(g.check(&cmd("max", u64::MAX, decide("yes")), NOW, &mac())), Some(ErrorCode::StaleCommand));
    assert_eq!(code(g.check(&cmd("zero", 0, decide("yes")), NOW, &mac())), Some(ErrorCode::StaleCommand));
}

#[test]
fn model_choice_needs_the_models_capability() {
    let mut g = CommandGate::default();
    let pick = Op::NewSession { project_id: "p-1".into(), provider: "codex".into(), model: Some("gpt-5".into()), prompt: "x".into(), effort: None, mode: None };
    assert_eq!(code(g.check(&cmd("1", NOW, pick), NOW, &mac())), Some(ErrorCode::Unsupported));
}

#[test]
fn unknown_plan_action_is_a_bad_request() {
    let mut g = CommandGate::default();
    let plan = Op::Plan { sid: "s-1".into(), ask_id: "pl".into(), action: PlanAction::Unknown };
    assert_eq!(code(g.check(&cmd("1", NOW, plan), NOW, &mac())), Some(ErrorCode::BadRequest));
}

//! A phone's controls, checked on the Mac (spec M5 §4.4–4.5): a choice must
//! be one the session offers now, a mode never Full access and never wider
//! than the session and its project allow, a name one short line. Every
//! frame here is hand-written, as an altered phone would send it.

use baaz_remote::command::{CommandGate, MacView, SessionFacts, Verdict};
use baaz_remote::wire::*;

const NOW: u64 = 1_765_800_000_000;

struct Mac;

fn choices(ids: &[&str]) -> Vec<Choice> {
    ids.iter().map(|id| Choice { id: (*id).into(), label: (*id).into() }).collect()
}

fn controls(mode: &str) -> Controls {
    Controls {
        models: choices(&["gpt-5", "gpt-5-mini"]),
        model: Some("gpt-5".into()),
        efforts: vec!["low".into(), "high".into()],
        effort: Some("low".into()),
        // An altered Mac list would not matter: Full access is refused anyway.
        modes: choices(&["allowAll", "onRequest", "promptUnmatched", "denyUnmatched"]),
        mode: Some(mode.into()),
        plan: None,
    }
}

impl MacView for Mac {
    fn session(&self, sid: &str) -> Option<SessionFacts> {
        match sid {
            // Live, standing in Read-only, in a project whose phone cap is Ask.
            "s-narrow" => Some(SessionFacts { controls: Some(controls("denyUnmatched")), mode_cap: Some("promptUnmatched".into()), ..SessionFacts::default() }),
            // Live, standing in Full access (set on the Mac).
            "s-full" => Some(SessionFacts { controls: Some(controls("allowAll")), mode_cap: Some("onRequest".into()), ..SessionFacts::default() }),
            // Only kept: nothing to change until it wakes.
            "s-kept" => Some(SessionFacts::default()),
            _ => None,
        }
    }
    fn project_folder_exists(&self, project_id: &str) -> Option<bool> {
        matches!(project_id, "p-ask" | "p-auto").then_some(true)
    }
    fn provider(&self, id: &str) -> Option<ProviderInfo> {
        (id == "codex").then(|| ProviderInfo {
            id: id.into(),
            label: "Codex".into(),
            enabled: true,
            caps: vec!["models".into()],
            models: choices(&["gpt-5"]),
            efforts: vec!["low".into()],
            modes: choices(&["onRequest", "promptUnmatched"]),
        })
    }
    fn start_mode(&self, project_id: &str, _provider: &str) -> Option<String> {
        Some(if project_id == "p-ask" { "promptUnmatched" } else { "onRequest" }.into())
    }
}

fn verdict(op: Op) -> Result<(), (ErrorCode, String)> {
    let cmd = Cmd { cmd_id: format!("c-{}", serde_json::to_string(&op).expect("op")), issued_at: NOW, op };
    match CommandGate::default().check(&cmd, NOW, &Mac) {
        Verdict::Run => Ok(()),
        Verdict::Refuse(error) => Err((error.code, error.message)),
        Verdict::Replay(_) => panic!("first sight"),
    }
}

fn set_mode(sid: &str, mode: &str) -> Op {
    Op::SetMode { sid: sid.into(), mode: mode.into() }
}

fn new_session(project: &str, mode: Option<&str>, effort: Option<&str>, model: Option<&str>) -> Op {
    Op::NewSession {
        project_id: project.into(),
        provider: "codex".into(),
        model: model.map(Into::into),
        prompt: "Run ls".into(),
        effort: effort.map(Into::into),
        mode: mode.map(Into::into),
    }
}

/// A hand-written SetMode to Full access is refused, whatever mode the
/// session stands in and whatever its controls list.
#[test]
fn full_access_is_never_set_from_a_phone() {
    for sid in ["s-narrow", "s-full"] {
        let refused = verdict(set_mode(sid, "allowAll")).expect_err(sid);
        assert_eq!(refused.0, ErrorCode::BadRequest, "{sid}");
    }
    let refused = verdict(new_session("p-auto", Some("allowAll"), None, None)).expect_err("new session in Full access");
    assert_eq!(refused.0, ErrorCode::BadRequest);
}

/// A phone may narrow a session, or widen it up to the wider of where it
/// stands and its project's phone default, never further; an unknown mode
/// is refused.
#[test]
fn a_mode_is_never_wider_than_the_session_and_project_allow() {
    assert!(verdict(set_mode("s-narrow", "promptUnmatched")).is_ok(), "back up to the project's Ask");
    assert!(verdict(set_mode("s-narrow", "onRequest")).is_err(), "past the project's Ask");
    assert!(verdict(set_mode("s-narrow", "denyUnmatched")).is_ok(), "where it stands");
    // A session in Full access on the Mac may be narrowed, never kept wide.
    assert!(verdict(set_mode("s-full", "onRequest")).is_ok());
    assert!(verdict(set_mode("s-full", "teleport")).is_err());
    // A new session: never wider than its project's phone default.
    assert!(verdict(new_session("p-ask", Some("onRequest"), None, None)).is_err(), "wider than the project's Ask");
    assert!(verdict(new_session("p-ask", Some("promptUnmatched"), None, None)).is_ok());
    assert!(verdict(new_session("p-ask", Some("denyUnmatched"), None, None)).is_ok());
    assert!(verdict(new_session("p-auto", Some("onRequest"), None, None)).is_ok());
}

/// A model or effort must be one the session (or provider) offers now; a
/// kept session has nothing to change until it wakes; plan needs plan mode.
#[test]
fn choices_must_be_offered_and_the_session_live() {
    assert!(verdict(Op::SetModel { sid: "s-narrow".into(), model: "gpt-5-mini".into() }).is_ok());
    assert!(verdict(Op::SetModel { sid: "s-narrow".into(), model: "gpt-9".into() }).is_err());
    assert!(verdict(Op::SetEffort { sid: "s-narrow".into(), effort: "high".into() }).is_ok());
    assert!(verdict(Op::SetEffort { sid: "s-narrow".into(), effort: "max".into() }).is_err());
    let kept = verdict(Op::SetModel { sid: "s-kept".into(), model: "gpt-5".into() }).expect_err("kept");
    assert_eq!(kept.0, ErrorCode::Unsupported);
    assert_eq!(kept.1, "Send a message to wake it, then change these");
    assert!(verdict(Op::SetPlan { sid: "s-narrow".into(), on: true }).is_err(), "no plan mode");
    assert_eq!(verdict(Op::SetModel { sid: "gone".into(), model: "gpt-5".into() }).expect_err("gone").0, ErrorCode::UnknownSession);
    assert!(verdict(new_session("p-auto", None, Some("low"), Some("gpt-5"))).is_ok());
    assert!(verdict(new_session("p-auto", None, Some("max"), None)).is_err());
    assert!(verdict(new_session("p-auto", None, None, Some("gpt-9"))).is_err());
}

/// A name is at most 120 characters of one line; empty clears it.
#[test]
fn a_name_is_one_short_line() {
    let rename = |name: String| verdict(Op::Rename { sid: "s-kept".into(), name });
    assert!(rename("é".repeat(NAME_CAP)).is_ok(), "120 characters, not bytes");
    assert!(rename("x".repeat(NAME_CAP + 1)).is_err());
    assert!(rename("two\nlines".into()).is_err());
    assert!(rename("bell\u{7}".into()).is_err());
    assert!(rename(String::new()).is_ok(), "empty clears the name");
    // Nothing that reorders, hides or breaks the line on the Mac's sidebar.
    for sneaky in ["\u{202E}gnp.exe", "a\u{200B}b", "one\u{2028}two", "one\u{2029}two", "\u{2066}isolate", "\u{FEFF}bom", "soft\u{AD}hyphen"] {
        assert!(rename(sneaky.into()).is_err(), "{sneaky:?} is refused");
    }
    assert!(rename("Café ☕ 日本語 — fine".into()).is_ok(), "ordinary words in any script pass");
}

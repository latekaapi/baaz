//! The Mac's protocol state against a model whose rows come and go.

use aui_protocol::Session;
use baaz_remote::command::{MacView, SessionFacts};
use baaz_remote::endpoint::{Applied, Endpoint, Model};
use baaz_remote::wire::*;

#[derive(Default)]
struct Rows(Vec<Row>);

impl MacView for Rows {
    fn session(&self, _: &str) -> Option<SessionFacts> {
        None
    }
    fn project_folder_exists(&self, _: &str) -> Option<bool> {
        Some(true)
    }
    fn provider(&self, id: &str) -> Option<ProviderInfo> {
        Some(ProviderInfo { id: id.into(), enabled: true, ..ProviderInfo::default() })
    }
}

impl Model for Rows {
    fn mac_name(&self) -> String {
        "Studio".into()
    }
    fn rows(&self) -> Vec<Row> {
        self.0.clone()
    }
    fn projects(&self) -> Vec<Project> {
        Vec::new()
    }
    fn providers(&self) -> Vec<ProviderInfo> {
        Vec::new()
    }
    fn header(&self, _: &str) -> Option<SessHeader> {
        None
    }
    fn transcript(&self, _: &str) -> Option<&Session> {
        None
    }
    fn apply(&mut self, _: &Cmd, _: u64) -> Applied {
        // A new session opens in the background: its ack waits for it.
        Applied::Later
    }
}

fn row(id: &str, title: &str) -> Row {
    Row { id: id.into(), title: title.into(), updated: 1, ..Row::default() }
}

fn hello(have: Option<Have>) -> PhoneMsg {
    PhoneMsg::Hello(PhoneHello { proto: PROTO.into(), min: MIN_VERSION, max: MAX_VERSION, device: DeviceInfo::default(), have: HaveList { list: have } })
}

fn ops(out: &[(u32, MacMsg)]) -> Vec<ListOp> {
    out.iter()
        .flat_map(|(_, m)| match m {
            MacMsg::ListDelta(d) => d.ops.clone(),
            _ => Vec::new(),
        })
        .collect()
}

#[test]
fn rows_that_leave_or_change_reach_the_phone_and_a_rejoin_replays_them() {
    let mut model = Rows(vec![row("a", "One"), row("b", "Two")]);
    let mut mac = Endpoint::new(9);
    let first = mac.handle(&mut model, 1, hello(None), 0);
    let snapshot = first.iter().find_map(|(_, m)| match m {
        MacMsg::ListSnapshot(s) => Some(s.clone()),
        _ => None,
    });
    let snapshot = snapshot.expect("a first hello gets the list");
    assert_eq!(snapshot.rows.len(), 2);

    // Nothing moved: nothing goes out.
    assert!(mac.list_changed(&model).is_empty());

    // One retitled, one gone: one seq carrying both.
    model.0 = vec![row("a", "One, renamed")];
    let out = mac.list_changed(&model);
    assert_eq!(ops(&out), vec![ListOp::RowRemoved { id: "b".into() }, ListOp::RowUpsert { row: row("a", "One, renamed") }]);

    // A phone that had the snapshot catches up from the delta, not a new snapshot.
    let have = Have { epoch: 9, seq: snapshot.seq };
    let again = mac.handle(&mut model, 2, hello(Some(have)), 0);
    assert!(!again.iter().any(|(_, m)| matches!(m, MacMsg::ListSnapshot(_))));
    assert_eq!(ops(&again).len(), 2);

    // Forgetting a session sends its removal once, to each phone.
    let gone = mac.forget("a");
    assert_eq!(gone.iter().map(|(conn, _)| *conn).collect::<Vec<_>>(), vec![1, 2]);
    assert_eq!(ops(&gone), vec![ListOp::RowRemoved { id: "a".into() }; 2]);
    assert!(mac.forget("a").is_empty());
}

/// A command whose work lands later (a session opened in the background)
/// is answered once, when it lands, on the connection that sent it; a
/// repeat meanwhile is "already running", and after it the first answer.
#[test]
fn a_command_answered_later_is_answered_once_on_its_connection() {
    let mut model = Rows::default();
    let mut endpoint = Endpoint::new(5);
    let cmd = Cmd { cmd_id: "c-1".into(), issued_at: 1_000, op: Op::NewSession { project_id: "p".into(), provider: "codex".into(), model: None, prompt: "hi".into() } };
    assert!(endpoint.handle(&mut model, 3, PhoneMsg::Cmd(cmd.clone()), 1_000).is_empty(), "no answer until it lands");
    let again = endpoint.handle(&mut model, 3, PhoneMsg::Cmd(cmd.clone()), 1_000);
    assert!(matches!(&again[..], [(3, MacMsg::Error(e))] if e.code == ErrorCode::Duplicate), "{again:?}");
    let ack = MacMsg::Ack(Ack { cmd_id: "c-1".into(), ok: true, result: Some(serde_json::json!({ "sid": "s-9" })) });
    let out = endpoint.complete(&model, "c-1", ack.clone(), None);
    assert_eq!(out, vec![(3, ack.clone())], "to the connection that asked");
    assert!(endpoint.complete(&model, "c-1", ack.clone(), None).is_empty(), "once");
    let replayed = endpoint.handle(&mut model, 4, PhoneMsg::Cmd(cmd), 1_000);
    assert_eq!(replayed, vec![(4, ack)], "a repeat after it gets the first answer");
}

/// One session the phone may subscribe to.
struct OneSession(Session);

impl MacView for OneSession {
    fn session(&self, _: &str) -> Option<SessionFacts> {
        None
    }
    fn project_folder_exists(&self, _: &str) -> Option<bool> {
        Some(true)
    }
    fn provider(&self, _: &str) -> Option<ProviderInfo> {
        None
    }
}

impl Model for OneSession {
    fn mac_name(&self) -> String {
        "Studio".into()
    }
    fn rows(&self) -> Vec<Row> {
        vec![row("s", "Work")]
    }
    fn projects(&self) -> Vec<Project> {
        Vec::new()
    }
    fn providers(&self) -> Vec<ProviderInfo> {
        Vec::new()
    }
    fn header(&self, _: &str) -> Option<SessHeader> {
        Some(SessHeader::default())
    }
    fn transcript(&self, sid: &str) -> Option<&Session> {
        (sid == "s").then_some(&self.0)
    }
    fn apply(&mut self, _: &Cmd, _: u64) -> Applied {
        Applied::Later
    }
}

fn twenty_turns() -> OneSession {
    let mut session = Session::new("s", aui_protocol::Provider::Codex, "gpt", "/tmp/w");
    for i in 0..20 {
        session.turns.push(aui_protocol::Turn::User { id: format!("u{i}"), text: format!("turn {i}"), attachments: vec![], mentions: vec![], timestamp: Some(i) });
    }
    OneSession(session)
}

fn set_text(model: &mut OneSession, index: usize, words: &str) {
    if let aui_protocol::Turn::User { text, .. } = &mut model.0.turns[index] {
        *text = words.into();
    }
}

fn subscribe(sid: &str) -> PhoneMsg {
    PhoneMsg::Subscribe(Subscribe { sid: sid.into(), have: None })
}

fn upserts_to(out: &[(u32, MacMsg)], conn: u32) -> Vec<String> {
    out.iter()
        .filter(|(to, _)| *to == conn)
        .flat_map(|(_, m)| match m {
            MacMsg::SessDelta(d) => d.ops.iter().filter_map(|op| if let SessOp::TurnUpsert { turn } = op { Some(turn.id.clone()) } else { None }).collect(),
            _ => Vec::new(),
        })
        .collect()
}

/// A turn far from the tail changes: the quick look misses it, the full
/// pass (spec §1.2, at most every 5 s) sends it.
#[test]
fn an_old_turn_that_changes_reaches_the_phone_on_the_full_pass() {
    let mut model = twenty_turns();
    let mut endpoint = Endpoint::new(7);
    endpoint.handle(&mut model, 1, hello(None), 1);
    endpoint.handle(&mut model, 1, subscribe("s"), 1);
    set_text(&mut model, 2, "turn 2, edited");
    assert!(upserts_to(&endpoint.changed(&model, "s"), 1).is_empty(), "the quick look keeps to the tail");
    assert_eq!(upserts_to(&endpoint.changed_with(&model, "s", true), 1), ["u2"]);
    assert_eq!(endpoint.streamed(), ["s"]);
}

/// A second phone subscribes while a change waits for the flush: the
/// first phone still hears it.
#[test]
fn a_second_subscriber_does_not_swallow_the_firsts_change() {
    let mut model = twenty_turns();
    let mut endpoint = Endpoint::new(7);
    endpoint.handle(&mut model, 1, hello(None), 1);
    endpoint.handle(&mut model, 2, hello(None), 1);
    endpoint.handle(&mut model, 1, subscribe("s"), 1);
    set_text(&mut model, 19, "turn 19, edited");
    let mut out = endpoint.handle(&mut model, 2, subscribe("s"), 1);
    out.extend(endpoint.changed(&model, "s"));
    assert_eq!(upserts_to(&out, 1), ["u19"]);
}

/// A Mac with thousands of sessions: the phone's live list holds only what
/// is not idle and the 50 newest, and every frame fits (the relay closes a
/// socket on a bigger one), however the rows arrive.
#[test]
fn a_large_mac_sends_a_bounded_live_list() {
    use baaz_remote::project::FRAME_CAP;
    let many = |n: usize, title: &str| -> Vec<Row> {
        (0..n)
            .map(|i| Row {
                id: format!("s-{i:05}"),
                title: format!("{title} {i} {}", "a long session title ".repeat(4)),
                updated: i as u64,
                state: if i % 3 == 0 { RowState::DoneUnread } else { RowState::Idle },
                ..Row::default()
            })
            .collect()
    };
    let fits = |out: &[(u32, MacMsg)]| {
        for (_, msg) in out {
            let bytes = serde_json::to_vec(msg).expect("encodes").len();
            assert!(bytes <= FRAME_CAP, "a {bytes}-byte frame");
        }
    };
    let live = |rows: &[Row]| rows.iter().filter(|r| r.state != RowState::Idle).count() + rows.iter().filter(|r| r.state == RowState::Idle).rev().take(50).count();
    let mut model = Rows(many(3000, "Session"));
    let mut mac = Endpoint::new(9);
    let first = mac.handle(&mut model, 1, hello(None), 0);
    fits(&first);
    let sent: usize = first
        .iter()
        .map(|(_, m)| match m {
            MacMsg::ListSnapshot(s) => s.rows.len(),
            _ => 0,
        })
        .sum();
    assert_eq!(sent, live(&model.0), "non-idle rows and the 50 newest idle ones, in parts");
    // Every row changes at once (a rename sweep): the deltas fit too.
    model.0 = many(3000, "Renamed");
    fits(&mac.list_changed(&model));
}

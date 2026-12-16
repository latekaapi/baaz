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

//! The Mac's protocol state against a model whose rows come and go.

use aui_protocol::Session;
use baaz_remote::command::{MacView, SessionFacts};
use baaz_remote::endpoint::{Endpoint, Model};
use baaz_remote::wire::*;

#[derive(Default)]
struct Rows(Vec<Row>);

impl MacView for Rows {
    fn session(&self, _: &str) -> Option<SessionFacts> {
        None
    }
    fn project_folder_exists(&self, _: &str) -> Option<bool> {
        None
    }
    fn provider(&self, _: &str) -> Option<ProviderInfo> {
        None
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
    fn apply(&mut self, _: &Cmd, _: u64) -> (MacMsg, Option<String>) {
        unreachable!("no command reaches this model")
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

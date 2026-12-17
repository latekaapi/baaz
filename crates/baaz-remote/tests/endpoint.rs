//! The Mac's protocol state against a model whose rows come and go.

use aui_protocol::Session;
use baaz_remote::command::{MacView, SessionFacts};
use baaz_remote::endpoint::{Applied, Endpoint, Model};
use baaz_remote::wire::*;

#[derive(Default)]
struct Rows(Vec<Row>, Vec<Project>);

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
        self.1.clone()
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
    fn features(&self) -> Vec<String> {
        vec!["browse".into()]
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
    let mut model = Rows(vec![row("a", "One"), row("b", "Two")], Vec::new());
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
    let cmd = Cmd { cmd_id: "c-1".into(), issued_at: 1_000, op: Op::NewSession { project_id: "p".into(), provider: "codex".into(), model: None, prompt: "hi".into(), effort: None, mode: None } };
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
    PhoneMsg::Subscribe(Subscribe { sid: sid.into(), have: None, tail: None })
}

fn upserts_to(out: &[(u32, MacMsg)], conn: u32) -> Vec<String> {
    out.iter()
        .filter(|(to, _)| *to == conn)
        .flat_map(|(_, m)| match m {
            MacMsg::SessDelta(d) => d.ops.iter().filter_map(|op| if let SessOp::TurnUpsert { turn, .. } = op { Some(turn.id.clone()) } else { None }).collect(),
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
    let mut model = Rows(many(3000, "Session"), Vec::new());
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

/// Each project says how many sessions it has, how many need the person and
/// when it last moved; a count that changes reaches the phone. The hello
/// lists what this Mac serves.
#[test]
fn projects_carry_their_counts_and_the_hello_its_features() {
    let in_project = |id: &str, project: &str, updated: u64, state: RowState| Row { id: id.into(), project_id: Some(project.into()), updated, state, ..Row::default() };
    let project = |id: &str| Project { id: id.into(), name: id.into(), folder: id.into(), ..Project::default() };
    let mut model = Rows(
        vec![in_project("a", "p1", 5, RowState::Idle), in_project("b", "p1", 9, RowState::NeedsYou), in_project("c", "p2", 7, RowState::Working)],
        vec![project("p1"), project("p2"), project("p3")],
    );
    let mut mac = Endpoint::new(9);
    let first = mac.handle(&mut model, 1, hello(None), 0);
    let hello_features = first.iter().find_map(|(_, m)| match m {
        MacMsg::Hello(h) => Some(h.features.clone()),
        _ => None,
    });
    assert_eq!(hello_features, Some(vec!["browse".to_string()]));
    let projects = first
        .iter()
        .find_map(|(_, m)| match m {
            MacMsg::ListSnapshot(s) if s.part == 0 => Some(s.projects.clone()),
            _ => None,
        })
        .expect("projects in part 0");
    let counts: Vec<(&str, u32, u32, u64)> = projects.iter().map(|p| (p.id.as_str(), p.sessions, p.needs_you, p.updated)).collect();
    assert_eq!(counts, vec![("p1", 2, 1, 9), ("p2", 1, 0, 7), ("p3", 0, 0, 0)]);
    // The session that needed the person is answered: p1's count moves.
    model.0[1].state = RowState::Idle;
    let out = mac.list_changed(&model);
    let sent = ops(&out).into_iter().find_map(|op| match op {
        ListOp::Projects { projects } => Some(projects),
        _ => None,
    });
    assert_eq!(sent.expect("the counts go out").iter().find(|p| p.id == "p1").map(|p| p.needs_you), Some(0));
    // Nothing moved: no projects op.
    assert!(mac.list_changed(&model).is_empty());
}

fn n_turns(n: usize, words: usize) -> OneSession {
    let mut session = Session::new("s", aui_protocol::Provider::Codex, "gpt", "/tmp/w");
    for i in 0..n {
        let text = format!("turn {i} {}", "w".repeat(words));
        session.turns.push(aui_protocol::Turn::User { id: format!("u{i}"), text, attachments: vec![], mentions: vec![], timestamp: Some(i as u64) });
    }
    OneSession(session)
}

fn snapshot_turns(out: &[(u32, MacMsg)]) -> (Vec<String>, u32) {
    let mut ids = Vec::new();
    let mut first = u32::MAX;
    for (_, m) in out {
        if let MacMsg::SessSnapshot(s) = m {
            ids.extend(s.turns.iter().map(|t| t.id.clone()));
            first = first.min(s.first);
        }
    }
    (ids, first)
}

fn older(endpoint: &mut Endpoint, model: &mut OneSession, before: u32, limit: u32) -> SessOlder {
    let out = endpoint.handle(model, 1, PhoneMsg::Older(Older { req: "o".into(), sid: "s".into(), before, limit }), 1);
    match &out[..] {
        [(1, MacMsg::SessOlder(page))] => {
            let bytes = serde_json::to_vec(&MacMsg::SessOlder(page.clone())).expect("encodes").len();
            assert!(bytes <= baaz_remote::project::FRAME_CAP, "one frame ({bytes} bytes)");
            page.clone()
        }
        other => panic!("one page back: {other:?}"),
    }
}

/// A phone that asks for a tail gets the newest 30 turns and where they
/// start; a tail of 10,000 is clamped; older pages walk back to 0, at most
/// 30 at a time, never past the start, never past the end.
#[test]
fn a_session_opens_at_its_tail_and_pages_back_to_its_start() {
    let mut model = n_turns(75, 10);
    let mut endpoint = Endpoint::new(7);
    endpoint.handle(&mut model, 1, hello(None), 1);
    let out = endpoint.handle(&mut model, 1, PhoneMsg::Subscribe(Subscribe { sid: "s".into(), have: None, tail: Some(10_000) }), 1);
    let (ids, first) = snapshot_turns(&out);
    assert_eq!((ids.len(), first), (30, 45), "clamped to 30, starting at 45");
    assert_eq!(ids.first().map(String::as_str), Some("u45"));

    let page = older(&mut endpoint, &mut model, 45, 10_000);
    assert_eq!((page.first, page.turns.len()), (15, 30), "exactly 30");
    assert_eq!(page.turns.last().map(|t| t.id.as_str()), Some("u44"));
    let page = older(&mut endpoint, &mut model, 15, 30);
    assert_eq!((page.first, page.turns.len()), (0, 15), "fewer: the start");
    let page = older(&mut endpoint, &mut model, 0, 30);
    assert_eq!((page.first, page.turns.len()), (0, 0), "nothing before the start");
    let page = older(&mut endpoint, &mut model, 4_000_000, 2);
    assert_eq!((page.first, page.turns.len()), (73, 2), "a `before` past the end means the end");

    // A phone sending no tail still gets everything, from 0.
    let out = endpoint.handle(&mut model, 2, hello(None), 1);
    drop(out);
    let (ids, first) = snapshot_turns(&endpoint.handle(&mut model, 2, subscribe("s"), 1));
    assert_eq!((ids.len(), first), (75, 0));
    // An unknown session is refused, not answered empty.
    let out = endpoint.handle(&mut model, 1, PhoneMsg::Older(Older { req: "o".into(), sid: "nope".into(), before: 3, limit: 3 }), 1);
    assert!(matches!(&out[..], [(1, MacMsg::Error(e))] if e.code == ErrorCode::UnknownSession), "{out:?}");
}

/// Older pages of big turns are trimmed to one frame, nearest turns kept.
#[test]
fn an_older_page_of_big_turns_fits_one_frame() {
    let mut model = n_turns(40, 20_000);
    let mut endpoint = Endpoint::new(7);
    let page = older(&mut endpoint, &mut model, 40, 30);
    assert!(page.turns.len() < 30 && !page.turns.is_empty(), "{}", page.turns.len());
    assert_eq!(page.turns.last().map(|t| t.id.as_str()), Some("u39"), "the nearest kept");
    assert_eq!(page.first as usize, 40 - page.turns.len());
}

/// Every upsert says where its turn sits, so a phone holding the tail can
/// tell a changed old turn (below its first) from a new one.
#[test]
fn upserts_carry_their_index_and_an_old_change_is_marked_old() {
    let mut model = n_turns(75, 1);
    let mut endpoint = Endpoint::new(7);
    endpoint.handle(&mut model, 1, hello(None), 1);
    endpoint.handle(&mut model, 1, PhoneMsg::Subscribe(Subscribe { sid: "s".into(), have: None, tail: Some(30) }), 1);
    set_text(&mut model, 3, "turn 3, edited");
    let out = endpoint.changed_with(&model, "s", true);
    let indexes: Vec<(String, Option<u32>)> = out
        .iter()
        .flat_map(|(_, m)| match m {
            MacMsg::SessDelta(d) => d.ops.iter().filter_map(|op| if let SessOp::TurnUpsert { turn, index } = op { Some((turn.id.clone(), *index)) } else { None }).collect(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(indexes, [("u3".to_owned(), Some(3))], "below the phone's first (45)");
}

/// A kept session the Mac read from its newest turns only.
struct Kept(OneSession, u32);

impl MacView for Kept {
    fn session(&self, sid: &str) -> Option<SessionFacts> {
        self.0.session(sid)
    }
    fn project_folder_exists(&self, id: &str) -> Option<bool> {
        self.0.project_folder_exists(id)
    }
    fn provider(&self, id: &str) -> Option<ProviderInfo> {
        self.0.provider(id)
    }
}

impl Model for Kept {
    fn mac_name(&self) -> String {
        self.0.mac_name()
    }
    fn rows(&self) -> Vec<Row> {
        self.0.rows()
    }
    fn projects(&self) -> Vec<Project> {
        Vec::new()
    }
    fn providers(&self) -> Vec<ProviderInfo> {
        Vec::new()
    }
    fn header(&self, sid: &str) -> Option<SessHeader> {
        self.0.header(sid)
    }
    fn transcript(&self, sid: &str) -> Option<&Session> {
        self.0.transcript(sid)
    }
    fn first_turn(&self, _: &str) -> u32 {
        self.1
    }
    fn apply(&mut self, _: &Cmd, _: u64) -> Applied {
        Applied::Later
    }
}

/// A kept session held from turn 370 of 400: its snapshot and pages say
/// session-wide places, and when it wakes with all 400 turns the 370 the
/// Mac never held are not sent as news; a new turn is, at 400.
#[test]
fn a_kept_session_read_from_its_tail_speaks_in_whole_session_places() {
    let mut whole = n_turns(400, 1);
    let tail = whole.0.turns.split_off(370);
    let mut held = n_turns(0, 1);
    held.0.turns = tail;
    let mut model = Kept(held, 370);
    let mut endpoint = Endpoint::new(7);
    endpoint.handle(&mut model, 1, hello(None), 1);
    let (ids, first) = snapshot_turns(&endpoint.handle(&mut model, 1, PhoneMsg::Subscribe(Subscribe { sid: "s".into(), have: None, tail: Some(30) }), 1));
    assert_eq!((ids.len(), first), (30, 370));
    let out = endpoint.handle(&mut model, 1, PhoneMsg::Older(Older { req: "o".into(), sid: "s".into(), before: 380, limit: 30 }), 1);
    assert!(matches!(&out[..], [(_, MacMsg::SessOlder(p))] if p.first == 370 && p.turns.len() == 10), "only what is held: {out:?}");

    // It wakes: the runtime holds all 400.
    whole.0.turns.append(&mut model.0 .0.turns);
    let mut model = Kept(whole, 0);
    let out = endpoint.changed_with(&model, "s", true);
    assert!(upserts_to(&out, 1).is_empty(), "nothing old is news: {:?}", upserts_to(&out, 1));
    assert!(!out.iter().any(|(_, m)| matches!(m, MacMsg::SessDelta(d) if d.ops.iter().any(|op| matches!(op, SessOp::TurnRemoved { .. })))), "nothing leaves");
    model.0 .0.turns.push(aui_protocol::Turn::User { id: "u400".into(), text: "new".into(), attachments: vec![], mentions: vec![], timestamp: Some(400) });
    let out = endpoint.changed(&model, "s");
    let indexed: Vec<Option<u32>> = out
        .iter()
        .flat_map(|(_, m)| match m {
            MacMsg::SessDelta(d) => d.ops.iter().filter_map(|op| if let SessOp::TurnUpsert { index, .. } = op { Some(*index) } else { None }).collect(),
            _ => Vec::new(),
        })
        .collect();
    assert_eq!(indexed, [Some(400)]);
}

/// [`Rows`] whose providers change: a model list learnt from a live
/// session, a provider enabled later.
struct Offers(Rows, Vec<ProviderInfo>);

impl MacView for Offers {
    fn session(&self, sid: &str) -> Option<SessionFacts> {
        self.0.session(sid)
    }
    fn project_folder_exists(&self, id: &str) -> Option<bool> {
        self.0.project_folder_exists(id)
    }
    fn provider(&self, id: &str) -> Option<ProviderInfo> {
        self.0.provider(id)
    }
}

impl Model for Offers {
    fn mac_name(&self) -> String {
        self.0.mac_name()
    }
    fn rows(&self) -> Vec<Row> {
        self.0.rows()
    }
    fn projects(&self) -> Vec<Project> {
        self.0.projects()
    }
    fn providers(&self) -> Vec<ProviderInfo> {
        self.1.clone()
    }
    fn header(&self, sid: &str) -> Option<SessHeader> {
        self.0.header(sid)
    }
    fn transcript(&self, sid: &str) -> Option<&Session> {
        self.0.transcript(sid)
    }
    fn apply(&mut self, cmd: &Cmd, now: u64) -> Applied {
        self.0.apply(cmd, now)
    }
    fn features(&self) -> Vec<String> {
        self.0.features()
    }
}

/// When what a phone may start a session with changes after its hello (a
/// live session listed its models), the phone hears it as a list change,
/// on rejoin too; an unchanged offer sends nothing.
#[test]
fn a_changed_offer_reaches_a_phone_already_listening() {
    let codex = |models: &[&str]| ProviderInfo {
        id: "codex".into(),
        enabled: true,
        models: models.iter().map(|m| Choice { id: (*m).into(), label: (*m).into() }).collect(),
        ..ProviderInfo::default()
    };
    let mut model = Offers(Rows(vec![row("a", "A")], Vec::new()), vec![codex(&[])]);
    let mut endpoint = Endpoint::new(1);
    let out = endpoint.handle(&mut model, 1, hello(None), 0);
    let seq = out.iter().find_map(|(_, m)| if let MacMsg::ListSnapshot(s) = m { Some(s.seq) } else { None }).expect("a snapshot");
    assert!(ops(&endpoint.list_changed(&model)).is_empty(), "nothing changed, nothing sent");

    model.1 = vec![codex(&["gpt-5", "gpt-5-mini"])];
    let sent = ops(&endpoint.list_changed(&model));
    assert_eq!(sent, vec![ListOp::Providers { providers: model.1.clone() }]);
    assert!(ops(&endpoint.list_changed(&model)).is_empty(), "sent once");

    // A phone that rejoins from before the change catches up on it.
    let rejoin = endpoint.handle(&mut model, 2, hello(Some(Have { epoch: 1, seq })), 0);
    assert!(ops(&rejoin).contains(&ListOp::Providers { providers: model.1.clone() }), "{rejoin:?}");
}

/// A second phone's hello between a change and its flush must not swallow
/// the change for the phone already listening.
#[test]
fn a_hello_between_a_change_and_its_flush_still_tells_the_first_phone() {
    let codex = |models: &[&str]| ProviderInfo {
        id: "codex".into(),
        enabled: true,
        models: models.iter().map(|m| Choice { id: (*m).into(), label: (*m).into() }).collect(),
        ..ProviderInfo::default()
    };
    let mut model = Offers(Rows(vec![row("a", "A")], Vec::new()), vec![codex(&[])]);
    let mut endpoint = Endpoint::new(1);
    endpoint.handle(&mut model, 1, hello(None), 0);
    model.1 = vec![codex(&["gpt-5"])];
    let second = endpoint.handle(&mut model, 2, hello(None), 0);
    let to_first: Vec<ListOp> = ops(&second.iter().filter(|(c, _)| *c == 1).cloned().collect::<Vec<_>>())
        .into_iter()
        .chain(ops(&endpoint.list_changed(&model).into_iter().filter(|(c, _)| *c == 1).collect::<Vec<_>>()))
        .collect();
    assert!(to_first.contains(&ListOp::Providers { providers: model.1.clone() }), "{to_first:?}");
}

/// However long a provider's own lists are, what the phone is offered
/// fits a frame: a bounded number of models, efforts and modes, no id too
/// long to send back, every label clipped.
#[test]
fn a_huge_offer_still_fits_a_frame() {
    let long = "m".repeat(400);
    let huge = ProviderInfo {
        id: "codex".into(),
        enabled: true,
        models: (0..2000).map(|i| Choice { id: format!("model-{i}"), label: format!("{i} {long}") }).chain([Choice { id: long.clone(), label: "too long an id".into() }]).collect(),
        efforts: (0..500).map(|i| format!("effort-{i}")).collect(),
        modes: (0..500).map(|i| Choice { id: format!("mode-{i}"), label: long.clone() }).collect(),
        ..ProviderInfo::default()
    };
    let mut model = Offers(Rows(vec![row("a", "A")], Vec::new()), vec![ProviderInfo { id: "codex".into(), enabled: true, ..ProviderInfo::default() }]);
    let mut endpoint = Endpoint::new(1);
    endpoint.handle(&mut model, 1, hello(None), 0);
    model.1 = vec![huge; 3];
    let frames = endpoint.list_changed(&model);
    let snapshot = endpoint.handle(&mut model, 2, hello(None), 0);
    for (_, msg) in frames.iter().chain(&snapshot) {
        let size = serde_json::to_vec(msg).unwrap().len();
        assert!(size <= baaz_remote::project::FRAME_CAP, "{size} bytes");
    }
    let sent: Vec<ProviderInfo> = ops(&frames).into_iter().find_map(|op| if let ListOp::Providers { providers } = op { Some(providers) } else { None }).expect("sent");
    for p in &sent {
        assert!(p.models.len() <= 64 && p.efforts.len() <= 64 && p.modes.len() <= 64);
        assert!(p.models.iter().chain(&p.modes).all(|c| c.id.chars().count() <= NAME_CAP && c.label.chars().count() <= NAME_CAP));
        assert_eq!(p.models[0].id, "model-0", "the first ones are kept, in order");
    }
}

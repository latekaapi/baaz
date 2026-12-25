use super::*;
use crate::layout::LayoutGlobal as _;
use std::sync::atomic::{AtomicU32, AtomicU64};
use std::time::Duration;

use aui_terminal::{ScriptChunk, TermEvent, TerminalBackend, TerminalSession};
use gpui::AppContext as _;

static NEXT_PID: AtomicU32 = AtomicU32::new(1_000_000);
pub(super) static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// A fresh support-dir stand-in per test: parallel tests never share a
/// socket path, and the tree is removed afterwards.
struct TmpDir {
    path: PathBuf,
}

impl TmpDir {
    fn new() -> Self {
        // Short on purpose: unix socket paths die past ~104 bytes
        // (SUN_LEN), and the default temp dir on this machine is already
        // most of that.
        let n = NEXT_PID.fetch_add(1, Ordering::Relaxed);
        let path = PathBuf::from(format!("/tmp/bt-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).expect("tmp dir");
        Self { path }
    }
}

impl Drop for TmpDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

pub(super) struct Fixture {
    pub(super) service: TerminalService,
    host: Entity<TerminalHost>,
    tmp: TmpDir,
    pub(super) root: PathBuf,
    session: String,
}

/// A service whose person says yes to every command.
pub(super) fn fixture(cx: &mut gpui::TestAppContext, session: &str) -> Fixture {
    let fx = fixture_unasked(cx, session);
    fx.service.set_ask_hook(|_, ask| (ask.reply)(Ok(())));
    fx
}

fn fixture_unasked(cx: &mut gpui::TestAppContext, session: &str) -> Fixture {
    let tmp = TmpDir::new();
    let root = tmp.path.clone();
    let host = cx.new(|_| TerminalHost::new());
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let service = TerminalService::start_at(host.clone(), &tmp.path, pid);
    service.register_session(session, root.clone());
    Fixture { service, host, tmp, root, session: session.into() }
}

/// One line-delimited request over a real socket, draining the service
/// on the UI thread until the reply arrives. The socket thread waits;
/// the test pumps — the same division the app's 15 ms task performs.
fn call_as(
    cx: &mut gpui::TestAppContext,
    fx: &Fixture,
    session: &str,
    tool: &str,
    params: Value,
) -> Value {
    call_judged(cx, fx, session, tool, params, None)
}

/// No mode is known for any session: calls are judged by their token.
pub(super) fn unjudged(_: &App, _: &str) -> Option<aui_protocol::PermissionMode> {
    None
}

/// [`call_as`] with the calling session in `mode`.
fn call_judged(
    cx: &mut gpui::TestAppContext,
    fx: &Fixture,
    session: &str,
    tool: &str,
    params: Value,
    mode: Option<aui_protocol::PermissionMode>,
) -> Value {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let request = serde_json::to_string(&json!({
        "id": id,
        "session": session,
        "token": provider::bridge_token::token_for(session),
        "tool": tool,
        "params": params,
    }))
    .expect("request serializes");
    let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
    stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
    stream.write_all(request.as_bytes()).expect("request writes");
    stream.write_all(b"\n").expect("request ends");
    stream.flush().expect("request flushes");
    let mut reader = BufReader::new(stream);
    for _ in 0..400 {
        cx.update(|cx| fx.service.drain(cx, &|_, _| mode));
        if let Some(reply) = try_recv(&mut reader, id) {
            return reply;
        }
    }
    panic!("{tool}: no reply after draining");
}

fn call(cx: &mut gpui::TestAppContext, fx: &Fixture, tool: &str, params: Value) -> Value {
    call_as(cx, fx, &fx.session.clone(), tool, params)
}

pub(super) fn result(reply: &Value) -> Value {
    assert_eq!(reply.get("ok"), Some(&Value::Bool(true)), "tool succeeded: {reply}");
    reply.get("result").cloned().expect("success carries a result")
}

pub(super) fn err_text(reply: &Value) -> String {
    assert_eq!(reply.get("ok"), Some(&Value::Bool(false)), "tool refused: {reply}");
    reply
        .pointer("/error/error")
        .and_then(Value::as_str)
        .expect("refusal names itself")
        .to_owned()
}

/// The service refuses what the calling session's mode refuses on the
/// cards — one table, `mcp_bridge::classes`, for both — before anything
/// runs, though the call carries its valid token; what the mode lets
/// through is not refused here. Every tool, every mode.
#[gpui::test]
fn each_mode_refuses_on_the_socket_what_it_refuses_on_the_cards(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode::{AllowAll, DenyUnmatched, OnRequest, PromptUnmatched};
    use mcp_bridge::classes::{answer_call, ToolAnswer, TOOL_TABLE};
    for mode in [AllowAll, OnRequest, PromptUnmatched, DenyUnmatched] {
        let session = format!("mode-{}", NEXT_ID.fetch_add(1, Ordering::Relaxed));
        let fx = fixture(cx, &session);
        fx.service.set_pane_hook(|_, call| {
            let tool = call.tool.clone();
            call.answer(Ok(json!({"hooked": tool})));
        });
        for entry in TOOL_TABLE {
            let card = answer_call(entry.name, &json!({}), mode).expect("every tool has a class");
            // Past sessions and notes are read on a worker thread from
            // the database: where the mode lets one through, the
            // table's own tests cover it, and nothing is read here.
            if card != ToolAnswer::Refuse && names::MEMORY_TOOL_NAMES.contains(&entry.name) {
                continue;
            }
            let reply = call_judged(cx, &fx, &session, entry.name, json!({}), Some(mode));
            let refused = reply["ok"] == json!(false)
                && reply.pointer("/error/error").and_then(Value::as_str).is_some_and(|error| error.starts_with(REFUSED_MODE));
            assert_eq!(refused, card == ToolAnswer::Refuse, "{} in {mode:?}: the card says {card:?}, the socket said {reply}", entry.name);
        }
    }
}

/// A request line past the cap is refused and the connection closed,
/// before any of it is parsed.
#[gpui::test]
fn an_oversized_request_line_is_refused(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "cap-1");
    fx.service.set_conn_limits(ConnLimits { max_line: 1024, ..ConnLimits::SERVED });
    let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
    let request = json!({"id": 1, "session": "cap-1", "token": provider::bridge_token::token_for("cap-1"), "tool": "terminal_list", "params": {"pad": "x".repeat(4096)}});
    // The service may hang up before it has read all of it.
    let _ = stream.write_all(format!("{request}\n").as_bytes());
    let mut reader = BufReader::new(stream);
    let mut line = String::new();
    reader.read_line(&mut line).expect("a reply, not a silence");
    assert!(line.contains(REFUSED_TOO_LONG), "{line}");
    line.clear();
    assert_eq!(reader.read_line(&mut line).ok(), Some(0), "then the connection is closed: {line}");
}

/// A client that connects and never writes is dropped once the read
/// timeout passes, not held open on a thread forever.
#[gpui::test]
fn a_silent_connection_is_dropped_after_the_read_timeout(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "slow-1");
    fx.service.set_conn_limits(ConnLimits { read_timeout: Duration::from_millis(200), ..ConnLimits::SERVED });
    let stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
    let started = Instant::now();
    let mut byte = [0u8; 1];
    let read = std::io::Read::read(&mut &stream, &mut byte).expect("the service hangs up before the client gives up");
    assert_eq!(read, 0, "an end of file");
    assert!(started.elapsed() < Duration::from_secs(3), "{:?}", started.elapsed());
}

/// Connections past the cap are refused at once; when the held ones
/// go, there is room again.
#[gpui::test]
fn connections_past_the_cap_are_refused(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "many-1");
    fx.service.set_conn_limits(ConnLimits { max_conns: 2, ..ConnLimits::SERVED });
    let held: Vec<UnixStream> = (0..2).map(|_| UnixStream::connect(fx.service.socket_path()).expect("socket answers")).collect();
    let third = UnixStream::connect(fx.service.socket_path()).expect("the kernel accepts it");
    third.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
    let mut line = String::new();
    BufReader::new(&third).read_line(&mut line).expect("a refusal, not a silence");
    assert!(line.contains(REFUSED_BUSY), "{line}");
    drop(held);
    let deadline = Instant::now() + Duration::from_secs(5);
    while fx.service.shared.conns.load(Ordering::Acquire) > 0 {
        assert!(Instant::now() < deadline, "the held connections were let go");
        std::thread::sleep(Duration::from_millis(10));
    }
    let ok = call(cx, &fx, "terminal_list", json!({}));
    assert_eq!(ok["ok"], json!(true), "room again: {ok}");
}

/// A read-only session's terminal run is refused at the socket and
/// leaves the terminal untouched.
#[gpui::test]
fn a_read_only_terminal_run_is_refused_and_types_nothing(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "ro-run");
    let reply = call_judged(cx, &fx, "ro-run", "terminal_run", json!({"command": "echo read-only"}), Some(aui_protocol::PermissionMode::DenyUnmatched));
    assert!(err_text(&reply).starts_with(REFUSED_MODE), "refused by the mode: {reply}");
    assert!(cx.update(|cx| fx.host.read(cx).tabs_for(&fx.root).is_empty()), "no tab opened, nothing typed");
}

/// Desktop calls reach the desktop tools (the scripted fixture app under
/// tests, never the native driver) and nothing else answers them; a
/// read-only session's act is refused at the socket before it gets there.
#[gpui::test]
fn desktop_calls_reach_the_desktop_tools_and_nothing_else(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk");
    // The person says yes to every app (the card's own test is below).
    fx.service.set_ask_hook(|_, ask: TerminalAsk| (ask.reply)(Ok(())));
    let apps = result(&call(cx, &fx, "desktop_apps", json!({})));
    assert!(apps.as_array().expect("a list").iter().any(|app| app["bundle_id"] == "sh.baaz.fixture"), "{apps}");
    let read = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture"})));
    let tree = read["tree"].as_str().expect("a tree");
    assert!(tree.contains("\"Increment\""), "{read}");
    let line = tree.lines().find(|line| line.contains("\"Increment\"")).expect("the button");
    let index = line.trim_start().trim_start_matches('[').split(']').next().expect("an index");
    let step = json!([{"action": "click", "ref": format!("{}:{index}", read["snapshot"].as_str().expect("a snapshot"))}]);
    let refused = call_judged(cx, &fx, "desk", "desktop_act", json!({"app": "sh.baaz.fixture", "steps": step}), Some(aui_protocol::PermissionMode::DenyUnmatched));
    assert!(err_text(&refused).starts_with(REFUSED_MODE), "refused by the mode: {refused}");
    let acted = result(&call(cx, &fx, "desktop_act", json!({"app": "sh.baaz.fixture", "steps": step})));
    assert_eq!(acted["done"], 1, "{acted}");
    assert!(acted["diff"].as_str().unwrap_or_default().contains("Count: 1"), "{acted}");
    for tool in names::DESKTOP_TOOL_NAMES {
        let elsewhere = TOOL_NAMES.contains(&tool) || BROWSER_TOOL_NAMES.contains(&tool) || names::PANE_TOOL_NAMES.contains(&tool);
        assert!(!elsewhere, "{tool} routes once");
    }
}

/// `desktop_launch` starts an app built in the session's project without
/// asking; one anywhere else waits on its own card naming the path, and a
/// no starts nothing.
#[gpui::test]
fn launching_an_app_outside_the_project_asks_first(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-launch");
    let asks: Arc<Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| held.lock().expect("asks").push(ask));
    // An app of the project is asked about too (the session's mode may let
    // it start without a card), with its arguments.
    let inside = fx.root.join("build/BaazFixture.app");
    let (mut reader, id) = bsend(&fx, "desk-launch", "desktop_launch", json!({"path": inside, "args": ["--fixture", "two words"]}));
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    let ask = asks.lock().expect("asks").pop().expect("an ask");
    assert_eq!(ask.kind, AskKind::DesktopLaunchInProject);
    assert_eq!(ask.command, format!("{} --fixture 'two words'", inside.display()));
    (ask.reply)(Ok(()));
    let launched = result(&breceive(cx, &fx, &mut reader, id));
    assert_eq!(launched["bundle_id"], "sh.baaz.fixture", "{launched}");
    let outside = "/Applications/BaazFixture.app";
    for (answer, started) in [(Err("the person said no".to_owned()), false), (Ok(()), true)] {
        let (mut reader, id) = bsend(&fx, "desk-launch", "desktop_launch", json!({"path": outside}));
        drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
        let ask = asks.lock().expect("asks").pop().expect("an ask");
        assert_eq!((ask.kind, ask.command.as_str(), ask.session.as_str()), (AskKind::DesktopLaunch, outside, "desk-launch"));
        assert_eq!(ask.runs, Runs::App { name: "BaazFixture".into(), bundle_id: String::new() });
        (ask.reply)(answer);
        let reply = breceive(cx, &fx, &mut reader, id);
        if started {
            assert_eq!(result(&reply)["bundle_id"], "sh.baaz.fixture", "{reply}");
        } else {
            assert_eq!(err_text(&reply), "the person said no");
        }
    }
}

/// The first use of an app in a session waits on Baaz's card, naming the
/// app and its tier; a no answers the agent and nothing is read or done,
/// a yes sends the same call on. Listing apps asks nothing.
#[gpui::test]
fn an_app_asks_before_its_first_use_and_a_no_does_nothing(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-ask");
    let asks: Arc<Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| held.lock().expect("asks").push(ask));
    let next = |cx: &mut gpui::TestAppContext| {
        drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
        asks.lock().expect("asks").pop().expect("an ask")
    };
    result(&call(cx, &fx, "desktop_apps", json!({})));
    assert!(asks.lock().expect("asks").is_empty(), "listing apps asks nothing");
    let fixture_app = Runs::App { name: "Baaz Fixture".into(), bundle_id: "sh.baaz.fixture".into() };
    let read = json!({"app": "sh.baaz.fixture"});
    let (mut reader, id) = bsend(&fx, "desk-ask", "desktop_read", read.clone());
    let ask = next(cx);
    assert_eq!((ask.kind, ask.command.as_str(), ask.session.as_str()), (AskKind::DesktopApp(desktop_core::safety::Tier::Full), "Baaz Fixture", "desk-ask"));
    assert_eq!(ask.runs, fixture_app);
    (ask.reply)(Err("the person said no".into()));
    assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "the person said no");
    // A click that is refused leaves the count where it was.
    let (mut reader, id) = bsend(&fx, "desk-ask", "desktop_read", read.clone());
    (next(cx).reply)(Ok(()));
    let tree = result(&breceive(cx, &fx, &mut reader, id));
    assert!(tree["tree"].as_str().expect("a tree").contains("Count: 0"), "{tree}");
    let line = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains("\"Increment\"")).expect("the button").to_owned();
    let index = line.trim_start().trim_start_matches('[').split(']').next().expect("an index").to_owned();
    let step = json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": format!("{}:{index}", tree["snapshot"].as_str().expect("a snapshot"))}]});
    let (mut reader, id) = bsend(&fx, "desk-ask", "desktop_act", step);
    (next(cx).reply)(Err("the person said no".into()));
    assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "the person said no");
    let (mut reader, id) = bsend(&fx, "desk-ask", "desktop_read", read);
    (next(cx).reply)(Ok(()));
    let after = result(&breceive(cx, &fx, &mut reader, id));
    assert!(after["tree"].as_str().expect("a tree").contains("Count: 0"), "nothing was done: {after}");
}

/// An app's tier holds whatever the session allowed: a browser is read
/// only (Baaz has its own), a terminal takes clicks and scrolls but no
/// typing (Baaz has terminal tools); the refusal names the tool to use.
#[gpui::test]
fn an_apps_tier_limits_what_an_agent_may_do_there(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-tier");
    fx.service.set_ask_hook(|_, ask: TerminalAsk| (ask.reply)(Ok(())));
    let window = |cx: &mut gpui::TestAppContext, app: &str| {
        let read = result(&call(cx, &fx, "desktop_read", json!({"app": app})));
        format!("{}:0", read["snapshot"].as_str().expect("a snapshot"))
    };
    let act = |cx: &mut gpui::TestAppContext, app: &str, step: Value| call(cx, &fx, "desktop_act", json!({"app": app, "steps": [step]}));
    let safari = window(cx, "com.apple.Safari");
    let refused = err_text(&act(cx, "com.apple.Safari", json!({"action": "click", "ref": safari})));
    assert!(refused.contains("Baaz's browser"), "{refused}");
    let terminal = window(cx, "com.apple.Terminal");
    let typed = err_text(&act(cx, "com.apple.Terminal", json!({"action": "type", "ref": terminal, "text": "ls"})));
    assert!(typed.contains("terminal tools"), "{typed}");
    let keys = err_text(&act(cx, "com.apple.Terminal", json!({"action": "key", "keys": "cmd+k"})));
    assert!(keys.contains("terminal tools"), "{keys}");
    let clicked = result(&act(cx, "com.apple.Terminal", json!({"action": "click", "ref": terminal})));
    assert_eq!(clicked["done"], 1, "a click is allowed: {clicked}");
}

/// What no card can lift answers an error and asks nobody: Baaz itself
/// and what it started, its other builds, the login window, an app with a
/// security prompt up, a password field, the quit chord and a Quit item.
#[gpui::test]
fn hard_refusals_answer_an_error_and_draw_no_card(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-hard");
    let asked: Arc<Mutex<Vec<String>>> = Default::default();
    let seen = asked.clone();
    fx.service.set_ask_hook(move |_, ask: TerminalAsk| {
        seen.lock().expect("asked").push(ask.command.clone());
        (ask.reply)(Ok(()));
    });
    let read = |app: &str| json!({"app": app});
    for (app, says) in [
        ("org.example.browser-helper", "Baaz cannot drive or read its own windows"),
        ("sh.baaz.check", "Baaz cannot drive or read its own windows"),
        ("com.apple.loginwindow", "never touch it"),
        ("com.example.installer", "security prompt"),
    ] {
        let refused = err_text(&call(cx, &fx, "desktop_read", read(app)));
        assert!(refused.contains(says), "{app}: {refused}");
    }
    let cards = || asked.lock().expect("asked").clone();
    assert!(cards().is_empty(), "no card for a refusal: {:?}", cards());
    // Inside an app the person allowed, the refusals still hold.
    let tree = result(&call(cx, &fx, "desktop_read", read("sh.baaz.fixture")));
    assert_eq!(cards(), ["Baaz Fixture"], "one card, for the app");
    let snapshot = tree["snapshot"].as_str().expect("a snapshot");
    let password = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains("AXSecureTextField")).expect("the field").to_owned();
    let password = format!("{snapshot}:{}", password.trim_start().trim_start_matches('[').split(']').next().expect("an index"));
    for (step, says) in [
        (json!({"action": "type", "ref": password, "text": "hunter2"}), "password"),
        (json!({"action": "key", "keys": "cmd+q"}), "cmd+q"),
        (json!({"action": "menu", "menu": ["Baaz Fixture", "Quit Baaz Fixture"]}), "quits"),
    ] {
        let refused = err_text(&call(cx, &fx, "desktop_act", json!({"app": "sh.baaz.fixture", "steps": [step.clone()]})));
        assert!(refused.contains(says), "{step}: {refused}");
    }
    assert_eq!(cards(), ["Baaz Fixture"], "a refused act draws no card either");
}

/// A control that deletes (or sends, pays, uploads, signs in) asks every
/// time, even in an app the person allowed; the call waits for the answer
/// up to 10 minutes, then answers stopped with nothing done, and a late
/// answer changes nothing.
#[gpui::test]
fn a_delete_asks_and_waits_at_most_ten_minutes(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-press");
    let asks: Arc<Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| match ask.kind {
        AskKind::DesktopApp(_) => (ask.reply)(Ok(())),
        _ => held.lock().expect("asks").push(ask),
    });
    let tree = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture"})));
    let line = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains("\"Delete all\"")).expect("the button").to_owned();
    let delete = format!("{}:{}", tree["snapshot"].as_str().expect("a snapshot"), line.trim_start().trim_start_matches('[').split(']').next().expect("an index"));
    let press = json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": delete}]});
    // A yes presses it.
    let (mut reader, id) = bsend(&fx, "desk-press", "desktop_act", press.clone());
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    let ask = asks.lock().expect("asks").pop().expect("an ask");
    assert_eq!((ask.kind, ask.command.as_str()), (AskKind::DesktopPress, "Delete all"));
    assert_eq!(ask.runs, Runs::App { name: "Baaz Fixture".into(), bundle_id: "sh.baaz.fixture".into() });
    (ask.reply)(Ok(()));
    let pressed = result(&breceive(cx, &fx, &mut reader, id));
    assert!(pressed["diff"].as_str().unwrap_or_default().contains("Delete everything?"), "{pressed}");
    // Nobody answers: still waiting just short of 10 minutes, stopped after.
    let tree = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture", "query": "Delete"})));
    let line = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains("\"Delete\"") && line.contains("AXButton")).unwrap_or_else(|| panic!("the sheet's button: {tree}")).to_owned();
    let sheet = format!("{}:{}", tree["snapshot"].as_str().expect("a snapshot"), line.trim_start().trim_start_matches('[').split(']').next().expect("an index"));
    let (mut reader, id) = bsend(&fx, "desk-press", "desktop_act", json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": sheet}]}));
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    let late = asks.lock().expect("asks").pop().expect("an ask");
    let asked_at = std::time::Instant::now();
    cx.update(|cx| fx.service.ask_desktop_at(asked_at + Duration::from_secs(590), cx));
    assert!(try_recv(&mut reader, id).is_none(), "still waiting at 590 s");
    cx.update(|cx| fx.service.ask_desktop_at(asked_at + Duration::from_secs(601), cx));
    let stopped = breceive(cx, &fx, &mut reader, id);
    assert!(err_text(&stopped).starts_with("stopped:"), "{stopped}");
    (late.reply)(Ok(()));
    let after = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture", "query": "Delete"})));
    assert!(after["tree"].as_str().expect("a tree").contains("Delete everything?"), "the sheet is still up: nothing was done: {after}");
}

/// Stop ends the turn part way through an act: the steps after the one
/// running are not done, the app is free for another session, and a call
/// of the session waiting on a card is answered without running.
#[gpui::test]
fn stop_ends_an_act_part_way_and_frees_the_app(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-stop");
    let asks: Arc<Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| match ask.kind {
        AskKind::DesktopApp(_) => (ask.reply)(Ok(())),
        _ => held.lock().expect("asks").push(ask),
    });
    let tree = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture"})));
    let ref_of = |title: &str| {
        let line = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains(&format!("\"{title}\""))).expect("the control").to_owned();
        format!("{}:{}", tree["snapshot"].as_str().expect("a snapshot"), line.trim_start().trim_start_matches('[').split(']').next().expect("an index"))
    };
    let (mut waiting, waiting_id) = bsend(&fx, "desk-stop", "desktop_act", json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": ref_of("Delete all")}]}));
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    let mut steps = vec![json!({"action": "click", "ref": ref_of("Increment")})];
    steps.extend((0..9).map(|_| json!({"action": "wait", "ms": 100})));
    let (mut acting, acting_id) = bsend(&fx, "desk-stop", "desktop_act", json!({"app": "sh.baaz.fixture", "steps": steps}));
    let started = std::time::Instant::now();
    drain_until(cx, &fx, || started.elapsed() > Duration::from_millis(300));
    fx.service.end_desktop_of("desk-stop");
    let acted = result(&breceive(cx, &fx, &mut acting, acting_id));
    let done = acted["done"].as_u64().expect("done");
    assert!((1..10).contains(&done), "stopped part way: {acted}");
    assert_eq!(acted["stopped"]["reason"], desktop_core::server::STOPPED_BY_PERSON);
    assert!(started.elapsed() < Duration::from_millis(900), "not run to the end: {:?}", started.elapsed());
    let answered = breceive(cx, &fx, &mut waiting, waiting_id);
    assert_eq!(err_text(&answered), super::desktop_tools::TURN_ENDED);
    let other = fx.service.desktop_call_for_test("desk-other", "desktop_read", json!({"app": "sh.baaz.fixture"}), &["sh.baaz.fixture"]);
    assert!(other.to_string().contains("Count: 1"), "free for another session, and Increment ran once: {other}");
    assert_eq!(fx.service.desktop_using(), Vec::<(String, String)>::new(), "the stopped act does not leave the app in use");
}

/// All of a call's cards share one limit, counted from when the call came
/// in: a yes on the first card just before it runs out leaves the next
/// card only what is left, so nothing is done after the agent gave up.
#[gpui::test]
fn a_calls_cards_share_one_limit(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-chain");
    let asks: Arc<Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| held.lock().expect("asks").push(ask));
    let read = fx.service.desktop_call_for_test("desk-chain", "desktop_read", json!({"app": "sh.baaz.fixture"}), &["sh.baaz.fixture"])["result"].clone();
    let tree = read["tree"].as_str().expect("a tree");
    let line = tree.lines().find(|line| line.contains("\"Delete all\"")).expect("the button").to_owned();
    let delete = format!("{}:{}", read["snapshot"].as_str().expect("a snapshot"), line.trim_start().trim_start_matches('[').split(']').next().expect("an index"));
    let (mut reader, id) = bsend(&fx, "desk-chain", "desktop_act", json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": delete}]}));
    let came_in = std::time::Instant::now();
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    let app = asks.lock().expect("asks").pop().expect("the app card");
    assert!(matches!(app.kind, AskKind::DesktopApp(_)), "{:?}", app.kind);
    (app.reply)(Ok(()));
    // The yes lands at 590 s; the press card that follows has 10 s left.
    cx.update(|cx| fx.service.ask_desktop_at(came_in + Duration::from_secs(590), cx));
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    cx.update(|cx| fx.service.ask_desktop_at(came_in + Duration::from_secs(590), cx));
    let press = asks.lock().expect("asks").pop().expect("the press card");
    assert_eq!(press.kind, AskKind::DesktopPress);
    assert!(try_recv(&mut reader, id).is_none(), "still waiting at 590 s");
    cx.update(|cx| fx.service.ask_desktop_at(came_in + Duration::from_secs(601), cx));
    assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), super::desktop_tools::NOBODY_ANSWERED);
    (press.reply)(Ok(()));
    let after = fx.service.desktop_call_for_test("desk-chain", "desktop_read", json!({"app": "sh.baaz.fixture", "query": "Delete"}), &["sh.baaz.fixture"]);
    assert!(!after.to_string().contains("Delete everything?"), "nothing was pressed: {after}");
}

/// An act leaves what the right pane's Desktop screen and the sidebar row
/// show: the app in use, a line per step, the window after it, where the
/// pointer last landed. The agent's answer carries none of it, and the
/// turn's end lets go of the app but keeps the log.
#[gpui::test]
fn an_act_leaves_the_panes_activity_and_the_agent_sees_none_of_it(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-activity");
    fx.service.set_ask_hook(move |_, ask| (ask.reply)(Ok(())));
    assert_eq!(fx.service.desktop_activity("desk-activity"), None, "nothing before the first act");
    let tree = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture"})));
    let line = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains("\"Increment\"")).expect("the button").to_owned();
    let increment = format!("{}:{}", tree["snapshot"].as_str().expect("a snapshot"), line.trim_start().trim_start_matches('[').split(']').next().expect("an index"));
    let before = fx.service.desktop_activity_print();
    let acted = result(&call(cx, &fx, "desktop_act", json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": increment}]})));
    assert!(acted.get("logged").is_none(), "the log entry never reaches the agent: {acted}");
    assert_ne!(fx.service.desktop_activity_print(), before, "the window redraws");
    let activity = fx.service.desktop_activity("desk-activity").expect("activity");
    assert_eq!(activity.using.as_deref(), Some("Baaz Fixture"));
    assert_eq!(activity.lines.iter().map(|line| line.line.as_str()).collect::<Vec<_>>(), ["click \"Increment\""]);
    assert!(activity.image.as_ref().is_some_and(|image| image.exists()), "{activity:?}");
    assert!(activity.size.is_some() && activity.point.is_some(), "{activity:?}");
    assert!(crate::right_desktop::log_line(&activity.lines[0]).ends_with("click \"Increment\" · background"));
    assert_eq!(fx.service.desktop_using(), [("desk-activity".to_owned(), "Baaz Fixture".to_owned())]);
    fx.service.end_desktop_of("desk-activity");
    let after = fx.service.desktop_activity("desk-activity").expect("kept");
    assert_eq!(after.using, None, "the turn's end lets go");
    assert_eq!(after.lines.len(), 1, "the log stays");
    assert!(fx.service.desktop_using().is_empty());
}

/// One session uses an app at a time: another's call answers busy without
/// naming it, until the first one's turn ends.
#[gpui::test]
fn an_app_in_use_is_busy_for_other_sessions_until_the_turn_ends(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-a");
    fx.service.register_session("desk-b", fx.root.clone());
    let read = json!({"app": "sh.baaz.fixture"});
    result(&call_as(cx, &fx, "desk-a", "desktop_read", read.clone()));
    let busy = err_text(&call_as(cx, &fx, "desk-b", "desktop_read", read.clone()));
    assert!(busy.starts_with("busy: Baaz Fixture is being used by another session"), "{busy}");
    assert!(!busy.contains("desk-a"), "{busy}");
    fx.service.end_desktop_of("desk-a");
    result(&call_as(cx, &fx, "desk-b", "desktop_read", read.clone()));
    // Its ended turn's calls are refused; its next turn finds the app busy.
    assert_eq!(err_text(&call_as(cx, &fx, "desk-a", "desktop_read", read.clone())), super::desktop_tools::TURN_ENDED);
    fx.service.desktop_turn_began("desk-a");
    assert!(err_text(&call_as(cx, &fx, "desk-a", "desktop_read", read)).starts_with("busy:"));
}

/// Forgetting a session lets go of its apps and answers its call still on
/// a card; nothing of it stays in the service.
#[gpui::test]
fn forgetting_a_session_frees_its_apps_and_answers_its_waiting_calls(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-gone");
    fx.service.register_session("desk-next", fx.root.clone());
    let asks: Arc<Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| match ask.kind {
        AskKind::DesktopApp(_) => (ask.reply)(Ok(())),
        _ => held.lock().expect("asks").push(ask),
    });
    let tree = result(&call_as(cx, &fx, "desk-gone", "desktop_read", json!({"app": "sh.baaz.fixture"})));
    let line = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains("\"Delete all\"")).expect("the button").to_owned();
    let delete = format!("{}:{}", tree["snapshot"].as_str().expect("a snapshot"), line.trim_start().trim_start_matches('[').split(']').next().expect("an index"));
    let (mut reader, id) = bsend(&fx, "desk-gone", "desktop_act", json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": delete}]}));
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    assert!(fx.service.holders_of("desk-gone").contains(&"desktop_asks"));
    fx.service.forget_sessions(&["desk-gone".to_owned()], true, &[]);
    assert!(err_text(&breceive(cx, &fx, &mut reader, id)).starts_with("stopped: the session was closed"));
    assert_eq!(fx.service.holders_of("desk-gone"), Vec::<&str>::new());
    result(&call_as(cx, &fx, "desk-next", "desktop_read", json!({"app": "sh.baaz.fixture"})));
}

/// A step that lands only with the app in front puts up its own card and
/// waits; a no answers stopped with nothing done, a yes runs it and the
/// answer says the app came to the front.
#[gpui::test]
fn bringing_an_app_to_the_front_needs_its_own_card_and_is_reported(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "desk-front");
    let asks: Arc<Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| match ask.kind {
        AskKind::DesktopApp(_) => (ask.reply)(Ok(())),
        _ => held.lock().expect("asks").push(ask),
    });
    let colour = |cx: &mut gpui::TestAppContext| {
        let tree = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture"})));
        let line = tree["tree"].as_str().expect("a tree").lines().find(|line| line.contains("\"Colour\"")).expect("the pop-up").to_owned();
        let reference = format!("{}:{}", tree["snapshot"].as_str().expect("a snapshot"), line.trim_start().trim_start_matches('[').split(']').next().expect("an index"));
        json!({"app": "sh.baaz.fixture", "steps": [{"action": "click", "ref": reference}]})
    };
    for (answer, colour_after) in [(Err("the person said no".to_owned()), "Red"), (Ok(()), "Green")] {
        let act = colour(cx);
        let (mut reader, id) = bsend(&fx, "desk-front", "desktop_act", act);
        drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
        let ask = asks.lock().expect("asks").pop().expect("an ask");
        assert_eq!((ask.kind, ask.command.as_str()), (AskKind::DesktopFront, "Baaz Fixture"));
        let said_no = answer.is_err();
        (ask.reply)(answer);
        let reply = breceive(cx, &fx, &mut reader, id);
        if said_no {
            assert_eq!(err_text(&reply), "the person said no");
        } else {
            assert_eq!(result(&reply)["delivery"], "foreground", "{reply}");
        }
        let tree = result(&call(cx, &fx, "desktop_read", json!({"app": "sh.baaz.fixture"})));
        assert!(tree["tree"].as_str().expect("a tree").contains(&format!("\"Colour\" = \"{colour_after}\"")), "{tree}");
    }
}

/// Settings › Desktop: checking never captures (so it never raises
/// macOS's capture alert); Take a test capture captures once and checks
/// again; a second press while one runs does nothing.
#[gpui::test]
fn the_setup_check_never_captures_and_the_test_capture_does_once(cx: &mut gpui::TestAppContext) {
    use super::{Check, Setup};
    let fx = fixture(cx, "desk-setup");
    fx.service.script_desktop_setup(Setup { accessibility: true, screen_recording: true, capture_consented: false }, true);
    let check = fx.service.begin_desktop_setup_check().expect("a check");
    assert!(fx.service.begin_desktop_setup_check().is_none(), "one at a time");
    check();
    let view = fx.service.desktop_setup();
    let checked = view.checked.clone().expect("checked").expect("an answer");
    assert_eq!((checked.accessibility(), checked.screen_recording(), checked.capture()), (Check::Allowed, Check::Allowed, Check::NotAllowed));
    assert_eq!(fx.service.scripted_desktop_captures(), 0, "no capture before the button");

    let capture = fx.service.begin_desktop_test_capture().expect("a capture");
    assert!(fx.service.desktop_setup().capturing);
    assert!(fx.service.begin_desktop_test_capture().is_none(), "one at a time");
    capture();
    let view = fx.service.desktop_setup();
    assert_eq!(fx.service.scripted_desktop_captures(), 1);
    assert_eq!(view.capture, Some(Ok(())));
    assert!(!view.capturing);
    assert_eq!(view.checked.expect("checked").expect("an answer").capture(), Check::Allowed);
}

/// A test capture that worked is the proof macOS's alert was allowed:
/// the row says Done even when the driver cannot read macOS's record, and
/// still does after Baaz starts again.
#[gpui::test]
fn a_test_capture_that_worked_shows_done_and_stays_done(cx: &mut gpui::TestAppContext) {
    use super::{Check, Setup};
    let fx = fixture(cx, "desk-capture-done");
    let unseen = Setup { accessibility: true, screen_recording: true, capture_consented: false };
    fx.service.script_desktop_setup(unseen, true);
    fx.service.begin_desktop_test_capture().expect("a capture")();
    let view = fx.service.desktop_setup();
    assert_eq!(view.capture, Some(Ok(())));
    assert_eq!(view.checked.expect("checked").expect("an answer").capture(), Check::Allowed, "a capture that worked is done");

    fx.service.script_desktop_setup(unseen, true);
    fx.service.begin_desktop_setup_check().expect("a check")();
    let view = fx.service.desktop_setup();
    assert_eq!(view.checked.expect("checked").expect("an answer").capture(), Check::Allowed, "and stays done after a restart");
}

/// a pane tool reaches the harness's hook with the
/// bridge's own session and root and answers from there; with
/// no hook it says the tools are not available.
#[gpui::test]
fn a_pane_tool_reaches_the_hook_with_the_bridges_session_and_root(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "sp-1");
    let message = err_text(&call(cx, &fx, "pane_show", json!({"view": "terminal"})));
    assert!(message.contains("not available"), "{message}");
    let seen = Arc::new(Mutex::new(Vec::new()));
    {
        let seen = seen.clone();
        fx.service.set_pane_hook(move |_, call: PaneCall| {
            seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((call.tool.clone(), call.session.clone(), call.root.clone(), call.params.clone()));
            call.answer(Ok(json!({"shown": "the terminal"})));
        });
    }
    let out = result(&call(cx, &fx, "pane_show", json!({"view": "terminal", "session": "someone-else"})));
    assert_eq!(out["shown"], "the terminal");
    let seen = seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].0, "pane_show");
    assert_eq!(seen[0].1, "sp-1", "the bridge's session, never the agent's word");
    assert_eq!(seen[0].2, fx.root);
    for tool in names::PANE_TOOL_NAMES {
        assert!(!TOOL_NAMES.contains(&tool) && !BROWSER_TOOL_NAMES.contains(&tool), "{tool} routes once");
    }
}

/// A scripted pty that answers writes: once the session pastes a command
/// and sends Enter, later polls replay a full OSC 133 block — a running
/// one first, the `D` close after `finish_after` running polls (never,
/// when that is `usize::MAX`). Each running poll also replays `trickle`.
#[derive(Clone, Copy)]
enum Stage {
    Idle,
    Running { polls: usize },
    Done,
}

struct RespondBackend {
    nonce: String,
    seen: Vec<u8>,
    used: usize,
    stage: Stage,
    exit: i32,
    first_output: Vec<u8>,
    trickle: Vec<u8>,
    finish_after: usize,
}

impl RespondBackend {
    fn new(nonce: &str, exit: i32, first_output: Vec<u8>) -> Self {
        Self {
            nonce: nonce.into(),
            seen: Vec::new(),
            used: 0,
            stage: Stage::Idle,
            exit,
            first_output,
            trickle: Vec::new(),
            finish_after: 1,
        }
    }

    fn trickling(nonce: &str, first_output: Vec<u8>, trickle: Vec<u8>) -> Self {
        Self {
            nonce: nonce.into(),
            seen: Vec::new(),
            used: 0,
            stage: Stage::Idle,
            exit: 0,
            first_output,
            trickle,
            finish_after: usize::MAX,
        }
    }

    /// The command line the session just submitted: bytes since the last
    /// Enter, without bracketed-paste wrapping.
    fn take_command(&mut self) -> String {
        let end = self.seen[self.used..]
            .iter()
            .position(|b| *b == b'\r')
            .map(|i| self.used + i)
            .unwrap_or(self.seen.len());
        let raw = String::from_utf8_lossy(&self.seen[self.used..end]).into_owned();
        self.used = if end < self.seen.len() { end + 1 } else { end };
        raw.replace("\u{1b}[200~", "").replace("\u{1b}[201~", "").trim().to_owned()
    }

    fn open_chunk(&self, command: &str) -> Vec<u8> {
        let cmd = base64::engine::general_purpose::STANDARD.encode(command);
        // No prompt text: the block's output range then holds exactly
        // the program's bytes, which is what the cap tests compare.
        format!(
            "\x1b]133;A;k={n}\x07\x1b]133;C;k={n};cmd={cmd};enc=b64\x07\r\n{out}",
            n = self.nonce,
            out = String::from_utf8_lossy(&self.first_output),
        )
        .into_bytes()
    }

    fn done_chunk(&self) -> Vec<u8> {
        format!("\x1b]133;D;{e};k={n}\x07", e = self.exit, n = self.nonce).into_bytes()
    }
}

impl TerminalBackend for RespondBackend {
    fn spawn(&mut self, _shell: &str, _cwd: &Path) -> std::io::Result<()> {
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) {
        self.seen.extend_from_slice(bytes);
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn poll(&mut self) -> Vec<TermEvent> {
        match self.stage {
            Stage::Idle => {
                if self.seen[self.used..].contains(&b'\r') {
                    let command = self.take_command();
                    self.stage = Stage::Running { polls: 0 };
                    vec![TermEvent::Output(self.open_chunk(&command))]
                } else {
                    vec![]
                }
            }
            Stage::Running { polls } => {
                if polls >= self.finish_after {
                    self.stage = Stage::Done;
                    vec![TermEvent::Output(self.done_chunk())]
                } else {
                    self.stage = Stage::Running { polls: polls + 1 };
                    if self.trickle.is_empty() {
                        vec![]
                    } else {
                        vec![TermEvent::Output(self.trickle.clone())]
                    }
                }
            }
            Stage::Done => vec![],
        }
    }
}

/// A tab over a responding backend. The owner is the caller's: most
/// service tabs are agent-owned, and the user-tab sharing tests need a
/// user-owned one running an agent-started block.
fn open_responding(
    cx: &mut gpui::TestAppContext,
    fx: &Fixture,
    title: &str,
    owner: TabOwner,
    backend: RespondBackend,
) -> String {
    let nonce = backend.nonce.clone();
    let root = fx.root.clone();
    let origin = Some(fx.session.clone());
    cx.update(|cx| {
        fx.host.update(cx, |host, cx| {
            let session =
                TerminalSession::new(Box::new(backend), 100, 32).with_nonce(&nonce);
            host.open_session(&root, title.into(), owner, origin, session, cx)
        })
    })
}

/// A tab over a recording: writes vanish, so runs never complete — the
/// timeout and refusal paths' route.
fn open_recording(
    cx: &mut gpui::TestAppContext,
    fx: &Fixture,
    title: &str,
    owner: TabOwner,
    bytes: Vec<u8>,
    nonce: &str,
) -> String {
    let root = fx.root.clone();
    let origin = Some(fx.session.clone());
    cx.update(|cx| {
        fx.host.update(cx, |host, cx| {
            let script = vec![ScriptChunk { at: Duration::from_millis(0), bytes }];
            let id = host.open_fake(&root, title.into(), owner, origin, script, nonce, cx);
            host.drain(&id, cx);
            id
        })
    })
}

/// One scripted chunk whose block is still running: `C` arrived, `D`
/// never did, the command riding the `C` payload.
fn running_script(nonce: &str, command: &str) -> Vec<u8> {
    let cmd = base64::engine::general_purpose::STANDARD.encode(command);
    format!(
        "\x1b]133;A;k={nonce}\x07test % \x1b]133;C;k={nonce};cmd={cmd};enc=b64\x07\r\npartial output"
    )
    .into_bytes()
}

/// One request written, reply not yet read: for tests that drain by
/// hand between the two (a `wait: exit` observed mid-flight).
fn send_json(fx: &Fixture, session: &str, id: u64, tool: &str, params: Value) -> BufReader<UnixStream> {
    let request = serde_json::to_string(&json!({
        "id": id, "session": session, "token": provider::bridge_token::token_for(session), "tool": tool, "params": params,
    }))
    .expect("request serializes");
    let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
    stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
    stream.write_all(request.as_bytes()).expect("request writes");
    stream.write_all(b"\n").expect("request ends");
    stream.flush().expect("request flushes");
    BufReader::new(stream)
}

/// One non-blocking reply attempt: `None` when the service has not
/// answered yet (it answers from `drain`, on the UI thread).
pub(super) fn try_recv(reader: &mut BufReader<UnixStream>, id: u64) -> Option<Value> {
    let mut line = String::new();
    match reader.read_line(&mut line) {
        Ok(0) => panic!("server closed the connection"),
        Ok(_) => {
            if line.trim().is_empty() {
                return None;
            }
            let reply: Value = serde_json::from_str(&line)
                .unwrap_or_else(|e| panic!("reply parses ({} bytes): {e}", line.len()));
            assert_eq!(reply.get("id"), Some(&json!(id)), "ids echo");
            Some(reply)
        }
        Err(e)
            if e.kind() == std::io::ErrorKind::TimedOut
                || e.kind() == std::io::ErrorKind::WouldBlock =>
        {
            None
        }
        Err(e) => panic!("socket read failed: {e}"),
    }
}

#[gpui::test]
fn the_socket_is_owner_only_and_dies_with_the_service(cx: &mut gpui::TestAppContext) {
    let tmp = TmpDir::new();
    // A crash-leftover file binds fine once removed.
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let stale = socket_path_for(&tmp.path, pid);
    std::fs::create_dir_all(stale.parent().expect("run dir")).expect("run dir");
    // A pre-existing run dir with loose modes is tightened, not kept.
    std::fs::set_permissions(
        stale.parent().expect("run dir"),
        std::fs::Permissions::from_mode(0o777),
    )
    .expect("loose run dir");
    std::fs::write(&stale, b"stale").expect("stale file");
    let host = cx.new(|_| TerminalHost::new());
    let service = TerminalService::start_at(host, &tmp.path, pid);
    assert_eq!(service.socket_path(), stale);
    let dir_mode = std::fs::metadata(stale.parent().expect("run dir"))
        .expect("run dir reads")
        .permissions()
        .mode()
        & 0o777;
    assert_eq!(dir_mode, 0o700, "the run dir is owner-only");
    let sock_mode =
        std::fs::metadata(&stale).expect("socket reads").permissions().mode() & 0o777;
    assert_eq!(sock_mode, 0o600, "the socket is owner-only");
    assert!(UnixStream::connect(&stale).is_ok(), "the service answers");
    // A second window keeps its hands off the first window's name.
    let host2 = cx.new(|_| TerminalHost::new());
    let second = TerminalService::start_at(host2, &tmp.path, pid);
    drop(second);
    assert!(stale.exists(), "a guest drop removes nothing");
    drop(service);
    assert!(!stale.exists(), "quit removes the socket");
}

#[gpui::test]
fn unknown_sessions_are_refused(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let reply = call_as(cx, &fx, "ghost", "terminal_list", json!({}));
    assert!(err_text(&reply).contains("unknown session"), "refusal names it: {reply}");
}

/// A session that left the list is let go: a bridge still holding its
/// token (or the request id's it opened under) is refused at the
/// socket, nothing the service keeps names either id, and a fresh
/// token finds no session to run for.
#[gpui::test]
fn a_forgotten_sessions_token_is_refused(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "fg-s1");
    cx.update(|cx| fx.service.alias_session("fg-req", "fg-s1", cx));
    fx.service.page_tools.set_worker_lead("fg-s1", Some("fg-lead"));
    let (old, alias) = (provider::bridge_token::token_for("fg-s1"), provider::bridge_token::token_for("fg-req"));
    assert_eq!(result(&call(cx, &fx, "terminal_list", json!({}))), json!({"tabs": []}), "served before");
    fx.service.forget_sessions(&["fg-s1".to_owned()], true, &[]);
    for (session, token) in [("fg-s1", &old), ("fg-req", &alias)] {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let request = json!({"id": id, "session": session, "token": token, "tool": "terminal_list", "params": {}});
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
        stream.write_all(format!("{request}\n").as_bytes()).expect("request writes");
        let mut reader = BufReader::new(stream);
        let reply = (0..100)
            .find_map(|_| {
                cx.update(|cx| fx.service.drain(cx, &unjudged));
                try_recv(&mut reader, id)
            })
            .expect("a reply");
        assert!(err_text(&reply).contains("bridge token"), "{session}'s old token is refused: {reply}");
        assert_eq!(fx.service.holders_of(session), Vec::<&str>::new(), "nothing names {session}");
    }
    assert!(err_text(&call(cx, &fx, "terminal_list", json!({}))).contains("unknown session"), "a fresh token finds no session");
}

/// a registered session id alone is not enough — a call
/// with a missing, wrong or another session's token is refused before
/// it is queued, and the right token is served.
#[gpui::test]
fn a_call_without_its_sessions_token_is_refused(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "tok-s1");
    fx.service.register_session("tok-s2", fx.root.clone());
    let other = provider::bridge_token::token_for("tok-s2");
    let raw = |token: Option<&str>| {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let mut request = json!({"id": id, "session": "tok-s1", "tool": "terminal_list", "params": {}});
        if let Some(token) = token {
            request["token"] = json!(token);
        }
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
        stream.write_all(format!("{request}\n").as_bytes()).expect("request writes");
        let mut reader = BufReader::new(stream);
        for _ in 0..100 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            if let Some(reply) = try_recv(&mut reader, id) {
                return reply;
            }
        }
        panic!("no reply");
    };
    for token in [None, Some("not-the-token"), Some(other.as_str())] {
        let reply = raw(token);
        assert_eq!(reply["ok"], json!(false), "{token:?} refused: {reply}");
        assert!(err_text(&reply).contains("bridge token"), "refusal names the token: {reply}");
    }
    let ok = call(cx, &fx, "terminal_list", json!({}));
    assert_eq!(ok["ok"], json!(true), "the session's own token is served: {ok}");
}

#[gpui::test]
fn open_and_list_report_the_contract_shape(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    assert_eq!(result(&call(cx, &fx, "terminal_list", json!({}))), json!({"tabs": []}));
    let subdir = fx.tmp.path.join("sub");
    std::fs::create_dir_all(&subdir).expect("subdir");
    let t1 = result(&call(cx, &fx, "terminal_open", json!({"title": "agent shell"})));
    assert_eq!(t1.get("tab"), Some(&json!("t1")));
    let t2 = result(
        &call(cx, &fx, "terminal_open", json!({"cwd": subdir.to_string_lossy(), "title": "down"})),
    );
    assert_eq!(t2.get("tab"), Some(&json!("t2")));
    let bad = call(cx, &fx, "terminal_open", json!({"cwd": "/no/such/dir-anywhere"}));
    assert!(err_text(&bad).contains("cwd does not exist"), "refusal: {bad}");
    let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
    let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
    assert_eq!(tabs.len(), 2);
    assert_eq!(tabs[0].get("owner"), Some(&json!("agent")));
    assert_eq!(tabs[0].get("cwd"), Some(&json!(fx.root.to_string_lossy())));
    assert_eq!(tabs[0].get("last_block"), Some(&Value::Null));
    assert_eq!(tabs[0].get("busy"), Some(&Value::Bool(false)));
    assert_eq!(tabs[1].get("cwd"), Some(&json!(subdir.to_string_lossy())));
    assert_eq!(tabs[1].get("owner"), Some(&json!("agent")));
}

#[gpui::test]
fn run_wait_exit_returns_code_and_output(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let hooks = Arc::new(AtomicU64::new(0));
    let seen = hooks.clone();
    fx.service.set_activity_hook(move |_, session| {
        assert_eq!(session, Some("s1"), "the hook names whose run it is");
        seen.fetch_add(1, Ordering::Relaxed);
    });
    open_responding(
        cx,
        &fx,
        "agent",
        TabOwner::Agent,
        RespondBackend::new("exit-nonce", 3, b"hello from agent\r\nsecond line\r\n".to_vec()),
    );
    let out = result(
        &call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t1", "wait": "exit"})),
    );
    assert_eq!(out.get("tab"), Some(&json!("t1")));
    assert_eq!(out.get("block"), Some(&json!("t1:0")));
    assert_eq!(out.get("status"), Some(&json!("exited")));
    assert_eq!(out.get("exit_code"), Some(&json!(3)));
    assert!(out.get("duration_ms").and_then(Value::as_u64).is_some(), "duration: {out}");
    let output = out.get("output").and_then(Value::as_str).expect("output text");
    assert!(output.contains("hello from agent") && output.contains("second line"), "output: {output}");
    assert_eq!(out.get("truncated_bytes"), Some(&json!(0)));
    assert!(out.get("cursor").and_then(Value::as_i64).is_some(), "cursor: {out}");
    assert_eq!(fx.service.pending_runs(), 0, "the run answered and retired");
    assert_eq!(hooks.load(Ordering::Relaxed), 1, "the dock opens for a run");
    cx.read(|cx| {
        let blocks = fx.host.read(cx).get("t1").expect("tab").session.read(cx).blocks();
        assert_eq!(blocks.len(), 1);
        assert!(!blocks[0].running());
        assert_eq!(blocks[0].author, BlockAuthor::Agent, "the run's block carries the agent mark");
        assert_eq!(blocks[0].command, "echo hi", "the command rides the C payload");
    });
    let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
    let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
    assert_eq!(tabs[0].get("last_block"), Some(&json!("t1:0")));
}

#[gpui::test]
fn exit_waits_across_drains(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("mid-nonce", 0, b"hi\r\n".to_vec()));
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let mut reader =
        send_json(&fx, &fx.session.clone(), id, "terminal_run", json!({"command": "echo hi", "tab": "t1"}));
    // The accept thread queues asynchronously (it polls every 50 ms):
    // drain until the run is in flight, then observe it mid-flight.
    for _ in 0..400 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        if fx.service.pending_runs() == 1 {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(fx.service.pending_runs(), 1, "the C arrived, the D has not");
    let mut reply = try_recv(&mut reader, id);
    for _ in 0..400 {
        if reply.is_some() {
            break;
        }
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        reply = try_recv(&mut reader, id);
    }
    let reply = reply.expect("the D closes the run");
    assert_eq!(result(&reply).get("status"), Some(&json!("exited")));
    assert_eq!(fx.service.pending_runs(), 0);
}

#[gpui::test]
fn wait_none_answers_running_and_marks_late(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("late-nonce", 0, b"late output\r\n".to_vec()));
    let out = result(
        &call(cx, &fx, "terminal_run", json!({"command": "echo late", "tab": "t1", "wait": "none"})),
    );
    assert_eq!(out.get("status"), Some(&json!("running")));
    assert_eq!(out.get("block"), Some(&json!("t1:0")));
    assert_eq!(out.get("duration_ms"), Some(&json!(0)));
    assert_eq!(fx.service.pending_runs(), 0, "wait:none never pends");
    for _ in 0..6 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        cx.read(|cx| fx.host.read(cx).get("t1").expect("tab").session.read(cx).pump());
    }
    cx.read(|cx| {
        let blocks = fx.host.read(cx).get("t1").expect("tab").session.read(cx).blocks();
        assert_eq!(blocks.len(), 1);
        assert!(!blocks[0].running(), "drains pumped the close");
        assert_eq!(blocks[0].author, BlockAuthor::Agent, "the late block is still marked");
    });
}

#[gpui::test]
fn timeout_leaves_it_running_and_read_continues(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_responding(
        cx,
        &fx,
        "agent",
        TabOwner::Agent,
        RespondBackend::trickling("tick-nonce", b"partial\r\n".to_vec(), b"tick\r\n".to_vec()),
    );
    let out = result(
        &call(
            cx,
            &fx,
            "terminal_run",
            json!({"command": "sleep 300", "tab": "t1", "timeout_ms": 50}),
        ),
    );
    assert_eq!(out.get("status"), Some(&json!("timeout")));
    assert!(out.get("duration_ms").and_then(Value::as_u64).is_some(), "duration: {out}");
    let output = out.get("output").and_then(Value::as_str).expect("output text");
    assert!(output.contains("partial"), "what arrived so far: {output}");
    let cursor = out.get("cursor").and_then(Value::as_i64).expect("cursor");
    assert_eq!(fx.service.pending_runs(), 0, "timeout stops waiting");
    // A scripted tab has no reader thread of its own.
    for _ in 0..5 {
        cx.read(|cx| fx.host.read(cx).get("t1").expect("tab").session.read(cx).pump());
    }
    let read = result(&call(cx, &fx, "terminal_read", json!({"tab": "t1", "since": cursor})));
    assert_eq!(read.get("running"), Some(&Value::Bool(true)), "the command runs on");
    let output = read.get("output").and_then(Value::as_str).expect("delta text");
    assert!(output.contains("tick"), "what arrived since: {output}");
    assert!(
        read.get("cursor").and_then(Value::as_i64).expect("cursor") > cursor,
        "the cursor advanced: {read}"
    );
    let block = result(&call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t1:0"})));
    assert_eq!(block.get("running"), Some(&Value::Bool(true)));
    assert!(
        block.get("output").and_then(Value::as_str).expect("block text").contains("partial"),
        "block reads see the running block: {block}"
    );
}

#[gpui::test]
fn auto_reuses_idle_and_opens_new_when_busy(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_recording(cx, &fx, "user shell", TabOwner::User, b"test % ".to_vec(), "idle-nonce");
    let out = result(
        &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "auto", "wait": "none"})),
    );
    assert_eq!(out.get("tab"), Some(&json!("t1")), "D43: the idle active tab takes it");
    let busy =
        open_recording(cx, &fx, "busy shell", TabOwner::User, running_script("busy-nonce", "sleep 300"), "busy-nonce");
    assert_eq!(busy, "t2");
    let out = result(
        &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "auto", "wait": "none"})),
    );
    assert_eq!(out.get("tab"), Some(&json!("t3")), "D43: a busy tab never takes a command");
    let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
    let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
    assert_eq!(tabs[2].get("owner"), Some(&json!("agent")), "the fallback tab is the agent's");
    let refused = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t2"}));
    let message = err_text(&refused);
    assert!(
        message.contains("owned by the user") && message.contains("sleep 300"),
        "names it: {message}"
    );
}

#[gpui::test]
fn run_into_an_idle_user_tab_succeeds(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_recording(cx, &fx, "user shell", TabOwner::User, b"test % ".to_vec(), "idle-run-nonce");
    let out = result(
        &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "t1", "wait": "none"})),
    );
    assert_eq!(out.get("tab"), Some(&json!("t1")), "D43: an idle user tab takes the run");
}

#[gpui::test]
fn run_refuses_an_altscreen_user_tab_and_auto_opens_an_agent_one(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_recording(
        cx,
        &fx,
        "person pager",
        TabOwner::User,
        b"\x1b[?1049hless\rlines\r\n:".to_vec(),
        "less-nonce",
    );
    cx.read(|cx| {
        assert!(
            fx.host.read(cx).get("t1").expect("tab").session.read(cx).alt_screen(),
            "the script entered the alternate screen"
        );
    });
    let refused = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t1"}));
    let message = err_text(&refused);
    assert!(
        message.contains("owned by the user") && message.contains("busy"),
        "names it: {message}"
    );
    let out = result(
        &call(cx, &fx, "terminal_run", json!({"command": "true", "tab": "auto", "wait": "none"})),
    );
    assert_eq!(out.get("tab"), Some(&json!("t2")), "auto never takes an alt-screen tab");
    let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
    let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
    assert_eq!(tabs[1].get("owner"), Some(&json!("agent")), "the fallback tab is the agent's");
}

#[gpui::test]
fn send_into_user_tabs_reaches_only_agent_started_prompts(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    // Idle: the person's own prompt — hands off.
    open_recording(cx, &fx, "idle shell", TabOwner::User, b"test % ".to_vec(), "idle-nonce");
    let refused = call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": "x"}));
    assert!(err_text(&refused).contains("owned by the user"), "refusal: {refused}");
    // Busy with the person's own command: a human-authored running
    // block the agent must never type into.
    open_recording(
        cx,
        &fx,
        "person shell",
        TabOwner::User,
        running_script("person-nonce", "ssh prod"),
        "person-nonce",
    );
    let refused = call(cx, &fx, "terminal_send", json!({"tab": "t2", "text": "x"}));
    assert!(err_text(&refused).contains("owned by the user"), "refusal: {refused}");
    // Busy with a command the agent ran there: answering its prompt is
    // the one send a user tab takes.
    open_responding(
        cx,
        &fx,
        "shared shell",
        TabOwner::User,
        RespondBackend::trickling(
            "shared-nonce",
            b"partial\r\n".to_vec(),
            b"tick\r\n".to_vec(),
        ),
    );
    let started = result(
        &call(cx, &fx, "terminal_run", json!({"command": "sleep 300", "tab": "t3", "wait": "none"})),
    );
    assert_eq!(started.get("tab"), Some(&json!("t3")));
    assert_eq!(
        result(&call(cx, &fx, "terminal_send", json!({"tab": "t3", "text": "y", "keys": "enter"}))),
        json!({"ok": true})
    );
    // Agent-owned tabs stay unrestricted, even mid-command.
    open_responding(
        cx,
        &fx,
        "agent shell",
        TabOwner::Agent,
        RespondBackend::trickling("own-nonce", b"partial\r\n".to_vec(), Vec::new()),
    );
    let started = result(
        &call(cx, &fx, "terminal_run", json!({"command": "sleep 300", "tab": "t4", "wait": "none"})),
    );
    assert_eq!(started.get("tab"), Some(&json!("t4")));
    assert_eq!(
        result(&call(cx, &fx, "terminal_send", json!({"tab": "t4", "text": "z"}))),
        json!({"ok": true})
    );
}

#[gpui::test]
fn close_is_refused_for_user_tabs(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_recording(cx, &fx, "user shell", TabOwner::User, b"test % ".to_vec(), "close-nonce");
    let open = result(&call(cx, &fx, "terminal_open", json!({})));
    assert_eq!(open.get("tab"), Some(&json!("t2")));
    let refused = call(cx, &fx, "terminal_close", json!({"tab": "t1"}));
    assert!(err_text(&refused).contains("owned by the user"), "refusal: {refused}");
    let missing = call(cx, &fx, "terminal_close", json!({"tab": "t404"}));
    assert!(err_text(&missing).contains("unknown tab"), "refusal: {missing}");
    assert_eq!(result(&call(cx, &fx, "terminal_close", json!({"tab": "t2"}))), json!({"ok": true}));
    let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
    let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
    assert_eq!(tabs.len(), 1, "only the agent tab closed: {tabs:?}");
    assert_eq!(tabs[0].get("tab"), Some(&json!("t1")));
}

#[gpui::test]
fn tabs_belong_to_the_registered_project(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let other = fx.tmp.path.join("other");
    std::fs::create_dir_all(&other).expect("other root");
    fx.service.register_session("s2", other.clone());
    assert_eq!(
        result(&call_as(cx, &fx, "s2", "terminal_list", json!({}))),
        json!({"tabs": []}),
        "a session sees only its own project's tabs"
    );
    let open = result(&call_as(cx, &fx, "s2", "terminal_open", json!({})));
    assert_eq!(open.get("tab"), Some(&json!("t1")));
    let tabs = result(&call_as(cx, &fx, "s2", "terminal_list", json!({})));
    let tabs = tabs.get("tabs").and_then(Value::as_array).expect("tabs array");
    assert_eq!(tabs[0].get("cwd"), Some(&json!(other.to_string_lossy())));
    let refused = call_as(cx, &fx, "s2", "terminal_read", json!({"tab": "t9"}));
    assert!(err_text(&refused).contains("unknown tab"), "refusal: {refused}");
    let mine = result(&call(cx, &fx, "terminal_list", json!({})));
    assert_eq!(mine.get("tabs").and_then(Value::as_array).expect("tabs").len(), 0);
    let others = call(cx, &fx, "terminal_read", json!({"tab": "t1"}));
    assert!(
        err_text(&others).contains("belongs to another project"),
        "s1 cannot touch s2's tab: {others}"
    );
}

#[gpui::test]
fn run_validates_its_inputs(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let empty = call(cx, &fx, "terminal_run", json!({"command": "   "}));
    assert!(err_text(&empty).contains("command is empty"), "refusal: {empty}");
    let wait = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "wait": "whenever"}));
    assert!(err_text(&wait).contains("wait must be"), "refusal: {wait}");
    let tab = call(cx, &fx, "terminal_run", json!({"command": "echo hi", "tab": "t404"}));
    assert!(err_text(&tab).contains("unknown tab"), "refusal: {tab}");
}

#[gpui::test]
fn send_types_text_and_named_keys(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_recording(cx, &fx, "agent shell", TabOwner::Agent, b"test % ".to_vec(), "send-nonce");
    assert_eq!(
        result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": "hello"}))),
        json!({"ok": true})
    );
    assert_eq!(
        result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "keys": "enter"}))),
        json!({"ok": true})
    );
    assert_eq!(
        result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "keys": ["ctrl-c", "ctrl-d"]}))),
        json!({"ok": true})
    );
    let neither = call(cx, &fx, "terminal_send", json!({"tab": "t1"}));
    assert!(err_text(&neither).contains("needs text or keys"), "refusal: {neither}");
    let bogus = call(cx, &fx, "terminal_send", json!({"tab": "t1", "keys": "bogus"}));
    assert!(err_text(&bogus).contains("unknown key"), "refusal: {bogus}");
    let missing = call(cx, &fx, "terminal_send", json!({"tab": "t404", "text": "hi"}));
    assert!(err_text(&missing).contains("unknown tab"), "refusal: {missing}");
}

#[gpui::test]
fn screen_and_read_report_the_grid(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_recording(
        cx,
        &fx,
        "user shell",
        TabOwner::User,
        b"visible line\r\nsecond\r\ntest % ".to_vec(),
        "screen-nonce",
    );
    let screen = result(&call(cx, &fx, "terminal_screen", json!({"tab": "t1"})));
    assert!(
        screen.get("lines").and_then(Value::as_str).expect("lines").contains("visible line"),
        "screen: {screen}"
    );
    assert_eq!(screen.get("rows"), Some(&json!(32)));
    assert_eq!(screen.get("cols"), Some(&json!(100)));
    assert_eq!(screen.get("alt_screen"), Some(&Value::Bool(false)));
    assert!(screen.get("cursor").and_then(Value::as_object).is_some(), "cursor: {screen}");
    let missing = call(cx, &fx, "terminal_screen", json!({"tab": "t404"}));
    assert!(err_text(&missing).contains("unknown tab"), "refusal: {missing}");
    let read = result(&call(cx, &fx, "terminal_read", json!({"tab": "t1"})));
    assert!(
        read.get("output").and_then(Value::as_str).expect("output").contains("visible line"),
        "read: {read}"
    );
    assert_eq!(read.get("running"), Some(&Value::Bool(false)));
    assert!(read.get("cursor").and_then(Value::as_i64).is_some(), "cursor: {read}");
    let bad_block = call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "zzz"}));
    assert!(err_text(&bad_block).contains("bad block id"), "refusal: {bad_block}");
    let foreign = call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t2:0"}));
    assert!(err_text(&foreign).contains("not in tab"), "refusal: {foreign}");
}

#[gpui::test]
fn terminal_read_dispatch_reads_and_leaves_the_agent_tab_open(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "read-agent-tab");
    open_recording(cx, &fx, "agent shell", TabOwner::Agent, b"kept open\r\ntest % ".to_vec(), "read-nonce");

    let reply = result(&call(cx, &fx, names::TERMINAL_READ, json!({"tab": "t1"})));
    assert!(reply["output"].as_str().is_some_and(|output| output.contains("kept open")), "{reply}");
    assert!(cx.read(|cx| fx.host.read(cx).get("t1").is_some()), "reading keeps the tab open");
}

#[gpui::test]
fn terminal_output_reaches_the_socket_without_being_logged(cx: &mut gpui::TestAppContext) {
    const CHILD: &str = "BAAZ_TEST_TERMINAL_LOG_CHILD";
    const OUTPUT: &str = "terminal-output-test-marker";
    if std::env::var_os(CHILD).is_some() {
        let fx = fixture(cx, "terminal-log-test");
        let bytes = format!("{OUTPUT}\r\ntest % ").into_bytes();
        open_recording(cx, &fx, "agent shell", TabOwner::Agent, bytes, "terminal-log-nonce");
        let reply = result(&call(cx, &fx, names::TERMINAL_READ, json!({"tab": "t1"})));
        assert!(reply["output"].as_str().is_some_and(|text| text.contains(OUTPUT)), "{reply}");
        let reply = result(&call(cx, &fx, names::TERMINAL_SCREEN, json!({"tab": "t1"})));
        assert!(reply["lines"].as_str().is_some_and(|text| text.contains(OUTPUT)), "{reply}");

        let run_bytes = format!("{OUTPUT}\r\n").into_bytes();
        let tab = open_responding(cx, &fx, "run shell", TabOwner::Agent, RespondBackend::new("terminal-run-log-nonce", 0, run_bytes));
        let reply = result(&call(cx, &fx, names::TERMINAL_RUN, json!({"command": "printf test", "tab": tab, "wait": "exit"})));
        assert_eq!(reply["exit_code"], 0, "{reply}");
        assert!(reply["output"].as_str().is_some_and(|text| text.contains(OUTPUT)), "{reply}");
        return;
    }

    // Capture both streams, including direct writes that bypass libtest's capture.
    let module = module_path!().split_once("::").expect("test module path").1;
    let child = std::process::Command::new(std::env::current_exe().expect("test binary"))
        .args(["--exact", &format!("{module}::terminal_output_reaches_the_socket_without_being_logged"), "--nocapture"])
        .env(CHILD, "1")
        .output()
        .expect("run the socket scenario in a test subprocess");
    let stdout = String::from_utf8_lossy(&child.stdout);
    let stderr = String::from_utf8_lossy(&child.stderr);
    assert!(child.status.success() && stdout.contains("1 passed"), "{stdout}\n{stderr}");
    assert!(!stdout.contains(OUTPUT) && !stderr.contains(OUTPUT), "terminal bytes reached a log: {stdout}\n{stderr}");
}

#[gpui::test]
fn output_is_head_and_tail_capped(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    // Trailing newline so the `D` close lands on a fresh line, outside
    // the output range.
    let big = format!("{}{}\r\n", "Q".repeat(20_000), "Z".repeat(20_000));
    open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("cap-nonce", 0, big.into_bytes()));
    let out = result(
        &call(cx, &fx, "terminal_run", json!({"command": "firehose", "tab": "t1", "wait": "exit"})),
    );
    let output = out.get("output").and_then(Value::as_str).expect("output text");
    assert_eq!(output.len(), RUN_OUTPUT_CAP, "runs cap at 4 KB");
    // The grid wraps long lines, so wrap newlines fall out of the
    // comparison; what remains must be one Q run then one Z run, both
    // substantial — head+tail, not head-only.
    assert_head_tail(output, 1500, "runs cap head+tail");
    assert!(out.get("truncated_bytes").and_then(Value::as_u64).expect("count") > 0, "count: {out}");
    let read = result(
        &call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t1:0", "max_bytes": 1_000_000})),
    );
    let output = read.get("output").and_then(Value::as_str).expect("output text");
    assert_eq!(output.len(), READ_MAX, "reads clamp at 32 KB");
    assert_head_tail(output, 12_000, "reads clamp head+tail");
    let small = result(
        &call(cx, &fx, "terminal_read", json!({"tab": "t1", "block": "t1:0", "max_bytes": 8})),
    );
    let output = small.get("output").and_then(Value::as_str).expect("output text");
    assert!(output.len() <= 8, "small caps hold: {small}");
    assert!(small.get("truncated_bytes").and_then(Value::as_u64).expect("count") > 0, "count: {small}");
}

#[gpui::test]
fn malformed_requests_error_and_unknown_tools_name_themselves(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
    stream.set_read_timeout(Some(Duration::from_secs(5))).expect("read timeout");
    stream.write_all(br#"{"id": 501}"#).expect("malformed writes");
    stream.write_all(b"\n").expect("malformed ends");
    stream.flush().expect("malformed flushes");
    let mut reader = BufReader::new(stream.try_clone().expect("socket clones"));
    let mut line = String::new();
    reader.read_line(&mut line).expect("malformed answered");
    let reply: Value = serde_json::from_str(&line).expect("reply parses");
    assert_eq!(reply.get("id"), Some(&json!(501)));
    assert_eq!(reply.get("ok"), Some(&Value::Bool(false)));
    drop(reader);
    drop(stream);
    // The server outlives a bad line: the next connection works.
    assert_eq!(result(&call(cx, &fx, "terminal_list", json!({}))), json!({"tabs": []}));
    let unknown = call(cx, &fx, "frobnicate", json!({}));
    let message = err_text(&unknown);
    assert!(message.contains("unknown tool") && message.contains("terminal_run"), "names: {message}");
}

/// Wrap newlines out, then one Q run into one Z run, both at least
/// `each` long: the shape a head+tail cap leaves behind.
fn assert_head_tail(output: &str, each: usize, what: &str) {
    let flat: String = output.chars().filter(|c| *c != '\n' && *c != '\r').collect();
    let tail = flat.trim_start_matches('Q');
    let head_len = flat.len() - tail.len();
    assert!(head_len >= each && tail.len() >= each, "{what}: {head_len} Q then {} Z", tail.len());
    assert!(tail.chars().all(|c| c == 'Z'), "{what}: the tail is all Z");
}

#[test]
fn cap_bytes_keeps_head_and_tail() {
    let (out, trunc) = cap_bytes("abc", 4096);
    assert_eq!((out.as_str(), trunc), ("abc", 0));
    let text = format!("{}{}", "H".repeat(5000), "T".repeat(5000));
    let (out, trunc) = cap_bytes(&text, 4096);
    assert_eq!(out.len(), 4096);
    assert_eq!(trunc, 10_000 - 4096);
    assert!(out.starts_with("HHH") && out.ends_with("TTT"));
    // A cut landing mid-emoji retreats to the char boundary, and the
    // retreated byte counts as truncated too.
    let text = format!("{}◉{}", "a".repeat(2047), "b".repeat(3000));
    let (out, trunc) = cap_bytes(&text, 4096);
    assert_eq!(out.len(), 4095, "the split head byte falls out");
    assert_eq!(trunc, text.len() - out.len());
    assert!(out.starts_with("aaa") && out.ends_with("bbb"));
}

#[test]
fn strip_ansi_drops_escapes_and_keeps_text() {
    assert_eq!(strip_ansi("\x1b[31mred\x1b[0m plain"), "red plain");
    assert_eq!(strip_ansi("\x1b]8;;https://example.com\x07link"), "link");
    assert_eq!(strip_ansi("a\x1bbc"), "ac");
    assert_eq!(strip_ansi("plain"), "plain");
}

#[test]
fn socket_path_for_names_the_run_socket() {
    assert_eq!(
        socket_path_for(Path::new("/sup"), 42),
        PathBuf::from("/sup/run/terminal-42.sock")
    );
}

#[test]
fn the_contract_lists_eight_tools() {
    assert_eq!(
        TOOL_NAMES,
        [
            "terminal_list",
            "terminal_open",
            "terminal_run",
            "terminal_read",
            "terminal_screen",
            "terminal_send",
            "terminal_close",
            "terminal_stop"
        ]
    );
    assert_eq!((RUN_DEFAULT_TIMEOUT_MS, RUN_MAX_TIMEOUT_MS), (30_000, 600_000));
    assert_eq!((READ_DEFAULT_MAX, READ_MAX), (4_096, 32_768));
    assert_eq!(RUN_OUTPUT_CAP, 4_096);
}

#[test]
fn send_keys_cover_the_contract_set() {
    for key in [
        "enter", "tab", "esc", "up", "down", "left", "right", "backspace", "ctrl-c", "ctrl-d",
        "ctrl-z", "ctrl-l",
    ] {
        assert!(key_bytes_for(key).is_ok(), "{key} has bytes");
    }
    assert!(key_bytes_for("bogus").is_err());
}

/// A real Harness with its own isolated socket: the test args carry a
/// unique short dir and the Harness serves it under a unique fake pid,
/// so this Harness always owns its socket — no ownership loop, no wait
/// on a parallel Harness test holding one pid-wide name.
fn harness_with_socket(
    vc: &mut gpui::VisualTestContext,
    dir: &Path,
) -> gpui::Entity<crate::app::Harness> {
    let harness = vc.update(|window, cx| {
        cx.new(|cx| {
            crate::app::Harness::new(
                crate::Args::test(dir),
                crate::runtime::CaptureToken::default(),
                window,
                cx,
            )
        })
    });
    let owned = vc.update(|_, cx| harness.read(cx).terminal_service.owned);
    assert!(owned, "the isolated Harness owns its terminal socket");
    harness
}

/// A window's Harness, once nothing else holds it, is freed — the
/// service's hooks hold it weakly, so they keep no cycle through the
/// service it owns — and the service's drop removes the socket file.
#[gpui::test]
fn a_released_harness_is_freed_and_its_socket_goes(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let tmp = TmpDir::new();
    let vc = cx.add_empty_window();
    let harness = harness_with_socket(vc, &tmp.path);
    let socket = vc.update(|_, cx| harness.read(cx).terminal_service.socket_path().to_path_buf());
    assert!(socket.exists(), "the Harness bound its socket");
    let weak = harness.downgrade();
    drop(harness);
    vc.run_until_parked();
    assert!(weak.upgrade().is_none(), "the Harness entity is freed");
    assert!(!socket.exists(), "its socket file is removed");
}

/// The quit path: a quit exits without dropping the window, so the quit
/// hook shuts the service down, which removes the socket; a second
/// shut-down and the later drop remove nothing else.
#[gpui::test]
fn shutting_down_at_quit_removes_the_socket(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "quit-1");
    let socket = fx.service.socket_path().to_path_buf();
    assert!(UnixStream::connect(&socket).is_ok(), "the service answers");
    fx.service.shut_down();
    assert!(!socket.exists(), "quit removes the socket");
    std::fs::write(&socket, b"another process's file").expect("a file at the name");
    fx.service.shut_down();
    drop(fx.service);
    assert!(socket.exists(), "a second shut-down and the drop leave the name alone");
}

/// `terminal_run` through the real Harness wiring: the Harness `new`
/// builds, its own activity hook installed, the request over its real
/// socket, and the drain inside a Harness update — exactly the pump
/// task's shape. Before the hook deferred, this died re-entering the
/// Harness (`cannot update baaz::app::Harness while it is already being
/// updated`); the service tests never saw it because their hosts were
/// standalone and their hooks never touched an entity.
#[gpui::test]
fn run_through_the_harness_pump_never_reenters(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let tmp = TmpDir::new();
    let root = tmp.path.clone();
    let vc = cx.add_empty_window();
    let harness = harness_with_socket(vc, &root);
    vc.update(|_, cx| {
        harness.update(cx, |harness, cx| {
            harness.register_terminal_session("t1c", root.clone(), "muse", cx);
            // No session is open behind it to be asked (12.1).
            harness.terminal_service.set_ask_hook(|_, ask| (ask.reply)(Ok(())));
        });
    });
    let host = vc.update(|_, cx| harness.read(cx).terminal_host(cx));
    let tab = vc.update(|_, cx| {
        host.update(cx, |host, cx| {
            host.open_fake(&root, "agent".into(), TabOwner::Agent, Some("t1c".into()), Vec::new(), "t1c-nonce", cx)
        })
    });
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let request = serde_json::to_string(&json!({
        "id": id, "session": "t1c", "token": provider::bridge_token::token_for("t1c"), "tool": "terminal_run",
        "params": {"command": "echo hi-from-harness", "tab": tab, "wait": "none"},
    }))
    .expect("request serializes");
    let socket = vc.update(|_, cx| harness.read(cx).terminal_service.socket_path().to_owned());
    let mut stream = UnixStream::connect(&socket).expect("socket answers");
    stream.set_read_timeout(Some(Duration::from_millis(300))).expect("read timeout");
    stream.write_all(request.as_bytes()).expect("request writes");
    stream.write_all(b"\n").expect("request ends");
    stream.flush().expect("request flushes");
    let mut reader = BufReader::new(stream);
    let mut reply = None;
    for _ in 0..400 {
        // The pump task's exact shape: the service drains inside a
        // Harness update, so a hook that touches the Harness re-enters.
        vc.update(|_, cx| {
            harness.update(cx, |harness, cx| harness.drain_agent_tools(cx));
        });
        reply = try_recv(&mut reader, id);
        if reply.is_some() {
            break;
        }
    }
    let out = result(&reply.expect("terminal_run answered through the Harness pump"));
    assert_eq!(out.get("tab"), Some(&json!(tab)), "the run landed: {out}");
    assert_eq!(out.get("status"), Some(&json!("running")));
    vc.update(|_, cx| {
        assert!(
            crate::layout::Layout::get(cx).terminal_open,
            "the run opens the dock for the person to watch"
        );
    });
}

/// A support dir whose computed socket path runs past the kernel's
/// `sun_path` limit still serves: the service reroutes at a short
/// private path, owns it, and answers a client there.
#[gpui::test]
fn overlong_support_dir_serves_a_short_owned_socket(cx: &mut gpui::TestAppContext) {
    let base = PathBuf::from(format!("/tmp/bt-long-{}", std::process::id()));
    let long = base.join("d".repeat(160));
    let _ = std::fs::remove_dir_all(&base);
    std::fs::create_dir_all(&long).expect("long dir");
    let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);
    let primary = socket_path_for(&long, pid);
    assert!(
        socket_path_len(&primary) > 104,
        "the primary path must really be over the limit, or this proves nothing"
    );
    let host = cx.new(|_| TerminalHost::new());
    let service = TerminalService::start_at(host, &long, pid);
    assert!(service.owned, "the rerouted socket binds");
    let bound = service.socket_path().to_path_buf();
    assert_ne!(bound, primary, "the bound path is the fallback, not the primary");
    assert!(
        socket_path_len(&bound) <= 103,
        "the fallback fits the bind: {}",
        bound.display()
    );
    let name = bound.file_name().and_then(|name| name.to_str()).unwrap_or("");
    assert!(
        name.starts_with("t-") && name.ends_with(".sock"),
        "the fallback is the short private name: {name}"
    );
    assert!(UnixStream::connect(&bound).is_ok(), "a client reaches the fallback socket");
    drop(service);
    let _ = std::fs::remove_dir_all(&base);
}

/// Two Harnesses built in one test both own distinct sockets: the
/// per-Harness isolation holds, so parallel Harness tests never race
/// for one pid-wide name.
#[gpui::test]
fn two_harnesses_in_one_test_both_own_distinct_sockets(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let tmp_a = TmpDir::new();
    let tmp_b = TmpDir::new();
    let vc = cx.add_empty_window();
    let first = harness_with_socket(vc, &tmp_a.path);
    let second = harness_with_socket(vc, &tmp_b.path);
    let (path_a, path_b) = vc.update(|_, cx| {
        (
            first.read(cx).terminal_service.socket_path().to_path_buf(),
            second.read(cx).terminal_service.socket_path().to_path_buf(),
        )
    });
    assert_ne!(path_a, path_b, "each Harness serves its own socket");
    for path in [&path_a, &path_b] {
        assert!(UnixStream::connect(path).is_ok(), "both sockets answer: {}", path.display());
    }
}

/// The Claude Code and Codex relays point at the socket the service
/// actually bound — not a recomputed support-dir path.
#[gpui::test]
fn relay_sockets_equal_the_bound_service_socket(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let tmp = TmpDir::new();
    let vc = cx.add_empty_window();
    let harness = harness_with_socket(vc, &tmp.path);
    let socket = vc.update(|_, cx| harness.read(cx).terminal_service.socket_path().to_path_buf());
    let stale = socket_path_for(&crate::store::support_dir(), std::process::id());
    assert_ne!(
        socket, stale,
        "the isolated Harness does not serve the recomputed production name"
    );
    assert_eq!(
        crate::providers::terminal_relay(&socket).socket,
        socket,
        "every lane's relay (each adapter's, through its spawn) points at the bound socket"
    );
}

/// Sends a tool call without waiting for its reply.
pub(super) fn bsend(fx: &Fixture, session: &str, tool: &str, params: Value) -> (BufReader<UnixStream>, u64) {
    let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
    let request = json!({"id": id, "session": session, "token": provider::bridge_token::token_for(session), "tool": tool, "params": params}).to_string();
    let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
    stream.set_read_timeout(Some(Duration::from_millis(5))).expect("read timeout");
    stream.write_all(request.as_bytes()).expect("request writes");
    stream.write_all(b"\n").expect("request ends");
    stream.flush().expect("request flushes");
    (BufReader::new(stream), id)
}

/// Drains until the reply to `id` lands.
pub(super) fn breceive(cx: &mut gpui::TestAppContext, fx: &Fixture, reader: &mut BufReader<UnixStream>, id: u64) -> Value {
    for _ in 0..2000 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        if let Some(reply) = try_recv(reader, id) {
            return reply;
        }
    }
    panic!("no reply after draining");
}

/// Drains until `check` passes.
pub(super) fn drain_until(cx: &mut gpui::TestAppContext, fx: &Fixture, mut check: impl FnMut() -> bool) {
    // The call arrives on the service's real socket thread: wait by the
    // clock. A fixed count of passes could all run before that thread
    // was scheduled, and failed by chance.
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while std::time::Instant::now() < deadline {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        if check() {
            return;
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    panic!("the condition never came true");
}

// ── tasks ─────────────────────────────────────────────

/// `session`'s tasks as rows, after one host poll.
fn polled_rows(cx: &mut gpui::TestAppContext, fx: &Fixture, session: &str) -> Vec<super::super::tasks::TaskRow> {
    cx.update(|cx| fx.host.update(cx, |host, cx| host.poll_tasks(cx)));
    cx.read(|cx| fx.host.read(cx).tasks.rows(session, Instant::now()))
}

/// A `terminal_run` becomes the session's task: running while its block
/// runs, then its exit code; the sidebar count follows.
#[gpui::test]
fn a_run_through_the_tools_is_a_task_with_its_command_and_exit(cx: &mut gpui::TestAppContext) {
    use super::super::tasks::TaskState;
    let fx = fixture(cx, "s1");
    open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("task-nonce", 3, b"boom\r\n".to_vec()));
    let out = result(&call(cx, &fx, "terminal_run", json!({"command": "pnpm lint", "tab": "t1", "wait": "exit"})));
    assert_eq!(out.get("exit_code"), Some(&json!(3)));
    let rows = polled_rows(cx, &fx, "s1");
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].command, "pnpm lint");
    assert_eq!(rows[0].state, TaskState::Exited(3));
    assert_eq!(rows[0].state.label(), "exited 3");
    assert_eq!(rows[0].tab.as_deref(), Some("t1"), "a row opens its tab");
    assert!(cx.read(|cx| fx.host.read(cx).tasks.running_counts().is_empty()), "nothing runs now");
    assert!(polled_rows(cx, &fx, "someone-else").is_empty(), "tasks are the session's own");
}

/// A run still going counts toward the row's "N commands".
#[gpui::test]
fn a_run_left_running_counts_for_its_session(cx: &mut gpui::TestAppContext) {
    use super::super::tasks::TaskState;
    let fx = fixture(cx, "s1");
    open_responding(
        cx,
        &fx,
        "agent",
        TabOwner::Agent,
        RespondBackend::trickling("count-nonce", b"listening\r\n".to_vec(), b".".to_vec()),
    );
    let out = result(&call(cx, &fx, "terminal_run", json!({"command": "pnpm dev", "tab": "t1", "wait": "none"})));
    assert_eq!(out.get("status"), Some(&json!("running")));
    let rows = polled_rows(cx, &fx, "s1");
    assert_eq!(rows[0].state, TaskState::Running);
    assert_eq!(cx.read(|cx| fx.host.read(cx).tasks.running_counts()), vec![("s1".to_owned(), 1)]);
    // A server left running keeps its agent mark and does not
    // keep the pump awake.
    cx.update(|cx| fx.service.drain(cx, &unjudged));
    assert_eq!(fx.service.pace(), None, "nothing is waiting");
    assert_eq!(cx.read(|cx| fx.host.read(cx).get("t1").expect("tab").session.read(cx).blocks()[0].author), BlockAuthor::Agent);
    // A scripted tab has no shell of its own: Stop refuses, says why,
    // and signals nothing.
    let id = rows[0].id;
    let refused = cx.update(|cx| fx.host.update(cx, |host, cx| host.stop_task(id, cx)));
    assert!(refused.is_err_and(|why| why.contains("no process group")), "nothing to signal");
    assert_eq!(polled_rows(cx, &fx, "s1")[0].state, TaskState::Running, "still running, not stopped");
}

/// A command line typed at the prompt of a tab the agent opened is a
/// task; text without Enter, an answer to a running program, and the
/// person's own tab are not.
#[gpui::test]
fn a_command_typed_into_an_idle_agent_tab_is_a_task_and_an_answer_is_not(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    open_responding(cx, &fx, "agent", TabOwner::Agent, RespondBackend::new("send-nonce", 0, b"ok\r\n".to_vec()));
    result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": "npm run"})));
    assert!(polled_rows(cx, &fx, "s1").is_empty(), "no Enter: still being typed");
    result(&call(cx, &fx, "terminal_send", json!({"tab": "t1", "text": " dev", "keys": ["enter"]})));
    let rows = polled_rows(cx, &fx, "s1");
    assert_eq!(rows.iter().map(|row| row.command.as_str()).collect::<Vec<_>>(), vec![" dev".trim()], "the line sent with Enter");
    // A busy agent tab: what it is sent answers the running program.
    let busy = open_recording(cx, &fx, "busy", TabOwner::Agent, running_script("busy-nonce", "read name"), "busy-nonce");
    result(&call(cx, &fx, "terminal_send", json!({"tab": busy, "text": "ada", "keys": ["enter"]})));
    assert_eq!(polled_rows(cx, &fx, "s1").len(), 1, "an answer is not a task");
}

#[gpui::test]
fn terminal_approval_previews_only_the_new_keys_in_a_busy_tab(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let busy = open_recording(cx, &fx, "pager", TabOwner::Agent, running_script("pager", "/usr/bin/less README.md"), "pager");
    let idle = open_recording(cx, &fx, "shell", TabOwner::Agent, vec![], "shell");
    for tab in [&busy, &idle] {
        result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "G"})));
    }
    cx.update(|cx| {
        assert_eq!(fx.service.lines_after(&idle, "q", cx), ["Gq"]);
        assert_eq!(fx.service.lines_after(&busy, "q", cx), ["q"]);
        assert_eq!(fx.service.guard_lines(&busy, "q", cx), ["Gq", "q"]);
    });
    let asks = Arc::new(std::sync::Mutex::new(Vec::new()));
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| held.lock().expect("asks").push(ask));
    let (mut reader, id) = bsend(&fx, "s1", "terminal_send", json!({"tab": busy, "text": "q"}));
    drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
    let ask = asks.lock().expect("asks").pop().expect("one question");
    assert_eq!(ask.runs, Runs::Keys { program: Some("less".into()), preview: "q".into(), target: "q".into() });
    assert_eq!(ask.command, "Gq", "a decision stays tied to all guarded input");
    (ask.reply)(Ok(()));
    result(&breceive(cx, &fx, &mut reader, id));
}

/// A backend that keeps every byte written to it in a log the test
/// holds, and never answers: what reached the tab, and nothing else.
struct LoggedBackend {
    log: Arc<std::sync::Mutex<Vec<u8>>>,
}

impl TerminalBackend for LoggedBackend {
    fn spawn(&mut self, _shell: &str, _cwd: &Path) -> std::io::Result<()> {
        Ok(())
    }

    fn write(&mut self, bytes: &[u8]) {
        self.log.lock().expect("log").extend_from_slice(bytes);
    }

    fn resize(&mut self, _cols: u16, _rows: u16) {}

    fn poll(&mut self) -> Vec<TermEvent> {
        Vec::new()
    }
}

/// docs/90 4.10: a CLI plugin install or MCP add an agent sends
/// through `terminal_run` or `terminal_send` — bare, chained, by path,
/// under `sh -c` — is refused with the one refusal every provider gives,
/// before a tab is opened or a byte typed; an allowed command still runs
/// and allowed text is still typed.
#[gpui::test]
fn an_agents_install_command_is_refused_before_anything_is_typed(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let root = fx.root.clone();
    let origin = Some(fx.session.clone());
    let backend = LoggedBackend { log: log.clone() };
    let tab = cx.update(|cx| {
        fx.host.update(cx, |host, cx| {
            let session = TerminalSession::new(Box::new(backend), 100, 32).with_nonce("guard-nonce");
            host.open_session(&root, "agent".into(), TabOwner::Agent, origin, session, cx)
        })
    });
    let typed = || String::from_utf8_lossy(&log.lock().expect("log")).into_owned();
    let before = typed();
    for command in [
        "codex plugin add github@openai",
        "cd /tmp && codex plugin marketplace add a/b",
        "/opt/homebrew/bin/claude plugin install x@y",
        "true; claude mcp add-json s {}",
        "zsh -lc 'codex mcp add docs -- npx docs-mcp'",
    ] {
        for tab_arg in [tab.as_str(), "auto", "new"] {
            let refused = call(cx, &fx, "terminal_run", json!({"command": command, "tab": tab_arg, "wait": "none"}));
            assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "{command} in {tab_arg}: {refused}");
        }
        let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "text": command, "keys": ["enter"]}));
        assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "send {command}: {refused}");
        let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "text": format!("{command}\n")}));
        assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "send {command} with a newline: {refused}");
    }
    assert_eq!(typed(), before, "nothing was typed");
    let tabs = result(&call(cx, &fx, "terminal_list", json!({})));
    assert_eq!(tabs["tabs"].as_array().map(Vec::len), Some(1), "no tab opened for a refused run: {tabs}");
    assert!(polled_rows(cx, &fx, "s1").is_empty(), "a refused command is no task");
    // Reads and the person's business still pass.
    let ran = result(&call(cx, &fx, "terminal_run", json!({"command": "codex mcp list", "tab": tab, "wait": "none"})));
    assert_eq!(ran["status"], json!("running"), "{ran}");
    assert!(typed().contains("codex mcp list"), "an allowed command is typed: {:?}", typed());
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "echo claude plugin"})));
    assert!(typed().contains("echo claude plugin"), "allowed text is typed: {:?}", typed());
}

/// docs/90 12.1: every command and every typed line waits for the
/// harness, as the line the terminal would run; stopping, moving about
/// and reading never do; a call the tool refuses asks nobody; and a line
/// that changed while it waited is asked about again.
#[gpui::test]
fn every_command_waits_for_the_harness_and_reading_never_does(cx: &mut gpui::TestAppContext) {
    let fx = fixture_unasked(cx, "s1");
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (root, origin, backend) = (fx.root.clone(), Some(fx.session.clone()), LoggedBackend { log: log.clone() });
    let (tab, persons) = cx.update(|cx| {
        fx.host.update(cx, |host, cx| {
            let quiet = LoggedBackend { log: Default::default() };
            (
                host.open_session(&root, "agent".into(), TabOwner::Agent, origin, TerminalSession::new(Box::new(backend), 100, 32).with_nonce("ask-nonce"), cx),
                host.open_session(&root, "mine".into(), TabOwner::User, None, TerminalSession::new(Box::new(quiet), 100, 32).with_nonce("own-nonce"), cx),
            )
        })
    });
    let typed = || String::from_utf8_lossy(&log.lock().expect("log")).into_owned();
    let asks: Arc<std::sync::Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| held.lock().expect("asks").push(ask));
    let next = |cx: &mut gpui::TestAppContext| {
        drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
        asks.lock().expect("asks").pop().expect("an ask")
    };
    for (tool, params, command) in [
        ("terminal_run", json!({"command": "ls -la", "tab": tab, "wait": "none"}), "ls -la"),
        ("terminal_send", json!({"tab": tab, "text": "rm -r bui"}), "rm -r bui"),
        ("terminal_send", json!({"tab": tab, "keys": ["enter"]}), "press enter"),
    ] {
        let (mut reader, id) = bsend(&fx, "s1", tool, params);
        let ask = next(cx);
        assert_eq!((ask.kind, ask.command.as_str(), ask.session.as_str()), (AskKind::Command, command, "s1"));
        assert_eq!(typed(), "", "nothing is typed while the person decides");
        (ask.reply)(Err("the person said no".into()));
        assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "the person said no");
    }
    assert_eq!(typed(), "");
    // Free: reading, and keys that stop or move about.
    for (tool, params) in [
        ("terminal_list", json!({})),
        ("terminal_read", json!({"tab": tab})),
        ("terminal_screen", json!({"tab": tab})),
        ("terminal_send", json!({"tab": tab, "keys": ["ctrl-c", "up"]})),
    ] {
        result(&call(cx, &fx, tool, params));
    }
    // Refused by the tool: nobody is asked.
    for (tool, params) in [
        ("terminal_run", json!({"command": "  "})),
        ("terminal_run", json!({"command": "claude plugin install x@y"})),
        ("terminal_send", json!({"tab": persons, "text": "ls", "keys": ["enter"]})),
        ("terminal_send", json!({"tab": "t999", "text": "ls"})),
    ] {
        err_text(&call(cx, &fx, tool, params));
    }
    assert!(asks.lock().expect("asks").is_empty());
    // Allowed for `make`, but by then `make` would run something else.
    let (mut first, first_id) = bsend(&fx, "s1", "terminal_send", json!({"tab": tab, "text": "make\n"}));
    let make = next(cx);
    assert_eq!(make.command, "make");
    let (mut second, second_id) = bsend(&fx, "s1", "terminal_send", json!({"tab": tab, "text": "rm x; "}));
    (next(cx).reply)(Ok(()));
    result(&breceive(cx, &fx, &mut second, second_id));
    (make.reply)(Ok(()));
    let again = next(cx);
    assert_eq!(again.command, "rm x; make", "asked again, about the line as it is now");
    (again.reply)(Ok(()));
    result(&breceive(cx, &fx, &mut first, first_id));
    assert!(typed().contains("make"));
    // Closing is free.
    result(&call(cx, &fx, "terminal_close", json!({"tab": tab})));
    assert!(asks.lock().expect("asks").is_empty());
}

/// What is asked about several lines at once is the worst of them,
/// wherever it stands.
#[test]
fn the_worst_line_of_a_paste_is_the_one_asked_about() {
    use provider::shell_guard::Push;
    let asks = |lines: &[&str]| {
        let typed = Typed { runs: Runs::Terminal, lines: lines.iter().map(|line| (*line).to_owned()).collect(), enters: true, keys: String::new(), types: true };
        typed.asks(&HashMap::new())
    };
    for lines in [["git push origin main", "git push --force"], ["git push --force", "git push origin main"]] {
        assert_eq!(asks(&lines), Some((AskKind::Push(Push::Force), "git push --force".to_owned())));
    }
    assert_eq!(asks(&["ls", "git push", "make"]), Some((AskKind::Push(Push::Plain), "git push".to_owned())));
    assert_eq!(asks(&["ls", "make"]), Some((AskKind::Command, "ls".to_owned())));
}

/// docs/90 11.8: a push through the terminal tools waits for the
/// harness before anything is typed — run whole, or typed in pieces —
/// and is typed on a yes, refused on a no. (addendum) An install
/// split across calls is refused at the piece that completes it, and a
/// recalled line's Enter comes in a call of its own.
#[gpui::test]
fn a_push_waits_for_an_answer_and_a_line_is_checked_whole(cx: &mut gpui::TestAppContext) {
    let fx = fixture_unasked(cx, "s1");
    let log = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (root, origin, backend) = (fx.root.clone(), Some(fx.session.clone()), LoggedBackend { log: log.clone() });
    let tab = cx.update(|cx| {
        fx.host.update(cx, |host, cx| {
            host.open_session(&root, "agent".into(), TabOwner::Agent, origin, TerminalSession::new(Box::new(backend), 100, 32).with_nonce("push-nonce"), cx)
        })
    });
    let typed = || String::from_utf8_lossy(&log.lock().expect("log")).into_owned();
    // Nobody to ask: refused, nothing typed.
    let refused = call(cx, &fx, "terminal_run", json!({"command": "git push", "tab": tab, "wait": "none"}));
    assert!(err_text(&refused).contains("nobody can be asked"), "{refused}");
    let asks: Arc<std::sync::Mutex<Vec<TerminalAsk>>> = Default::default();
    let held = asks.clone();
    fx.service.set_ask_hook(move |_, ask| match ask.kind {
        AskKind::Push(_) => held.lock().expect("asks").push(ask),
        AskKind::Command | AskKind::DesktopApp(_) | AskKind::DesktopPress | AskKind::DesktopFront | AskKind::DesktopLaunch | AskKind::DesktopLaunchInProject => (ask.reply)(Ok(())),
    });
    let wait_ask = |cx: &mut gpui::TestAppContext, command: &str| {
        drain_until(cx, &fx, || !asks.lock().expect("asks").is_empty());
        let ask = asks.lock().expect("asks").pop().expect("an ask");
        assert_eq!((ask.session.as_str(), ask.command.as_str()), ("s1", command));
        ask
    };
    let (mut reader, id) = bsend(&fx, "s1", "terminal_run", json!({"command": "git merge x && git push origin main", "tab": tab, "wait": "none"}));
    let ask = wait_ask(cx, "git merge x && git push origin main");
    assert_eq!(typed(), "", "nothing is typed while the person decides");
    (ask.reply)(Err("the person said no".into()));
    assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "the person said no");
    assert_eq!(typed(), "");
    let (mut reader, id) = bsend(&fx, "s1", "terminal_run", json!({"command": "git push", "tab": tab, "wait": "none"}));
    (wait_ask(cx, "git push").reply)(Ok(()));
    assert_eq!(result(&breceive(cx, &fx, &mut reader, id))["status"], json!("running"));
    assert!(typed().contains("git push"), "{:?}", typed());
    // docs/90 12.2: an alias of the repo is looked up first, and one that
    // replaces what is there is told apart.
    for args in [["init", "-q", "."], ["config", "alias.zz", "push --force"]] {
        assert!(std::process::Command::new("git").current_dir(&fx.root).args(args).status().expect("git").success());
    }
    let (mut reader, id) = bsend(&fx, "s1", "terminal_run", json!({"command": "git zz", "tab": tab, "wait": "none"}));
    let ask = wait_ask(cx, "git zz");
    assert_eq!(ask.kind, AskKind::Push(provider::shell_guard::Push::Force));
    (ask.reply)(Err("no".into()));
    assert_eq!(err_text(&breceive(cx, &fx, &mut reader, id)), "no");
    // In pieces: the Enter asks, about the whole line.
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "git pu"})));
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "shh", "keys": ["backspace"]})));
    let (mut reader, id) = bsend(&fx, "s1", "terminal_send", json!({"tab": tab, "keys": ["enter"]}));
    (wait_ask(cx, "git push").reply)(Ok(()));
    result(&breceive(cx, &fx, &mut reader, id));
    // The Enter cleared the line: the next one starts afresh.
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "git status", "keys": ["enter"]})));
    // An install in pieces, by send or by a run after a send.
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "codex plu"})));
    let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "gin add x", "keys": ["enter"]}));
    assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL);
    for tab_arg in [tab.as_str(), "auto"] {
        let refused = call(cx, &fx, "terminal_run", json!({"command": "gin add x", "tab": tab_arg, "wait": "none"}));
        assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL, "{tab_arg}");
    }
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["ctrl-c"]})));
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "text": "gin add x"})));
    result(&call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["ctrl-c"]})));
    let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["up", "enter"]}));
    assert!(err_text(&refused).contains("its own call"), "{refused}");
    assert!(asks.lock().expect("asks").is_empty());
}

/// docs/90 11.8 (addendum): a line the shell recalled or completed
/// is read off the prompt, so its bare Enter is checked too.
#[gpui::test]
fn a_recalled_line_is_checked_as_the_shell_drew_it(cx: &mut gpui::TestAppContext) {
    let fx = fixture(cx, "s1");
    let bytes = b"\x1b]133;A;k=draw-nonce\x07~/repo main % \x1b]133;B;k=draw-nonce\x07claude plugin install x@y".to_vec();
    let tab = open_recording(cx, &fx, "drawn", TabOwner::Agent, bytes, "draw-nonce");
    let refused = call(cx, &fx, "terminal_send", json!({"tab": tab, "keys": ["enter"]}));
    assert_eq!(err_text(&refused), provider::shell_guard::OWNER_CONFIG_REFUSAL);
}

/// docs/90 4.10: the check is the agent's socket path only — the two
/// tools that type for an agent. Nothing the person types in the dock
/// (the grid's own keys, a block rerun, Run, the setup sheet) passes
/// through it.
#[test]
fn only_the_agents_terminal_tools_check_the_refusal_list() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut callers = Vec::new();
    let mut stack = vec![src.clone()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).expect("src reads").filter_map(Result::ok) {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().is_some_and(|ext| ext == "rs")
                && !path.ends_with("terminal/service/tests.rs")
            {
                let text = std::fs::read_to_string(&path).expect("source reads");
                let code = text.split("mod tests {").next().unwrap_or(&text);
                for _ in code.matches("refuses_owner_config(") {
                    callers.push(path.strip_prefix(&src).expect("under src").to_string_lossy().into_owned());
                }
            }
        }
    }
    callers.sort();
    // In agent_checks: a check an agent supplies, the project's own, and
    // whether that one waits for the person (a refused one is never asked).
    // In start: each proof a reviewer is to be given the output of.
    // In walks: the project's run, which Baaz starts to look at its screens.
    assert_eq!(callers, ["agent_checks.rs", "agent_checks.rs", "agent_checks.rs", "orchestra/start.rs", "terminal/service.rs", "walks.rs"], "what types, asks about or runs a check for an agent, nothing else");
    let service = std::fs::read_to_string(src.join("terminal/service.rs")).expect("service reads");
    let body = &service[service.find("    fn execute(").expect("execute")..service.find("    /// What `job` would type").expect("typed_in")];
    assert!(body.contains("self.owner_config_line("), "checked before a tool runs");
}

/// docs/90 5.9: two sessions of one project — a main session
/// and a worktree one — each see whose tab is whose (`owner` is
/// `agent`, never a provider; `session`; `mine`); an agent stops its own
/// job by handle (SIGINT reaches the job, the shell stays) and is
/// refused another session's tab and the person's; the owner map follows
/// a lane's new id and an ended worker's lead, and is cleared when the
/// session leaves the list.
#[gpui::test]
fn an_agent_stops_its_own_jobs_and_only_those(cx: &mut gpui::TestAppContext) {
    if !Path::new("/bin/zsh").exists() {
        return;
    }
    let fx = fixture(cx, "s-main");
    fx.service.register_session("s-tree", fx.root.clone());
    let config = aui_terminal::PtyConfig::new("/bin/zsh", fx.root.clone()).without_user_rc();
    let root = fx.root.clone();
    let (mine, theirs, persons) = cx.update(|cx| {
        fx.host.update(cx, |host, cx| {
            (
                host.open_config(&root, &config, TabOwner::Agent, Some("s-main".into()), cx),
                host.open_config(&root, &config, TabOwner::Agent, Some("s-tree".into()), cx),
                host.open_config(&root, &config, TabOwner::User, None, cx),
            )
        })
    });
    let listed = |cx: &mut gpui::TestAppContext, who: &str| -> Vec<Value> {
        result(&call_as(cx, &fx, who, "terminal_list", json!({})))["tabs"].as_array().cloned().unwrap_or_default()
    };
    let row = |tabs: &[Value], id: &str| tabs.iter().find(|t| t["tab"] == id).cloned().expect("listed");
    let tabs = listed(cx, "s-main");
    assert_eq!((row(&tabs, &mine)["owner"].clone(), row(&tabs, &mine)["session"].clone(), row(&tabs, &mine)["mine"].clone()), (json!("agent"), json!("s-main"), json!(true)));
    assert_eq!((row(&tabs, &theirs)["session"].clone(), row(&tabs, &theirs)["mine"].clone()), (json!("s-tree"), json!(false)));
    assert_eq!((row(&tabs, &persons)["owner"].clone(), row(&tabs, &persons)["mine"].clone()), (json!("user"), json!(false)));
    assert_eq!(row(&listed(cx, "s-tree"), &theirs)["mine"], json!(true), "the worktree session sees its own");

    // Both run a server; the worktree session cannot stop the main one's.
    for (who, tab) in [("s-main", &mine), ("s-tree", &theirs)] {
        result(&call_as(cx, &fx, who, "terminal_run", json!({"command": "sleep 60", "tab": tab, "wait": "none"})));
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let group_of = |cx: &mut gpui::TestAppContext, tab: &str| {
        let shell = cx.read(|cx| fx.host.read(cx).get(tab).and_then(|t| t.shell_pid)).expect("a real shell");
        provider::runtime::foreground_group(shell as i32)
    };
    let (main_group, tree_group) = loop {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        if let (Some(a), Some(b)) = (group_of(cx, &mine), group_of(cx, &theirs)) {
            break (a, b);
        }
        assert!(Instant::now() < deadline, "the servers never took the foreground");
        std::thread::sleep(Duration::from_millis(50));
    };
    let refused = err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": mine})));
    assert!(refused.contains("another session"), "{refused}");
    let refused = err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": persons})));
    assert!(refused.contains("the person's"), "{refused}");
    let stopped = result(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": theirs})));
    assert_eq!(stopped["group"], json!(tree_group), "{stopped}");
    // The signals go off the UI thread.
    cx.run_until_parked();
    let gone = Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only asks.
    while unsafe { libc::kill(-tree_group, 0) } == 0 {
        assert!(Instant::now() < gone, "SIGINT ended the worktree session's server");
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: signal 0 only asks.
    assert_eq!(unsafe { libc::kill(-main_group, 0) }, 0, "the main session's server survives");
    assert!(cx.read(|cx| fx.host.read(cx).get(&theirs).is_some()), "the tab stays");
    let idle = err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": theirs})));
    assert!(idle.contains("nothing is running"), "{idle}");

    // The idle tab is the next session's that runs in it, and an
    // agent stops its own command in the person's tab too.
    for tab in [&theirs, &persons] {
        result(&call_as(cx, &fx, "s-main", "terminal_run", json!({"command": "sleep 60", "tab": tab, "wait": "none"})));
        let deadline = Instant::now() + Duration::from_secs(15);
        while group_of(cx, tab).is_none() {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            assert!(Instant::now() < deadline, "the command never took the foreground");
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!err_text(&call_as(cx, &fx, "s-tree", "terminal_stop", json!({"tab": tab}))).is_empty(), "not the other session's");
        result(&call_as(cx, &fx, "s-main", "terminal_stop", json!({"tab": tab})));
        cx.run_until_parked();
        let gone = Instant::now() + Duration::from_secs(10);
        while group_of(cx, tab).is_some() {
            assert!(Instant::now() < gone, "its own command ends");
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    cx.update(|cx| fx.host.update(cx, |host, _| host.claim_tab(&theirs, "s-tree")));

    // The owner map: a lane's new id, a worker's end, the session gone.
    cx.update(|cx| fx.service.alias_session("s-main", "s-main-2", cx));
    fx.service.register_session("s-main-2", fx.root.clone());
    assert_eq!(row(&listed(cx, "s-main-2"), &mine)["mine"], json!(true), "the tab follows the lane's id");
    cx.update(|cx| fx.host.update(cx, |host, _| host.rehome_tabs("s-tree", "s-main-2")));
    assert_eq!(row(&listed(cx, "s-main-2"), &theirs)["mine"], json!(true), "an ended worker's tabs are its lead's");
    cx.update(|cx| fx.host.update(cx, |host, cx| host.forget_tasks(&["s-main-2".to_owned()], cx)));
    let tabs = listed(cx, "s-main-2");
    assert_eq!((row(&tabs, &mine)["session"].clone(), row(&tabs, &mine)["mine"].clone()), (Value::Null, json!(false)), "a session that left owns nothing");
    assert!(err_text(&call_as(cx, &fx, "s-main-2", "terminal_stop", json!({"tab": mine}))).contains("another session"));
    // The test's own leftover server.
    provider::runtime::end_groups(&[main_group], Duration::from_millis(300));
}

/// The real thing: a shell in a pty, a command that ignores SIGTERM and
/// leaves a second process in its group. Stop ends the whole group —
/// SIGKILL after the grace — the task reads `stopped`, and the shell
/// itself stays.
#[gpui::test]
fn stop_ends_the_tasks_process_group_and_the_shell_stays(cx: &mut gpui::TestAppContext) {
    use super::super::tasks::TaskState;
    if !Path::new("/bin/zsh").exists() {
        // No zsh on this machine: nothing to drive (no log line: the
        // no-logging ratchet scans this whole file).
        return;
    }
    let fx = fixture(cx, "s1");
    let config = aui_terminal::PtyConfig::new("/bin/zsh", fx.root.clone()).without_user_rc();
    let root = fx.root.clone();
    let tab = cx.update(|cx| {
        fx.host.update(cx, |host, cx| host.open_config(&root, &config, TabOwner::Agent, Some("s1".into()), cx))
    });
    let shell = cx.read(|cx| fx.host.read(cx).get(&tab).and_then(|tab| tab.shell_pid)).expect("a real shell");
    let command = "sh -c 'trap \"\" TERM; sleep 60 & echo \"$$ $!\" > stop-group-members; sleep 60'";
    result(&call(cx, &fx, "terminal_run", json!({"command": command, "tab": tab, "wait": "none"})));
    // Wait (real time: the shell is real) until the command holds the
    // terminal's foreground in a group of its own.
    let deadline = Instant::now() + Duration::from_secs(15);
    let (id, group) = loop {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        let rows = polled_rows(cx, &fx, "s1");
        let group = cx.read(|cx| fx.host.read(cx).tasks.running_groups().first().copied());
        if let (Some(row), Some(group)) = (rows.first(), group) {
            break (row.id, group);
        }
        assert!(Instant::now() < deadline, "the command never took the foreground: {rows:?}");
        std::thread::sleep(Duration::from_millis(50));
    };
    // The foreground shell announces its own PID and its background sleep's
    // PID after forking. Check both directly, even on a host which restricts
    // listing other processes.
    let members_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let members = std::fs::read_to_string(fx.root.join("stop-group-members")).unwrap_or_default();
        let pids: Vec<i32> = members.split_whitespace().filter_map(|word| word.parse().ok()).collect();
        // SAFETY: getpgid only queries the process group of each fixture PID.
        if pids.len() == 2 && pids[0] != pids[1] && pids.iter().all(|pid| unsafe { libc::getpgid(*pid) } == group) {
            break;
        }
        assert!(Instant::now() < members_deadline, "the group never held the background sleep too");
        std::thread::sleep(Duration::from_millis(50));
    }
    let started = Instant::now();
    let stopped = cx.update(|cx| fx.host.update(cx, |host, cx| host.stop_task(id, cx)));
    assert_eq!(stopped, Ok(group));
    cx.run_until_parked();
    assert!(started.elapsed() >= super::super::tasks::STOP_GRACE, "SIGTERM was ignored, so SIGKILL ended it after the grace");
    // No process of the group survives. Killed members stay visible to
    // `kill(-group, 0)` as zombies until their parent reaps them, so the
    // check polls (a single read right after SIGKILL raced the reaping).
    let gone_deadline = Instant::now() + Duration::from_secs(10);
    // SAFETY: signal 0 only asks.
    while unsafe { libc::kill(-group, 0) } == 0 {
        assert!(Instant::now() < gone_deadline, "a process of the group survives");
        std::thread::sleep(Duration::from_millis(50));
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        let rows = polled_rows(cx, &fx, "s1");
        if rows[0].state == TaskState::Stopped {
            break;
        }
        assert!(Instant::now() < deadline, "the task never read stopped: {rows:?}");
        std::thread::sleep(Duration::from_millis(50));
    }
    // SAFETY: signal 0 only asks.
    assert_eq!(unsafe { libc::kill(shell as i32, 0) }, 0, "the tab's shell stays");
    assert!(cx.read(|cx| fx.host.read(cx).tasks.running_counts().is_empty()));
    cx.update(|cx| fx.host.update(cx, |host, cx| host.close(&tab, cx)));
}

/// Quitting ends what still runs: a server that ignores the hang-up and
/// SIGTERM alike does not outlive the app.
#[gpui::test]
fn quitting_ends_every_running_tasks_group(cx: &mut gpui::TestAppContext) {
    if !Path::new("/bin/zsh").exists() {
        // No zsh on this machine: nothing to drive (no log line: the
        // no-logging ratchet scans this whole file).
        return;
    }
    let fx = fixture(cx, "s1");
    let config = aui_terminal::PtyConfig::new("/bin/zsh", fx.root.clone()).without_user_rc();
    let root = fx.root.clone();
    let tab = cx.update(|cx| {
        fx.host.update(cx, |host, cx| host.open_config(&root, &config, TabOwner::Agent, Some("s1".into()), cx))
    });
    result(&call(cx, &fx, "terminal_run", json!({"command": "sh -c 'trap \"\" TERM HUP; sleep 60'", "tab": tab, "wait": "none"})));
    let deadline = Instant::now() + Duration::from_secs(15);
    let group = loop {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        polled_rows(cx, &fx, "s1");
        if let Some(group) = cx.read(|cx| fx.host.read(cx).tasks.running_groups().first().copied()) {
            break group;
        }
        assert!(Instant::now() < deadline, "the command never took the foreground");
        std::thread::sleep(Duration::from_millis(50));
    };
    cx.read(|cx| fx.host.read(cx).end_all_tasks(cx));
    // SAFETY: signal 0 only asks.
    assert_ne!(unsafe { libc::kill(-group, 0) }, 0, "no process of the group survives quit");
    cx.update(|cx| fx.host.update(cx, |host, cx| host.close(&tab, cx)));
}

#[test]
fn dead_sockets_are_swept_and_live_ones_kept() {
    let dir = std::env::temp_dir().join(format!("baaz-sweep-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("run dir");
    let own = std::process::id();
    // pid 1 (launchd) is always alive; a huge pid never is.
    for name in [format!("terminal-{own}.sock"), "terminal-1.sock".into(), "terminal-4000000.sock".into(), "notes.txt".into()] {
        std::fs::write(dir.join(name), b"").expect("file");
    }
    assert_eq!(sweep_dead_sockets(&dir, own), 1, "only the dead pid's socket goes");
    assert!(dir.join(format!("terminal-{own}.sock")).exists());
    assert!(dir.join("terminal-1.sock").exists(), "a live process keeps its socket");
    assert!(!dir.join("terminal-4000000.sock").exists());
    assert!(dir.join("notes.txt").exists(), "other names are never touched");
    let _ = std::fs::remove_dir_all(&dir);
}

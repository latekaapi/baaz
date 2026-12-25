use super::*;
use super::super::tests::{Fixture, NEXT_ID, breceive, bsend, drain_until, err_text, fixture, result, try_recv, unjudged};
use aui_webview::FakeWebBackend;
use gpui::AppContext as _;
use std::io::{BufReader, Write};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Mutex};
use std::sync::atomic::{AtomicBool, Ordering};

/// One browser request over a real socket, draining until the reply
/// arrives. Evaluations ride the webview's own poll timer (50 ms)
/// before the service can collect them, and the test executor is
/// deterministic — wall-clock never fires its timers — so each pass
/// advances the virtual clock past one poll, then parks: the app's
/// 15 ms pump, at test speed. A breath of real time per pass lets
/// `Instant` deadlines expire for the timeout path.
fn bcall(
    cx: &mut gpui::TestAppContext,
    fx: &Fixture,
    session: &str,
    tool: &str,
    params: Value,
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
    stream.set_read_timeout(Some(Duration::from_millis(10))).expect("read timeout");
    stream.write_all(request.as_bytes()).expect("request writes");
    stream.write_all(b"\n").expect("request ends");
    stream.flush().expect("request flushes");
    let mut reader = BufReader::new(stream);
    for _ in 0..300 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        cx.dispatcher.advance_clock(Duration::from_millis(60));
        cx.run_until_parked();
        if let Some(reply) = try_recv(&mut reader, id) {
            return reply;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    panic!("{tool}: no reply after draining");
}

/// A fixture with the scripted page registered as `session`'s webview.
fn browser_fixture(
    cx: &mut gpui::TestAppContext,
    session: &str,
) -> (Fixture, Entity<WebviewState>) {
    let fx = fixture(cx, session);
    let state = cx.new(|cx| WebviewState::new(Box::new(FakeWebBackend::new()), cx));
    fx.service.page_tools.register_browser(session, state.clone());
    (fx, state)
}

/// Only page URLs reach a webview: `javascript:`, `data:` and unknown
/// schemes are refused before any navigation.
#[test]
fn only_page_urls_reach_the_webview() {
    assert!(browser_url_allowed("https://example.com/x?q=1"));
    assert!(browser_url_allowed("http://localhost:3000/pricing"));
    assert!(browser_url_allowed("HTTP://UPPERCASE-SCHEME.EXAMPLE/"));
    assert!(browser_url_allowed("file:///tmp/page.html"));
    assert!(browser_url_allowed("about:blank"));
    for bad in [
        "javascript:alert(1)",
        "JaVaScRiPt:alert(1)",
        "data:text/html,<h1>hi</h1>",
        "about:config",
        "chrome://settings",
        "ftp://files.example/x",
        "https",
        "",
    ] {
        assert!(!browser_url_allowed(bad), "refused: {bad}");
    }
}

/// `unregister_browser` forgets the session's page, so a closed tab
/// stays dead through the agent tools. Idempotent: unknown sessions
/// remove nothing, and other sessions keep their pages.
#[gpui::test]
fn unregister_browser_forgets_only_that_session(cx: &mut gpui::TestAppContext) {
    let (fx, state) = browser_fixture(cx, "sb-unreg");
    let other = cx.new(|cx| WebviewState::new(Box::new(FakeWebBackend::new()), cx));
    fx.service.page_tools.register_browser("sb-unreg-other", other.clone());
    assert_eq!(fx.service.page_tools.test_browser_state("sb-unreg"), Some(state.clone()));
    fx.service.page_tools.unregister_browser("sb-unreg");
    assert!(fx.service.page_tools.test_browser_state("sb-unreg").is_none());
    assert_eq!(
        fx.service.page_tools.test_browser_state("sb-unreg-other"),
        Some(other.clone()),
        "other sessions keep their pages"
    );
    fx.service.page_tools.unregister_browser("sb-unreg");
    fx.service.page_tools.unregister_browser("sb-never-registered");
}

/// A page that answers every DevTools call an agent makes on a checkout page.
fn scripted_page(url: &str) -> FakeWebBackend {
    let mut page = FakeWebBackend::new();
    for domain in ["Page", "Runtime", "Network", "Log", "DOM", "Accessibility"] {
        page.answer_call(&format!("{domain}.enable"), "{}");
    }
    page.answer_call("Network.setCacheDisabled", "{}");
    page.answer_call("Page.navigate", "{}");
    page.answer_call("Page.getFrameTree", r#"{"frameTree":{"frame":{"id":"main"}}}"#);
    page.answer_call(
        "Accessibility.getFullAXTree",
        r#"{"nodes":[
            {"nodeId":"1","role":{"value":"RootWebArea"},"name":{"value":""},"childIds":["2"],"backendDOMNodeId":1},
            {"nodeId":"2","parentId":"1","role":{"value":"button"},"name":{"value":"Pay €97"},"childIds":[],"backendDOMNodeId":2}
        ]}"#,
    );
    page.answer_call("DOM.resolveNode", r#"{"object":{"objectId":"pay"}}"#);
    page.answer_call("Runtime.callFunctionOn", r#"{"result":{"value":{"name":"Pay €97"}}}"#);
    page.answer_call(
        "Runtime.evaluate",
        &json!({"result": {"value": {"url": url, "title": "T"}}}).to_string(),
    );
    page
}

fn scripted_fixture(cx: &mut gpui::TestAppContext, session: &str, url: &str) -> (Fixture, Entity<WebviewState>) {
    let (fx, _) = browser_fixture(cx, session);
    let page = scripted_page(url);
    let state = cx.new(|cx| WebviewState::new(Box::new(page), cx));
    fx.service.page_tools.register_browser(session, state.clone());
    (fx, state)
}

/// The pane opens for the session and the answer comes from the page itself.
#[gpui::test]
fn browser_navigate_answers_the_pages_own_url_and_opens_the_pane(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-open", "https://example.com/");
    let seen = Arc::new(Mutex::new(Vec::new()));
    {
        let seen = seen.clone();
        fx.service.page_tools.set_browser_open_hook(move |_, session: String| {
            seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(session);
        });
    }
    let out = result(&bcall(cx, &fx, "sb-open", "browser_navigate", json!({"url": "https://example.com"})));
    assert_eq!(out["url"], "https://example.com/");
    assert_eq!(&*seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner), &["sb-open".to_owned()]);
}

/// A-009: the agent's `open page.html` — the bridge's `--open` sending the
/// Page verb with the session's open ticket — opens the session's Page and
/// navigates it, exactly as `browser_navigate` does. The real client
/// (`mcp_bridge::open::show`) talks to the real socket.
#[gpui::test]
fn an_agents_open_lands_in_the_sessions_page(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-shim", "file:///w/tiny.html");
    let seen = Arc::new(Mutex::new(Vec::new()));
    {
        let seen = seen.clone();
        fx.service.page_tools.set_browser_open_hook(move |_, session: String| {
            seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(session);
        });
    }
    let target = mcp_bridge::open::OpenTarget {
        socket: fx.service.socket_path().to_owned(),
        session: "sb-shim".into(),
        ticket: provider::bridge_token::open_ticket_for("sb-shim"),
    };
    let client = std::thread::spawn(move || mcp_bridge::open::show(&target, "file:///w/tiny.html", Duration::from_secs(20)));
    for _ in 0..300 {
        if client.is_finished() {
            break;
        }
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        cx.dispatcher.advance_clock(Duration::from_millis(60));
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(client.join().expect("client ran"), Ok(()), "the page was shown");
    assert_eq!(&*seen.lock().unwrap_or_else(std::sync::PoisonError::into_inner), &["sb-shim".to_owned()], "the Page opened");
}

/// The open ticket opens a page and nothing else; the bridge token is no
/// ticket, and a page verb without one is refused before it is queued.
#[gpui::test]
fn the_open_ticket_only_opens_pages(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-ticket", "https://example.com/");
    let ticket = provider::bridge_token::open_ticket_for("sb-ticket");
    let raw = |cx: &mut gpui::TestAppContext, tool: &str, token: &str, params: Value| {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let request = json!({"id": id, "session": "sb-ticket", "token": token, "tool": tool, "params": params});
        let mut stream = UnixStream::connect(fx.service.socket_path()).expect("socket answers");
        stream.set_read_timeout(Some(Duration::from_millis(10))).expect("read timeout");
        stream.write_all(format!("{request}\n").as_bytes()).expect("request writes");
        let mut reader = BufReader::new(stream);
        for _ in 0..300 {
            cx.update(|cx| fx.service.drain(cx, &unjudged));
            cx.dispatcher.advance_clock(Duration::from_millis(60));
            cx.run_until_parked();
            if let Some(reply) = try_recv(&mut reader, id) {
                return reply;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("{tool}: no reply");
    };
    let token = provider::bridge_token::token_for("sb-ticket");
    assert!(err_text(&raw(cx, "browser_read", &ticket, json!({}))).contains("bridge token"), "a ticket is no token");
    assert!(err_text(&raw(cx, "terminal_list", &ticket, json!({}))).contains("bridge token"), "a ticket is no token");
    assert!(err_text(&raw(cx, mcp_bridge::open::VERB, &token, json!({"url": "https://example.com"}))).contains("open ticket"), "a token is no ticket");
    assert!(err_text(&raw(cx, mcp_bridge::open::VERB, &ticket, json!({"url": "javascript:alert(1)"}))).contains("refused URL"), "the navigate rules hold");
    assert_eq!(raw(cx, mcp_bridge::open::VERB, &ticket, json!({"url": "https://example.com", "tab": 4}))["ok"], json!(true), "served, on the session's own page");
}

/// `javascript:` and friends never reach the page.
#[gpui::test]
fn browser_navigate_refuses_non_page_schemes(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-scheme", "about:blank");
    for url in ["javascript:alert(1)", "data:text/html,hi", ""] {
        let message = err_text(&bcall(cx, &fx, "sb-scheme", "browser_navigate", json!({"url": url})));
        assert!(message.contains("browser_navigate"), "{url}: {message}");
    }
}

/// Tools need a page, and say how to get one.
#[gpui::test]
fn a_tool_with_no_page_says_navigate_first(cx: &mut gpui::TestAppContext) {
    let (fx, _) = browser_fixture(cx, "sb-none");
    fx.service.page_tools.unregister_browser("sb-none");
    let message = err_text(&bcall(cx, &fx, "sb-none", "browser_snapshot", json!({})));
    assert!(message.contains("browser_navigate"), "{message}");
}

/// A navigation with no page yet waits for one, then gives up by name.
#[gpui::test]
fn a_navigation_that_never_gets_a_page_times_out(cx: &mut gpui::TestAppContext) {
    let (fx, _) = browser_fixture(cx, "sb-wait");
    fx.service.page_tools.unregister_browser("sb-wait");
    fx.service.page_tools.set_browser_timeout(Duration::from_millis(30));
    let message = err_text(&bcall(cx, &fx, "sb-wait", "browser_navigate", json!({"url": "https://example.com"})));
    assert_eq!(message, BROWSER_NO_ANSWER);
}

/// A snapshot walks the page's tree and mints the refs an action will name.
#[gpui::test]
fn the_real_snapshot_runs_through_a_page_and_mints_refs(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-snap", "http://localhost:5173/");
    let out = result(&bcall(cx, &fx, "sb-snap", "browser_snapshot", json!({})));
    assert!(out["snapshot"].as_str().unwrap().contains("button \"Pay €97\" [ref=e1]"), "{out}");
}

/// One session's page is never reached through another: its own current page
/// answers, and naming the other's tab is refused.
#[gpui::test]
fn browser_sessions_cannot_touch_each_others_pages(cx: &mut gpui::TestAppContext) {
    let (fx, state_a) = scripted_fixture(cx, "sb-a", "https://a.example/");
    fx.service.register_session("sb-b", fx.root.clone());
    let state_b = cx.new(|cx| WebviewState::new(Box::new(scripted_page("https://b.example/")), cx));
    fx.service.page_tools.register_browser("sb-b", state_b.clone());
    fx.service.page_tools.register_tab_page("sb-a", 1, state_a);
    fx.service.page_tools.register_tab_page("sb-b", 2, state_b);
    assert_eq!(result(&bcall(cx, &fx, "sb-a", "browser_read", json!({})))["url"], "https://a.example/");
    assert_eq!(result(&bcall(cx, &fx, "sb-b", "browser_read", json!({})))["url"], "https://b.example/");
    assert_eq!(result(&bcall(cx, &fx, "sb-a", "browser_read", json!({"tab": 1})))["url"], "https://a.example/");
    let refused = err_text(&bcall(cx, &fx, "sb-a", "browser_read", json!({"tab": 2})));
    assert!(refused.contains("no tab 2"), "{refused}");
}

/// A browser chat reaches the person's tab only through a grant (R3: the
/// line's "This page"): read-only grants read and refuse acting, a full
/// grant acts, and revoking takes it back.
#[gpui::test]
fn a_granted_person_tab_is_reachable_and_read_only_refuses_acting(cx: &mut gpui::TestAppContext) {
    let (fx, person) = scripted_fixture(cx, "person-key", "https://shop.example/returns");
    fx.service.page_tools.register_tab_page("person-key", 7, person.clone());
    fx.service.register_session("chat", fx.root.clone());
    let refused = err_text(&bcall(cx, &fx, "chat", "browser_read", json!({"tab": 7})));
    assert!(refused.contains("no tab 7"), "{refused}");
    fx.service.page_tools.grant_tab("chat", 7, person.clone(), true);
    assert_eq!(result(&bcall(cx, &fx, "chat", "browser_read", json!({"tab": 7})))["url"], "https://shop.example/returns");
    let acting = err_text(&bcall(cx, &fx, "chat", "browser_act", json!({"tab": 7, "action": "click", "ref": "e1"})));
    assert!(acting.contains("read-only"), "{acting}");
    fx.service.page_tools.revoke_grants("chat");
    let gone = err_text(&bcall(cx, &fx, "chat", "browser_read", json!({"tab": 7})));
    assert!(gone.contains("no tab 7"), "{gone}");
}

/// docs/90 2.8: a worker with no page of its own reads its
/// lead's current page and tabs; acting there is refused; once it has
/// its own page it reads that; another session's page stays out of
/// reach, and a worker let go reads nothing.
#[gpui::test]
fn a_worker_reads_its_leads_page_and_never_acts_on_it(cx: &mut gpui::TestAppContext) {
    let (fx, lead_page) = scripted_fixture(cx, "lead", "http://localhost:5173/");
    fx.service.page_tools.register_tab_page("lead", 4, lead_page.clone());
    fx.service.register_session("worker", fx.root.clone());
    fx.service.register_session("stranger", fx.root.clone());
    let before = err_text(&bcall(cx, &fx, "worker", "browser_read", json!({})));
    assert!(before.contains("no browser for this session yet"), "not a worker yet: {before}");
    fx.service.page_tools.set_worker_lead("worker", Some("lead"));
    assert_eq!(result(&bcall(cx, &fx, "worker", "browser_read", json!({})))["url"], "http://localhost:5173/");
    assert_eq!(result(&bcall(cx, &fx, "worker", "browser_read", json!({"tab": 4})))["url"], "http://localhost:5173/");
    for (tool, params) in [("browser_act", json!({"action": "click", "ref": "e1"})), ("browser_act", json!({"tab": 4, "action": "click", "ref": "e1"})), ("browser_run", json!({"script": "1"}))] {
        let refused = err_text(&bcall(cx, &fx, "worker", tool, params.clone()));
        assert!(refused.contains("your lead's") && refused.contains("do not act"), "{tool} {params}: {refused}");
    }
    let stranger = err_text(&bcall(cx, &fx, "stranger", "browser_read", json!({})));
    assert!(stranger.contains("no browser for this session yet"), "only its own lead's: {stranger}");
    // The page it opens is its own, never its lead's.
    let refused = err_text(&bcall(cx, &fx, "worker", "browser_navigate", json!({"tab": 4, "url": "https://own.example/"})));
    assert!(refused.contains("your lead's"), "{refused}");
    let own = cx.new(|cx| WebviewState::new(Box::new(scripted_page("https://own.example/")), cx));
    let asked = Arc::new(AtomicBool::new(false));
    {
        let asked = asked.clone();
        fx.service.page_tools.set_browser_open_hook(move |_, _: String| asked.store(true, Ordering::Relaxed));
    }
    let _opening = bsend(&fx, "worker", "browser_navigate", json!({"url": "https://own.example/"}));
    for _ in 0..200 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
        if asked.load(Ordering::Relaxed) {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..5 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
    }
    assert!(fx.service.page_tools.jobs.borrow().iter().any(|job| job.opens && job.view.is_none()), "it waits for a page of its own");
    fx.service.page_tools.register_browser("worker", own.clone());
    cx.update(|cx| fx.service.drain(cx, &unjudged));
    assert!(
        !fx.service.page_tools.jobs.borrow().iter().any(|job| job.view.as_ref() == Some(&lead_page)),
        "and never runs on its lead's"
    );
    assert!(fx.service.page_tools.jobs.borrow().iter().all(|job| job.view.as_ref() == Some(&own)), "but on that one");
    assert_eq!(result(&bcall(cx, &fx, "worker", "browser_read", json!({})))["url"], "https://own.example/", "its own page wins");
    fx.service.page_tools.unregister_browser("worker");
    fx.service.page_tools.set_worker_lead("worker", None);
    let gone = err_text(&bcall(cx, &fx, "worker", "browser_read", json!({})));
    assert!(gone.contains("no browser for this session yet"), "{gone}");
}

/// The alias a Codex lane keeps calling with reaches the lane's page.
#[gpui::test]
fn browser_calls_through_a_codex_request_id_alias(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "thread-id", "https://t.example/");
    fx.service.register_session("request-id", fx.root.clone());
    cx.update(|cx| fx.service.alias_session("request-id", "thread-id", cx));
    assert_eq!(result(&bcall(cx, &fx, "request-id", "browser_read", json!({})))["url"], "https://t.example/");
}

/// "Pay" stops: the tool waits for the person, the line can see it, and when they
/// say no the tool answers `stopped` without having pressed anything.
#[gpui::test]
fn pay_waits_for_the_person_and_no_means_nothing_was_done(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-pay", "https://shop.example/");
    let _ = result(&bcall(cx, &fx, "sb-pay", "browser_snapshot", json!({})));
    let (mut reader, id) = bsend(&fx, "sb-pay", "browser_act", json!({"action": "click", "ref": "e1"}));
    drain_until(cx, &fx, || fx.service.page_tools.session_asking().is_some());
    let activity = fx.service.page_tools.agent_activity("sb-pay").expect("the line has something to show");
    assert_eq!(activity.asking.expect("asking").kind, "Pay");
    for _ in 0..50 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
    }
    assert!(try_recv(&mut reader, id).is_none(), "the tool waits as long as the person takes");
    fx.service.page_tools.answer_person("sb-pay", false);
    let reply = breceive(cx, &fx, &mut reader, id);
    assert_eq!(result(&reply)["stopped"], "needs_approval");
    assert_eq!(fx.service.page_tools.session_asking(), None);
}

#[gpui::test]
fn browser_ask_dispatch_hands_the_page_to_the_person(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "ask-person", "http://localhost/");
    let (mut reader, id) = bsend(&fx, "ask-person", names::BROWSER_ASK, json!({"kind": "login", "message": "Sign in"}));
    let mut early_reply = None;
    drain_until(cx, &fx, || {
        early_reply = try_recv(&mut reader, id);
        early_reply.is_some() || fx.service.page_tools.session_asking().is_some()
    });
    assert!(early_reply.is_none(), "the ask waits for the person: {early_reply:?}");
    assert_eq!(fx.service.page_tools.session_asking().as_deref(), Some("ask-person"));
    assert!(fx.service.page_tools.end_asks_of("ask-person"));
    assert_eq!(result(&breceive(cx, &fx, &mut reader, id))["done"], false);
}

/// Reading a page leaves the person's Annotate mode alone; asking
/// them to sign in, or acting there, ends it, or every click is a pin.
#[gpui::test]
fn an_agent_that_needs_the_page_ends_annotate(cx: &mut gpui::TestAppContext) {
    let (fx, page) = scripted_fixture(cx, "sb-pins", "http://localhost/");
    page.update(cx, |page, _| page.set_annotate(true));
    let _ = result(&bcall(cx, &fx, "sb-pins", "browser_snapshot", json!({})));
    assert!(cx.read(|cx| page.read(cx).annotating()), "a read changes nothing");
    let _asking = bsend(&fx, "sb-pins", "browser_ask", json!({"kind": "login", "message": "Sign in"}));
    drain_until(cx, &fx, || fx.service.page_tools.session_asking().is_some());
    assert!(!cx.read(|cx| page.read(cx).annotating()), "the person can click the page");
}

/// docs/90 6.11: a `browser_ask` whose turn ended leaves the
/// line — the hand-over bar does not outlive the turn — and its tool
/// answers `done: false`; another session's ask is untouched.
#[gpui::test]
fn an_ask_ends_with_the_turn_that_asked(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-ask", "https://github.com/login");
    let (mut reader, id) = bsend(&fx, "sb-ask", "browser_ask", json!({"kind": "login", "message": "Sign in to GitHub"}));
    drain_until(cx, &fx, || fx.service.page_tools.session_asking().is_some());
    assert!(fx.service.page_tools.agent_activity("sb-ask").and_then(|a| a.asking).is_some(), "the bar is up");
    assert!(!fx.service.page_tools.end_asks_of("another-session"), "not that session's");
    assert!(fx.service.page_tools.session_asking().is_some());
    assert!(fx.service.page_tools.end_asks_of("sb-ask"));
    assert_eq!(fx.service.page_tools.session_asking(), None, "the bar goes with the turn");
    let reply = breceive(cx, &fx, &mut reader, id);
    assert_eq!(result(&reply)["done"], false);
    assert!(!fx.service.page_tools.end_asks_of("sb-ask"), "nothing left to end");
}

#[gpui::test]
fn forgetting_a_session_cancels_its_held_page_job(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "held-at-archive", "http://localhost:5173/");
    fx.service.page_tools.take_over("held-at-archive");
    let (mut reader, id) = bsend(&fx, "held-at-archive", "browser_snapshot", json!({}));
    drain_until(cx, &fx, || !fx.service.page_tools.jobs.borrow().is_empty());
    assert_eq!(fx.service.page_tools.jobs.borrow().len(), 1);
    fx.service.forget_sessions(&["held-at-archive".into()], false, &[]);
    assert!(fx.service.page_tools.jobs.borrow().is_empty(), "the held job cannot resume");
    assert_eq!(breceive(cx, &fx, &mut reader, id)["ok"], false);
}

/// Taking over pauses the tool; handing back lets it finish.
#[gpui::test]
fn taking_over_holds_the_tool_until_handed_back(cx: &mut gpui::TestAppContext) {
    let (fx, _) = scripted_fixture(cx, "sb-hold", "http://localhost:5173/");
    fx.service.page_tools.take_over("sb-hold");
    let (mut reader, id) = bsend(&fx, "sb-hold", "browser_snapshot", json!({}));
    for _ in 0..200 {
        cx.update(|cx| fx.service.drain(cx, &unjudged));
    }
    assert!(try_recv(&mut reader, id).is_none(), "held while the person drives");
    assert!(fx.service.page_tools.agent_activity("sb-hold").expect("activity").held);
    fx.service.page_tools.hand_back("sb-hold");
    assert!(result(&breceive(cx, &fx, &mut reader, id))["snapshot"].is_string());
}

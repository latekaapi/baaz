//! UI-thread state and dispatch for agent tools on browser pages.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use aui_webview::WebviewState;
use gpui::{App, Entity};
use mcp_bridge::names;
use serde_json::{Value, json};

use crate::browser::automation::{measure, tools, Job as PageJob, JobStep, PersonAsk, TabHandle};

use super::{SessionAliases, send};

/// How long a `browser_*` evaluation waits for the page's answer before
/// the tool reports [`BROWSER_NO_ANSWER`].
const BROWSER_TIMEOUT: Duration = Duration::from_secs(15);
/// How long one capture of a walk may take, its steps' waits in it.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(90);
/// Whose jobs a walk's are: no session has this id.
const WALKER: &str = "baaz-walk";
/// What a `browser_*` tool reports when the page never answered.
const BROWSER_NO_ANSWER: &str = "the page did not answer";

/// At most this many early/late browser answers wait in the stash.
const EVAL_STASH_MAX: usize = 64;

/// What the harness does when the agent opens a URL: open the right pane
/// on the Browser kind for that session. Same re-entrancy rule as
/// [`super::ActivityHook`]: runs inside `drain`, so the harness defers its own
/// update with `cx.defer`.
type BrowserOpenHook = Box<dyn Fn(&mut App, String) + Send + Sync>;

/// A `browser_*` call still waiting on its page: the script is sent once,
/// and each drain collects what arrived until the matching answer lands or
/// the deadline passes. The page keeps loading either way — the deadline
/// only stops waiting, and reports [`BROWSER_NO_ANSWER`].
/// One agent tool at work on a page.
struct RunningJob {
    id: Value,
    session: String,
    /// The tab the call named; `None` follows the session's current tab.
    tab: Option<u64>,
    label: String,
    deadline: Instant,
    reply: mpsc::Sender<String>,
    /// What to run, until the page exists.
    start: Option<JobStart>,
    job: Option<PageJob>,
    /// The page it runs on, and the call in flight.
    view: Option<Entity<WebviewState>>,
    in_flight: Option<u64>,
    /// What the person is being asked, while they are.
    asking: Option<PersonAsk>,
    /// The named tab's page was asleep: the harness's answer to the wake,
    /// and when its page came up.
    waking: Option<(mpsc::Receiver<String>, Option<Instant>)>,
    /// It opens a page: it waits for the session's own, and never runs on
    /// the lead's one a worker without a page reads.
    opens: bool,
}

/// How long a woken page gets before its first call when it says it is not
/// loading, and at most when it still is.
const WAKE_SETTLE: Duration = Duration::from_millis(800);
const WAKE_LOAD: Duration = Duration::from_secs(15);

/// Builds a [`PageJob`] once its page exists.
type JobStart = Box<dyn FnOnce(TabHandle) -> PageJob>;

/// What an agent is doing where the person can see it.
#[derive(Debug, Clone, PartialEq)]
pub struct AgentActivity {
    pub label: String,
    /// Waiting on the person.
    pub asking: Option<PersonAsk>,
    /// The person took the wheel.
    pub held: bool,
}

/// How long a question waits before it reads as "no". The bridge's socket gives
/// up at 720 s.
const ASK_TIMEOUT: Duration = Duration::from_secs(600);

/// A call to `browser_tabs`, answered by the harness, which owns the registry.
pub struct TabsCall {
    pub session: String,
    pub params: Value,
    pub id: Value,
    pub reply: mpsc::Sender<String>,
}

/// Answers a [`TabsCall`] (or anything else the harness answers for the service).
pub(crate) fn answer_tabs(call: &TabsCall, outcome: Result<Value, String>) {
    match outcome {
        Ok(value) => send(&call.reply, &call.id, true, value),
        Err(error) => send(&call.reply, &call.id, false, json!({"error": error})),
    }
}

/// What the harness runs for `browser_tabs` (deferred, like [`BrowserOpenHook`]).
type BrowserTabsHook = Box<dyn Fn(&mut App, TabsCall) + Send + Sync>;

/// docs/90 8.9: a page tool's answer carries the downloads that
/// ended in the session's page since its agent last heard
/// ([`crate::download_notes`]): where each landed, or why it did not. An
/// answer that is not an object keeps the notes for the next one.
fn with_download_notes(session: &str, value: Value) -> Value {
    let Value::Object(mut map) = value else { return value };
    let notes = crate::download_notes::take(session);
    if !notes.is_empty() {
        map.insert("downloads".to_owned(), json!(notes));
    }
    Value::Object(map)
}

#[cfg(test)]
#[test]
fn a_page_tool_answer_carries_the_sessions_ended_downloads_once() {
    crate::download_notes::push("s-tool-dl", "A download from your page finished: a.csv landed at /tmp/a.csv (3 bytes).".to_owned());
    let answer = with_download_notes("s-tool-dl", json!({"clicked": "Download CSV"}));
    assert_eq!(answer["downloads"][0].as_str().map(|s| s.contains("/tmp/a.csv")), Some(true), "{answer}");
    assert_eq!(answer["clicked"], "Download CSV", "the tool's own answer is kept");
    let again = with_download_notes("s-tool-dl", json!({"clicked": "x"}));
    assert!(again.get("downloads").is_none(), "told once: {again}");
    crate::download_notes::push("s-tool-dl", "later".to_owned());
    assert_eq!(with_download_notes("s-tool-dl", json!("text")), json!("text"), "a bare answer keeps the note for the next");
    assert_eq!(crate::download_notes::take("s-tool-dl"), ["later"]);
}

pub(crate) struct PageTools {
    aliases: Rc<SessionAliases>,
    /// Running page jobs, including waits for a person or a sleeping tab.
    jobs: RefCell<Vec<RunningJob>>,
    /// What each page's tools remember (refs, console, network), by page.
    tab_agents: RefCell<HashMap<gpui::EntityId, TabHandle>>,
    /// Sessions the person took the wheel from: their jobs wait.
    held: RefCell<HashSet<String>>,
    /// Explicit tab registrations carry their session, page and last use together.
    tab_pages: RefCell<HashMap<u64, TabPage>>,
    /// Tabs a session may use although it does not own them: the person's page a browser chat was asked about. By tab id:
    /// `(session, page, read_only)`. A read-only grant reads and never acts.
    tab_grants: RefCell<HashMap<u64, Vec<TabGrant>>>,
    /// What the harness does for `browser_tabs`.
    browser_tabs: RefCell<Option<BrowserTabsHook>>,
    /// docs/90 2.8: each live worker's lead (worker session → lead
    /// session), set by the harness as it starts a worker and cleared as it
    /// lets one go: a worker with no page of its own reads its lead's.
    worker_leads: RefCell<HashMap<String, String>>,
    /// One live webview per session id, registered by the harness when the
    /// pane creates it. A `browser_*` tool acts only on its calling
    /// session's entry here — never another session's — which is what
    /// keeps sessions' pages apart.
    browsers: RefCell<HashMap<String, Entity<WebviewState>>>,
    /// Evaluation answers that arrived for a request still queued: the
    /// page answers every outstanding script at once, so a drain that
    /// collects for one pending evaluation stashes the others' here.
    eval_stash: RefCell<HashMap<(String, u64), Result<String, String>>>,
    /// The next evaluation request id. Unique per service, so concurrent
    /// evaluations from one session never share an answer.
    next_request: Cell<u64>,
    /// How long a `browser_*` evaluation waits for the page. Production is
    /// [`BROWSER_TIMEOUT`]; tests shorten it.
    browser_timeout: Cell<Duration>,
    /// What the harness does when the agent opens a URL: open the Browser
    /// pane, which the harness defers like [`super::ActivityHook`] (same
    /// re-entrancy rule — `drain` runs inside a Harness update).
    browser_open: RefCell<Option<BrowserOpenHook>>,
}

struct TabPage {
    session: String,
    page: Entity<WebviewState>,
    used: Instant,
}

/// One session's use of a tab it does not own: who, the page, read-only.
type TabGrant = (String, Entity<WebviewState>, bool);

/// The pill's words for a browser tool (D6, docs/43 §2.7).
fn browser_activity_label(tool: &str, params: &Value) -> String {
    let arg = |k: &str| params.get(k).and_then(Value::as_str).unwrap_or("").trim().to_string();
    let quoted = |s: String| {
        let s = s.strip_prefix("text=").unwrap_or(&s).trim_matches(['"', '\'']).to_string();
        let s: String = if s.chars().count() > 32 { format!("{}…", s.chars().take(31).collect::<String>()) } else { s };
        format!("\u{201C}{s}\u{201D}")
    };
    match tool {
        names::BROWSER_NAVIGATE => {
            let url = arg("url");
            let host = url.split_once("://").map(|(_, r)| r).unwrap_or(&url).split('/').next().unwrap_or("").to_owned();
            format!("opening {host}")
        }
        names::BROWSER_SNAPSHOT | names::BROWSER_READ => "reading the page".into(),
        names::BROWSER_ACT => {
            let target = quoted(arg("ref"));
            match arg("action").as_str() {
                "type" | "fill" => format!("typing into {target}"),
                "press" => format!("pressing {}", arg("key")),
                "scroll" => "scrolling".into(),
                "hover" => "pointing at the page".into(),
                _ => format!("clicking {target}"),
            }
        }
        names::BROWSER_SCREENSHOT => "taking a screenshot".into(),
        names::BROWSER_CONSOLE | names::BROWSER_ERRORS => "reading the console".into(),
        names::BROWSER_NETWORK => "reading the network log".into(),
        names::BROWSER_EMULATE => "setting up the viewport".into(),
        names::BROWSER_MEASURE => "measuring the page".into(),
        names::BROWSER_WAIT => "waiting for the page".into(),
        names::BROWSER_RUN => "running a script".into(),
        names::BROWSER_FETCH => "fetching a page".into(),
        names::BROWSER_UPLOAD => "uploading files".into(),
        names::BROWSER_ASK => "waiting for you".into(),
        _ => "working on the page".into(),
    }
}

impl PageTools {
    pub(super) fn new(aliases: Rc<SessionAliases>) -> Self {
        Self {
            aliases,
            jobs: Default::default(),
            tab_agents: Default::default(),
            held: Default::default(),
            browsers: Default::default(),
            eval_stash: Default::default(),
            next_request: Cell::new(1),
            browser_timeout: Cell::new(BROWSER_TIMEOUT),
            browser_open: Default::default(),
            tab_pages: Default::default(),
            tab_grants: Default::default(),
            browser_tabs: Default::default(),
            worker_leads: Default::default(),
        }
    }

    pub(super) fn forget_sessions(&self, gone: &HashSet<String>, delete: bool) {
        self.browsers.borrow_mut().retain(|id, _| !gone.contains(id));
        if delete {
            self.worker_leads.borrow_mut().retain(|worker, lead| !gone.contains(worker) && !gone.contains(lead));
        }
        self.jobs.borrow_mut().retain(|job| {
            if gone.contains(&job.session) {
                send(&job.reply, &job.id, false, json!({"error": "session closed"}));
                return false;
            }
            true
        });
        self.eval_stash.borrow_mut().retain(|(id, _), _| !gone.contains(id));
        let tabs: Vec<u64> = {
            let mut pages = self.tab_pages.borrow_mut();
            let tabs = pages.iter().filter(|(_, page)| gone.contains(&page.session)).map(|(tab, _)| *tab).collect::<Vec<_>>();
            pages.retain(|tab, _| !tabs.contains(tab));
            tabs
        };
        {
            let mut grants = self.tab_grants.borrow_mut();
            grants.retain(|tab, _| !tabs.contains(tab));
            for list in grants.values_mut() {
                list.retain(|(who, _, _)| !gone.contains(who));
            }
            grants.retain(|_, list| !list.is_empty());
        }
        self.held.borrow_mut().retain(|id| !gone.contains(id));
    }

    #[cfg(test)]
    pub(super) fn holders_of(&self, session: &str) -> impl Iterator<Item = &'static str> {
        let named = |held: bool, name: &'static str| held.then_some(name);
        [
            named(self.browsers.borrow().contains_key(session), "browsers"),
            named(self.worker_leads.borrow().iter().any(|(worker, lead)| worker == session || lead == session), "worker_leads"),
            named(self.eval_stash.borrow().keys().any(|(id, _)| id == session), "eval_stash"),
            named(self.tab_pages.borrow().values().any(|tab| tab.session == session), "tab_pages"),
            named(self.tab_grants.borrow().values().flatten().any(|(who, _, _)| who == session), "tab_grants"),
            named(self.jobs.borrow().iter().any(|job| job.session == session), "jobs"),
            named(self.held.borrow().contains(session), "held"),
        ]
        .into_iter()
        .flatten()
    }

    pub(super) fn has_jobs(&self) -> bool {
        !self.jobs.borrow().is_empty()
    }

    /// Trust `state` as `session`'s webview for `browser_*` tools. Called
    /// on the UI thread when the pane creates (or reuses) the session's
    /// webview; re-registering moves the session to the new state.
    pub fn register_browser(&self, session: &str, state: Entity<WebviewState>) {
        self.browsers.borrow_mut().insert(session.to_owned(), state);
    }

    /// Remembers the page of `session`'s tab `tab`, for the tools' `tab` argument.
    pub fn register_tab_page(&self, session: &str, tab: u64, state: Entity<WebviewState>) {
        self.tab_pages.borrow_mut().insert(tab, TabPage { session: session.to_owned(), page: state, used: Instant::now() });
    }

    /// When tab `tab`'s page was last used by a tool, or made.
    pub fn tab_used(&self, tab: u64) -> Option<Instant> {
        self.tab_pages.borrow().get(&tab).map(|tab| tab.used)
    }

    /// Whether a tool is at work on tab `tab`.
    pub fn tab_busy(&self, tab: u64) -> bool {
        self.jobs.borrow().iter().any(|job| job.tab == Some(tab))
    }

    /// Release the page and every grant on it. Remove current-page
    /// registrations by entity so another tab a session switched to stays.
    pub fn unregister_tab_page(&self, tab: u64, page: Option<&Entity<WebviewState>>) {
        let registered = self.tab_pages.borrow_mut().remove(&tab);
        self.tab_grants.borrow_mut().remove(&tab);
        let released = [page.map(Entity::entity_id), registered.as_ref().map(|tab| tab.page.entity_id())];
        let is_released = |page: &Entity<WebviewState>| released.contains(&Some(page.entity_id()));
        if released.iter().any(Option::is_some) {
            self.browsers.borrow_mut().retain(|_, page| !is_released(page));
            let mut agents = self.tab_agents.borrow_mut();
            for id in released.into_iter().flatten() {
                agents.remove(&id);
            }
            self.jobs.borrow_mut().retain(|job| {
                if job.view.as_ref().is_some_and(is_released) {
                    send(&job.reply, &job.id, false, json!({"error": "the tab's page was released"}));
                    return false;
                }
                true
            });
        }
    }

    /// Lets `session` use the person's tab `tab` (its page `state`) through
    /// the `browser_*` tools' `tab` argument (R3: the line's "This page").
    /// `read_only` lets it read and never act. A second grant replaces the
    /// first for the same session.
    pub fn grant_tab(&self, session: &str, tab: u64, state: Entity<WebviewState>, read_only: bool) {
        let key = self.aliases.resolve_session(session);
        let mut grants = self.tab_grants.borrow_mut();
        let list = grants.entry(tab).or_default();
        list.retain(|(who, _, _)| *who != key);
        list.push((key, state, read_only));
    }

    /// Takes back every grant `session` holds (its chat closed or handed off).
    pub fn revoke_grants(&self, session: &str) {
        let key = self.aliases.resolve_session(session);
        let mut grants = self.tab_grants.borrow_mut();
        for list in grants.values_mut() {
            list.retain(|(who, _, _)| *who != key);
        }
        grants.retain(|_, list| !list.is_empty());
    }

    /// Whether `session`'s current page (the one its tools use when they
    /// name no tab) is a tab of the person's it may only read.
    fn current_page_read_only(&self, session: &str) -> bool {
        let key = self.aliases.resolve_session(session);
        let Some(current) = self.browsers.borrow().get(&key).map(|state| state.entity_id()) else {
            return false;
        };
        let grants = self.tab_grants.borrow();
        grants.values().flatten().any(|(who, state, read_only)| *who == key && *read_only && state.entity_id() == current)
    }

    /// The page and read-only flag of `session`'s grant on `tab`, if any.
    fn granted(&self, session_key: &str, tab: u64) -> Option<(Entity<WebviewState>, bool)> {
        let grants = self.tab_grants.borrow();
        grants.get(&tab)?.iter().find(|(who, _, _)| who == session_key).map(|(_, state, read_only)| (state.clone(), *read_only))
    }

    /// What the harness does for `browser_tabs`. Same re-entrancy rule as
    /// [`super::TerminalService::set_activity_hook`]: it runs inside `drain`.
    pub fn set_browser_tabs_hook(&self, hook: impl Fn(&mut App, TabsCall) + Send + Sync + 'static) {
        *self.browser_tabs.borrow_mut() = Some(Box::new(hook));
    }

    /// docs/90 2.8: `worker` works for `lead` (`None`: no longer). A
    /// worker with no page of its own reads its lead's page and tabs, and
    /// never acts on them.
    pub fn set_worker_lead(&self, worker: &str, lead: Option<&str>) {
        let mut leads = self.worker_leads.borrow_mut();
        match lead {
            Some(lead) => leads.insert(worker.to_owned(), lead.to_owned()),
            None => leads.remove(worker),
        };
    }

    /// The lead `worker` works for, as [`Self::set_worker_lead`] last said.
    pub fn worker_lead(&self, worker: &str) -> Option<String> {
        let key = self.aliases.resolve_session(worker);
        let lead = self.worker_leads.borrow().get(&key).cloned()?;
        Some(self.aliases.resolve_session(&lead))
    }

    /// docs/90 2.8: the lead's page `session` borrows for a call naming
    /// `tab` (its lead's tab) or no tab (the lead's current page) — only
    /// when `session` is a worker with no page of its own there.
    fn borrowed_page(&self, session: &str, tab: Option<u64>) -> Option<Entity<WebviewState>> {
        let key = self.aliases.resolve_session(session);
        let lead = self.worker_lead(&key)?;
        match tab {
            Some(tab) => {
                let pages = self.tab_pages.borrow();
                pages.get(&tab).filter(|tab| tab.session == lead).map(|tab| tab.page.clone())
            }
            None => {
                let browsers = self.browsers.borrow();
                if browsers.contains_key(&key) {
                    return None;
                }
                browsers.get(&lead).cloned()
            }
        }
    }

    /// Drop just the current-page registration for service tests.
    #[cfg(all(test, feature = "probe"))]
    pub fn unregister_browser(&self, session: &str) {
        self.browsers.borrow_mut().remove(session);
    }

    /// The webview `browser_*` tools currently act on for `session`, if
    /// one is registered. Test-only: the tab switch test pins that the
    /// agent registration follows the active tab.
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn test_browser_state(&self, session: &str) -> Option<Entity<WebviewState>> {
        self.browsers.borrow().get(session).cloned()
    }

    pub(crate) fn rekey_pages(&self, from: &str, to: &str) {
        let mut browsers = self.browsers.borrow_mut();
        if let Some(page) = browsers.remove(from) { browsers.entry(to.to_owned()).or_insert(page); }
        let mut pages = self.tab_pages.borrow_mut();
        for tab in pages.values_mut().filter(|tab| tab.session == from) {
            tab.session = to.to_owned();
        }
    }

    /// What the harness runs on the UI thread when the agent opens a URL
    /// (open the Browser pane for that session). Test hooks observe it
    /// instead. Same re-entrancy rule as
    /// [`set_activity_hook`][super::TerminalService::set_activity_hook]: the hook
    /// fires inside [`drain`][super::TerminalService::drain], so it must defer
    /// entity work with `cx.defer`.
    pub fn set_browser_open_hook(&self, hook: impl Fn(&mut App, String) + Send + Sync + 'static) {
        *self.browser_open.borrow_mut() = Some(Box::new(hook));
    }

    /// How long a `browser_*` evaluation waits for the page. Tests shorten
    /// it so the timeout path does not take [`BROWSER_TIMEOUT`].
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) fn set_browser_timeout(&self, timeout: Duration) {
        self.browser_timeout.set(timeout);
    }

    /// What the agent is doing on `session`'s pages right now, for the line.
    /// The job asking the person comes first: it is what they must see.
    pub fn agent_activity(&self, session: &str) -> Option<AgentActivity> {
        let session = self.aliases.resolve_session(session);
        let held = self.held.borrow().contains(&session);
        let jobs = self.jobs.borrow();
        let mine = || jobs.iter().filter(|job| job.session == session);
        let job = mine().find(|job| job.asking.is_some()).or_else(|| mine().next());
        match job {
            Some(job) => Some(AgentActivity { label: job.label.clone(), asking: job.asking.clone(), held }),
            None => held.then(|| AgentActivity { label: String::new(), asking: None, held }),
        }
    }

    /// The session whose page tool is acting on `view` now (not held by the
    /// person), and where its last action landed on that page, in the
    /// page's CSS pixels: what the agent cursor draws.
    pub fn driving(&self, view: &Entity<WebviewState>) -> Option<(String, (f64, f64))> {
        let held = self.held.borrow();
        let jobs = self.jobs.borrow();
        let job = jobs.iter().find(|job| job.view.as_ref().is_some_and(|v| v.entity_id() == view.entity_id()) && !held.contains(&job.session))?;
        let point = self.tab_agents.borrow().get(&view.entity_id())?.borrow().last_point?;
        Some((job.session.clone(), point))
    }

    /// A page tool that `session` runs on `view` and that never finishes,
    /// having last acted at `point`: the agent cursor and the driving bar's
    /// capture fixture (`agent-drive:`), on the real activity path. It
    /// sends nothing anywhere; its deadline is a day away.
    #[cfg(feature = "probe")]
    pub fn script_driving(&self, session: &str, view: &Entity<WebviewState>, label: &str, point: (f64, f64)) {
        self.tab_handle(view).borrow_mut().last_point = Some(point);
        let (reply, _) = mpsc::channel();
        self.jobs.borrow_mut().push(RunningJob {
            id: Value::Null,
            session: session.to_owned(),
            tab: None,
            label: label.to_owned(),
            deadline: Instant::now() + Duration::from_secs(86_400),
            reply,
            start: Some(Box::new(|tab: TabHandle| PageJob::new(tab, |_| std::future::pending::<Result<Value, String>>()))),
            job: None,
            view: Some(view.clone()),
            in_flight: None,
            asking: None,
            waking: None,
            opens: false,
        });
    }

    /// One capture of a walk on `page`, a page of Baaz's own that no session
    /// holds: the answer as a tool's reply. [`super::TerminalService::run_on_page`]
    /// wakes the pump for it.
    pub(super) fn run_capture(&self, page: Entity<WebviewState>, capture: measure::Capture) -> mpsc::Receiver<String> {
        let (reply, answer) = mpsc::channel();
        self.jobs.borrow_mut().push(RunningJob {
            id: Value::Null,
            session: WALKER.to_owned(),
            tab: None,
            label: "capturing a screen".to_owned(),
            deadline: Instant::now() + CAPTURE_TIMEOUT,
            reply,
            start: Some(Box::new(move |tab: TabHandle| PageJob::new(tab, move |ctx| measure::walk(ctx, capture)))),
            job: None,
            view: Some(page),
            in_flight: None,
            asking: None,
            waking: None,
            opens: false,
        });
        answer
    }

    /// Forget what the tools remember of `page`, which is going.
    pub(crate) fn forget_page(&self, page: &Entity<WebviewState>) {
        self.tab_agents.borrow_mut().remove(&page.entity_id());
    }

    /// The host of `session`'s current page.
    pub fn page_host(&self, session: &str, cx: &App) -> Option<String> {
        let key = self.aliases.resolve_session(session);
        let view = self.browsers.borrow().get(&key).cloned()?;
        let url = view.read(cx).url().to_string();
        let rest = url.split_once("://").map(|(_, rest)| rest).unwrap_or(&url);
        Some(rest.split('/').next().unwrap_or("").to_owned())
    }

    /// A fingerprint of every session's page work: who works, who asks, who is
    /// held. What a cached view keys on to follow it.
    pub fn activity_print(&self) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut hasher = std::collections::hash_map::DefaultHasher::new();
        for job in self.jobs.borrow().iter() {
            (&job.session, &job.label, job.asking.is_some()).hash(&mut hasher);
            // Where it last acted: the agent cursor moves with it.
            let point = job.view.as_ref().and_then(|view| self.tab_agents.borrow().get(&view.entity_id()).and_then(|tab| tab.borrow().last_point));
            point.map(|(x, y)| (x.to_bits(), y.to_bits())).hash(&mut hasher);
        }
        let mut held: Vec<String> = self.held.borrow().iter().cloned().collect();
        held.sort();
        held.hash(&mut hasher);
        hasher.finish()
    }

    /// The first session waiting on the person, wherever its page is.
    pub fn session_asking(&self) -> Option<String> {
        self.jobs.borrow().iter().find(|job| job.asking.is_some()).map(|job| job.session.clone())
    }

    /// Every session waiting on the person at a page, in order.
    pub fn sessions_asking(&self) -> Vec<String> {
        let mut asking: Vec<String> = self.jobs.borrow().iter().filter(|job| job.asking.is_some()).map(|job| job.session.clone()).collect();
        asking.sort();
        asking.dedup();
        asking
    }

    /// Make `session`'s running page tool wait on the person.
    #[cfg(test)]
    pub fn test_ask(&self, session: &str, ask: PersonAsk) {
        let mut jobs = self.jobs.borrow_mut();
        jobs.iter_mut().find(|job| job.session == session).expect("a page tool runs").asking = Some(ask);
    }

    /// The person's answer settles the first question in this session.
    pub fn answer_person(&self, session: &str, allowed: bool) {
        self.settle_asks(session, allowed, false);
    }

    /// A turn's end settles all its outstanding questions as denied.
    pub fn end_asks_of(&self, session: &str) -> bool {
        self.settle_asks(session, false, true)
    }

    fn settle_asks(&self, session: &str, allowed: bool, all: bool) -> bool {
        let session = self.aliases.resolve_session(session);
        let mut settled = false;
        for job in self.jobs.borrow_mut().iter_mut().filter(|job| job.session == session) {
            if job.asking.take().is_none() {
                continue;
            }
            if let Some(running) = job.job.as_mut() {
                running.decide(allowed);
            }
            job.deadline = Instant::now() + self.job_timeout();
            if !all {
                return true;
            }
            settled = true;
        }
        settled
    }

    /// `session`'s turn ended: a page its agent made wider than the place it
    /// is drawn in goes back to that place's own size. The person was left
    /// with the left half of a 1280 px page and no way back (seen). A phone-sized page fits, and stays as the agent left it.
    pub fn end_wide_pages_of(&self, session: &str, cx: &mut App) {
        let session = self.aliases.resolve_session(session);
        let pages: Vec<Entity<WebviewState>> = {
            let pages = self.tab_pages.borrow();
            pages.values().filter(|tab| tab.session == session).map(|tab| tab.page.clone()).collect()
        };
        for page in pages {
            let agent = self.tab_handle(&page);
            let place = f32::from(page.read(cx).page_size().width);
            if !agent.borrow().viewport_width.is_some_and(|width| place > 0.0 && width as f32 > place) {
                continue;
            }
            agent.borrow_mut().viewport_width = None;
            let request = self.next_request();
            page.update(cx, |state, _| {
                if let Some(page) = state.automation() {
                    page.call(request, "Emulation.clearDeviceMetricsOverride", "{}");
                }
            });
        }
    }

    /// The person takes the wheel: `session`'s jobs wait until they hand it back.
    pub fn take_over(&self, session: &str) {
        self.held.borrow_mut().insert(self.aliases.resolve_session(session));
    }

    /// The person hands the wheel back.
    pub fn hand_back(&self, session: &str) {
        let session = self.aliases.resolve_session(session);
        self.held.borrow_mut().remove(&session);
        for job in self.jobs.borrow_mut().iter_mut().filter(|job| job.session == session) {
            job.deadline = Instant::now() + self.job_timeout();
        }
    }

    /// `params` with `ref` swapped for the element's name from the last snapshot,
    /// so the line says "clicking “Pay 97”" rather than "clicking “e5”".
    fn with_ref_name(&self, session: &str, tab: Option<u64>, params: &Value) -> Value {
        let mut out = params.clone();
        let Some(reference) = params.get("ref").and_then(Value::as_str) else { return out };
        let Ok(Some(view)) = self.page_for(session, tab) else { return out };
        let agent = self.tab_handle(&view);
        let marker = format!("[ref={reference}]");
        let name = agent.borrow().last_snapshot.iter().find(|line| line.contains(&marker)).and_then(|line| {
            let start = line.find('"')?;
            let end = line[start + 1..].find('"')? + start + 1;
            Some(line[start + 1..end].to_owned())
        });
        if let Some(name) = name {
            out["ref"] = Value::String(name);
        }
        out
    }

    /// How long a job may run, not counting time waiting on the person: a navigation
    /// and a settle fit inside it.
    fn job_timeout(&self) -> Duration {
        self.browser_timeout.get() * 4
    }

    fn next_request(&self) -> u64 {
        let id = self.next_request.get();
        self.next_request.set(id.wrapping_add(1));
        id
    }

    /// The page a job acts on: its named tab (only if this session owns it, a
    /// grant gives it, or — a worker — its lead owns it), else the session's
    /// current page, else — a worker with none — its lead's (docs/90 2.8;
    /// `browser_tool` refuses acting on a borrowed page).
    pub(crate) fn page_for(&self, session: &str, tab: Option<u64>) -> Result<Option<Entity<WebviewState>>, String> {
        let key = self.aliases.resolve_session(session);
        if let Some(tab) = tab {
            if let Some(page) = self.tab_pages.borrow_mut().get_mut(&tab).filter(|page| page.session == key) {
                page.used = Instant::now();
                return Ok(Some(page.page.clone()));
            }
            if let Some((state, _)) = self.granted(&key, tab) {
                return Ok(Some(state));
            }
            if let Some(state) = self.borrowed_page(&key, Some(tab)) {
                return Ok(Some(state));
            }
            return Err(format!("no tab {tab} in this session: browser_tabs lists them"));
        }
        let own = self.browsers.borrow().get(&key).cloned();
        Ok(own.or_else(|| self.borrowed_page(&key, None)))
    }

    fn tab_handle(&self, view: &Entity<WebviewState>) -> TabHandle {
        self.tab_agents.borrow_mut().entry(view.entity_id()).or_default().clone()
    }

    /// Reads what `view` has said into its tab's log. A main-frame navigation ends
    /// the document's refs.
    fn pump_events(&self, view: &Entity<WebviewState>, tab: &TabHandle, cx: &mut App) {
        let events = view.update(cx, |state, _| match state.automation() {
            Some(page) => {
                page.keep_events(true);
                page.take_events()
            }
            None => Vec::new(),
        });
        let mut agent = tab.borrow_mut();
        for event in events {
            let params = serde_json::from_str::<Value>(&event.params).unwrap_or(Value::Null);
            agent.log.absorb(&event.method, &params);
        }
        let documents = agent.log.documents();
        if documents != agent.refs_document {
            agent.refs_document = documents;
            agent.refs.clear();
            agent.last_snapshot.clear();
        }
    }

    /// One pass over the running jobs. Never blocks: a job sends at most one call
    /// per pass and answers arrive on later ones.
    pub(super) fn poll_jobs(&self, cx: &mut App) {
        let now = Instant::now();
        let mut jobs = std::mem::take(&mut *self.jobs.borrow_mut());
        let mut keep = Vec::with_capacity(jobs.len());
        for mut running in jobs.drain(..) {
            let finished = self.poll_job(&mut running, now, cx);
            if !finished {
                keep.push(running);
            }
        }
        let mut slot = self.jobs.borrow_mut();
        // Jobs started during this pass landed in the slot behind these.
        keep.append(&mut slot);
        *slot = keep;
    }

    /// Advances one job; `true` when it has answered.
    fn poll_job(&self, running: &mut RunningJob, now: Instant, cx: &mut App) -> bool {
        let respond = |running: &RunningJob, outcome: Result<Value, String>| match outcome {
            Ok(value) => send(&running.reply, &running.id, true, with_download_notes(&running.session, value)),
            Err(error) => send(&running.reply, &running.id, false, json!({"error": error})),
        };
        if running.view.is_none() {
            let page = if running.opens && self.borrowed_page(&running.session, running.tab).is_some() {
                Ok(None)
            } else {
                self.page_for(&running.session, running.tab)
            };
            match page {
                // A page that was just woken loads before it is read.
                Ok(Some(view)) if running.waking.is_some() => {
                    let since = running.waking.as_mut().map(|(_, up)| up.get_or_insert(now).elapsed()).unwrap_or_default();
                    if since < WAKE_SETTLE || (since < WAKE_LOAD && view.read(cx).loading()) {
                        return false;
                    }
                    running.deadline = now + self.job_timeout();
                    running.waking = None;
                    running.view = Some(view);
                }
                Ok(Some(view)) => running.view = Some(view),
                Ok(None) => {
                    if now >= running.deadline {
                        respond(running, Err(BROWSER_NO_ANSWER.to_owned()));
                        return true;
                    }
                    return false;
                }
                Err(error) => {
                    // Asleep: the harness is building it, unless it said the
                    // tab is not this session's.
                    if let Some((answer, _)) = &running.waking {
                        let refused = answer.try_recv().is_ok_and(|text| text.contains("\"error\""));
                        if !refused && now < running.deadline {
                            return false;
                        }
                    }
                    respond(running, Err(error));
                    return true;
                }
            }
        }
        let Some(view) = running.view.clone() else { return false };
        let tab = self.tab_handle(&view);
        self.pump_events(&view, &tab, cx);
        if view.update(cx, |state, _| state.automation().is_none()) {
            respond(running, Err(String::from("this page has no DevTools channel (it is not a Chromium page)")));
            return true;
        }
        if let Some(start) = running.start.take() {
            running.job = Some(start(tab));
        }
        // The person driving pauses the tool between calls; the deadline waits too.
        if self.held.borrow().contains(&running.session) && running.in_flight.is_none() {
            running.deadline = now + self.job_timeout();
            return false;
        }
        if running.asking.is_some() {
            if now >= running.deadline {
                running.asking = None;
                if let Some(job) = running.job.as_mut() {
                    job.decide(false);
                }
                running.deadline = now + self.job_timeout();
            }
            return false;
        }
        if let Some(request) = running.in_flight {
            let answers = view.update(cx, |state, _| state.automation().map(|page| page.take_answers()).unwrap_or_default());
            let mut ours = None;
            for (id, answer) in answers {
                if id == request {
                    ours = Some(answer);
                } else {
                    let mut stash = self.eval_stash.borrow_mut();
                    if stash.len() >= EVAL_STASH_MAX {
                        stash.clear();
                    }
                    stash.insert((running.session.clone(), id), answer);
                }
            }
            if ours.is_none() {
                ours = self.eval_stash.borrow_mut().remove(&(running.session.clone(), request));
            }
            let Some(answer) = ours else {
                if now >= running.deadline {
                    respond(running, Err(BROWSER_NO_ANSWER.to_owned()));
                    return true;
                }
                return false;
            };
            running.in_flight = None;
            let answer = answer.and_then(|text| serde_json::from_str::<Value>(&text).map_err(|error| error.to_string()));
            if let Some(job) = running.job.as_mut() {
                job.answer(answer);
            }
        }
        let Some(job) = running.job.as_mut() else { return false };
        match job.poll(now) {
            JobStep::Send(method, params) => {
                let request = self.next_request();
                let params = params.to_string();
                view.update(cx, |state, _| {
                    if let Some(page) = state.automation() {
                        page.call(request, &method, &params);
                    }
                });
                running.in_flight = Some(request);
                false
            }
            JobStep::Ask(ask) => {
                running.asking = Some(ask);
                running.deadline = now + ASK_TIMEOUT;
                // The person must be able to see it: the foreground session's pane
                // opens on its page, as it does for an agent's navigation.
                if let Some(hook) = self.browser_open.borrow().as_ref() {
                    hook(cx, running.session.clone());
                }
                false
            }
            JobStep::Waiting => {
                if now >= running.deadline {
                    respond(running, Err(BROWSER_NO_ANSWER.to_owned()));
                    return true;
                }
                false
            }
            JobStep::Done(outcome) => {
                respond(running, outcome);
                true
            }
        }
    }

    /// Dispatch one `browser_*` job. Refusals answer at once; everything else
    /// becomes a [`RunningJob`] for [`Self::poll_jobs`]. Every arm ends in exactly
    /// one reply.
    pub(super) fn browser_tool(
        &self,
        session: &str,
        tool: &str,
        params: &Value,
        job_id: &Value,
        reply: mpsc::Sender<String>,
        cx: &mut App,
    ) {
        // `execute` already resolved once; resolve again so a lane whose
        // thread id landed between queueing and this drain still reaches its
        // browser — and so the pane hook below sees the lane's current id.
        let session = self.aliases.resolve_session(session);
        let session = session.as_str();
        let tab = params.get("tab").and_then(Value::as_u64);
        let label = browser_activity_label(tool, &self.with_ref_name(session, tab, params));
        let args = params.clone();
        let start: JobStart = match tool {
            names::BROWSER_TABS => {
                let call = TabsCall { session: session.to_owned(), params: args, id: job_id.clone(), reply };
                match self.browser_tabs.borrow().as_ref() {
                    Some(hook) => hook(cx, call),
                    None => answer_tabs(&call, Err(String::from("tabs are not available here"))),
                }
                return;
            }
            names::BROWSER_NAVIGATE => {
                let url = params.get("url").and_then(Value::as_str).unwrap_or("").to_owned();
                if url.trim().is_empty() {
                    send(&reply, job_id, false, json!({"error": "browser_navigate needs url"}));
                    return;
                }
                if !browser_url_allowed(&url) {
                    send(
                        &reply,
                        job_id,
                        false,
                        json!({"error": format!(
                            "refused URL: {url} (browser_navigate takes http, https, file, or about:blank)"
                        )}),
                    );
                    return;
                }
                // The person watches the agent browse: the pane opens on
                // Browser, unfocused. Deferred like the dock hook — `drain`
                // runs inside a Harness update.
                if tab.is_none() {
                    if let Some(hook) = self.browser_open.borrow().as_ref() {
                        hook(cx, session.to_owned());
                    }
                }
                Box::new(move |handle| PageJob::new(handle, move |ctx| tools::navigate(ctx, url)))
            }
            names::BROWSER_SNAPSHOT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::snapshot(ctx, args))),
            names::BROWSER_ACT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::act(ctx, args))),
            names::BROWSER_READ => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::read(ctx, args))),
            names::BROWSER_SCREENSHOT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::screenshot(ctx, args))),
            names::BROWSER_WAIT => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::wait(ctx, args))),
            names::BROWSER_RUN => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::run(ctx, args))),
            names::BROWSER_FETCH => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::fetch(ctx, args))),
            names::BROWSER_CONSOLE => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::console(ctx, args))),
            names::BROWSER_NETWORK => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::network(ctx, args))),
            names::BROWSER_ERRORS => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::errors(ctx, args))),
            names::BROWSER_EMULATE => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::emulate(ctx, args))),
            names::BROWSER_MEASURE => Box::new(move |handle| PageJob::new(handle, move |ctx| measure::measure(ctx, args))),
            names::BROWSER_UPLOAD => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::upload(ctx, args))),
            names::BROWSER_ASK => Box::new(move |handle| PageJob::new(handle, move |ctx| tools::ask_tool(ctx, args))),
            // `execute` only routes the browser family here.
            _ => {
                send(&reply, job_id, false, json!({"error": format!("unknown tool: {tool}")}));
                return;
            }
        };
        // docs/90 2.8: a worker reads its lead's page; acting there is the
        // lead's (and the person's) — refused before anything runs.
        // Opening a page without naming a tab gives it one of its own.
        let opens = tool == names::BROWSER_NAVIGATE && tab.is_none();
        let borrowed = self.borrowed_page(session, tab).is_some();
        if !opens && !read_only_tool(tool) && borrowed {
            let whose = match tab {
                Some(tab) => format!("tab {tab} is your lead's"),
                None => "the page you see is your lead's (you have none of your own)".to_owned(),
            };
            send(&reply, job_id, false, json!({"error": format!("{whose}: read it with browser_snapshot, browser_read or browser_screenshot, but do not act on it. To act, open your own page with browser_navigate.")}));
            return;
        }
        if let Some(tab) = tab {
            let key = self.aliases.resolve_session(session);
            let owned = self.tab_pages.borrow().get(&tab).is_some_and(|page| page.session == key);
            let grant = (!owned).then(|| self.granted(&key, tab)).flatten();
            if grant.as_ref().is_some_and(|(_, read_only)| *read_only) && !read_only_tool(tool) {
                send(&reply, job_id, false, json!({"error": format!("tab {tab} is the person's and read-only for you: read it, or open your own tab with browser_tabs")}));
                return;
            }
        } else if !read_only_tool(tool) && self.current_page_read_only(session) {
            // A browser chat's default page is the person's tab in front; Read only holds there too.
            send(&reply, job_id, false, json!({"error": "the page in front is the person's and read-only for you (Settings › Browser › Agents): read it, never act on it"}));
            return;
        }
        // A tab of the session's whose page sleeps is woken, and the
        // call waits for it.
        let mut waking = None;
        if let Some(named) = tab.filter(|_| self.page_for(session, tab).is_err()) {
            if let Some(hook) = self.browser_tabs.borrow().as_ref() {
                let (answer, woken) = mpsc::channel();
                hook(cx, TabsCall { session: session.to_owned(), params: json!({"op": WAKE_TAB, "tab": named}), id: job_id.clone(), reply: answer });
                waking = Some((woken, None));
            }
        }
        if tool != names::BROWSER_NAVIGATE && waking.is_none() {
            match self.page_for(session, tab) {
                Ok(Some(_)) => {}
                Ok(None) => {
                    send(&reply, job_id, false, json!({"error": "no browser for this session yet; browser_navigate opens it"}));
                    return;
                }
                Err(error) => {
                    send(&reply, job_id, false, json!({"error": error}));
                    return;
                }
            }
        }
        if !read_only_tool(tool) && !borrowed {
            if let Ok(Some(page)) = self.page_for(session, tab) {
                page.update(cx, |page, cx| page.end_annotate(cx));
            }
        }
        self.jobs.borrow_mut().push(RunningJob {
            id: job_id.clone(),
            session: session.to_owned(),
            tab,
            label,
            deadline: Instant::now() + self.job_timeout(),
            reply,
            start: Some(start),
            job: None,
            view: None,
            in_flight: None,
            asking: None,
            waking,
            opens,
        });
    }
}

/// The `browser_tabs` op the service itself sends: build the page of a
/// sleeping tab.
pub(crate) const WAKE_TAB: &str = "wake";

/// Whether `tool` only reads a page: what a read-only tab grant allows.
fn read_only_tool(tool: &str) -> bool {
    matches!(
        tool,
        names::BROWSER_SNAPSHOT | names::BROWSER_READ | names::BROWSER_SCREENSHOT | names::BROWSER_WAIT | names::BROWSER_CONSOLE | names::BROWSER_NETWORK | names::BROWSER_ERRORS | names::BROWSER_MEASURE
    )
}

/// Whether `browser_navigate` takes `url`: `http`, `https`, `file`, or
/// `about:blank` — anything else (`javascript:`, `data:`, custom schemes)
/// is refused before any webview ever sees it.
pub(crate) fn browser_url_allowed(url: &str) -> bool {
    if url == "about:blank" {
        return true;
    }
    let lower = url.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://") || lower.starts_with("file://")
}

#[cfg(all(test, feature = "probe"))]
mod tests;

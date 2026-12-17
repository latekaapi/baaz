//! The `desktop_*` tools on the app side: one worker thread per window owns
//! the desktop driver and answers each call's reply channel when the driver
//! does, so a 30 s `desktop_wait` never holds the UI thread.
//!
//! The driver is the request server of `desktop-core` over a backend: the
//! `baaz-desktop` child (the native backend, which needs the person's
//! Accessibility and Screen Recording grants) or, for tests and captures, the
//! scripted fixture app in this process, which needs nothing. Which one a run
//! gets is decided once, by the runtime ([`DesktopDriver`]); a run that gets
//! the scripted one never starts the child.
//!
//! The child dies alone: a call it does not answer within [`CALL_LIMIT`] ends
//! it, a call it stops on answers [`STOPPED`], and the next call starts a new
//! one. A child that stops twice in a row rests for [`REST`] before the next
//! start, so a driver that cannot run (no grants, a broken install) is not
//! started on every call. Calls are answered one at a time, in order.
//!
//! A call on an app the person has not allowed comes back as an [`Ask`]
//! instead of an answer ([`DesktopTools::take_asks`]): the service puts it on
//! Baaz's card and, on a yes, sends the same call again with the app allowed.

use desktop_core::scripted::Scripted;
use desktop_core::server::Server;
use desktop_core::wire::{write_request, Allow, Ask, Request, Response, END_SESSION, STOPPED};
use provider_runtime::ChildProcess;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The longest a call may take in the child: `desktop_wait` stops at 30 s,
/// and an act's own waits are short. Below the bridge's read timeout.
pub(crate) const CALL_LIMIT: Duration = Duration::from_secs(90);

/// How long a call waits on the person's card before Baaz answers it
/// itself. Below the bridge's read timeout (660 s).
pub(crate) const ASK_LIMIT: Duration = Duration::from_secs(600);

/// What a call that waited out [`ASK_LIMIT`] answers.
pub(crate) const NOBODY_ANSWERED: &str = "stopped: nobody answered on Baaz's card within 10 minutes; nothing was done";

/// How long a child that stopped twice in a row is left alone.
pub(crate) const REST: Duration = Duration::from_secs(60);

/// What a call answers when the child did not answer in time.
const NO_ANSWER: &str = "the desktop driver did not answer";

/// Which driver answers this run's desktop calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DesktopDriver {
    /// The `baaz-desktop` child at this path, started on the first call.
    Native(PathBuf),
    /// The scripted fixture app, in this process.
    Scripted,
}

/// One call on its way to the worker, or back from it with a question.
pub(crate) struct Work {
    pub(crate) session: String,
    pub(crate) tool: String,
    pub(crate) params: Value,
    pub(crate) id: Value,
    pub(crate) reply: mpsc::Sender<String>,
    /// What the person allowed for it.
    pub(crate) allow: Allow,
}

/// Calls waiting on the person, with what to ask, and the bell that tells
/// the service to look.
#[derive(Clone)]
struct Asked {
    calls: Arc<Mutex<Vec<(Ask, Work)>>>,
    /// Calls the person said yes to, to send again.
    again: Arc<Mutex<Vec<Work>>>,
    wake: futures::channel::mpsc::UnboundedSender<()>,
}

/// A call held on a card: taken by the person's answer or by the limit,
/// whichever comes first.
type Held = Arc<Mutex<Option<Work>>>;

pub(crate) struct DesktopTools {
    driver: DesktopDriver,
    /// Where kept screenshots go, one folder per session, and the child's log.
    runs: PathBuf,
    limit: Duration,
    asked: Asked,
    /// Calls on a card, with when they stop waiting.
    held: RefCell<Vec<(Instant, Held)>>,
    /// The worker, started on the first call.
    worker: RefCell<Option<mpsc::Sender<Work>>>,
}

impl DesktopTools {
    /// `wake` rings when a call comes back with a question.
    pub(crate) fn new(driver: DesktopDriver, runs: PathBuf, wake: futures::channel::mpsc::UnboundedSender<()>) -> Self {
        Self::with_limit(driver, runs, wake, CALL_LIMIT)
    }

    fn with_limit(driver: DesktopDriver, runs: PathBuf, wake: futures::channel::mpsc::UnboundedSender<()>, limit: Duration) -> Self {
        DesktopTools { driver, runs, limit, asked: Asked { calls: Arc::default(), again: Arc::default(), wake }, held: RefCell::default(), worker: RefCell::new(None) }
    }

    /// Hands one call to the worker; its reply goes to `work.reply` when the
    /// driver answers, unless it comes back through [`Self::take_asks`].
    /// Every call gets exactly one reply.
    pub(crate) fn call(&self, work: Work) {
        let mut worker = self.worker.borrow_mut();
        let sender = worker.get_or_insert_with(|| spawn_worker(self.driver.clone(), self.runs.clone(), self.limit, self.asked.clone()));
        if let Err(mpsc::SendError(work)) = sender.send(work) {
            // The worker thread is gone: answer this call; the next starts
            // a fresh worker.
            *worker = None;
            super::send(&work.reply, &work.id, false, json!({"error": STOPPED}));
        }
    }

    /// Ends `session`'s driver work: the apps it holds are free for another
    /// session. Its turn ended, it stopped, or it is forgotten. With no
    /// driver running nothing is held, and none is started for it.
    pub(crate) fn end_session(&self, session: &str) {
        if self.worker.borrow().is_none() {
            return;
        }
        let (reply, _) = mpsc::channel();
        self.call(Work { session: session.to_owned(), tool: END_SESSION.to_owned(), params: json!({}), id: Value::Null, reply, allow: Allow::default() });
    }

    /// Forgets `sessions`: their driver work ends (their apps are free) and
    /// a call of theirs still on a card answers that the session is gone.
    pub(crate) fn forget(&self, sessions: &std::collections::HashSet<String>) {
        self.held.borrow_mut().retain(|(_, held)| {
            let mut slot = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.as_ref().is_some_and(|work| sessions.contains(&work.session)) {
                let work = slot.take().expect("checked");
                super::send(&work.reply, &work.id, false, json!({"error": "stopped: the session was closed; nothing was done"}));
            }
            slot.is_some()
        });
        for session in sessions {
            self.end_session(session);
        }
    }

    /// Whether a call of `session` is waiting on a card: what a forget is
    /// tested against.
    #[cfg(test)]
    pub(crate) fn holds(&self, session: &str) -> bool {
        self.held.borrow().iter().any(|(_, held)| held.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_some_and(|work| work.session == session))
    }

    /// The calls that came back with a question since the last look; each
    /// is the service's to put on a card ([`Self::hold`]).
    pub(crate) fn take_asks(&self) -> Vec<(Ask, Work)> {
        std::mem::take(&mut *self.asked.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    /// Holds `work` on the card that asks `ask` until `deadline`. The
    /// returned answer sends it again with `ask` allowed on a yes, answers
    /// the agent with the reason on a no, and does nothing once the limit
    /// has answered it ([`Self::poll`]).
    pub(crate) fn hold(&self, ask: &Ask, work: Work, deadline: Instant) -> Box<dyn FnOnce(Result<(), String>) + Send> {
        let held: Held = Arc::new(Mutex::new(Some(work)));
        self.held.borrow_mut().push((deadline, held.clone()));
        let asked = self.asked.clone();
        let ask = ask.clone();
        Box::new(move |answer| {
            let Some(mut work) = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else { return };
            if let Err(why) = answer {
                return super::send(&work.reply, &work.id, false, json!({"error": why}));
            }
            match ask {
                Ask::App { bundle_id, .. } => work.allow.apps.push(bundle_id),
                Ask::Press { .. } => work.allow.press = true,
                Ask::Front { bundle_id, .. } => work.allow.front.push(bundle_id),
            }
            asked.again.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(work);
            let _ = asked.wake.unbounded_send(());
        })
    }

    /// Sends again the calls the person said yes to, and answers those
    /// nobody answered by their deadline.
    pub(crate) fn poll(&self, now: Instant) {
        let again = std::mem::take(&mut *self.asked.again.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        for work in again {
            self.call(work);
        }
        self.held.borrow_mut().retain(|(deadline, held)| {
            let mut slot = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if now >= *deadline {
                if let Some(work) = slot.take() {
                    super::send(&work.reply, &work.id, false, json!({"error": NOBODY_ANSWERED}));
                }
            }
            slot.is_some()
        });
    }
}

fn spawn_worker(driver: DesktopDriver, runs: PathBuf, limit: Duration, asked: Asked) -> mpsc::Sender<Work> {
    let (tx, rx) = mpsc::channel::<Work>();
    std::thread::Builder::new()
        .name("baaz-desktop-tools".into())
        .spawn(move || {
            let mut answerer = Answerer::new(&driver, &runs, limit);
            for work in rx {
                let request = Request { id: 0, session: work.session.clone(), tool: work.tool.clone(), params: work.params.clone(), allow: Some(work.allow.clone()) };
                // A panic in the driver answers this call and starts over
                // with a fresh one; the worker and the calls behind it carry on.
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answerer.answer(request))).unwrap_or_else(|_| {
                    answerer = Answerer::new(&driver, &runs, limit);
                    Err(STOPPED.to_owned())
                });
                if let Some(ask) = answer.as_ref().err().and_then(|error| Ask::of(error)) {
                    asked.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((ask, work));
                    let _ = asked.wake.unbounded_send(());
                    continue;
                }
                match answer {
                    Ok(result) => super::send(&work.reply, &work.id, true, result),
                    Err(error) => super::send(&work.reply, &work.id, false, json!({"error": error})),
                }
            }
        })
        .expect("desktop tools thread starts");
    tx
}

/// What answers on the worker thread.
enum Answerer {
    Scripted(Box<Server<Scripted>>),
    Native(Native),
}

impl Answerer {
    fn new(driver: &DesktopDriver, runs: &Path, limit: Duration) -> Self {
        match driver {
            // Baaz's own pid is refused, as the child refuses its parent.
            DesktopDriver::Scripted => {
                Answerer::Scripted(Box::new(Server::new(Scripted::default(), runs.to_owned(), vec![std::process::id() as i32])))
            }
            DesktopDriver::Native(path) => Answerer::Native(Native {
                path: path.clone(),
                runs: runs.to_owned(),
                limit,
                child: None,
                next: 0,
                stops_in_a_row: 0,
                resting_until: None,
            }),
        }
    }

    fn answer(&mut self, request: Request) -> Result<Value, String> {
        match self {
            Answerer::Scripted(server) => server.handle(&request),
            Answerer::Native(native) => native.answer(request),
        }
    }
}

/// The `baaz-desktop` child and what is known about its health.
struct Native {
    path: PathBuf,
    runs: PathBuf,
    limit: Duration,
    child: Option<Driver>,
    next: u64,
    /// Children that stopped since the last answer.
    stops_in_a_row: u32,
    resting_until: Option<Instant>,
}

/// A running `baaz-desktop serve` child. Dropping it ends the child.
struct Driver {
    _process: ChildProcess,
    stdin: File,
    /// Lines from its stdout, read on their own thread so a call can time out.
    lines: mpsc::Receiver<String>,
}

impl Native {
    fn answer(&mut self, mut request: Request) -> Result<Value, String> {
        if let Some(until) = self.resting_until {
            if Instant::now() < until {
                return Err("the desktop driver keeps stopping; try again in a minute".into());
            }
            self.resting_until = None;
        }
        if self.child.is_none() {
            // A child that is not running holds nothing to end.
            if request.tool == END_SESSION {
                return Ok(json!({"released": []}));
            }
            self.child = Some(start_driver(&self.path, &self.runs)?);
        }
        let driver = self.child.as_mut().expect("just started");
        self.next += 1;
        request.id = self.next;
        let reply = write_request(&mut driver.stdin, &request).and_then(|()| read_reply(&driver.lines, request.id, self.limit));
        match &reply {
            Err(error) if error == STOPPED || error.starts_with(NO_ANSWER) => {
                self.child = None;
                self.stops_in_a_row += 1;
                if self.stops_in_a_row >= 2 {
                    self.resting_until = Some(Instant::now() + REST);
                    self.stops_in_a_row = 0;
                }
            }
            _ => self.stops_in_a_row = 0,
        }
        reply
    }
}

/// Waits up to `limit` for the answer to `id`. The end of the child's
/// output answers [`STOPPED`]; other ids and unparseable lines are skipped.
fn read_reply(lines: &mpsc::Receiver<String>, id: u64, limit: Duration) -> Result<Value, String> {
    let deadline = Instant::now() + limit;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match lines.recv_timeout(left) {
            Ok(line) => {
                if let Ok(response) = serde_json::from_str::<Response>(line.trim_end()) {
                    if response.id == id {
                        return response.into_result();
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Err(format!("{NO_ANSWER} in {} s; it was restarted", limit.as_secs())),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(STOPPED.to_owned()),
        }
    }
}

fn start_driver(path: &Path, runs: &Path) -> Result<Driver, String> {
    let mut command = Command::new(path);
    command.arg("serve").arg("--runs").arg(runs);
    let spawned = ChildProcess::spawn(&command).map_err(|e| format!("the desktop driver did not start ({}): {e}", path.display()))?;
    let (tx, lines) = mpsc::channel();
    let stdout = spawned.stdout;
    std::thread::Builder::new()
        .name("baaz-desktop-out".into())
        .spawn(move || {
            for line in BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        })
        .map_err(|e| format!("the desktop driver's output: {e}"))?;
    // Its stderr goes to a log beside the runs, rewritten per start, so a
    // full pipe never stops it and a failed start can be read.
    let mut stderr = spawned.stderr;
    let log = runs.join("driver.log");
    let _ = std::fs::create_dir_all(runs);
    std::thread::Builder::new()
        .name("baaz-desktop-err".into())
        .spawn(move || {
            let _ = match File::create(&log) {
                Ok(mut file) => std::io::copy(&mut stderr, &mut file),
                Err(_) => std::io::copy(&mut stderr, &mut std::io::sink()),
            };
        })
        .map_err(|e| format!("the desktop driver's log: {e}"))?;
    Ok(Driver { _process: spawned.process, stdin: spawned.stdin, lines })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A stand-in `baaz-desktop`: a script that answers each request with
    /// `{"pid": <its pid>}`, and after `after` answers either exits
    /// (`exit`) or stops answering (`hang`).
    fn stand_in(dir: &Path, mode: &str, after: u32) -> PathBuf {
        let path = dir.join(format!("driver-{mode}-{after}"));
        let script = format!(
            "#!/usr/bin/env python3\nimport json, os, sys, time\nn = 0\nfor line in sys.stdin:\n    if n >= {after}:\n        if '{mode}' == 'exit':\n            sys.exit(0)\n        time.sleep(60)\n    req = json.loads(line)\n    print(json.dumps({{'id': req['id'], 'ok': {{'pid': os.getpid()}}}}), flush=True)\n    n += 1\n"
        );
        std::fs::write(&path, script).expect("script writes");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).expect("script runs");
        path
    }

    fn bell() -> futures::channel::mpsc::UnboundedSender<()> {
        futures::channel::mpsc::unbounded().0
    }

    fn scratch() -> PathBuf {
        use std::sync::atomic::{AtomicU32, Ordering};
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!("baaz-desktop-tools-{}-{}", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
        std::fs::create_dir_all(&dir).expect("scratch");
        dir
    }

    /// One call through the tools, waiting for its one reply.
    fn ask(tools: &DesktopTools) -> Value {
        let (tx, rx) = mpsc::channel();
        tools.call(Work { session: "s-1".into(), tool: "desktop_apps".into(), params: json!({}), id: json!(1), reply: tx, allow: Allow::default() });
        let reply = rx.recv_timeout(Duration::from_secs(20)).expect("one reply");
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err(), "only one reply");
        serde_json::from_str(&reply).expect("a JSON reply")
    }

    fn error(reply: &Value) -> String {
        assert_eq!(reply["ok"], false, "{reply}");
        reply["error"]["error"].as_str().unwrap_or_default().to_owned()
    }

    /// Forget removes the folder the driver keeps a session's screenshots in.
    #[test]
    fn forget_names_the_folder_the_driver_writes() {
        let root = Path::new("/state");
        for id in ["019b-abc", "req/../x", "", "a b:c"] {
            assert_eq!(baaz_core::sessions::desktop_runs_of(root, id), root.join("desktop-runs").join(desktop_core::server::runs_folder_name(id)), "{id}");
        }
    }

    /// The desktop gate asks about the same controls as the browser's.
    #[test]
    fn the_desktop_gate_asks_about_the_browsers_words() {
        let (words, phrases) = baaz_browser_core::automation::policy::button_words();
        assert_eq!(words.as_slice(), desktop_core::consequential::WORDS);
        assert_eq!(phrases, desktop_core::consequential::SIGN_IN_PHRASES);
    }

    #[test]
    fn a_driver_that_cannot_start_says_so() {
        let dir = scratch();
        let tools = DesktopTools::new(DesktopDriver::Native(dir.join("missing")), dir.clone(), bell());
        assert!(error(&ask(&tools)).starts_with("the desktop driver did not start"));
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_child_that_stops_answers_stopped_and_the_next_call_starts_a_new_one() {
        let dir = scratch();
        let tools = DesktopTools::new(DesktopDriver::Native(stand_in(&dir, "exit", 1)), dir.clone(), bell());
        let first = ask(&tools);
        assert_eq!(first["ok"], true, "{first}");
        assert_eq!(error(&ask(&tools)), STOPPED);
        let third = ask(&tools);
        assert_eq!(third["ok"], true, "a new child answers: {third}");
        assert_ne!(first["result"]["pid"], third["result"]["pid"]);
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_hung_child_is_ended_and_one_that_keeps_stopping_rests() {
        let dir = scratch();
        let tools = DesktopTools::with_limit(DesktopDriver::Native(stand_in(&dir, "hang", 0)), dir.clone(), bell(), Duration::from_millis(300));
        assert!(error(&ask(&tools)).starts_with(NO_ANSWER));
        assert!(error(&ask(&tools)).starts_with(NO_ANSWER), "started once more");
        assert!(error(&ask(&tools)).contains("keeps stopping"), "then left alone");
        std::fs::remove_dir_all(dir).ok();
    }
}

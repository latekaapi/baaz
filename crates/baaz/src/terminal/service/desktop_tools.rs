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
use desktop_core::wire::{stop_line, write_request, Allow, Ask, Request, Response, Stops, END_SESSION, STOPPED};
use provider_runtime::ChildProcess;
use serde_json::{json, Value};
use std::cell::RefCell;
use std::fs::File;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};

/// The longest a call may take in the child: `desktop_wait` stops at 30 s,
/// and an act's own waits are short. Below the bridge's read timeout.
pub(crate) const CALL_LIMIT: Duration = Duration::from_secs(90);

/// How long a call waits on the person's cards, all of them, counted from
/// when it came in, before Baaz answers it itself; a call not started in
/// the driver by then is not started. With [`CALL_LIMIT`] after it, below
/// the bridge's read timeout (720 s): nothing is done after the agent was
/// told the call failed.
pub(crate) const ASK_LIMIT: Duration = Duration::from_secs(600);

/// What a call that waited out [`ASK_LIMIT`] answers.
pub(crate) const NOBODY_ANSWERED: &str = "stopped: nobody answered on Baaz's card within 10 minutes; nothing was done";

/// The act and release tools' names.
const ACT: &str = "desktop_act";
const RELEASE: &str = "desktop_release";

/// What a call that came in more than [`ASK_LIMIT`] ago answers instead of
/// starting.
pub(crate) const TOO_LATE: &str = "stopped: the call waited too long to start; nothing was done";

/// What a call waiting on a card answers when its session's turn ends.
pub(crate) const TURN_ENDED: &str = "stopped: the turn ended; nothing was done";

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

/// What `baaz-desktop permissions` answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
pub(crate) struct Setup {
    pub(crate) accessibility: bool,
    pub(crate) screen_recording: bool,
    /// macOS 15+'s one-time capture alert was answered for Baaz.
    #[serde(default)]
    pub(crate) capture_consented: bool,
}

/// One setup check's answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Checked {
    pub(crate) setup: Setup,
    /// Whether Baaz's own process may record the screen: macOS keeps the
    /// answer it had at launch, so a grant made since needs a relaunch.
    pub(crate) own_screen_recording: bool,
    /// A test capture from this app worked once: macOS's alert was allowed
    /// (a capture it refused fails), even when the driver cannot read
    /// macOS's record of the answer.
    pub(crate) test_captured: bool,
}

/// One check on Settings › Desktop.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Check {
    Allowed,
    NotAllowed,
    /// Allowed in System Settings, taking effect when Baaz starts again.
    NeedsRelaunch,
}

/// What Settings › Desktop shows: the last check, and whether one or a
/// test capture is running.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct SetupView {
    /// Why computer use is off this run, when it is; the checks below are
    /// then not run.
    pub(crate) off: Option<DesktopOffView>,
    pub(crate) checked: Option<Result<Checked, String>>,
    pub(crate) checking: bool,
    /// The last test capture taken since Baaz started.
    pub(crate) capture: Option<Result<(), String>>,
    pub(crate) capturing: bool,
}

impl Checked {
    pub(crate) fn accessibility(&self) -> Check {
        if self.setup.accessibility { Check::Allowed } else { Check::NotAllowed }
    }

    pub(crate) fn screen_recording(&self) -> Check {
        match (self.setup.screen_recording, self.own_screen_recording) {
            (true, true) => Check::Allowed,
            (true, false) => Check::NeedsRelaunch,
            (false, _) => Check::NotAllowed,
        }
    }

    pub(crate) fn capture(&self) -> Check {
        if self.setup.capture_consented || self.test_captured { Check::Allowed } else { Check::NotAllowed }
    }
}

/// The scripted driver's setup: nothing allowed until a test sets it.
#[derive(Clone, Debug, Default)]
struct ScriptedSetup {
    setup: Setup,
    own_screen_recording: bool,
    captures: u32,
    off: Option<DesktopOffView>,
}

/// Why computer use is off, in the person's words, and the one command
/// that fixes it ([`provider_runtime::helper_seal::DesktopOff`]).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DesktopOffView {
    pub(crate) reason: String,
    pub(crate) fix: Option<String>,
}

impl From<provider_runtime::helper_seal::DesktopOff> for DesktopOffView {
    fn from(off: provider_runtime::helper_seal::DesktopOff) -> Self {
        DesktopOffView { reason: off.to_string(), fix: off.fix() }
    }
}

/// The variable that lets the driver's capture raise macOS's alert (cua's
/// `ALLOW_ALERT_ENV`); set only for the test capture.
const CAPTURE_ALERT_ENV: &str = "CUA_DRIVER_ALLOW_CAPTURE_CONSENT_ALERT";

/// Whether `note` lists `app`.
fn test_captured(note: &Path, app: &str) -> bool {
    std::fs::read_to_string(note).is_ok_and(|text| text.lines().any(|line| line == app))
}

/// Adds `app` to `note` once.
fn remember_test_capture(note: &Path, app: &str) -> std::io::Result<()> {
    if test_captured(note, app) {
        return Ok(());
    }
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(note)?;
    writeln!(file, "{app}")
}

fn last_line(bytes: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(bytes);
    text.lines().rev().find(|line| !line.trim().is_empty()).map(|line| line.trim().trim_start_matches("baaz-desktop: ").to_owned())
}

/// Baaz's own Screen Recording answer, as macOS gave it this process.
fn own_screen_recording() -> bool {
    #[cfg(target_os = "macos")]
    {
        #[link(name = "CoreGraphics", kind = "framework")]
        extern "C" {
            fn CGPreflightScreenCaptureAccess() -> bool;
        }
        // SAFETY: no arguments; only reads this process's answer, never
        // prompts.
        unsafe { CGPreflightScreenCaptureAccess() }
    }
    #[cfg(not(target_os = "macos"))]
    false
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
    /// What each session's agent did in other apps, for the pane and the
    /// sidebar row.
    activity: Arc<Mutex<Activities>>,
    /// When each call (session and id) first came in: its cards and its
    /// start are timed from there, however many times it is asked again.
    arrived: Arc<Mutex<std::collections::HashMap<String, Instant>>>,
    /// Sessions whose turn ended or was stopped, until their next turn
    /// begins: nothing of theirs runs, not even a call queued behind a hung
    /// act (only the end of their driver work).
    ended: Arc<Mutex<std::collections::HashSet<String>>>,
}

impl Asked {
    /// Whether `work` belongs to a turn that is over.
    fn after_its_turn(&self, work: &Work) -> bool {
        work.tool != END_SESSION && self.ended.lock().unwrap_or_else(std::sync::PoisonError::into_inner).contains(&work.session)
    }

    fn key(work: &Work) -> Option<String> {
        (!work.id.is_null()).then(|| format!("{}\u{0}{}", work.session, work.id))
    }

    /// When `work` first came in, now if this is the first time.
    fn arrive(&self, work: &Work, now: Instant) -> Instant {
        let Some(key) = Self::key(work) else { return now };
        *self.arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner).entry(key).or_insert(now)
    }

    /// `work` is answered for good.
    fn done(&self, work: &Work) {
        if let Some(key) = Self::key(work) {
            self.arrived.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&key);
        }
    }

    /// Answers `work` with `error` and forgets when it came in.
    fn refuse(&self, work: &Work, error: &str) {
        self.done(work);
        super::send(&work.reply, &work.id, false, json!({"error": error}));
    }
}

/// Each session's desktop activity, and a count that moves on every
/// change so the window redraws only then.
#[derive(Debug, Default)]
struct Activities {
    by_session: std::collections::HashMap<String, Activity>,
    generation: u64,
}

/// What the right pane's Desktop screen and the sidebar row show of one
/// session's work in other apps.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Activity {
    /// The app the session is using: from its first act until its turn
    /// ends, it lets go, or it is forgotten.
    pub(crate) using: Option<String>,
    /// The app the last act was in.
    pub(crate) app: Option<String>,
    /// The window after the last act, and its size in pixels.
    pub(crate) image: Option<PathBuf>,
    pub(crate) size: Option<[u32; 2]>,
    /// Where the last step that named an element landed, as a share of the
    /// window's width and height.
    pub(crate) point: Option<[f64; 2]>,
    /// One line per step, oldest first, at most [`ACTIVITY_LINES`].
    pub(crate) lines: Vec<ActivityLine>,
    /// The person stopped the last act part way.
    pub(crate) stopped: bool,
}

/// One step on the pane's log.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct ActivityLine {
    pub(crate) at_ms: u64,
    pub(crate) line: String,
    pub(crate) foreground: bool,
}

/// How many steps the pane's log keeps per session.
pub(crate) const ACTIVITY_LINES: usize = 200;

impl Activities {
    /// An act answered: take its log entry off the answer (the agent never
    /// sees it) and keep what the pane shows.
    fn act_answered(&mut self, session: &str, result: &mut Value) {
        let Some(logged) = result.as_object_mut().and_then(|answer| answer.remove(desktop_core::server::LOGGED)) else { return };
        let activity = self.by_session.entry(session.to_owned()).or_default();
        let app = logged["app"].as_str().map(str::to_owned);
        // An act the person stopped ends the turn: the app is not in use.
        let stopped = result["stopped"]["reason"] == desktop_core::server::STOPPED_BY_PERSON;
        activity.using = if stopped { None } else { app.clone() };
        activity.app = app;
        if let Some(image) = logged["image"].as_str() {
            activity.image = Some(PathBuf::from(image));
            activity.size = logged["size"].as_array().and_then(|size| Some([size.first()?.as_u64()? as u32, size.get(1)?.as_u64()? as u32]));
        }
        if let Some([x, y]) = logged["point"].as_array().and_then(|point| Some([point.first()?.as_f64()?, point.get(1)?.as_f64()?])) {
            activity.point = Some([x, y]);
        }
        for step in logged["steps"].as_array().into_iter().flatten() {
            activity.lines.push(ActivityLine {
                // The driver's wall time, except under a capture's frozen
                // clock, whose times are the same every run.
                at_ms: if baaz_core::runtime::clock().is_frozen() { baaz_core::clock::now_ms() } else { step["at_ms"].as_u64().unwrap_or_default() },
                line: step["line"].as_str().unwrap_or_default().to_owned(),
                foreground: step["delivery"] == "foreground",
            });
        }
        let over = activity.lines.len().saturating_sub(ACTIVITY_LINES);
        activity.lines.drain(..over);
        activity.stopped = result["stopped"]["reason"] == desktop_core::server::STOPPED_BY_PERSON;
        self.generation += 1;
    }

    /// The session let go of its apps (its turn ended, or it released them).
    fn let_go(&mut self, session: &str) {
        if let Some(activity) = self.by_session.get_mut(session) {
            if activity.using.take().is_some() {
                self.generation += 1;
            }
        }
    }

    fn forget(&mut self, session: &str) {
        if self.by_session.remove(session).is_some() {
            self.generation += 1;
        }
    }
}

/// A call held on a card: taken by the person's answer or by the limit,
/// whichever comes first.
type Held = Arc<Mutex<Option<Work>>>;

pub(crate) struct DesktopTools {
    driver: DesktopDriver,
    /// What Settings › Desktop shows, written by its checks off the UI
    /// thread.
    setup: Arc<Mutex<SetupView>>,
    /// The scripted driver's answers to those checks (tests and captures).
    scripted_setup: Arc<Mutex<ScriptedSetup>>,
    /// Where kept screenshots go, one folder per session, and the child's log.
    runs: PathBuf,
    limit: Duration,
    asked: Asked,
    /// Calls on a card, with when they stop waiting.
    held: RefCell<Vec<(Instant, Held)>>,
    /// The worker, started on the first call.
    worker: RefCell<Option<mpsc::Sender<Work>>>,
    /// Stops a session's act at once, while the worker waits on it.
    stopper: Arc<Stopper>,
}

/// Stops one session's act between steps from outside the worker: the
/// in-process server reads the flags, the child gets a stop line on a
/// second handle to its input (a line is written whole, so it never
/// splits a request the worker writes).
#[derive(Default)]
struct Stopper {
    stops: Arc<Stops>,
    pipe: Mutex<Option<File>>,
}

impl Stopper {
    fn stop(&self, session: &str) {
        self.stops.stop(session);
        if let Some(pipe) = self.pipe.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_mut() {
            let _ = pipe.write_all(stop_line(session).as_bytes());
        }
    }
}

impl DesktopTools {
    /// `wake` rings when a call comes back with a question.
    pub(crate) fn new(driver: DesktopDriver, runs: PathBuf, wake: futures::channel::mpsc::UnboundedSender<()>) -> Self {
        Self::with_limit(driver, runs, wake, CALL_LIMIT)
    }

    fn with_limit(driver: DesktopDriver, runs: PathBuf, wake: futures::channel::mpsc::UnboundedSender<()>, limit: Duration) -> Self {
        DesktopTools { driver, setup: Arc::default(), scripted_setup: Arc::default(), runs, limit, asked: Asked { calls: Arc::default(), again: Arc::default(), wake, activity: Arc::default(), arrived: Arc::default(), ended: Arc::default() }, held: RefCell::default(), worker: RefCell::new(None), stopper: Arc::default() }
    }

    /// What Settings › Desktop shows now.
    pub(crate) fn setup(&self) -> SetupView {
        self.setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone()
    }

    /// The setup check, to run off the UI thread; `None` while one is
    /// already running. It asks a new `baaz-desktop permissions` (a child,
    /// so macOS answers for Baaz) and never raises a prompt or alert.
    pub(crate) fn begin_setup_check(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let check = self.setup_check();
        let off = self.off_check();
        let view = self.setup.clone();
        {
            let mut view = view.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if view.checking {
                return None;
            }
            view.checking = true;
        }
        let changed = self.redraw();
        changed();
        Some(Box::new(move || {
            let off = off();
            let checked = match &off {
                Some(off) => Err(off.reason.clone()),
                None => check(),
            };
            {
                let mut view = view.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                view.checking = false;
                view.off = off;
                view.checked = Some(checked);
            }
            changed();
        }))
    }

    /// Whether computer use is off this run, by driver: the real one asks
    /// the launch checks (`helper_seal::desktop_ready`), the scripted one
    /// says what its scenario set.
    fn off_check(&self) -> Box<dyn FnOnce() -> Option<DesktopOffView> + Send> {
        match &self.driver {
            DesktopDriver::Native(_) => Box::new(|| provider_runtime::helper_seal::desktop_ready().err().map(DesktopOffView::from)),
            DesktopDriver::Scripted => {
                let scripted = self.scripted_setup.clone();
                Box::new(move || scripted.lock().unwrap_or_else(std::sync::PoisonError::into_inner).off.clone())
            }
        }
    }

    /// Take a test capture: the one call that lets macOS 15+ show its
    /// capture alert, of Baaz's own window, then checks again. `None`
    /// while one is running.
    pub(crate) fn begin_test_capture(&self) -> Option<Box<dyn FnOnce() + Send>> {
        let check = self.setup_check();
        let capture: Box<dyn FnOnce() -> Result<(), String> + Send> = match &self.driver {
            DesktopDriver::Native(path) => {
                let path = path.clone();
                Box::new(move || {
                    let out = provider_runtime::run::output_as_baaz(driver_command(&path).arg("test-capture").env(CAPTURE_ALERT_ENV, "1"))
                        .map_err(|e| format!("could not start the desktop driver: {e}"))?;
                    if out.status.success() {
                        Ok(())
                    } else {
                        Err(last_line(&out.stderr).unwrap_or_else(|| "the test capture failed".to_owned()))
                    }
                })
            }
            DesktopDriver::Scripted => {
                let scripted = self.scripted_setup.clone();
                Box::new(move || {
                    let mut scripted = scripted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    // Like the real driver, which often cannot read
                    // macOS's record of the answer: the capture works and
                    // the check still says no consent.
                    scripted.captures += 1;
                    Ok(())
                })
            }
        };
        let view = self.setup.clone();
        {
            let mut view = view.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if view.capturing {
                return None;
            }
            view.capturing = true;
        }
        let changed = self.redraw();
        changed();
        let (note, app) = (self.capture_note(), self.app_key());
        Some(Box::new(move || {
            let captured = capture();
            if captured.is_ok() {
                if let Err(error) = remember_test_capture(&note, &app) {
                    crate::baaz_log!("desktop: could not keep the test capture ({error})");
                }
            }
            let checked = check();
            {
                let mut view = view.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                view.capturing = false;
                view.capture = Some(captured);
                view.checked = Some(checked);
            }
            changed();
        }))
    }

    /// Moves the activity print and wakes the pump, which redraws the
    /// window: what Settings › Desktop calls when its view changes.
    fn redraw(&self) -> impl Fn() + Send + Sync + 'static {
        let (activity, wake) = (self.asked.activity.clone(), self.asked.wake.clone());
        move || {
            activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation += 1;
            let _ = wake.unbounded_send(());
        }
    }

    /// Where Baaz keeps the apps whose test capture worked: one app path a
    /// line, as the check build and Baaz can share a support folder.
    fn capture_note(&self) -> PathBuf {
        self.runs.with_file_name("desktop-test-captures")
    }

    /// This app, as the note names it: its desktop driver's path, inside
    /// the app bundle.
    fn app_key(&self) -> String {
        match &self.driver {
            DesktopDriver::Native(path) => path.to_string_lossy().into_owned(),
            DesktopDriver::Scripted => "scripted".to_owned(),
        }
    }

    /// The check itself, by driver.
    fn setup_check(&self) -> Box<dyn FnOnce() -> Result<Checked, String> + Send> {
        let (note, app) = (self.capture_note(), self.app_key());
        match &self.driver {
            DesktopDriver::Native(path) => {
                let path = path.clone();
                Box::new(move || {
                    let out = provider_runtime::run::output_as_baaz(driver_command(&path).arg("permissions")).map_err(|e| format!("could not start the desktop driver: {e}"))?;
                    let setup: Setup = serde_json::from_slice(&out.stdout).map_err(|_| "the desktop driver gave no answer".to_owned())?;
                    Ok(Checked { setup, own_screen_recording: own_screen_recording(), test_captured: test_captured(&note, &app) })
                })
            }
            DesktopDriver::Scripted => {
                let scripted = self.scripted_setup.clone();
                Box::new(move || {
                    let scripted = scripted.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    Ok(Checked { setup: scripted.setup, own_screen_recording: scripted.own_screen_recording, test_captured: test_captured(&note, &app) })
                })
            }
        }
    }

    /// The scripted driver's setup answers (tests and the probe's
    /// scripted scenarios); clears what the page last showed.
    #[cfg(any(test, feature = "probe"))]
    pub(crate) fn script_setup(&self, setup: Setup, own_screen_recording: bool, off: Option<DesktopOffView>) {
        *self.scripted_setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = ScriptedSetup { setup, own_screen_recording, captures: 0, off };
        *self.setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = SetupView::default();
    }

    /// How many test captures the scripted driver took.
    #[cfg(test)]
    pub(crate) fn scripted_captures(&self) -> u32 {
        self.scripted_setup.lock().unwrap_or_else(std::sync::PoisonError::into_inner).captures
    }

    /// Hands one call to the worker; its reply goes to `work.reply` when the
    /// driver answers, unless it comes back through [`Self::take_asks`].
    /// Every call gets exactly one reply.
    pub(crate) fn call(&self, work: Work) {
        if self.asked.after_its_turn(&work) {
            self.asked.refuse(&work, TURN_ENDED);
            return;
        }
        self.asked.arrive(&work, Instant::now());
        let mut worker = self.worker.borrow_mut();
        let sender = worker.get_or_insert_with(|| spawn_worker(self.driver.clone(), self.runs.clone(), self.limit, self.asked.clone(), self.stopper.clone()));
        if let Err(mpsc::SendError(work)) = sender.send(work) {
            // The worker thread is gone: answer this call; the next starts
            // a fresh worker.
            *worker = None;
            self.asked.refuse(&work, STOPPED);
        }
    }

    /// Ends `session`'s driver work: the apps it holds are free for another
    /// session. Its turn ended, it stopped, or it is forgotten. With no
    /// driver running nothing is held, and none is started for it.
    pub(crate) fn end_session(&self, session: &str) {
        self.asked.ended.lock().unwrap_or_else(std::sync::PoisonError::into_inner).insert(session.to_owned());
        // A call of its on a card, said yes to and not yet sent again, or
        // about to go on a card is answered: the turn that made it is over.
        self.held.borrow_mut().retain(|(_, held)| {
            let mut slot = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.as_ref().is_some_and(|work| work.session == session) {
                let work = slot.take().expect("checked");
                self.asked.refuse(&work, TURN_ENDED);
            }
            slot.is_some()
        });
        self.asked.again.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|work| {
            let mine = work.session == session;
            if mine {
                self.asked.refuse(work, TURN_ENDED);
            }
            !mine
        });
        self.asked.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).retain(|(_, work)| {
            let mine = work.session == session;
            if mine {
                self.asked.refuse(work, TURN_ENDED);
            }
            !mine
        });
        self.asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner).let_go(session);
        if self.worker.borrow().is_none() {
            return;
        }
        // An act running for it stops at its next step.
        self.stopper.stop(session);
        let (reply, _) = mpsc::channel();
        self.call(Work { session: session.to_owned(), tool: END_SESSION.to_owned(), params: json!({}), id: Value::Null, reply, allow: Allow::default() });
    }

    /// `session`'s next turn began: its desktop calls run again.
    pub(crate) fn turn_began(&self, session: &str) {
        self.asked.ended.lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(session);
    }

    /// Forgets `sessions`: their driver work ends (their apps are free) and
    /// a call of theirs still on a card answers that the session is gone.
    pub(crate) fn forget(&self, sessions: &std::collections::HashSet<String>) {
        self.held.borrow_mut().retain(|(_, held)| {
            let mut slot = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            if slot.as_ref().is_some_and(|work| sessions.contains(&work.session)) {
                let work = slot.take().expect("checked");
                self.asked.refuse(&work, "stopped: the session was closed; nothing was done");
            }
            slot.is_some()
        });
        for session in sessions {
            self.end_session(session);
            self.asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner).forget(session);
        }
    }

    /// What `session`'s agent did in other apps, if anything.
    pub(crate) fn activity(&self, session: &str) -> Option<Activity> {
        self.asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner).by_session.get(session).cloned()
    }

    #[cfg(feature = "probe")]
    pub(crate) fn mark_stopped(&self, session: &str) {
        let mut activity = self.asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(one) = activity.by_session.get_mut(session) {
            one.stopped = true;
        }
        activity.generation += 1;
    }

    /// Moves whenever any session's activity changes.
    pub(crate) fn activity_print(&self) -> u64 {
        self.asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner).generation
    }

    /// The sessions using an app now, with the app.
    pub(crate) fn using(&self) -> Vec<(String, String)> {
        let activity = self.asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut using: Vec<(String, String)> =
            activity.by_session.iter().filter_map(|(session, a)| Some((session.clone(), a.using.clone()?))).collect();
        using.sort();
        using
    }

    /// Whether a call of `session` is waiting on a card: what a forget is
    /// tested against.
    #[cfg(test)]
    pub(crate) fn holds(&self, session: &str) -> bool {
        self.held.borrow().iter().any(|(_, held)| held.lock().unwrap_or_else(std::sync::PoisonError::into_inner).as_ref().is_some_and(|work| work.session == session))
    }

    /// Puts `work` on a card asking `ask` without sending it first: what
    /// Baaz asks itself ([`launch_ask`]).
    pub(crate) fn ask(&self, ask: Ask, work: Work) {
        self.asked.arrive(&work, Instant::now());
        self.asked.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((ask, work));
        let _ = self.asked.wake.unbounded_send(());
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
        // One limit for all of a call's cards, from when it came in.
        let deadline = deadline.min(self.asked.arrive(&work, deadline.checked_sub(ASK_LIMIT).unwrap_or(deadline)) + ASK_LIMIT);
        let held: Held = Arc::new(Mutex::new(Some(work)));
        self.held.borrow_mut().push((deadline, held.clone()));
        let asked = self.asked.clone();
        let ask = ask.clone();
        Box::new(move |answer| {
            let Some(mut work) = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner).take() else { return };
            if let Err(why) = answer {
                return asked.refuse(&work, &why);
            }
            match ask {
                Ask::App { bundle_id, .. } => work.allow.apps.push(bundle_id),
                Ask::Press { .. } => work.allow.press = true,
                Ask::Front { bundle_id, .. } => work.allow.front.push(bundle_id),
                // Asked by Baaz, not the driver: the call goes again
                // straight to the driver, past the project check.
                Ask::Launch { .. } => {}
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
                    self.asked.refuse(&work, NOBODY_ANSWERED);
                }
            }
            slot.is_some()
        });
    }
}

fn spawn_worker(driver: DesktopDriver, runs: PathBuf, limit: Duration, asked: Asked, stopper: Arc<Stopper>) -> mpsc::Sender<Work> {
    let (tx, rx) = mpsc::channel::<Work>();
    std::thread::Builder::new()
        .name("baaz-desktop-tools".into())
        .spawn(move || {
            let mut answerer = Answerer::new(&driver, &runs, limit, &stopper);
            for work in rx {
                // Queued before its turn ended or was stopped (behind a hung
                // act, say): it never runs, nor starts a driver.
                if asked.after_its_turn(&work) {
                    asked.refuse(&work, TURN_ENDED);
                    continue;
                }
                if Instant::now() >= asked.arrive(&work, Instant::now()) + ASK_LIMIT {
                    asked.refuse(&work, TOO_LATE);
                    continue;
                }
                let request = Request { id: 0, session: work.session.clone(), tool: work.tool.clone(), params: work.params.clone(), allow: Some(work.allow.clone()) };
                // A panic in the driver answers this call and starts over
                // with a fresh one; the worker and the calls behind it carry on.
                let answer = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| answerer.answer(request))).unwrap_or_else(|_| {
                    answerer = Answerer::new(&driver, &runs, limit, &stopper);
                    Err(STOPPED.to_owned())
                });
                if let Some(ask) = answer.as_ref().err().and_then(|error| Ask::of(error)) {
                    asked.calls.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push((ask, work));
                    let _ = asked.wake.unbounded_send(());
                    continue;
                }
                asked.done(&work);
                if work.tool == END_SESSION {
                    // An act that was running when the turn ended answered
                    // before this: the app is let go after it (its answer
                    // woke the window), and the session's stop is cleared
                    // for its next turn.
                    asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner).let_go(&work.session);
                    stopper.stops.clear(&work.session);
                }
                match answer {
                    Ok(mut result) => {
                        if work.tool == ACT || work.tool == RELEASE {
                            let mut activity = asked.activity.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                            if work.tool == RELEASE {
                                activity.let_go(&work.session);
                            } else {
                                activity.act_answered(&work.session, &mut result);
                            }
                            drop(activity);
                            let _ = asked.wake.unbounded_send(());
                        }
                        super::send(&work.reply, &work.id, true, result)
                    }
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
    fn new(driver: &DesktopDriver, runs: &Path, limit: Duration, stopper: &Arc<Stopper>) -> Self {
        match driver {
            // Baaz's own pid is refused, as the child refuses its parent.
            DesktopDriver::Scripted => Answerer::Scripted(Box::new(
                Server::new(Scripted::default(), runs.to_owned(), vec![std::process::id() as i32]).with_stops(stopper.stops.clone()),
            )),
            DesktopDriver::Native(path) => Answerer::Native(Native {
                path: path.clone(),
                runs: runs.to_owned(),
                limit,
                child: None,
                next: 0,
                stops_in_a_row: 0,
                resting_until: None,
                stopper: stopper.clone(),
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
    /// Gets a second handle to each child's input, for stop lines.
    stopper: Arc<Stopper>,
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
            let child = start_driver(&self.path, &self.runs)?;
            *self.stopper.pipe.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = child.stdin.try_clone().ok();
            self.child = Some(child);
        }
        let driver = self.child.as_mut().expect("just started");
        self.next += 1;
        request.id = self.next;
        // Written under the stop line's lock: the two never interleave.
        let written = {
            let _pipe = self.stopper.pipe.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            write_request(&mut driver.stdin, &request)
        };
        let reply = written.and_then(|()| read_reply(&driver.lines, request.id, self.limit));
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

/// The driver as Baaz, checked against the launch seal. The unit tests'
/// stand-in drivers are scripts no seal can name, so there they start as
/// themselves; `provider_runtime`'s tests cover the sealed start.
#[cfg(not(test))]
fn spawn_driver(command: &Command) -> std::io::Result<provider_runtime::Spawned> {
    ChildProcess::spawn_as_baaz(command)
}

#[cfg(test)]
fn spawn_driver(command: &Command) -> std::io::Result<provider_runtime::Spawned> {
    ChildProcess::spawn(command)
}

/// The driver's command, with every `CUA_*` variable Baaz inherited
/// removed: the driver's library reads its switches from that prefix
/// (`CUA_DRIVER_DISABLE_KEY_FOCUS_GUARD`, `CUA_ENV_ALLOW_HOST_APP_EFFECTS`,
/// ...), so only the ones Baaz sets itself for a call reach it.
fn driver_command(path: &Path) -> Command {
    let mut command = Command::new(path);
    for (name, _) in std::env::vars_os() {
        if name.to_str().is_some_and(|name| name.starts_with("CUA_")) {
            command.env_remove(name);
        }
    }
    command
}

fn start_driver(path: &Path, runs: &Path) -> Result<Driver, String> {
    let mut command = driver_command(path);
    command.arg("serve").arg("--runs").arg(runs);
    // The one child that answers to macOS as Baaz: it acts on the person's
    // grants for Baaz, behind Baaz's own cards. It starts only as the driver
    // the seal read at launch recorded (`provider_runtime::helper_seal`).
    let spawned = spawn_driver(&command).map_err(|e| format!("the desktop driver did not start ({}): {e}", path.display()))?;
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

/// `path` with links resolved as far as it exists (`/tmp` is
/// `/private/tmp`), the rest as written: a bundle not built yet still reads
/// as inside its project.
fn resolved(path: &Path) -> PathBuf {
    for base in path.ancestors() {
        if let Ok(real) = std::fs::canonicalize(base) {
            return real.join(path.strip_prefix(base).unwrap_or(Path::new("")));
        }
    }
    path.to_path_buf()
}

/// The card a `desktop_launch` waits on, naming its arguments and whether
/// the app is built in `root` (the session's project: the session's mode
/// may let that one start without a card); `None` for any other call. A
/// path that is not an absolute `.app` goes on to the driver, which
/// refuses it.
pub(crate) fn launch_ask(work: &Work, root: &Path) -> Option<Ask> {
    if work.tool != mcp_bridge::names::DESKTOP_LAUNCH {
        return None;
    }
    let path = work.params.get("path").and_then(Value::as_str)?.trim_end_matches('/');
    if !path.starts_with('/') || !path.ends_with(".app") {
        return None;
    }
    let inside = resolved(Path::new(path)).starts_with(resolved(root));
    let args = work.params.get("args").and_then(Value::as_array).map(|args| args.iter().map(|a| a.as_str().map_or_else(|| a.to_string(), str::to_owned)).collect()).unwrap_or_default();
    let app = Path::new(path).file_stem().map(|stem| stem.to_string_lossy().into_owned()).unwrap_or_default();
    Some(Ask::Launch { app, path: path.to_owned(), args, inside })
}

/// The line a launch card shows, and what its yes covers: the path, then
/// each argument, quoted where the shell would split it.
pub(crate) fn launch_line(path: &str, args: &[String]) -> String {
    let quote = |word: &str| {
        if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./=:,+@%".contains(c)) {
            word.to_owned()
        } else {
            format!("'{}'", word.replace('\'', "'\\''"))
        }
    };
    std::iter::once(quote(path)).chain(args.iter().map(|a| quote(a))).collect::<Vec<_>>().join(" ")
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
    /// A call's cards and then its run in the driver end before the
    /// bridge stops reading: nothing is done after the agent was told the
    /// call failed.
    #[test]
    fn a_call_ends_before_the_bridge_gives_up() {
        let bridge = include_str!("../../../../mcp-bridge/src/terminal.rs");
        let ms: u64 = bridge
            .split("set_read_timeout(Some(Duration::from_millis(")
            .nth(1)
            .and_then(|rest| rest.split(')').next())
            .map(|n| n.replace('_', ""))
            .and_then(|n| n.parse().ok())
            .expect("the bridge's read timeout");
        assert!(ASK_LIMIT + CALL_LIMIT + Duration::from_secs(20) <= Duration::from_millis(ms), "{ms} ms");
    }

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

    /// No `CUA_*` switch Baaz inherited reaches the driver; the one Baaz
    /// sets for a test capture does.
    #[test]
    fn the_driver_gets_no_inherited_cua_switch() {
        let _guard = baaz_core::store::test_env_lock();
        let names = ["CUA_DRIVER_DISABLE_KEY_FOCUS_GUARD", "CUA_ENV_ALLOW_HOST_APP_EFFECTS", "CUA_ANYTHING_ELSE"];
        let saved: Vec<_> = names.iter().map(|name| (*name, std::env::var_os(name))).collect();
        for name in names {
            std::env::set_var(name, "1");
        }
        let plain = provider_runtime::session_spawn::command_env(&driver_command(Path::new("/usr/bin/true")));
        let capture = provider_runtime::session_spawn::command_env(driver_command(Path::new("/usr/bin/true")).env(CAPTURE_ALERT_ENV, "1"));
        for (name, value) in saved {
            match value {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
        let cua = |env: &[(std::ffi::OsString, std::ffi::OsString)]| env.iter().filter_map(|(name, _)| name.to_str().filter(|name| name.starts_with("CUA_")).map(str::to_owned)).collect::<Vec<_>>();
        assert!(cua(&plain).is_empty(), "{:?}", cua(&plain));
        assert_eq!(cua(&capture), vec![CAPTURE_ALERT_ENV.to_owned()]);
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

    /// Stop while an act hangs with another queued behind it: when the hung
    /// one times out, the queued one is refused and never reaches a driver,
    /// not even a fresh one; the session's next turn runs again.
    #[test]
    fn a_call_queued_behind_a_hung_act_never_runs_after_stop() {
        let dir = scratch();
        let seen = dir.join("seen");
        let recorder = dir.join("driver-recorder");
        let script = format!(
            "#!/usr/bin/env python3\nimport json, os, sys, time\nfor line in sys.stdin:\n    req = json.loads(line)\n    open('{}', 'a').write('%s %s\\n' % (req['tool'], req['id']))\n    if req['tool'] == 'desktop_act':\n        time.sleep(60)\n    print(json.dumps({{'id': req['id'], 'ok': {{'pid': os.getpid()}}}}), flush=True)\n",
            seen.display()
        );
        std::fs::write(&recorder, script).expect("script writes");
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&recorder, std::fs::Permissions::from_mode(0o755)).expect("script runs");
        let tools = DesktopTools::with_limit(DesktopDriver::Native(recorder), dir.clone(), bell(), Duration::from_millis(1500));
        let act = |id: u64| {
            let (tx, rx) = mpsc::channel();
            let params = json!({"app": "sh.baaz.fixture", "steps": [{"action": "key", "keys": "tab"}], "marker": id});
            tools.call(Work { session: "s-1".into(), tool: ACT.into(), params, id: json!(id), reply: tx, allow: Allow::default() });
            rx
        };
        let a = act(1);
        let started = Instant::now();
        while !std::fs::read_to_string(&seen).unwrap_or_default().contains("desktop_act") {
            assert!(started.elapsed() < Duration::from_secs(10), "the driver never got the first act");
            std::thread::sleep(Duration::from_millis(20));
        }
        let b = act(2);
        // The person stops the turn.
        tools.end_session("s-1");
        let a_reply: Value = serde_json::from_str(&a.recv_timeout(Duration::from_secs(20)).expect("A answers")).expect("JSON");
        assert!(error(&a_reply).starts_with(NO_ANSWER), "{a_reply}");
        let b_reply: Value = serde_json::from_str(&b.recv_timeout(Duration::from_secs(20)).expect("B answers")).expect("JSON");
        assert_eq!(error(&b_reply), TURN_ENDED);
        // Later calls of the stopped turn are refused too, without a driver.
        let late = act(3);
        let late: Value = serde_json::from_str(&late.recv_timeout(Duration::from_secs(5)).expect("answers")).expect("JSON");
        assert_eq!(error(&late), TURN_ENDED);
        std::thread::sleep(Duration::from_millis(300));
        let log = std::fs::read_to_string(&seen).unwrap_or_default();
        assert_eq!(log.matches("desktop_act").count(), 1, "only A ever reached a driver: {log}");
        // The next turn runs.
        tools.turn_began("s-1");
        assert_eq!(ask(&tools)["ok"], true);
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

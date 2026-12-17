//! The `desktop_*` tools on the app side: one worker thread per window owns
//! the desktop driver and answers each call's reply channel when the driver
//! does, so a 30 s `desktop_wait` never holds the UI thread.
//!
//! The driver is the request server of `desktop-core` over a backend: the
//! `baaz-desktop` child (the native backend, which needs the person's
//! Accessibility and Screen Recording grants) or, for tests and captures, the
//! scripted fixture app in this process, which needs nothing. Which one a run
//! gets is decided once ([`DesktopDriver`]); a run that gets the scripted one
//! never starts the child.

use desktop_core::scripted::Scripted;
use desktop_core::server::Server;
use desktop_core::wire::{read_reply, write_request, Request, STOPPED};
use serde_json::{json, Value};
use std::cell::RefCell;
use std::io::BufReader;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::mpsc;

/// Which driver answers this run's desktop calls.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DesktopDriver {
    /// The `baaz-desktop` child at this path, started on the first call.
    Native(PathBuf),
    /// The scripted fixture app, in this process.
    Scripted,
}

/// One call on its way to the worker.
struct Work {
    session: String,
    tool: String,
    params: Value,
    id: Value,
    reply: mpsc::Sender<String>,
}

pub(crate) struct DesktopTools {
    driver: DesktopDriver,
    /// Where kept screenshots go, one folder per session.
    runs: PathBuf,
    /// The worker, started on the first call.
    worker: RefCell<Option<mpsc::Sender<Work>>>,
}

impl DesktopTools {
    pub(crate) fn new(driver: DesktopDriver, runs: PathBuf) -> Self {
        DesktopTools { driver, runs, worker: RefCell::new(None) }
    }

    /// Hands one call to the worker; its reply goes to `reply` when the
    /// driver answers.
    pub(crate) fn call(&self, session: &str, tool: &str, params: &Value, id: &Value, reply: mpsc::Sender<String>) {
        let work = Work { session: session.to_owned(), tool: tool.to_owned(), params: params.clone(), id: id.clone(), reply };
        let mut worker = self.worker.borrow_mut();
        let sender = worker.get_or_insert_with(|| spawn_worker(self.driver.clone(), self.runs.clone()));
        if let Err(mpsc::SendError(work)) = sender.send(work) {
            // The worker died (a panic in the driver): answer this call and
            // start a fresh one for the next.
            *worker = None;
            super::send(&work.reply, &work.id, false, json!({"error": STOPPED}));
        }
    }
}

fn spawn_worker(driver: DesktopDriver, runs: PathBuf) -> mpsc::Sender<Work> {
    let (tx, rx) = mpsc::channel::<Work>();
    std::thread::Builder::new()
        .name("baaz-desktop-tools".into())
        .spawn(move || {
            let mut answerer = Answerer::new(driver, runs);
            for work in rx {
                let request = Request { id: 0, session: work.session, tool: work.tool, params: work.params };
                match answerer.answer(request) {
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
    Native { path: PathBuf, runs: PathBuf, child: Option<Driver>, next: u64 },
}

/// A running `baaz-desktop serve` child and its pipes.
struct Driver {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

impl Drop for Driver {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Answerer {
    fn new(driver: DesktopDriver, runs: PathBuf) -> Self {
        match driver {
            // Baaz's own pid is refused like the child's parent would be.
            DesktopDriver::Scripted => Answerer::Scripted(Box::new(Server::new(Scripted::default(), runs, vec![std::process::id() as i32]))),
            DesktopDriver::Native(path) => Answerer::Native { path, runs, child: None, next: 0 },
        }
    }

    fn answer(&mut self, mut request: Request) -> Result<Value, String> {
        match self {
            Answerer::Scripted(server) => server.handle(&request),
            Answerer::Native { path, runs, child, next } => {
                if child.is_none() {
                    *child = Some(start_driver(path, runs)?);
                }
                let driver = child.as_mut().expect("just started");
                *next += 1;
                request.id = *next;
                let reply = write_request(&mut driver.stdin, &request).and_then(|()| read_reply(&mut driver.stdout, request.id));
                if reply.as_ref().is_err_and(|error| error == STOPPED) {
                    // The child exited: the next call starts a new one.
                    *child = None;
                }
                reply
            }
        }
    }
}

fn start_driver(path: &PathBuf, runs: &PathBuf) -> Result<Driver, String> {
    let mut child = Command::new(path)
        .args(["serve", "--runs"])
        .arg(runs)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("the desktop driver did not start ({}): {e}", path.display()))?;
    let stdin = child.stdin.take().ok_or("the desktop driver has no input")?;
    let stdout = BufReader::new(child.stdout.take().ok_or("the desktop driver has no output")?);
    Ok(Driver { child, stdin, stdout })
}

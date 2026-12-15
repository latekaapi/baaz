//! The child's side of the line protocol: one request in, one answer out,
//! in order. Every check (hard refusals, tiers, refs) and all shaping
//! (paging, diffs, screenshots on disk) happen here, the same for both
//! backends; a backend only reads and acts.

use crate::backend::{Backend, Element, Target};
use desktop_core::safety::{check_app, check_step, AppFacts, Refusal, StepContext, Tier};
use desktop_core::tools::{
    ActParams, ActResult, AppRef, AppRow, Call, Delivery, Observe, ReadParams, ReadResult, ReleaseResult, Since,
    Step, StepAction, Stopped, WaitParams, WaitResult, DIFF_CHARS, READ_PAGE_CHARS,
};
use desktop_core::tree::{self, Node, Snapshots};
use desktop_core::wire::{Request, Response, END_SESSION};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap};
use std::io::{BufRead, Write};
use std::path::PathBuf;
use std::time::{Duration, Instant};

/// One window as one session last saw it.
#[derive(Default)]
struct View {
    snapshots: Snapshots,
    elements: Vec<Element>,
    /// What the last read showed, for `since: "last"`.
    last_read: Option<Vec<Node>>,
}

/// One Baaz session's state in the driver.
#[derive(Default)]
struct Session {
    views: HashMap<(i32, u32), View>,
    /// Bundle ids this session has read or driven, until released.
    held: BTreeSet<String>,
    /// pid of each held bundle id.
    pids: HashMap<String, i32>,
    shots: u32,
}

/// An app a call resolved to, with its tier.
struct Resolved {
    pid: i32,
    bundle_id: String,
    tier: Tier,
}

pub struct Server<B: Backend> {
    backend: B,
    runs: PathBuf,
    sessions: HashMap<String, Session>,
    /// Baaz's pid (the driver's parent) and the driver's own: never driven.
    own_pids: Vec<i32>,
    /// Writes `timing <id> <tool> <ms>` to stderr after each call.
    timings: bool,
}

impl<B: Backend> Server<B> {
    pub fn new(backend: B, runs: PathBuf, own_pids: Vec<i32>) -> Server<B> {
        Server { backend, runs, sessions: HashMap::new(), own_pids, timings: false }
    }

    pub fn with_timings(mut self, on: bool) -> Server<B> {
        self.timings = on;
        self
    }

    /// Answers requests from `input` until it closes.
    pub fn serve(&mut self, input: impl BufRead, mut output: impl Write) -> std::io::Result<()> {
        for line in input.lines() {
            let line = line?;
            if line.trim().is_empty() {
                continue;
            }
            let started = std::time::Instant::now();
            let response = match serde_json::from_str::<Request>(&line) {
                Ok(request) => {
                    let result = self.handle(&request);
                    if self.timings {
                        eprintln!("timing {} {} {}", request.id, request.tool, started.elapsed().as_millis());
                    }
                    Response::from_result(request.id, result)
                }
                Err(e) => Response::from_result(0, Err(format!("bad request: {e}"))),
            };
            let mut text = serde_json::to_string(&response).unwrap_or_else(|_| "{\"id\":0,\"err\":\"encode\"}".into());
            text.push('\n');
            output.write_all(text.as_bytes())?;
            output.flush()?;
        }
        Ok(())
    }

    pub fn handle(&mut self, request: &Request) -> Result<Value, String> {
        let session = request.session.as_str();
        if request.tool == END_SESSION {
            self.backend.end_session(session);
            let released = self.sessions.remove(session).map(|s| s.held.into_iter().collect()).unwrap_or_default();
            return to_value(ReleaseResult { released });
        }
        match Call::parse(&request.tool, request.params.clone())? {
            Call::Apps(p) => {
                let rows: Vec<AppRow> = self
                    .backend
                    .apps(p.running)?
                    .into_iter()
                    .map(|app| {
                        let facts = AppFacts { bundle_id: &app.bundle_id, pid: app.pid, claims_http: app.claims_http, ..AppFacts::default() };
                        let tier = check_app(&facts, &self.own_pids).unwrap_or(Tier::Refused);
                        AppRow { name: app.name, bundle_id: app.bundle_id, pid: app.pid, tier, granted: false }
                    })
                    .collect();
                to_value(rows)
            }
            Call::Windows(p) => {
                let app = self.resolve(&p.app)?;
                to_value(self.backend.windows(app.pid)?)
            }
            Call::Launch(p) => to_value(self.backend.launch(&p)?),
            Call::Read(p) => self.read(session, &p),
            Call::Act(p) => self.act(session, &p),
            Call::Screenshot(p) => {
                let app = self.resolve(&p.app)?;
                let window = self.window_of(app.pid, p.window)?;
                self.hold(session, &app);
                self.screenshot(session, app.pid, window)
            }
            Call::Wait(p) => self.wait(session, &p),
            Call::Release(p) => {
                let state = self.sessions.entry(session.to_owned()).or_default();
                let released: Vec<String> = match &p.app {
                    None => std::mem::take(&mut state.held).into_iter().collect(),
                    Some(app) => {
                        let bundle = match app {
                            AppRef::Bundle(b) => Some(b.clone()),
                            AppRef::Pid(pid) => state.pids.iter().find(|(_, p)| *p == pid).map(|(b, _)| b.clone()),
                        };
                        bundle.filter(|b| state.held.remove(b)).into_iter().collect()
                    }
                };
                for bundle in &released {
                    if let Some(pid) = state.pids.remove(bundle) {
                        state.views.retain(|(p, _), _| *p != pid);
                    }
                }
                to_value(ReleaseResult { released })
            }
        }
    }

    /// The app a call names, or the hard refusal that keeps it out.
    fn resolve(&mut self, app: &AppRef) -> Result<Resolved, String> {
        // The bridge sends `app` as a string: digits are a pid.
        let pid_text = match app {
            AppRef::Bundle(b) => b.parse::<i32>().ok().map(AppRef::Pid),
            AppRef::Pid(_) => None,
        };
        let app = pid_text.as_ref().unwrap_or(app);
        let apps = self.backend.apps(true)?;
        let found = apps.into_iter().find(|a| match app {
            AppRef::Pid(pid) => a.pid == *pid,
            AppRef::Bundle(b) => a.bundle_id.eq_ignore_ascii_case(b),
        });
        let Some(found) = found else {
            return Err(match app {
                AppRef::Pid(pid) => format!("no running app has pid {pid} (desktop_apps lists them)"),
                AppRef::Bundle(b) => format!("{b} is not running (desktop_launch starts a built app)"),
            });
        };
        let facts = AppFacts { bundle_id: &found.bundle_id, pid: found.pid, claims_http: found.claims_http, ..AppFacts::default() };
        let tier = check_app(&facts, &self.own_pids).map_err(|r| r.message().to_owned())?;
        Ok(Resolved { pid: found.pid, bundle_id: found.bundle_id, tier })
    }

    /// The window a call names, or the app's first window on screen.
    fn window_of(&mut self, pid: i32, window: Option<u32>) -> Result<u32, String> {
        let windows = self.backend.windows(pid)?;
        match window {
            Some(w) if windows.iter().any(|row| row.window == w) => Ok(w),
            Some(w) => Err(format!("the app has no window {w} (desktop_windows lists them)")),
            None => windows
                .iter()
                .find(|row| row.on_screen)
                .or(windows.first())
                .map(|row| row.window)
                .ok_or_else(|| "the app has no windows".to_owned()),
        }
    }

    fn hold(&mut self, session: &str, app: &Resolved) {
        let state = self.sessions.entry(session.to_owned()).or_default();
        state.held.insert(app.bundle_id.clone());
        state.pids.insert(app.bundle_id.clone(), app.pid);
    }

    /// Reads the window's tree into a new snapshot; returns its name and nodes.
    fn snapshot(&mut self, session: &str, pid: i32, window: u32) -> Result<(String, Vec<Node>), String> {
        let mut elements = self.backend.tree(session, pid, window)?;
        for (i, e) in elements.iter_mut().enumerate() {
            e.node.index = i as u32;
        }
        let nodes: Vec<Node> = elements.iter().map(|e| e.node.clone()).collect();
        let view = self.sessions.entry(session.to_owned()).or_default().views.entry((pid, window)).or_default();
        let name = view.snapshots.begin(elements.len() as u32);
        view.elements = elements;
        Ok((name, nodes))
    }

    fn read(&mut self, session: &str, p: &ReadParams) -> Result<Value, String> {
        let app = self.resolve(&p.app)?;
        let window = self.window_of(app.pid, p.window)?;
        self.hold(session, &app);
        let (snapshot, nodes) = self.snapshot(session, app.pid, window)?;
        let view = self.view(session, app.pid, window);
        let previous = view.last_read.replace(nodes.clone());
        let max = p.max_chars.unwrap_or(READ_PAGE_CHARS).min(READ_PAGE_CHARS * 4);
        let (text, truncated, next_cursor) = match (p.since, previous) {
            (Some(Since::Last), Some(before)) => (tree::diff(&before, &nodes, max), false, None),
            _ => {
                let lines = tree::render(&nodes, p.query.as_deref());
                let page = tree::page(&lines, p.cursor.unwrap_or(0), max);
                (page.text, page.truncated, page.next_cursor)
            }
        };
        let mut out = to_value(ReadResult { snapshot, tree: text, truncated, next_cursor })?;
        if p.screenshot {
            out["image"] = self.screenshot(session, app.pid, window)?;
        }
        Ok(out)
    }

    fn view(&mut self, session: &str, pid: i32, window: u32) -> &mut View {
        self.sessions.entry(session.to_owned()).or_default().views.entry((pid, window)).or_default()
    }

    fn act(&mut self, session: &str, p: &ActParams) -> Result<Value, String> {
        let app = self.resolve(&p.app)?;
        let window = self.window_of(app.pid, p.window)?;
        self.hold(session, &app);
        let of = p.steps.len();

        // Every step is checked before any runs: a refusal does nothing.
        let mut targets: Vec<Result<Option<usize>, String>> = Vec::with_capacity(of);
        for step in &p.steps {
            let target = self.target_index(session, app.pid, window, step);
            let role = target.as_ref().ok().copied().flatten().map(|i| {
                let view = self.view(session, app.pid, window);
                view.elements[i].node.role.clone()
            });
            let ctx = StepContext { tier: app.tier, foreground_granted: false, target_role: role.as_deref() };
            if let Err(refusal) = check_step(&ctx, step) {
                return Err(match refusal {
                    Refusal::Hard(m) | Refusal::Tier(m) => m,
                });
            }
            targets.push(target);
        }

        let seen: Vec<Node> = self.view(session, app.pid, window).elements.iter().map(|e| e.node.clone()).collect();
        let before = if seen.is_empty() {
            // Nothing read yet: diff against the window as it is now.
            self.backend.tree(session, app.pid, window)?.into_iter().map(|e| e.node).collect()
        } else {
            seen
        };
        let mut done = 0;
        let mut delivery = Delivery::Background;
        let mut stopped = None;
        for (i, (step, target)) in p.steps.iter().zip(targets).enumerate() {
            let result = match target {
                Err(reason) => Err(reason),
                Ok(index) => self.run_step(session, app.pid, window, step, index),
            };
            match result {
                Ok(Delivery::Foreground) => delivery = Delivery::Foreground,
                Ok(Delivery::Background) => {}
                Err(reason) => {
                    stopped = Some(Stopped { step: i, reason });
                    break;
                }
            }
            done += 1;
        }

        let (diff, snapshot) = if p.observe == Observe::None || done == 0 {
            (String::new(), None)
        } else {
            let (name, after) = self.snapshot(session, app.pid, window)?;
            let text = match p.observe {
                Observe::Tree => tree::page(&tree::render(&after, None), 0, READ_PAGE_CHARS).text,
                _ => tree::diff(&before, &after, DIFF_CHARS),
            };
            (text, Some(name))
        };
        let mut out = to_value(ActResult { done, of, delivery, diff, stopped })?;
        if let Some(name) = snapshot {
            out["snapshot"] = json!(name);
        }
        Ok(out)
    }

    /// The element index a step's ref names in the current snapshot.
    fn target_index(&mut self, session: &str, pid: i32, window: u32, step: &Step) -> Result<Option<usize>, String> {
        let Some(reference) = step.target.as_deref() else { return Ok(None) };
        let view = self.view(session, pid, window);
        view.snapshots.resolve(reference).map(|i| Some(i as usize))
    }

    fn run_step(&mut self, session: &str, pid: i32, window: u32, step: &Step, index: Option<usize>) -> Result<Delivery, String> {
        if step.action == StepAction::Wait {
            std::thread::sleep(Duration::from_millis(step.ms.unwrap_or(250).min(5000)));
            return Ok(Delivery::Background);
        }
        let element = index.map(|i| self.view(session, pid, window).elements[i].clone());
        let target = match (&element, step.x, step.y) {
            (Some(e), _, _) => Target::Element(e),
            (None, Some(x), Some(y)) => Target::Point(x, y),
            _ => Target::None,
        };
        self.backend.act(session, pid, window, step, target)
    }

    fn screenshot(&mut self, session: &str, pid: i32, window: u32) -> Result<Value, String> {
        let shot = self.backend.screenshot(session, pid, window)?;
        let state = self.sessions.entry(session.to_owned()).or_default();
        state.shots += 1;
        let dir = self.runs.join(safe_name(session));
        std::fs::create_dir_all(&dir).map_err(|e| format!("keep screenshot: {e}"))?;
        let path = dir.join(format!("shot-{:03}.jpg", state.shots));
        std::fs::write(&path, &shot.jpeg).map_err(|e| format!("keep screenshot: {e}"))?;
        Ok(json!({"path": path, "mime": "image/jpeg", "width": shot.width, "height": shot.height}))
    }

    fn wait(&mut self, session: &str, p: &WaitParams) -> Result<Value, String> {
        let app = self.resolve(&p.app)?;
        let window = self.window_of(app.pid, p.window)?;
        self.hold(session, &app);
        // The element a ref names, by role and title, so it survives re-reads.
        let wanted = match p.target.as_deref() {
            Some(r) => {
                let view = self.view(session, app.pid, window);
                let i = view.snapshots.resolve(r)? as usize;
                let n = &view.elements[i].node;
                Some((n.role.clone(), n.title.clone()))
            }
            None => None,
        };
        let start = Instant::now();
        let timeout = Duration::from_millis(p.timeout_ms);
        let first = self.backend.tree(session, app.pid, window)?.into_iter().map(|e| e.node).collect::<Vec<_>>();
        let mut last = first.clone();
        let met = loop {
            let met = condition_met(&last, p, wanted.as_ref());
            if met || start.elapsed() >= timeout {
                break met;
            }
            std::thread::sleep(Duration::from_millis(100));
            last = self.backend.tree(session, app.pid, window)?.into_iter().map(|e| e.node).collect();
        };
        to_value(WaitResult { met, after_ms: start.elapsed().as_millis() as u64, diff: tree::diff(&first, &last, DIFF_CHARS) })
    }
}

fn condition_met(nodes: &[Node], p: &WaitParams, wanted: Option<&(String, String)>) -> bool {
    let text_ok = p.text.as_deref().is_none_or(|text| {
        let present = nodes.iter().any(|n| n.title.contains(text) || n.value.as_deref().is_some_and(|v| v.contains(text)));
        present != p.gone
    });
    let element_ok = wanted.is_none_or(|(role, title)| {
        let found = nodes.iter().find(|n| &n.role == role && &n.title == title);
        match (found, p.gone) {
            (None, gone) => gone,
            (Some(_), true) => false,
            (Some(n), false) => p.enabled.is_none_or(|e| n.enabled == e),
        }
    });
    text_ok && element_ok
}

fn to_value(v: impl serde::Serialize) -> Result<Value, String> {
    serde_json::to_value(v).map_err(|e| e.to_string())
}

/// A session id as a folder name.
fn safe_name(session: &str) -> String {
    let name: String = session.chars().map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' }).collect();
    if name.is_empty() { "session".into() } else { name }
}

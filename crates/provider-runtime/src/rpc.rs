//! A session-group child speaking line-framed requests over a single writer.
use std::fs::File;
use std::hash::Hash;
use std::io;
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use crate::pump::{spawn_pump, Flow, PumpEnd};
use crate::{ChildProcess, Line, RequestMap, Spawned, StderrTail, StdinWriter, Waiter, TERM_GRACE};

/// A child's transport and request correlation. The adapter owns its wire
/// vocabulary, including the choice of key K and answer R.
pub struct RpcChild<K, R> {
    process: Arc<ChildProcess>,
    writer: StdinWriter,
    requests: Arc<RequestMap<K, R>>,
    stderr: StderrTail,
    state: Arc<ChildState>,
    next: AtomicU64,
}

/// The lifetime of one independently replaceable child generation.
#[derive(Default)]
pub struct ChildState {
    retired: AtomicBool,
    lost: AtomicBool,
}

impl ChildState {
    /// The owner deliberately hung up this generation.
    pub fn retired(&self) -> bool { self.retired.load(Ordering::Acquire) }

    /// Publish a loss after settling this generation and before waking the host.
    pub fn mark_lost(&self) {
        if !self.retired() { self.lost.store(true, Ordering::Release); }
    }
}

#[derive(Default)]
struct Owned {
    closed: bool,
    generation: Option<(Weak<ChildProcess>, Weak<ChildState>)>,
}

/// Tracks the process from spawn through handshake, even before it becomes
/// the session's active transport. Closing the owner also forbids a later spawn.
#[derive(Default)]
pub struct ChildOwner(Mutex<Owned>);

impl ChildOwner {
    /// Retire and reap the current generation without waiting for its protocol.
    pub fn shutdown(&self) {
        let generation = {
            let mut owner = self.0.lock().unwrap_or_else(|p| p.into_inner());
            owner.closed = true;
            owner.generation.take()
        };
        if let Some((process, state)) = generation {
            if let Some(state) = state.upgrade() { state.retired.store(true, Ordering::Release); }
            if let Some(process) = process.upgrade() { process.terminate(TERM_GRACE); }
        }
    }
}

impl<K: Eq + Hash + Clone + ToString + Send + 'static, R: Send + 'static> RpcChild<K, R> {
    /// Start the process, drain its stderr, and install its sole stdin writer.
    /// The returned stdout goes to the adapter's protocol pump.
    pub fn spawn(
        command: &Command, name: &str, stderr: StderrTail, echo: Option<&'static str>,
        failed: impl Fn(&RequestMap<K, R>, &str, &str) + Send + 'static,
    ) -> io::Result<(Self, File)> {
        Self::spawn_for(None, command, name, stderr, echo, failed)
    }

    /// Spawn for a session owner that can cancel a child still handshaking.
    pub fn spawn_for(
        owner: Option<&ChildOwner>, command: &Command, name: &str, stderr: StderrTail, echo: Option<&'static str>,
        failed: impl Fn(&RequestMap<K, R>, &str, &str) + Send + 'static,
    ) -> io::Result<(Self, File)> {
        Self::spawn_for_with_input(owner, command, None, name, stderr, echo, failed)
    }

    /// [`Self::spawn_for`] with a private one-shot input the child reads from
    /// /dev/fd/3 (see [`ChildProcess::spawn_with_input`]).
    pub fn spawn_for_with_input(
        owner: Option<&ChildOwner>, command: &Command, input: Option<Vec<u8>>, name: &str, stderr: StderrTail,
        echo: Option<&'static str>, failed: impl Fn(&RequestMap<K, R>, &str, &str) + Send + 'static,
    ) -> io::Result<(Self, File)> {
        // Registration and closing share this short lock. No handshake, wire
        // read, or protocol callback runs under it.
        let mut owner = owner.map(|o| o.0.lock().unwrap_or_else(|p| p.into_inner()));
        if owner.as_ref().is_some_and(|owner| owner.closed) {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the provider connection has shut down"));
        }
        let Spawned { process, stdin, stdout, stderr: pipe } = ChildProcess::spawn_with_input(command, input)?;
        stderr.drain(pipe, &format!("{name}-stderr"), echo)?;
        let requests = Arc::new(RequestMap::new());
        let pending = requests.clone();
        let process = Arc::new(process);
        let writer = StdinWriter::spawn_pipe(stdin, Arc::downgrade(&process), &format!("{name}-stdin"), move |key, error| failed(&pending, key, error))?;
        let state = Arc::new(ChildState::default());
        if let Some(owner) = owner.as_mut() {
            owner.generation = Some((Arc::downgrade(&process), Arc::downgrade(&state)));
        }
        Ok((Self { process, writer, requests, stderr, state, next: AtomicU64::new(1) }, stdout))
    }

    /// Route one stream and close every waiter before reporting its end.
    /// The end callback also runs on deliberate shutdown so protocol readers
    /// can wake their subscribers. The callback can publish a loss after settling its protocol state.
    pub fn pump(
        &self, name: &str, stdout: File, step: impl FnMut(Line) -> Flow + Send + 'static,
        close_reason: &'static str, fail: impl Fn(&str) -> R + Send + 'static,
        end: impl FnOnce(PumpEnd, &ChildState) + Send + 'static,
    ) -> io::Result<()> {
        let requests = self.requests.clone();
        let state = self.state.clone();
        spawn_pump(name, stdout, step, move |why| {
            requests.close(close_reason, fail);
            end(why, &state);
            state.mark_lost();
        }).map(|_| ())
    }

    /// Next client-minted numeric wire id.
    pub fn next_id(&self) -> u64 { self.next.fetch_add(1, Ordering::Relaxed) }

    /// Shared pending requests for the pump that decodes their answers.
    pub fn requests(&self) -> &Arc<RequestMap<K, R>> { &self.requests }

    /// The sole writer, also used for pump-generated replies.
    pub fn writer(&self) -> &StdinWriter { &self.writer }

    /// Register a request before any of its bytes can leave the process.
    pub fn request(&self, key: K, line: String, timeout: Duration) -> Result<Waiter<K, R>, String> {
        if self.state.retired() { return Err("the child has shut down".into()); }
        let waiter = self.requests.insert(key.clone(), timeout)?;
        if let Err(error) = self.writer.enqueue_request(line, key.to_string(), waiter.deadline()) {
            self.requests.forget(&key);
            return Err(error.to_string());
        }
        Ok(waiter)
    }

    /// Bound an interrupt's delivery independently of the server's reply time.
    pub fn interrupt_request(&self, key: K, line: String, reply_timeout: Duration) -> Result<Waiter<K, R>, String> {
        if self.state.retired() { return Err("the child has shut down".into()); }
        let waiter = self.requests.insert(key.clone(), reply_timeout)?;
        if let Err(error) = self.writer.enqueue_with_deadline(line, crate::deadlines::INTERRUPT_WRITE).wait() {
            self.requests.forget(&key);
            return Err(error.to_string());
        }
        Ok(waiter)
    }

    /// Queue a frame that does not expect a response.
    pub fn notify(&self, line: String) -> io::Result<()> {
        if self.state.retired() {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the child has shut down"));
        }
        self.writer.enqueue(line, None)
    }

    /// [`Self::notify`], waiting until the line reached the child's stdin
    /// (bounded by [`crate::deadlines::CONTROL`]). For an answer a person
    /// gave: `notify` only queues, and a broken pipe fails the write in the
    /// writer thread where nobody hears it (N-03). Never from the pump.
    pub fn notify_written(&self, line: &str) -> io::Result<()> {
        if self.state.retired() {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the child has shut down"));
        }
        self.writer.write_line(line)
    }

    /// The child group, including while another caller waits on a request.
    pub fn process(&self) -> &Arc<ChildProcess> { &self.process }

    /// Last stderr lines, also readable by the host after a lost connection.
    pub fn stderr(&self) -> &StderrTail { &self.stderr }

    /// Whether the stdout pump ended unexpectedly.
    pub fn is_lost(&self) -> bool { self.state.lost.load(Ordering::Acquire) }

    /// Stop this child's process group, marking the pump's end deliberate.
    pub fn shutdown(&self) {
        self.state.retired.store(true, Ordering::Release);
        self.process.terminate(TERM_GRACE);
    }
}

/// Compose an exit card from the protocol's lead, optional stderr excerpt,
/// and resumption hint. A silent exit retains its own complete sentence.
pub fn exit_sentence(lead: &str, silent: &str, lines: &[String], count: usize, suffix: &str) -> String {
    let start = lines.len().saturating_sub(count);
    let excerpt = lines[start..].iter().map(|line| line.trim()).collect::<Vec<_>>().join(" ");
    if excerpt.is_empty() { silent.to_owned() } else { format!("{lead}: {excerpt}{suffix}") }
}


/// Protocol-independent arguments for stopping the current turn.
pub struct Interrupt {
    /// The host's request identity.
    pub request_id: String,
    /// The session receiving Stop.
    pub session_id: String,
    /// The specific turn, if the protocol has already named it.
    pub turn: Option<String>,
    /// Whether the provider should retract the interrupted input.
    pub retract: bool,
}

/// A connected target's two operations that bypass the command mutex.
pub struct InterruptHandle<T, R> {
    target: Arc<T>,
    interrupt: fn(&T, Interrupt) -> R,
    hang_up: fn(&T),
}

impl<T, R> InterruptHandle<T, R> {
    /// Capture the target at attach. Only its interrupt can send a wire frame.
    pub fn new(target: Arc<T>, interrupt: fn(&T, Interrupt) -> R, hang_up: fn(&T)) -> Self {
        Self { target, interrupt, hang_up }
    }

    /// Deliver Stop to the connected target.
    pub fn send(&self, stop: Interrupt) -> R { (self.interrupt)(&self.target, stop) }

    /// Hang up independently of any caller awaiting an ordinary command.
    pub fn shutdown(&self) { (self.hang_up)(&self.target); }
}

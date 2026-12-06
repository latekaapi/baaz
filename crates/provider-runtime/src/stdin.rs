//! A child's stdin, owned by one writer thread.
//!
//! Nobody else touches the pipe: the pump and the dispatch side only
//! enqueue, so a large write stalled on the pipe (the child not reading
//! its stdin until its stdout drains) can never stall the pump that drains
//! that stdout, and never holds a lock a dispatch also needs (docs/81 B
//! PM-8: Codex's pump used to write its replies under the stdin mutex that
//! dispatch held while blocked on a full pipe). Lines go out whole and in
//! enqueue order.
//!
//! Claude Code's writer, moved here so every adapter shares it.

use std::fs::File;
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}};
use std::time::{Duration, Instant};

use crossbeam_channel::{bounded, unbounded, Receiver, RecvTimeoutError, Sender};

/// One line for the child's stdin: written whole, then `reply` answered
/// (when the sender waits) or, for a tagged line that failed, the owner
/// told which tag can never be answered.
struct WriteJob {
    line: String,
    reply: Option<Sender<std::io::Result<()>>>,
    tag: Option<String>,
    admission: Option<(Instant, Arc<AtomicBool>)>,
}

/// The single writer of one child's stdin. Cheap to clone: clones share
/// the thread. The thread ends once every clone is dropped and its queue
/// has drained.
#[derive(Clone)]
pub struct StdinWriter {
    tx: Sender<WriteJob>,
    deadline_pipe: bool,
}

/// A line queued while the caller still holds its protocol lock.
pub struct PendingWrite {
    reply: Receiver<io::Result<()>>,
    deadline: Instant,
    claimed: Arc<AtomicBool>,
    deadline_pipe: bool,
}

impl PendingWrite {
    /// Wait outside the protocol lock. A queued job can be withdrawn. A
    /// process pipe already being written decides at the same absolute deadline.
    pub fn wait(self) -> io::Result<()> {
        match self.reply.recv_deadline(self.deadline) {
            Ok(written) => written,
            Err(RecvTimeoutError::Disconnected) => Err(stopped()),
            Err(RecvTimeoutError::Timeout) => {
                if self.claimed.swap(true, Ordering::AcqRel) && self.deadline_pipe {
                    self.reply.recv().unwrap_or_else(|_| Err(stopped()))
                } else {
                    Err(timed_out())
                }
            }
        }
    }
}

fn timed_out() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the child is not reading its stdin")
}

/// Write a framed line without ever blocking in write(2). Keep the last
/// bytes, including the newline, together in one atomic pipe write.
fn pipe_line(file: &mut File, process: &std::sync::Weak<crate::ChildProcess>, line: &[u8], deadline: Option<Instant>) -> io::Result<()> {
    let mut remaining = line;
    while !remaining.is_empty() {
        let left = deadline.map(|end| end.saturating_duration_since(Instant::now()));
        if left == Some(Duration::ZERO) {
            if remaining.len() == line.len() { return Err(timed_out()); }
            // Another frame cannot follow a truncated JSON record. End only
            // this pipe's generation before reporting that delivery failed.
            if let Some(process) = process.upgrade() { process.terminate(Duration::ZERO); }
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "the child stopped reading a partial frame"));
        }
        let prefix = remaining.len().saturating_sub(libc::PIPE_BUF);
        let chunk = if prefix == 0 { remaining } else { &remaining[..prefix] };
        match file.write(chunk) {
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(count) => remaining = &remaining[count..],
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let mut fd = libc::pollfd { fd: file.as_raw_fd(), events: libc::POLLOUT, revents: 0 };
                let ms = left.map_or(-1, |t| t.as_nanos().div_ceil(1_000_000).min(i32::MAX as u128) as i32);
                // SAFETY: fd describes a live file and exactly one pollfd.
                if unsafe { libc::poll(&mut fd, 1, ms) } < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() != io::ErrorKind::Interrupted { return Err(error); }
                }
            }
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

/// The error every queued line gets once the writer thread is gone.
fn stopped() -> std::io::Error {
    std::io::Error::other("the child's stdin writer has stopped")
}

impl StdinWriter {
    /// Hand `stdin` to a fresh thread named `name`. Each line is written
    /// with a trailing newline. A failed write fails that line (its reply,
    /// or `on_failed(tag, error)` for a tagged line nobody waits on) and
    /// every line after it: a pipe that broke once stays broken.
    pub fn spawn(
        mut stdin: impl Write + Send + 'static,
        name: &str,
        on_failed: impl Fn(&str, &str) + Send + 'static,
    ) -> std::io::Result<Self> {
        Self::start(name, false, on_failed, move |line, _| stdin.write_all(line).and_then(|()| stdin.flush()))
    }

    pub(crate) fn spawn_pipe(
        mut stdin: File, process: std::sync::Weak<crate::ChildProcess>, name: &str,
        on_failed: impl Fn(&str, &str) + Send + 'static,
    ) -> io::Result<Self> {
        let fd = stdin.as_raw_fd();
        // SAFETY: this thread exclusively owns the live pipe descriptor.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Self::start(name, true, on_failed, move |line, deadline| {
            pipe_line(&mut stdin, &process, line, deadline)
        })
    }

    fn start(
        name: &str, deadline_pipe: bool, on_failed: impl Fn(&str, &str) + Send + 'static,
        mut write: impl FnMut(&[u8], Option<Instant>) -> io::Result<()> + Send + 'static,
    ) -> io::Result<Self> {
        let (tx, rx) = unbounded::<WriteJob>();
        std::thread::Builder::new()
            .name(name.to_owned())
            .spawn(move || {
                let mut broken: Option<String> = None;
                for mut job in rx {
                    let deadline = if let Some((deadline, claimed)) = &job.admission {
                        if claimed.swap(true, Ordering::AcqRel) { continue; }
                        Some(*deadline)
                    } else { None };
                    job.line.push('\n');
                    let written = match &broken {
                        Some(reason) => Err(std::io::Error::other(reason.clone())),
                        None => write(job.line.as_bytes(), deadline),
                    };
                    if let Err(error) = &written {
                        if error.kind() != io::ErrorKind::TimedOut { broken.get_or_insert_with(|| error.to_string()); }
                        if let Some(tag) = &job.tag {
                            on_failed(tag, &error.to_string());
                        }
                    }
                    if let Some(reply) = job.reply {
                        let _ = reply.send(written);
                    }
                }
            })
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        Ok(Self { tx, deadline_pipe })
    }

    /// Queue one line and return at once: the writer thread delivers it.
    /// `tag` names what the line carries (a request id), so a failed write
    /// reaches `on_failed` instead of leaving its request to a timeout.
    pub fn enqueue(&self, line: String, tag: Option<String>) -> std::io::Result<()> {
        self.tx.send(WriteJob { line, reply: None, tag, admission: None }).map_err(|_| stopped())
    }

    /// Queue a tagged request with the same absolute deadline as its reply.
    pub(crate) fn enqueue_request(&self, line: String, tag: String, deadline: Instant) -> io::Result<()> {
        self.tx.send(WriteJob {
            line,
            reply: None,
            tag: Some(tag),
            admission: Some((deadline, Arc::new(AtomicBool::new(false)))),
        }).map_err(|_| stopped())
    }

    /// Queue one line and hand back where its write result lands, without
    /// waiting for it: a caller holding a lock the pump needs waits only
    /// after releasing it.
    pub fn enqueue_with_reply(&self, line: String) -> Receiver<std::io::Result<()>> {
        let (reply, result) = bounded(1);
        if let Err(error) = self.tx.send(WriteJob { line, reply: Some(reply), tag: None, admission: None }) {
            if let Some(reply) = error.into_inner().reply {
                let _ = reply.send(Err(stopped()));
            }
        }
        result
    }

    /// Queue one line and wait for its write (never from the pump, which
    /// never waits on a write).
    pub fn write_line(&self, line: &str) -> std::io::Result<()> {
        self.write_line_within(line, crate::deadlines::CONTROL)
    }

    /// Write a process-pipe frame within one budget for queuing and delivery.
    pub fn write_line_within(&self, line: &str, timeout: Duration) -> io::Result<()> {
        self.enqueue_with_deadline(line.to_owned(), timeout).wait()
    }

    /// Install the frame and its deadline in queue order, without waiting for I/O.
    pub fn enqueue_with_deadline(&self, line: String, timeout: Duration) -> PendingWrite {
        let (reply, result) = bounded(1);
        let deadline = Instant::now() + timeout;
        let claimed = Arc::new(AtomicBool::new(false));
        let _ = self.tx.send(WriteJob {
            line, reply: Some(reply), tag: None, admission: Some((deadline, claimed.clone())),
        });
        PendingWrite { reply: result, deadline, claimed, deadline_pipe: self.deadline_pipe }
    }

    /// Wait for a write that was queued while its protocol state was locked.
    pub fn wait_written(reply: Receiver<std::io::Result<()>>, timeout: Duration) -> std::io::Result<()> {
        match reply.recv_timeout(timeout) {
            Ok(written) => written,
            Err(RecvTimeoutError::Timeout) => Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the child is not reading its stdin",
            )),
            Err(RecvTimeoutError::Disconnected) => Err(stopped()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    /// A stdin that keeps whole lines and fails once told to.
    #[derive(Clone, Default)]
    struct Kept {
        bytes: Arc<Mutex<Vec<u8>>>,
        fail: Arc<std::sync::atomic::AtomicBool>,
    }

    impl Write for Kept {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            if self.fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(std::io::Error::new(std::io::ErrorKind::BrokenPipe, "broken pipe"));
            }
            self.bytes.lock().expect("bytes").extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    #[test]
    fn lines_land_whole_and_in_order() {
        let kept = Kept::default();
        let writer = StdinWriter::spawn(kept.clone(), "test-stdin", |_, _| {}).expect("writer");
        writer.enqueue("one".into(), None).expect("queued");
        writer.write_line("two").expect("written");
        assert_eq!(&*kept.bytes.lock().expect("bytes"), b"one\ntwo\n");
    }

    #[test]
    fn a_broken_pipe_fails_the_tagged_line_and_every_line_after() {
        let kept = Kept::default();
        kept.fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let failed = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&failed);
        let writer = StdinWriter::spawn(kept, "test-stdin", move |tag, _| sink.lock().expect("failed").push(tag.to_owned()))
            .expect("writer");
        writer.enqueue("a".into(), Some("req-1".into())).expect("queued");
        assert!(writer.write_line("b").is_err());
        writer.enqueue("c".into(), Some("req-2".into())).expect("queued");
        assert!(writer.write_line("d").is_err(), "still broken");
        assert_eq!(*failed.lock().expect("failed"), ["req-1", "req-2"]);
    }
}

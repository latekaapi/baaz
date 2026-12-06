//! Short process-group probes with a shared deadline for both output pipes.
use std::collections::HashMap;
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::AsRawFd;
use std::path::PathBuf;
use std::process::Command;
use std::sync::{Arc, LazyLock, Mutex};
use std::time::{Duration, Instant, SystemTime};

use crate::{ChildProcess, Spawned};

/// What a bounded command printed and how it ended.
#[derive(Clone, Debug)]
pub struct ProbeOutput {
    /// Exit code for a normal exit.
    pub code: Option<i32>,
    /// Standard output, decoded lossily.
    pub stdout: String,
    /// Standard error, decoded lossily.
    pub stderr: String,
    /// The process or one of its output pipes stayed open past the deadline.
    pub timed_out: bool,
}

struct Pipe {
    file: File,
    bytes: Vec<u8>,
    eof: bool,
}

impl Pipe {
    fn new(file: File) -> io::Result<Self> {
        let fd = file.as_raw_fd();
        // SAFETY: fd is a live, owned pipe descriptor throughout both calls.
        let flags = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        if flags < 0 || unsafe { libc::fcntl(fd, libc::F_SETFL, flags | libc::O_NONBLOCK) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self { file, bytes: Vec::new(), eof: false })
    }

    fn read(&mut self) -> io::Result<bool> {
        if self.eof { return Ok(false); }
        let mut buffer = [0; 8192];
        match self.file.read(&mut buffer) {
            Ok(0) => { self.eof = true; Ok(false) }
            Ok(count) => {
                // Keep draining after the excerpt is full so the probe can finish.
                let keep = count.min(65536usize.saturating_sub(self.bytes.len()));
                self.bytes.extend_from_slice(&buffer[..keep]);
                Ok(true)
            }
            Err(error) if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted) => Ok(false),
            Err(error) => Err(error),
        }
    }
}

/// Run a short command and drain its output until it exits or the deadline expires.
pub fn run(command: &Command, timeout: Duration) -> io::Result<ProbeOutput> {
    let deadline = Instant::now() + timeout;
    let Spawned { process, stdin, stdout, stderr } = ChildProcess::spawn(command)?;
    drop(stdin);
    let mut stdout = Pipe::new(stdout)?;
    let mut stderr = Pipe::new(stderr)?;
    let (code, timed_out) = loop {
        let read_stdout = stdout.read()?;
        let read_stderr = stderr.read()?;
        if stdout.eof && stderr.eof {
            if let Some(exit) = process.try_exit() { break (exit.code(), false); }
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() { break (None, true); }
        if !read_stdout && !read_stderr {
            std::thread::sleep(remaining.min(Duration::from_millis(5)));
        }
    };
    Ok(ProbeOutput { code, timed_out, stdout: String::from_utf8_lossy(&stdout.bytes).into_owned(),
        stderr: String::from_utf8_lossy(&stderr.bytes).into_owned() })
}

type Entry = Arc<Mutex<Option<(SystemTime, ProbeOutput)>>>;
static VERSIONS: LazyLock<Mutex<HashMap<PathBuf, Entry>>> = LazyLock::new(Default::default);

/// Share a successful, readable version for this binary path and modification time.
/// Each caller checks the cached output with its own protocol's parser.
pub fn version(mut command: Command, timeout: Duration, readable: impl Fn(&str) -> bool) -> io::Result<ProbeOutput> {
    let deadline = Instant::now() + timeout;
    command.arg("--version");
    let path = PathBuf::from(crate::process::resolve(command.get_program(), &crate::process::command_env(&command)));
    let path = std::path::absolute(path)?;
    let Ok(modified) = std::fs::metadata(&path).and_then(|meta| meta.modified()) else {
        return run(&command, timeout);
    };
    let entry = VERSIONS.lock().unwrap_or_else(|p| p.into_inner()).entry(path).or_default().clone();
    // Concurrent probes for this binary share the caller's time budget.
    let mut entry = loop {
        match entry.try_lock() {
            Ok(locked) => break locked,
            Err(std::sync::TryLockError::Poisoned(error)) => break error.into_inner(),
            Err(std::sync::TryLockError::WouldBlock) => {
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    return Ok(ProbeOutput { code: None, stdout: String::new(), stderr: String::new(), timed_out: true });
                }
                std::thread::sleep(left.min(Duration::from_millis(5)));
            }
        }
    };
    if let Some((stamp, output)) = &*entry {
        if *stamp == modified && readable(&output.stdout) { return Ok(output.clone()); }
    }
    let output = run(&command, deadline.saturating_duration_since(Instant::now()))?;
    if output.code == Some(0) && !output.timed_out && readable(&output.stdout) { *entry = Some((modified, output.clone())); }
    Ok(output)
}

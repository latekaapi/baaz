//! Run a `std::process::Command` the way Baaz runs every child: through
//! [`crate::session_spawn`], in a session of its own and
//! [`Responsibility::Disclaimed`], so what the person granted Baaz
//! (Accessibility, Screen Recording, Automation) never reaches it or
//! anything it starts. `Command` stays the builder; only running it moves
//! here. A ratchet test holds Baaz's production code to this: no
//! `Command::spawn`, `output`, `status` or `exec` outside this module.
//!
//! A `Command` cannot say how its stdio was set, so each call takes it
//! ([`Io`]). The program, arguments, environment (`env`, `env_remove`) and
//! working directory are the command's, as [`crate::ChildProcess::spawn`]
//! reads them.

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io::{Read as _, Write as _};
use std::os::fd::{AsRawFd as _, FromRawFd as _, OwnedFd};
use std::os::unix::process::ExitStatusExt as _;
use std::process::{Command, ExitStatus, Output};

use crate::session_spawn::{spawn_in_new_session_as, FileAction, Responsibility};

/// Where one of the child's standard streams goes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// `/dev/null`.
    Null,
    /// A pipe whose other end the [`Child`] holds.
    Piped,
    /// This process's own descriptor.
    Inherit,
}

/// The child's stdin, stdout and stderr.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Io {
    /// Standard input.
    pub stdin: Stream,
    /// Standard output.
    pub stdout: Stream,
    /// Standard error.
    pub stderr: Stream,
}

impl Io {
    /// All three to `/dev/null`.
    pub const NULL: Self = Self { stdin: Stream::Null, stdout: Stream::Null, stderr: Stream::Null };
    /// Nothing in; both outputs captured (what `Command::output` does).
    pub const CAPTURE: Self = Self { stdin: Stream::Null, stdout: Stream::Piped, stderr: Stream::Piped };

    /// The three streams as given.
    pub const fn new(stdin: Stream, stdout: Stream, stderr: Stream) -> Self {
        Self { stdin, stdout, stderr }
    }
}

/// A child started by [`spawn`]: the parts of `std::process::Child` Baaz
/// uses, under the same names. Unlike it, [`kill`](Self::kill) ends the
/// child's whole group (it leads a session of its own), so a shell's own
/// children go too.
#[derive(Debug)]
pub struct Child {
    pid: libc::pid_t,
    status: Option<ExitStatus>,
    /// The write end of a piped stdin.
    pub stdin: Option<File>,
    /// The read end of a piped stdout.
    pub stdout: Option<File>,
    /// The read end of a piped stderr.
    pub stderr: Option<File>,
}

impl Child {
    /// The child's pid, also its session and group id.
    pub fn id(&self) -> u32 {
        self.pid as u32
    }

    /// Wait for the child to exit, closing a piped stdin first.
    pub fn wait(&mut self) -> std::io::Result<ExitStatus> {
        drop(self.stdin.take());
        if let Some(status) = self.status {
            return Ok(status);
        }
        let mut raw = 0;
        loop {
            // SAFETY: waits on our own unreaped child.
            let rc = unsafe { libc::waitpid(self.pid, &mut raw, 0) };
            if rc == self.pid {
                break;
            }
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::Interrupted {
                return Err(error);
            }
        }
        let status = ExitStatus::from_raw(raw);
        self.status = Some(status);
        Ok(status)
    }

    /// The exit status if the child has exited, without blocking.
    pub fn try_wait(&mut self) -> std::io::Result<Option<ExitStatus>> {
        if let Some(status) = self.status {
            return Ok(Some(status));
        }
        let mut raw = 0;
        // SAFETY: polls our own unreaped child.
        let rc = unsafe { libc::waitpid(self.pid, &mut raw, libc::WNOHANG) };
        match rc {
            0 => Ok(None),
            rc if rc == self.pid => {
                let status = ExitStatus::from_raw(raw);
                self.status = Some(status);
                Ok(Some(status))
            }
            _ => Err(std::io::Error::last_os_error()),
        }
    }

    /// SIGKILL the child's group. A child already reaped is left alone.
    pub fn kill(&mut self) -> std::io::Result<()> {
        if self.status.is_some() {
            return Ok(());
        }
        // SAFETY: the group id is our unreaped child's pid, so still ours.
        if unsafe { libc::kill(-self.pid, libc::SIGKILL) } != 0 {
            // The group may already be gone while the leader is unreaped.
            // SAFETY: as above, the leader itself.
            if unsafe { libc::kill(self.pid, libc::SIGKILL) } != 0 {
                return Err(std::io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Read both piped outputs to their end, then wait.
    pub fn wait_with_output(mut self) -> std::io::Result<Output> {
        drop(self.stdin.take());
        let stderr = self.stderr.take().map(|pipe| std::thread::spawn(move || read_all(pipe)));
        let stdout = self.stdout.take().map(read_all).unwrap_or_default();
        let stderr = stderr.and_then(|thread| thread.join().ok()).unwrap_or_default();
        let status = self.wait()?;
        Ok(Output { status, stdout, stderr })
    }
}

fn read_all(mut pipe: File) -> Vec<u8> {
    let mut bytes = Vec::new();
    let _ = pipe.read_to_end(&mut bytes);
    bytes
}

/// Start `command` with `io`, disclaimed.
pub fn spawn(command: &Command, io: Io) -> std::io::Result<Child> {
    spawn_as(command, io, Responsibility::Disclaimed)
}

/// Run `command` to its end with nothing on stdin, capturing both outputs.
pub fn output(command: &Command) -> std::io::Result<Output> {
    spawn(command, Io::CAPTURE)?.wait_with_output()
}

/// [`output`] with `input` written to the child's stdin, then closed.
pub fn output_with_input(command: &Command, input: &[u8]) -> std::io::Result<Output> {
    let mut child = spawn(command, Io::new(Stream::Piped, Stream::Piped, Stream::Piped))?;
    if let Some(mut stdin) = child.stdin.take() {
        let input = input.to_owned();
        // On its own thread: a child that answers as it reads would fill its
        // stdout while this thread still writes.
        std::thread::spawn(move || {
            let _ = stdin.write_all(&input);
        });
    }
    child.wait_with_output()
}

/// Run `command` to its end with all three streams on `/dev/null`.
pub fn status(command: &Command) -> std::io::Result<ExitStatus> {
    spawn(command, Io::NULL)?.wait()
}

/// [`output`] for the desktop driver alone, which must answer as Baaz.
pub fn output_as_baaz(command: &Command) -> std::io::Result<Output> {
    spawn_as(command, Io::CAPTURE, Responsibility::Baaz)?.wait_with_output()
}

fn pipe() -> std::io::Result<(OwnedFd, OwnedFd)> {
    let mut fds = [0 as libc::c_int; 2];
    // SAFETY: `fds` holds two ints for `pipe` to fill.
    if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: both fds were just returned by `pipe` and belong to nothing else.
    let (read, write) = unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
    for fd in [&read, &write] {
        // SAFETY: a valid fd we own.
        unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
    }
    Ok((read, write))
}

fn spawn_as(command: &Command, io: Io, responsibility: Responsibility) -> std::io::Result<Child> {
    let env = crate::process::command_env(command);
    let program = crate::process::resolve(command.get_program(), &env);
    let args: Vec<OsString> = command.get_args().map(OsStr::to_owned).collect();
    let mut files = Vec::new();
    // Held until the spawn returns: the child's ends of the pipes.
    let mut child_ends = Vec::new();
    let mut ours: [Option<File>; 3] = [None, None, None];
    for (fd, stream) in [(0, io.stdin), (1, io.stdout), (2, io.stderr)] {
        match stream {
            Stream::Null => {
                let flags = if fd == 0 { libc::O_RDONLY } else { libc::O_WRONLY };
                files.push(FileAction::Open { fd, path: "/dev/null".into(), flags });
            }
            Stream::Inherit => {
                // Darwin leaves CLOEXEC set on a dup2 onto the same fd: hand
                // the child a copy above its three to dup from.
                // SAFETY: `fd` is one of this process's stdio; on success fcntl returns a new owned fd.
                let copy = unsafe { libc::fcntl(fd, libc::F_DUPFD_CLOEXEC, 10) };
                if copy < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                // SAFETY: just returned by fcntl, owned by nothing else.
                let copy = unsafe { OwnedFd::from_raw_fd(copy) };
                files.push(FileAction::Dup2 { from: copy.as_raw_fd(), to: fd });
                child_ends.push(copy);
            }
            Stream::Piped => {
                let (read, write) = pipe()?;
                let (child_end, our_end) = if fd == 0 { (read, write) } else { (write, read) };
                files.push(FileAction::Dup2 { from: child_end.as_raw_fd(), to: fd });
                child_ends.push(child_end);
                ours[fd as usize] = Some(File::from(our_end));
            }
        }
    }
    if let Some(cwd) = command.get_current_dir() {
        files.push(FileAction::Chdir(cwd.as_os_str().to_owned()));
    }
    let pid = spawn_in_new_session_as(&program, &args, &env, &files, responsibility)?;
    drop(child_ends);
    let [stdin, stdout, stderr] = ours;
    Ok(Child { pid, status: None, stdin, stdout, stderr })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_spawn::responsible_for;

    #[test]
    fn output_captures_both_streams_and_the_code() {
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "printf out; printf err >&2; exit 3"]);
        let out = output(&command).expect("runs");
        assert_eq!(out.stdout, b"out");
        assert_eq!(out.stderr, b"err");
        assert_eq!(out.status.code(), Some(3));
    }

    #[test]
    fn input_reaches_the_child_and_the_working_directory_holds() {
        let dir = std::env::temp_dir().canonicalize().expect("temp dir");
        let mut command = Command::new("/bin/sh");
        command.args(["-c", "cat; pwd"]).current_dir(&dir).env("BAAZ_RUN_TEST", "1");
        let out = output_with_input(&command, b"hello\n").expect("runs");
        assert_eq!(String::from_utf8_lossy(&out.stdout), format!("hello\n{}\n", dir.display()));
    }

    #[test]
    fn an_inherited_stream_reaches_the_child() {
        let status = spawn(Command::new("/bin/sh").args(["-c", "exec 2>&-; true >&1"]), Io::new(Stream::Null, Stream::Inherit, Stream::Null))
            .expect("runs")
            .wait()
            .expect("reaps");
        assert!(status.success(), "stdout was closed in the child");
    }

    #[test]
    fn a_bare_name_is_found_on_the_path() {
        let out = output(Command::new("true").env("PATH", "/usr/bin:/bin")).expect("runs");
        assert!(out.status.success());
    }

    #[test]
    fn kill_ends_the_group_and_try_wait_sees_it() {
        let mut child = spawn(Command::new("/bin/sh").args(["-c", "sleep 30 & wait"]), Io::NULL).expect("runs");
        assert!(child.try_wait().expect("polls").is_none());
        child.kill().expect("kills");
        let status = child.wait().expect("reaps");
        assert_eq!(status.signal(), Some(libc::SIGKILL));
        let pgid = child.id() as libc::pid_t;
        // SAFETY: signal 0 only asks whether the group still exists.
        let alive = unsafe { libc::kill(-pgid, 0) } == 0;
        assert!(!alive, "the shell's sleep outlived the kill");
    }

    /// The point of this module: a child Baaz runs answers to macOS's
    /// privacy checks as itself.
    #[test]
    fn a_run_child_is_responsible_for_itself_and_the_drivers_is_not() {
        let mut child = spawn(Command::new("/bin/sleep").arg("5"), Io::NULL).expect("runs");
        let pid = child.id() as libc::pid_t;
        let disclaimed = responsible_for(pid);
        child.kill().expect("kills");
        child.wait().expect("reaps");
        assert_eq!(disclaimed, Some(pid));

        let mut driver = spawn_as(Command::new("/bin/sleep").arg("5"), Io::NULL, Responsibility::Baaz).expect("runs");
        let pid = driver.id() as libc::pid_t;
        let kept = responsible_for(pid);
        driver.kill().expect("kills");
        driver.wait().expect("reaps");
        // SAFETY: plain getter.
        assert_eq!(kept, responsible_for(unsafe { libc::getpid() }));
    }
}

//! File requests are rooted at the folder Baaz selected for this session.
use std::ffi::{CStr, CString};
use std::fs::File;
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use serde_json::{Value, json};

const MAX_TEXT: usize = 1024 * 1024;

pub(crate) struct Workspace {
    given: PathBuf,
    canonical: PathBuf,
    dir: File,
}

impl Workspace {
    pub(crate) fn new(path: &str) -> Option<Arc<Self>> {
        let given = PathBuf::from(path);
        let canonical = given.canonicalize().ok()?;
        if !given.is_absolute() || canonical.parent().is_none() {
            return None;
        }
        let dir = std::fs::OpenOptions::new().read(true)
            .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW).open(&canonical).ok()?;
        Some(Arc::new(Self { given, canonical, dir }))
    }
}

pub(crate) struct Request {
    workspace: Arc<Workspace>,
    path: PathBuf,
    action: Action,
}

enum Action {
    Read { line: Option<usize>, limit: Option<usize> },
    Write(String),
}

impl Request {
    pub(crate) fn parse(workspace: Option<&Arc<Workspace>>, write: bool, params: &Value) -> Result<Self, &'static str> {
        let workspace = workspace.ok_or("no session folder was selected")?;
        let path = Path::new(params["path"].as_str().ok_or("the request has no path")?);
        let path = path.strip_prefix(&workspace.given).or_else(|_| path.strip_prefix(&workspace.canonical))
            .map_err(|_| "the requested file is outside the session folder")?;
        if path.as_os_str().is_empty() || !path.components().all(|part| matches!(part, Component::Normal(_))) {
            return Err("the requested file is outside the session folder");
        }
        let number = |key: &str| params.get(key).filter(|value| !value.is_null()).map(|value| {
            value.as_u64().and_then(|n| usize::try_from(n).ok()).filter(|n| *n > 0)
                .ok_or("line and limit must be positive integers")
        }).transpose();
        let action = if write {
            let content = params["content"].as_str().ok_or("the request has no text to write")?;
            if content.len() > MAX_TEXT { return Err("the text exceeds the file request size limit"); }
            Action::Write(content.to_owned())
        } else {
            Action::Read { line: number("line")?, limit: number("limit")? }
        };
        Ok(Self { workspace: workspace.clone(), path: path.to_owned(), action })
    }

    /// These are Baaz's choices, never substituted for an agent's choices.
    pub(crate) fn approval(&self, id: &str) -> Value {
        let (kind, verb) = match self.action { Action::Read { .. } => ("read", "Read"), Action::Write(_) => ("edit", "Write") };
        json!({
            "toolCall": {
                "toolCallId": id, "kind": kind, "title": format!("{verb} {}", self.path.display()),
                "locations": [{"path": self.path}],
            },
            "options": [
                {"optionId": "allow-once", "name": "Once", "kind": "allow_once"},
                {"optionId": "reject-once", "name": "Deny", "kind": "reject_once"},
            ],
        })
    }

    pub(crate) fn perform(self) -> io::Result<Value> {
        let mut dir = self.workspace.dir.try_clone()?;
        let mut parts = self.path.components().peekable();
        while let Some(part) = parts.next() {
            let name = CString::new(part.as_os_str().as_encoded_bytes())?;
            if parts.peek().is_some() {
                dir = open_at(&dir, &name, libc::O_RDONLY | libc::O_DIRECTORY, 0)?;
                continue;
            }
            return match self.action {
                Action::Read { line, limit } => {
                    let mut text = String::new();
                    let file = regular_at(&dir, &name)?;
                    file.take((MAX_TEXT + 1) as u64).read_to_string(&mut text)?;
                    if text.len() > MAX_TEXT {
                        return Err(io::Error::other("the text exceeds the file request size limit"));
                    }
                    if line.is_some() || limit.is_some() {
                        text = text.split_inclusive('\n').skip(line.unwrap_or(1) - 1).take(limit.unwrap_or(usize::MAX)).collect();
                    }
                    Ok(json!({"content": text}))
                }
                Action::Write(text) => {
                    write_at(&dir, &name, &text)?;
                    Ok(json!({}))
                }
            };
        }
        Err(io::Error::other("the request has no file name"))
    }
}

fn open_at(dir: &File, name: &CStr, flags: libc::c_int, mode: libc::mode_t) -> io::Result<File> {
    // The held directory and NUL-terminated single component outlive this call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK, mode as libc::c_int) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // A successful openat transfers ownership of the new descriptor.
    Ok(unsafe { File::from_raw_fd(fd) })
}

fn regular_at(dir: &File, name: &CStr) -> io::Result<File> {
    let file = open_at(dir, name, libc::O_RDONLY, 0)?;
    let metadata = file.metadata()?;
    if !metadata.is_file() || metadata.nlink() != 1 {
        return Err(io::Error::other("a file request needs an ordinary file with one link"));
    }
    Ok(file)
}

fn write_at(dir: &File, name: &CStr, text: &str) -> io::Result<()> {
    let mode = match regular_at(dir, name) {
        Ok(file) => file.metadata()?.mode() & 0o777,
        Err(err) if err.kind() == io::ErrorKind::NotFound => 0o600,
        Err(err) => return Err(err),
    } as libc::mode_t;
    let temp = CString::new(format!(".baaz-{}", provider::new_request_id()))?;
    let mut file = open_at(dir, &temp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)?;
    let result = file.write_all(text.as_bytes()).and_then(|()| {
        // Set the exact ordinary permission bits, including on an existing file.
        if unsafe { libc::fchmod(file.as_raw_fd(), mode) } < 0 { return Err(io::Error::last_os_error()); }
        // Rename replaces the entry itself, even if it was changed into a symlink.
        if unsafe { libc::renameat(dir.as_raw_fd(), temp.as_ptr(), dir.as_raw_fd(), name.as_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    });
    if result.is_err() {
        // Clean up only the temporary entry this operation created.
        unsafe { libc::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0); }
    }
    result
}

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
    // SAFETY: the held directory's descriptor and the NUL-terminated single
    // component outlive this call.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK, mode as libc::c_int) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    // SAFETY: a successful openat returned a fresh descriptor that nothing
    // else owns; the File takes ownership of it.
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

#[cfg(target_os = "macos")]
fn keep_file_metadata(source: &File, destination: &File) -> io::Result<()> {
    // SAFETY: both descriptors are open (held by the borrowed Files) for the
    // call, and a null state pointer is allowed.
    let status = unsafe {
        libc::fcopyfile(source.as_raw_fd(), destination.as_raw_fd(), std::ptr::null_mut(),
            libc::COPYFILE_ACL | libc::COPYFILE_XATTR)
    };
    if status < 0 {
        return Err(io::Error::other(format!("could not preserve the file's ACL and extended attributes: {}", io::Error::last_os_error())));
    }
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn keep_file_metadata(source: &File, _destination: &File) -> io::Result<()> {
    // SAFETY: the descriptor is open for the call, and a null buffer with
    // size 0 only queries the attribute list's size (it includes the system
    // attributes that represent POSIX ACLs).
    let size = unsafe { libc::flistxattr(source.as_raw_fd(), std::ptr::null_mut(), 0) };
    match size {
        0 => Ok(()),
        n if n > 0 => Err(io::Error::other("could not preserve the file's ACL or extended attributes")),
        _ => Err(io::Error::other(format!("could not check the file's extended attributes: {}", io::Error::last_os_error()))),
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "android")))]
fn keep_file_metadata(_source: &File, _destination: &File) -> io::Result<()> {
    Err(io::Error::other("could not preserve ACLs and extended attributes on this platform"))
}

fn write_at(dir: &File, name: &CStr, text: &str) -> io::Result<()> {
    let existing = match regular_at(dir, name) {
        Ok(file) => Some(file),
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    let mode = existing.as_ref().map(File::metadata).transpose()?
        .map_or(0o600, |metadata| metadata.mode() & 0o777) as libc::mode_t;
    let temp = CString::new(format!(".baaz-{}", provider::new_request_id()))?;
    let mut file = open_at(dir, &temp, libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL, 0o600)?;
    let result = file.write_all(text.as_bytes()).and_then(|()| {
        // SAFETY: `file` is an open descriptor this function owns for the call.
        // Set the exact ordinary permission bits, including on an existing file.
        if unsafe { libc::fchmod(file.as_raw_fd(), mode) } < 0 { return Err(io::Error::last_os_error()); }
        if let Some(source) = &existing {
            keep_file_metadata(source, &file)?;
        }
        // SAFETY: `dir` is held open and both names are NUL-terminated CStrs that
        // outlive the call. Rename replaces the entry itself, even if it was
        // changed into a symlink.
        if unsafe { libc::renameat(dir.as_raw_fd(), temp.as_ptr(), dir.as_raw_fd(), name.as_ptr()) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    });
    if result.is_err() {
        // SAFETY: `dir` is held open and `temp` is a NUL-terminated CStr; the
        // result is ignored on purpose (best-effort cleanup of only the temporary
        // entry this operation created).
        unsafe { libc::unlinkat(dir.as_raw_fd(), temp.as_ptr(), 0); }
    }
    result
}

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn an_atomic_file_write_preserves_extended_attributes_and_acl() {
        let root = std::env::temp_dir().join(format!("baaz-acp-metadata-{}", provider::new_request_id()));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("note.txt");
        std::fs::write(&path, "original").unwrap();
        let name = c"com.example.baaz-metadata";
        let fd = File::open(&path).unwrap();
        let value = b"metadata";
        // SAFETY: the descriptor is open, and the attribute name and byte buffer
        // live across the call.
        assert_eq!(unsafe { libc::fsetxattr(fd.as_raw_fd(), name.as_ptr(), value.as_ptr().cast(), value.len(), 0, 0) }, 0);
        assert!(std::process::Command::new("/bin/chmod")
            .args(["+a", "everyone allow readattr"]).arg(&path).status().unwrap().success());
        let acl = || {
            let output = std::process::Command::new("/bin/ls").arg("-le").arg(&path).output().unwrap();
            assert!(output.status.success());
            let listing = String::from_utf8(output.stdout).unwrap();
            listing.lines().skip(1).map(str::to_owned).collect::<Vec<_>>()
        };
        let original_acl = acl();
        assert!(!original_acl.is_empty(), "the fixture has an ACL");
        let dir = File::open(&root).unwrap();
        write_at(&dir, c"note.txt", "replacement").unwrap();
        let replacement = File::open(&path).unwrap();
        let mut actual = [0; 8];
        // SAFETY: the descriptor is open, and the destination buffer is writable
        // for its full length.
        let size = unsafe { libc::fgetxattr(replacement.as_raw_fd(), name.as_ptr(), actual.as_mut_ptr().cast(), actual.len(), 0, 0) };
        let kept_acl = acl();
        let text = std::fs::read_to_string(&path).unwrap();
        std::fs::remove_dir_all(root).unwrap();
        assert_eq!(size, value.len() as isize, "the replacement must keep the attribute");
        assert_eq!(&actual, value);
        assert_eq!(kept_acl, original_acl);
        assert_eq!(text, "replacement");
    }
}

//! The seal of the Baaz that is running, read once at launch, and the check
//! a helper passes before Baaz starts it as itself.
//!
//! The desktop driver runs on the person's grants for Baaz, from a folder the
//! person's own user (an agent's commands among them) can write, so the file
//! on disk proves nothing. At launch Baaz asks the kernel for its own
//! code-directory hash (`SecCodeCopySelf`), takes its CodeDirectory and
//! checks that the directory's SHA-256 is that hash: the directory is the
//! running code's. Its resource slot holds the hash of the bundle's
//! `_CodeSignature/CodeResources`, so Baaz reads that file, checks the hash
//! and keeps the code-directory hash the seal records for each helper. A
//! bundle re-signed after launch has another CodeResources, which the running
//! code does not vouch for.
//!
//! A run outside an app bundle (`cargo run`, the tests) has no seal and starts
//! no helper as itself.

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

/// The helpers Baaz may start as itself, as the seal names them.
pub const HELPERS: &[&str] = &["MacOS/baaz-desktop"];

/// A code-directory hash: SHA-256 truncated to 20 bytes.
pub type CdHash = [u8; 20];

/// What the running Baaz's seal says about its helpers.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Seal {
    contents: PathBuf,
    cdhashes: Vec<(&'static str, CdHash)>,
    environment: Vec<(String, String)>,
    /// Each entry of `Contents/Frameworks` at launch and the cdhash the seal
    /// records for it (`None`: the seal names no such code).
    frameworks: Vec<(String, Option<CdHash>)>,
}

static LAUNCH: OnceLock<Result<Seal, String>> = OnceLock::new();

/// Reads the running Baaz's seal. Called once, early in launch; a later call
/// keeps the first reading.
pub fn read_at_launch() {
    LAUNCH.get_or_init(Seal::of_running);
}

/// The seal read at launch, or why there is none.
pub fn launch() -> Result<&'static Seal, String> {
    match LAUNCH.get() {
        Some(Ok(seal)) => Ok(seal),
        Some(Err(error)) => Err(error.clone()),
        None => Err("Baaz read no seal at launch, so it starts no helper as itself".into()),
    }
}

impl Seal {
    /// The running process's seal.
    pub fn of_running() -> Result<Seal, String> {
        let exe = std::env::current_exe().and_then(|exe| exe.canonicalize()).map_err(|e| format!("Baaz could not find itself: {e}"))?;
        let contents = contents_of(&exe).ok_or("Baaz is not running from its app, so it starts no helper as itself")?;
        let running = Signature::of_self()?;
        // The app on disk is still the one running: re-signed or replaced
        // since launch, it is not.
        let on_disk = Signature::of_file(&exe)?;
        if on_disk.cdhash != running.cdhash {
            return Err("Baaz's app changed on disk after it started, so it starts no helper as itself".into());
        }
        Self::from_signature(&contents, &running)
    }

    /// The seal `signature` (the main executable's) vouches for, read from
    /// `contents`.
    fn from_signature(contents: &Path, signature: &Signature) -> Result<Seal, String> {
        let directory = signature.code_directory.as_deref().ok_or("Baaz's signature carries no code directory")?;
        if sha256(directory)[..20] != signature.cdhash {
            return Err("Baaz's code directory is not the one the system runs".into());
        }
        let resources = std::fs::read(contents.join("_CodeSignature/CodeResources")).map_err(|e| format!("Baaz's seal could not be read: {e}"))?;
        if resource_slot(directory)? != sha256(&resources) {
            return Err("Baaz's seal is not the one it was signed with".into());
        }
        let mut cdhashes = Vec::new();
        for helper in HELPERS {
            if let Some(cdhash) = sealed_cdhash(&resources, helper)? {
                cdhashes.push((*helper, cdhash));
            }
        }
        let info = std::fs::read(contents.join("Info.plist")).map_err(|e| format!("Baaz's Info.plist could not be read: {e}"))?;
        if special_slot(directory, 1)? != sha256(&info) {
            return Err("Baaz's Info.plist is not the one it was signed with".into());
        }
        let frameworks = sealed_frameworks(&resources, &contents.join("Frameworks"))?;
        Ok(Seal { contents: contents.to_path_buf(), cdhashes, environment: launch_environment(&info), frameworks })
    }

    /// What the signed Info.plist's `LSEnvironment` sets `name` to: the
    /// release's own switches, which the command that started Baaz cannot
    /// change (`open --env` sets the process environment, not this).
    pub fn signed_environment(&self, name: &str) -> Option<&str> {
        self.environment.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str())
    }

    /// The code-directory hash the seal records for `program`, which must be
    /// one of [`HELPERS`] in this app.
    pub fn cdhash_of(&self, program: &Path) -> Result<CdHash, String> {
        let name = program.display();
        let parent = program.parent().and_then(|dir| dir.canonicalize().ok()).ok_or_else(|| format!("{name} is not one of Baaz's own helpers"))?;
        let path = parent.join(program.file_name().unwrap_or_default());
        let relative = path.strip_prefix(&self.contents).ok().and_then(Path::to_str).ok_or_else(|| format!("{name} is not one of Baaz's own helpers"))?;
        self.cdhashes.iter().find(|(helper, _)| *helper == relative).map(|(_, cdhash)| *cdhash).ok_or_else(|| format!("Baaz's seal names no helper {relative}"))
    }

    /// Whether the file at `program` is the helper this seal recorded,
    /// unchanged.
    pub fn check_file(&self, program: &Path) -> Result<(), String> {
        let sealed = self.cdhash_of(program)?;
        let found = Signature::of_file(program).map_err(|_| not_sealed(program))?;
        if found.cdhash == sealed && found.valid {
            Ok(())
        } else {
            Err(not_sealed(program))
        }
    }
}

fn not_sealed(program: &Path) -> String {
    format!("{} is not the helper Baaz was signed with, so it was not started", program.display())
}

/// `.../X.app/Contents` for `.../X.app/Contents/MacOS/<exe>`.
fn contents_of(exe: &Path) -> Option<PathBuf> {
    let macos = exe.parent()?;
    let contents = macos.parent()?;
    let app = contents.parent()?;
    (macos.file_name()? == "MacOS" && contents.file_name()? == "Contents" && app.extension()? == "app").then(|| contents.to_path_buf())
}

impl Seal {
    /// Whether the process `pid`, Baaz's own child started suspended from
    /// `program`, runs the helper this seal recorded: its code-directory
    /// hash as the kernel holds it, not as any file now says. The child is
    /// unreaped and has not run, so its pid names it alone.
    pub fn check_running(&self, program: &Path, pid: libc::pid_t) -> Result<(), String> {
        let sealed = self.cdhash_of(program)?;
        let found = Signature::of_pid(pid).map_err(|_| not_sealed(program))?;
        if found.cdhash == sealed && found.valid {
            Ok(())
        } else {
            Err(not_sealed(program))
        }
    }
}

/// The CodeDirectory's resource slot: special slot 3, the hash of
/// `CodeResources`.
fn resource_slot(directory: &[u8]) -> Result<[u8; 32], String> {
    special_slot(directory, 3)
}

/// The CodeDirectory's special slot `n` (1: Info.plist, 3: CodeResources).
fn special_slot(directory: &[u8], n: usize) -> Result<[u8; 32], String> {
    let malformed = || "Baaz's code directory is malformed".to_owned();
    let word = |at: usize| directory.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    // CodeDirectory: magic, length, version, flags, hashOffset (16),
    // identOffset, nSpecialSlots (24), nCodeSlots, codeLimit, hashSize (36),
    // hashType (37).
    let (hash_offset, special) = (word(16).ok_or_else(malformed)?, word(24).ok_or_else(malformed)?);
    let (size, kind) = (*directory.get(36).ok_or_else(malformed)? as usize, *directory.get(37).ok_or_else(malformed)?);
    // Only SHA-256 directories: the cdhash is that hash's first 20 bytes.
    if kind != 2 || size != 32 || n == 0 || special < n || hash_offset < n * size {
        return Err(malformed());
    }
    let slot = directory.get(hash_offset - n * size..hash_offset - (n - 1) * size).ok_or_else(malformed)?;
    Ok(slot.try_into().expect("32 bytes"))
}

/// Each entry of the bundle's `Frameworks` folder (the browser's helper
/// apps and framework) with the cdhash the seal records for it. Dot files
/// are no code and are skipped.
fn sealed_frameworks(resources: &[u8], frameworks: &Path) -> Result<Vec<(String, Option<CdHash>)>, String> {
    let Ok(entries) = std::fs::read_dir(frameworks) else { return Ok(Vec::new()) };
    let plist = cf::property_list(resources).ok_or("Baaz's seal is not a property list")?;
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let key = format!("Frameworks/{name}");
        let cdhash = plist.get("files2").and_then(|files| files.get(&key)).and_then(|entry| entry.get("cdhash")).and_then(|hash| hash.data()).and_then(|bytes| CdHash::try_from(bytes.as_slice()).ok());
        found.push((name, cdhash));
    }
    found.sort();
    Ok(found)
}

/// Why the desktop tools are off this run: they run on the person's grants
/// for Baaz, and so does every process the app's browser starts from
/// `Frameworks`, which Baaz does not start itself and so cannot check at
/// spawn as it does its driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesktopOff {
    /// Baaz has no seal this run (outside an app, or its app changed after
    /// launch).
    Unsealed(String),
    /// A part of the app under `Frameworks` is not the one Baaz was signed
    /// with.
    Altered(String),
    /// The person's user, and so any agent, can change the running app:
    Changeable {
        /// The running app.
        app: PathBuf,
        /// The first file or folder in it found that the user could change.
        path: PathBuf,
    },
}

impl std::fmt::Display for DesktopOff {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DesktopOff::Unsealed(why) => write!(f, "Computer use is off: {why}."),
            DesktopOff::Altered(name) => write!(f, "Computer use is off: part of Baaz's app ({name}) is not the one Baaz was signed with. Reinstall Baaz."),
            DesktopOff::Changeable { .. } => write!(f, "Computer use needs Baaz installed where agents can't change it."),
        }
    }
}

/// Where the fix installs Baaz.
pub const INSTALL_PATH: &str = "/Applications/Baaz.app";

impl DesktopOff {
    /// The one command that fixes it, for the person to run in a terminal.
    pub fn fix(&self) -> Option<String> {
        match self {
            DesktopOff::Changeable { app, .. } if app == Path::new(INSTALL_PATH) => Some(format!("sudo chown -R root:wheel {INSTALL_PATH}")),
            DesktopOff::Changeable { app, .. } => Some(format!("sudo ditto \"{}\" {INSTALL_PATH} && sudo chown -R root:wheel {INSTALL_PATH}", app.display())),
            _ => None,
        }
    }
}

impl Seal {
    /// The app bundle the seal is of.
    pub fn app(&self) -> &Path {
        self.contents.parent().unwrap_or(&self.contents)
    }

    /// Whether every helper app and framework under `Frameworks` is the code
    /// the seal records: named in it, with a valid signature whose cdhash is
    /// the recorded one. The browser starts these itself, unsuspended.
    pub fn check_frameworks(&self) -> Result<(), DesktopOff> {
        for (name, sealed) in &self.frameworks {
            let path = self.contents.join("Frameworks").join(name);
            let ok = sealed.is_some_and(|sealed| Signature::of_file(&path).is_ok_and(|found| found.cdhash == sealed && found.valid));
            if !ok {
                return Err(DesktopOff::Altered(name.clone()));
            }
        }
        Ok(())
    }
}

/// Whether the person's user can change `app` or anything in it: a file or
/// folder it owns (it could change the permissions) or may write to.
pub fn unchangeable(app: &Path) -> Result<(), DesktopOff> {
    // SAFETY: getuid has no preconditions.
    let uid = unsafe { libc::getuid() };
    let changeable = |path: PathBuf| DesktopOff::Changeable { app: app.to_path_buf(), path };
    let mut pending = vec![app.to_path_buf()];
    while let Some(path) = pending.pop() {
        let meta = std::fs::symlink_metadata(&path).map_err(|_| changeable(path.clone()))?;
        if std::os::unix::fs::MetadataExt::uid(&meta) == uid {
            return Err(changeable(path));
        }
        if !meta.file_type().is_symlink() {
            let c_path = std::ffi::CString::new(std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str())).map_err(|_| changeable(path.clone()))?;
            // SAFETY: a valid C string for the call.
            if unsafe { libc::access(c_path.as_ptr(), libc::W_OK) } == 0 {
                return Err(changeable(path));
            }
        }
        if meta.is_dir() {
            for entry in std::fs::read_dir(&path).map_err(|_| changeable(path.clone()))?.flatten() {
                pending.push(entry.path());
            }
        }
    }
    Ok(())
}

static DESKTOP: OnceLock<Result<(), DesktopOff>> = OnceLock::new();
static ALLOW_CHANGEABLE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// A developer's build (the probe's) may run the desktop tools from an app
/// it can change; the frameworks are still checked. Call before
/// [`desktop_ready`] is first asked.
pub fn allow_changeable_app(allow: bool) {
    ALLOW_CHANGEABLE.store(allow, std::sync::atomic::Ordering::SeqCst);
}

/// Whether the desktop tools may run this run: the seal read at launch, its
/// `Frameworks` as signed, and an app the person's user cannot change.
/// Worked out once (Baaz asks at launch, off the main thread) and kept.
pub fn desktop_ready() -> Result<(), DesktopOff> {
    DESKTOP
        .get_or_init(|| {
            let seal = launch().map_err(DesktopOff::Unsealed)?;
            seal.check_frameworks()?;
            if ALLOW_CHANGEABLE.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(());
            }
            unchangeable(seal.app())
        })
        .clone()
}

/// The string entries of an Info.plist's `LSEnvironment` that Baaz reads.
fn launch_environment(info: &[u8]) -> Vec<(String, String)> {
    let Some(plist) = cf::property_list(info) else { return Vec::new() };
    let Some(environment) = plist.get("LSEnvironment") else { return Vec::new() };
    SIGNED_ENVIRONMENT.iter().filter_map(|name| environment.get(name).and_then(|value| value.text()).map(|value| ((*name).to_owned(), value))).collect()
}

/// The `LSEnvironment` switches a release sets that Baaz reads from its
/// signed Info.plist rather than its environment.
pub const SIGNED_ENVIRONMENT: &[&str] = &["BAAZ_CEF_KEYCHAIN"];

/// The signed Info.plist's `LSEnvironment` value for `name`, from the seal
/// read at launch; `None` without one.
pub fn signed_environment(name: &str) -> Option<&'static str> {
    launch().ok()?.signed_environment(name)
}

/// `files2["<helper>"].cdhash` from a CodeResources plist.
fn sealed_cdhash(resources: &[u8], helper: &str) -> Result<Option<CdHash>, String> {
    let plist = cf::property_list(resources).ok_or("Baaz's seal is not a property list")?;
    let entry = plist.get("files2").and_then(|files| files.get(helper));
    Ok(entry.and_then(|entry| entry.get("cdhash")).and_then(|hash| hash.data()).and_then(|bytes| CdHash::try_from(bytes.as_slice()).ok()))
}

/// A signature as the Security framework reports it.
#[derive(Debug)]
pub(crate) struct Signature {
    pub(crate) cdhash: CdHash,
    code_directory: Option<Vec<u8>>,
    valid: bool,
}

impl Signature {
    /// The running process's, from the kernel.
    fn of_self() -> Result<Signature, String> {
        let mut code = std::ptr::null();
        // SAFETY: an out-pointer for a new reference.
        let status = unsafe { ffi::SecCodeCopySelf(0, &mut code) };
        let code = owned_if(status, code).ok_or_else(|| format!("Baaz could not read its own signature ({status})"))?;
        Self::read(&code, true)
    }

    /// The file at `path`'s, as signed.
    pub(crate) fn of_file(path: &Path) -> Result<Signature, String> {
        let url = cf::file_url(path).ok_or_else(|| format!("{}: not a path", path.display()))?;
        let mut code = std::ptr::null();
        // SAFETY: `url` is a live CFURL; an out-pointer for a new reference.
        let status = unsafe { ffi::SecStaticCodeCreateWithPath(url.get(), 0, &mut code) };
        let code = owned_if(status, code).ok_or_else(|| format!("{}: no signature ({status})", path.display()))?;
        // SAFETY: a live static code; no requirement.
        let valid = unsafe { ffi::SecStaticCodeCheckValidity(code.get(), ffi::K_SEC_CS_STRICT_VALIDATE, std::ptr::null()) } == 0;
        let mut signature = Self::read(&code, false)?;
        signature.valid = valid;
        Ok(signature)
    }

    /// The running process `pid`'s, from the kernel.
    pub(crate) fn of_pid(pid: libc::pid_t) -> Result<Signature, String> {
        let attributes = cf::dictionary_with_pid(pid).ok_or("no attributes")?;
        let mut code = std::ptr::null();
        // SAFETY: a live dictionary; an out-pointer for a new reference.
        let status = unsafe { ffi::SecCodeCopyGuestWithAttributes(std::ptr::null(), attributes.get(), 0, &mut code) };
        let code = owned_if(status, code).ok_or_else(|| format!("process {pid} has no signature ({status})"))?;
        // SAFETY: a live code object; no requirement.
        let valid = unsafe { ffi::SecCodeCheckValidity(code.get(), 0, std::ptr::null()) } == 0;
        let mut signature = Self::read(&code, false)?;
        signature.valid = valid;
        Ok(signature)
    }

    fn read(code: &cf::Owned, with_directory: bool) -> Result<Signature, String> {
        let flags = ffi::K_SEC_CS_SIGNING_INFORMATION | if with_directory { ffi::K_SEC_CS_INTERNAL_INFORMATION } else { 0 };
        let mut info = std::ptr::null();
        // SAFETY: a live code object; an out-pointer for a new reference.
        let status = unsafe { ffi::SecCodeCopySigningInformation(code.get(), flags, &mut info) };
        let info = owned_if(status, info).ok_or_else(|| format!("no signing information ({status})"))?;
        let info = cf::Value(info.get());
        // SAFETY: framework constants, valid for the process's life.
        let (unique, directory) = unsafe { (ffi::kSecCodeInfoUnique, ffi::kSecCodeInfoCodeDirectory) };
        let cdhash = info.get_key(unique).and_then(|v| v.data()).and_then(|bytes| CdHash::try_from(bytes.as_slice()).ok()).ok_or("not signed")?;
        let code_directory = info.get_key(directory).and_then(|v| v.data());
        Ok(Signature { cdhash, code_directory, valid: true })
    }
}

/// The object a Security call handed back, only when it succeeded: on
/// failure the out-pointer is not a reference to release.
fn owned_if(status: i32, object: *const std::ffi::c_void) -> Option<cf::Owned> {
    if status == 0 { cf::Owned::new(object) } else { None }
}

fn sha256(bytes: &[u8]) -> [u8; 32] {
    let mut digest = [0u8; 32];
    // SAFETY: `digest` holds the 32 bytes CC_SHA256 writes.
    unsafe { ffi::CC_SHA256(bytes.as_ptr().cast(), bytes.len() as u32, digest.as_mut_ptr()) };
    digest
}

#[allow(non_upper_case_globals, non_snake_case)]
mod ffi {
    use std::ffi::c_void;

    pub(super) const K_SEC_CS_INTERNAL_INFORMATION: u32 = 1 << 0;
    pub(super) const K_SEC_CS_SIGNING_INFORMATION: u32 = 1 << 1;
    pub(super) const K_SEC_CS_STRICT_VALIDATE: u32 = 1 << 4;

    #[link(name = "Security", kind = "framework")]
    extern "C" {
        pub(super) static kSecCodeInfoUnique: *const c_void;
        pub(super) static kSecCodeInfoCodeDirectory: *const c_void;
        pub(super) static kSecGuestAttributePid: *const c_void;
        pub(super) fn SecCodeCopySelf(flags: u32, code: *mut *const c_void) -> i32;
        pub(super) fn SecStaticCodeCreateWithPath(path: *const c_void, flags: u32, code: *mut *const c_void) -> i32;
        pub(super) fn SecCodeCopySigningInformation(code: *const c_void, flags: u32, information: *mut *const c_void) -> i32;
        pub(super) fn SecCodeCopyGuestWithAttributes(host: *const c_void, attributes: *const c_void, flags: u32, guest: *mut *const c_void) -> i32;
        pub(super) fn SecCodeCheckValidity(code: *const c_void, flags: u32, requirement: *const c_void) -> i32;
        pub(super) fn SecStaticCodeCheckValidity(code: *const c_void, flags: u32, requirement: *const c_void) -> i32;
    }

    extern "C" {
        pub(super) fn CC_SHA256(data: *const c_void, len: u32, md: *mut u8) -> *mut u8;
    }
}

/// The few Core Foundation calls the seal needs.
mod cf {
    use std::ffi::c_void;
    use std::os::unix::ffi::OsStrExt as _;
    use std::path::Path;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        fn CFRelease(cf: *const c_void);
        fn CFGetTypeID(cf: *const c_void) -> usize;
        fn CFDataGetTypeID() -> usize;
        fn CFStringGetTypeID() -> usize;
        fn CFStringGetCString(string: *const c_void, buffer: *mut u8, size: isize, encoding: u32) -> u8;
        fn CFDictionaryGetTypeID() -> usize;
        fn CFDataCreate(allocator: *const c_void, bytes: *const u8, length: isize) -> *const c_void;
        fn CFDataGetLength(data: *const c_void) -> isize;
        fn CFDataGetBytePtr(data: *const c_void) -> *const u8;
        fn CFDictionaryGetValue(dictionary: *const c_void, key: *const c_void) -> *const c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            count: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFStringCreateWithBytes(allocator: *const c_void, bytes: *const u8, length: isize, encoding: u32, external: u8) -> *const c_void;
        fn CFNumberCreate(allocator: *const c_void, kind: isize, value: *const c_void) -> *const c_void;
        fn CFPropertyListCreateWithData(allocator: *const c_void, data: *const c_void, options: usize, format: *mut isize, error: *mut *const c_void) -> *const c_void;
        fn CFURLCreateFromFileSystemRepresentation(allocator: *const c_void, buffer: *const u8, length: isize, directory: u8) -> *const c_void;
    }

    const UTF8: u32 = 0x0800_0100;
    const SINT32: isize = 3;

    /// A Core Foundation object this code holds one reference to.
    pub(super) struct Owned(*const c_void);

    impl Owned {
        pub(super) fn new(object: *const c_void) -> Option<Owned> {
            (!object.is_null()).then_some(Owned(object))
        }

        pub(super) fn get(&self) -> *const c_void {
            self.0
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            // SAFETY: the one reference this value holds.
            unsafe { CFRelease(self.0) };
        }
    }

    /// A borrowed object inside an [`Owned`] one.
    #[derive(Clone, Copy)]
    pub(super) struct Value(pub(super) *const c_void);

    impl Value {
        pub(super) fn get(&self, key: &str) -> Option<Value> {
            let key = string(key)?;
            self.get_key(key.get())
        }

        pub(super) fn get_key(&self, key: *const c_void) -> Option<Value> {
            // SAFETY: a live object; the type is checked before the lookup.
            unsafe {
                if CFGetTypeID(self.0) != CFDictionaryGetTypeID() {
                    return None;
                }
                let value = CFDictionaryGetValue(self.0, key);
                (!value.is_null()).then_some(Value(value))
            }
        }

        pub(super) fn data(&self) -> Option<Vec<u8>> {
            // SAFETY: a live object; the type is checked; the bytes are
            // copied while it lives.
            unsafe {
                if CFGetTypeID(self.0) != CFDataGetTypeID() {
                    return None;
                }
                Some(std::slice::from_raw_parts(CFDataGetBytePtr(self.0), CFDataGetLength(self.0) as usize).to_vec())
            }
        }

        /// A string's text (up to 1 KiB, as much as an environment
        /// value here needs), or `None` for anything else.
        pub(super) fn text(&self) -> Option<String> {
            let mut buffer = [0u8; 1024];
            // SAFETY: a live object; the type is checked; the buffer's
            // size is passed and the text is copied out of it.
            unsafe {
                if CFGetTypeID(self.0) != CFStringGetTypeID() || CFStringGetCString(self.0, buffer.as_mut_ptr(), buffer.len() as isize, UTF8) == 0 {
                    return None;
                }
            }
            let end = buffer.iter().position(|byte| *byte == 0)?;
            String::from_utf8(buffer[..end].to_vec()).ok()
        }
    }

    pub(super) struct Plist(Owned);

    impl Plist {
        pub(super) fn get(&self, key: &str) -> Option<Value> {
            Value(self.0.get()).get(key)
        }
    }

    pub(super) fn string(text: &str) -> Option<Owned> {
        // SAFETY: the bytes outlive the call.
        Owned::new(unsafe { CFStringCreateWithBytes(std::ptr::null(), text.as_ptr(), text.len() as isize, UTF8, 0) })
    }

    pub(super) fn property_list(bytes: &[u8]) -> Option<Plist> {
        // SAFETY: the bytes outlive the call; the data object is released
        // after the plist is made from it.
        let data = Owned::new(unsafe { CFDataCreate(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize) })?;
        let mut error = std::ptr::null();
        let plist = Owned::new(unsafe { CFPropertyListCreateWithData(std::ptr::null(), data.get(), 0, std::ptr::null_mut(), &mut error) });
        if !error.is_null() {
            // SAFETY: an error object the call handed over.
            unsafe { CFRelease(error) };
        }
        plist.map(Plist)
    }

    pub(super) fn file_url(path: &Path) -> Option<Owned> {
        let bytes = path.as_os_str().as_bytes();
        // SAFETY: the bytes outlive the call.
        Owned::new(unsafe { CFURLCreateFromFileSystemRepresentation(std::ptr::null(), bytes.as_ptr(), bytes.len() as isize, 0) })
    }


    /// `{kSecGuestAttributePid: pid}`.
    pub(super) fn dictionary_with_pid(pid: libc::pid_t) -> Option<Owned> {
        // SAFETY: `pid` is read during the call; CF copies it into a new
        // number, which `Owned` releases.
        let number = Owned::new(unsafe { CFNumberCreate(std::ptr::null(), SINT32, (&pid as *const libc::pid_t).cast()) })?;
        // SAFETY: the key and value are live for the call; the dictionary
        // retains them; the callbacks are Core Foundation's own.
        let key = unsafe { super::ffi::kSecGuestAttributePid };
        Owned::new(unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                &key,
                &number.get(),
                1,
                std::ptr::addr_of!(kCFTypeDictionaryKeyCallBacks),
                std::ptr::addr_of!(kCFTypeDictionaryValueCallBacks),
            )
        })
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::process::Command;

    pub(crate) fn sign(path: &Path) {
        let out = Command::new("/usr/bin/codesign").args(["--force", "--sign", "-"]).arg(path).output().expect("codesign");
        assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    }

    /// An ad hoc `Fake.app` in `dir`: its main executable a copy of
    /// `/usr/bin/true`, its driver a copy of `driver`.
    pub(crate) fn fake_app(dir: &Path, driver: &str) -> PathBuf {
        let _ = std::fs::remove_dir_all(dir);
        let app = dir.join("Fake.app");
        let macos = app.join("Contents/MacOS");
        std::fs::create_dir_all(&macos).unwrap();
        std::fs::write(
            app.join("Contents/Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>sh.baaz.sealtest</string><key>CFBundleExecutable</key><string>Fake</string><key>LSEnvironment</key><dict><key>BAAZ_CEF_KEYCHAIN</key><string>1</string><key>BAAZ_STATE_DIR</key><string>/elsewhere</string></dict></dict></plist>\n",
        )
        .unwrap();
        std::fs::copy("/usr/bin/true", macos.join("Fake")).unwrap();
        std::fs::copy(driver, macos.join("baaz-desktop")).unwrap();
        sign(&macos.join("baaz-desktop"));
        let helper = app.join("Contents/Frameworks/Fake Helper (GPU).app/Contents");
        std::fs::create_dir_all(helper.join("MacOS")).unwrap();
        std::fs::write(
            helper.join("Info.plist"),
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>sh.baaz.sealtest.helper</string><key>CFBundleExecutable</key><string>Fake Helper (GPU)</string></dict></plist>\n",
        )
        .unwrap();
        std::fs::copy("/usr/bin/true", helper.join("MacOS/Fake Helper (GPU)")).unwrap();
        sign(helper.parent().unwrap());
        sign(&app);
        app.canonicalize().unwrap()
    }

    /// The release switches come from the Info.plist the running code was
    /// signed with, and only the ones Baaz reads that way; an Info.plist
    /// changed after signing is refused with the rest of the seal.
    #[test]
    fn the_signed_info_plist_sets_the_release_switches() {
        let dir = std::env::temp_dir().join(format!("baaz-seal-env-{}", std::process::id()));
        let app = fake_app(&dir, "/usr/bin/true");
        let seal = seal_of(&app).expect("the seal");
        assert_eq!(seal.signed_environment("BAAZ_CEF_KEYCHAIN"), Some("1"));
        assert_eq!(seal.signed_environment("BAAZ_STATE_DIR"), None, "only the switches Baaz reads from it");
        let signature = signature_of_main(&app);
        let info = app.join("Contents/Info.plist");
        let edited = std::fs::read_to_string(&info).unwrap().replace("<string>1</string>", "<string>0</string>");
        std::fs::write(&info, edited).unwrap();
        let error = Seal::from_signature(&app.join("Contents"), &signature).expect_err("an edited Info.plist");
        assert!(error.contains("Info.plist"), "{error}");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The signature of `app`'s main executable as signed on disk now,
    /// with its code directory: what the kernel reports for it once running.
    fn signature_of_main(app: &Path) -> Signature {
        let url = cf::file_url(&app.join("Contents/MacOS/Fake")).unwrap();
        let mut code = std::ptr::null();
        // SAFETY: a live URL; an out-pointer for a new reference.
        assert_eq!(unsafe { ffi::SecStaticCodeCreateWithPath(url.get(), 0, &mut code) }, 0);
        Signature::read(&cf::Owned::new(code).unwrap(), true).unwrap()
    }

    /// The seal of `app` as if its main executable were running.
    pub(crate) fn seal_of(app: &Path) -> Result<Seal, String> {
        Seal::from_signature(&app.join("Contents"), &signature_of_main(app))
    }

    #[test]
    fn the_seal_names_the_driver_as_signed_and_refuses_a_swap() {
        let dir = std::env::temp_dir().join(format!("baaz-seal-{}", std::process::id()));
        let app = fake_app(&dir, "/usr/bin/true");
        let seal = seal_of(&app).expect("the app's seal");
        let driver = app.join("Contents/MacOS/baaz-desktop");
        assert_eq!(seal.check_file(&driver), Ok(()));
        assert_eq!(seal.cdhash_of(&driver).map(|h| h == Signature::of_file(&driver).unwrap().cdhash), Ok(true));
        // Not a helper the seal names.
        assert!(seal.check_file(&app.join("Contents/MacOS/Fake")).is_err());
        assert!(seal.check_file(Path::new("/usr/bin/true")).is_err());
        // Swapped for another binary signed ad hoc, then the whole bundle
        // re-signed after the seal was read: the seal held from launch
        // refuses it, and the old signature no longer vouches for the new
        // CodeResources.
        std::fs::remove_file(&driver).unwrap();
        std::fs::copy("/usr/bin/false", &driver).unwrap();
        sign(&driver);
        assert!(seal.check_file(&driver).unwrap_err().contains("not the helper Baaz was signed with"));
        let launch = signature_of_main(&app);
        sign(&app);
        let resigned = Seal::from_signature(&app.join("Contents"), &launch);
        assert_eq!(resigned.unwrap_err(), "Baaz's seal is not the one it was signed with");
        // Swapped for a script with no signature.
        std::fs::remove_file(&driver).unwrap();
        std::fs::write(&driver, "#!/bin/sh\nexit 0\n").unwrap();
        assert!(seal.check_file(&driver).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }

    /// A code directory whose hash is not the reported cdhash is refused
    /// before CodeResources is read.
    #[test]
    fn a_directory_that_is_not_the_running_codes_is_refused() {
        let dir = std::env::temp_dir().join(format!("baaz-seal-cd-{}", std::process::id()));
        let app = fake_app(&dir, "/usr/bin/true");
        let mut signature = signature_of_main(&app);
        signature.code_directory = Some(vec![0; 64]);
        assert_eq!(Seal::from_signature(&app.join("Contents"), &signature).unwrap_err(), "Baaz's code directory is not the one the system runs");
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The browser's helpers and framework under `Frameworks` must be the
    /// ones the seal records: a swapped helper, re-signed ad hoc, and an
    /// entry the seal never named, turn the desktop tools off.
    #[test]
    fn a_swapped_or_planted_browser_helper_turns_the_desktop_tools_off() {
        let dir = std::env::temp_dir().join(format!("baaz-seal-fw-{}", std::process::id()));
        let app = fake_app(&dir, "/usr/bin/true");
        let seal = seal_of(&app).expect("the seal");
        assert_eq!(seal.check_frameworks(), Ok(()));
        let helper = app.join("Contents/Frameworks/Fake Helper (GPU).app");
        let exe = helper.join("Contents/MacOS/Fake Helper (GPU)");
        std::fs::remove_file(&exe).unwrap();
        std::fs::copy("/usr/bin/false", &exe).unwrap();
        sign(&helper);
        assert_eq!(seal.check_frameworks(), Err(DesktopOff::Altered("Fake Helper (GPU).app".into())));
        let fresh = fake_app(&dir, "/usr/bin/true");
        let seal = seal_of(&fresh).expect("the seal");
        let planted = fresh.join("Contents/Frameworks/Planted.app");
        std::fs::create_dir_all(&planted).unwrap();
        let reread = seal_of(&fresh).expect("the seal");
        assert_eq!(seal.check_frameworks(), Ok(()), "read before it was planted");
        assert_eq!(reread.check_frameworks(), Err(DesktopOff::Altered("Planted.app".into())));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// An app the person's user owns or may write to is changeable, and the
    /// fix names the command; a system app it can't change passes.
    #[test]
    fn only_an_app_the_user_cannot_change_runs_the_desktop_tools() {
        let dir = std::env::temp_dir().join(format!("baaz-seal-rw-{}", std::process::id()));
        let app = fake_app(&dir, "/usr/bin/true");
        let off = unchangeable(&app).expect_err("the user's own app");
        assert!(matches!(&off, DesktopOff::Changeable { app: found, .. } if found == &app), "{off:?}");
        assert_eq!(off.to_string(), "Computer use needs Baaz installed where agents can't change it.");
        assert_eq!(off.fix(), Some(format!("sudo ditto \"{}\" /Applications/Baaz.app && sudo chown -R root:wheel /Applications/Baaz.app", app.display())));
        let installed = DesktopOff::Changeable { app: PathBuf::from(INSTALL_PATH), path: PathBuf::from(INSTALL_PATH) };
        assert_eq!(installed.fix().as_deref(), Some("sudo chown -R root:wheel /Applications/Baaz.app"));
        // Read-only but still the user's own: it could make it writable again.
        let status = std::process::Command::new("chmod").arg("-R").arg("a-w").arg(&app).status().unwrap();
        assert!(status.success());
        assert!(unchangeable(&app).is_err(), "owned by the user, so changeable");
        let _ = std::process::Command::new("chmod").arg("-R").arg("u+w").arg(&dir).status();
        // Root's, and not writable by this user.
        assert_eq!(unchangeable(Path::new("/System/Applications/Calculator.app")), Ok(()));
        std::fs::remove_dir_all(&dir).ok();
    }

    /// The test binary runs from no app, so it has no seal.
    #[test]
    fn a_run_outside_an_app_has_no_seal() {
        assert!(Seal::of_running().unwrap_err().contains("not running from its app"));
    }
}

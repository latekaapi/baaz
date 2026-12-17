//! What the Mac keeps for its phones.
//!
//! Secrets go to a [`SecretStore`]: the Keychain for the person's state
//! (service `sh.baaz.remote`, suffixed with the state dir when that is
//! not the default, so a check build never shares the person's items),
//! memory for tests and captures. The account `identity` holds the Mac's
//! identity seed, `enroll` the relay's enrollment secret, and
//! `pair:<pair_id>` each phone's `K_pair` and push subscription.
//!
//! Everything else is `remote.json` in the state dir: the relay URL, the
//! allow-list version, and per phone its name, dates, mute and replay
//! window. The window is written before a frame is used
//! ([`RemoteStore::accept_frame`]), so a restart cannot be replayed into.

use std::path::{Path, PathBuf};

use baaz_core::mcp_servers::{Keychain, MemorySecrets, SecretStore};
use baaz_remote::pairing::{Identity, MacSide};
use baaz_remote::relay::{bearer, token_hash, AllowEntry};
use baaz_remote::replay::{ReplayWindow, Replayed};
use baaz_remote::wire::PushSub;
use serde::{Deserialize, Serialize};

/// The Keychain service of the person's own state.
pub(crate) const KEYCHAIN_SERVICE: &str = "sh.baaz.remote";
const IDENTITY: &str = "identity";
const ENROLL: &str = "enroll";
const FILE: &str = "remote.json";

/// `remote.json`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct RemoteFile {
    /// `wss://…` (or `ws://` to this Mac), once the person set it.
    pub relay_url: Option<String>,
    /// The phone app's address (`https://…`): what the pairing link opens.
    pub app_url: Option<String>,
    /// The last allow-list version sent; each upload goes one higher.
    pub allow_version: u64,
    /// "Hide details on the lock screen": pushes name neither the session nor the command.
    pub hide_details: bool,
    /// "Keep this Mac awake while sessions run": unset until the person
    /// answers the offer shown after their first pairing.
    pub keep_awake: Option<bool>,
    pub pairs: Vec<PairMeta>,
}

impl RemoteFile {
    /// Whether the phone companion asks for the Mac to stay awake now:
    /// the person turned it on, a phone is paired, and a session is busy.
    /// Closing the lid still sleeps the Mac; this only stops idle sleep.
    pub(crate) fn wants_awake(&self, any_busy: bool) -> bool {
        self.keep_awake == Some(true) && !self.pairs.is_empty() && any_busy
    }

    /// The offer shows once a phone is paired and until it is answered.
    pub(crate) fn offers_keep_awake(&self) -> bool {
        self.keep_awake.is_none() && !self.pairs.is_empty()
    }
}

/// One paired phone, without its keys.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct PairMeta {
    pub pair_id: String,
    pub device_name: String,
    /// Unix ms.
    pub paired_at: u64,
    /// Unix ms of the last frame taken from it; 0 for never.
    pub last_seen: u64,
    /// No pushes to this phone.
    pub muted: bool,
    /// Hex SHA-256 of its bearer text: what the relay's allow-list holds.
    pub token_hash: String,
    /// The frames taken from it so far.
    pub window: ReplayWindow,
    /// The phone app's build hash, as its last hello said: which build the
    /// phone runs. Self-reported, so a label, never proof the app is unaltered.
    pub build: String,
}

/// What a pairing keeps in the secret store.
#[derive(Serialize, Deserialize)]
struct PairSecret {
    /// K_pair, hex.
    k_pair: String,
    #[serde(default)]
    push: Option<PushSub>,
}

/// The Mac's phones: secrets in `secrets`, the rest in `dir/remote.json`.
pub(crate) struct RemoteStore {
    secrets: &'static dyn SecretStore,
    dir: PathBuf,
}

/// The store the app uses: the Keychain for the person's state, memory
/// for tests and captures.
pub(crate) fn secrets() -> &'static dyn SecretStore {
    static MEMORY: std::sync::OnceLock<MemorySecrets> = std::sync::OnceLock::new();
    static KEYCHAIN: std::sync::OnceLock<Keychain> = std::sync::OnceLock::new();
    if cfg!(test) || baaz_core::runtime::state_isolated() {
        return MEMORY.get_or_init(MemorySecrets::default);
    }
    #[cfg(feature = "probe")]
    if baaz_core::runtime::secrets_in_state() {
        static FILE: std::sync::OnceLock<StateFileSecrets> = std::sync::OnceLock::new();
        return FILE.get_or_init(|| StateFileSecrets(baaz_core::store::support_dir().join("remote-secrets.json"), std::sync::Mutex::new(())));
    }
    KEYCHAIN.get_or_init(|| {
        let state = baaz_core::store::support_dir();
        let default = std::env::var_os("HOME").map(|home| PathBuf::from(home).join("Library/Application Support/baaz"));
        if default.as_deref() == Some(state.as_path()) {
            Keychain::new(KEYCHAIN_SERVICE)
        } else {
            Keychain::new(format!("{KEYCHAIN_SERVICE} ({})", state.display()))
        }
    })
}

/// The real-Mac suite's secrets: one owner-only JSON file in its scratch
/// state folder ([`baaz_core::runtime::secrets_in_state`]), so a run
/// survives its own restart without touching the person's Keychain.
#[cfg(feature = "probe")]
struct StateFileSecrets(PathBuf, std::sync::Mutex<()>);

#[cfg(feature = "probe")]
impl StateFileSecrets {
    /// Every secret kept; none when the file is absent. A file that does
    /// not read is an error, so a write never silently drops the others.
    fn all(&self) -> Result<std::collections::BTreeMap<String, String>, String> {
        match std::fs::read(&self.0) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("the secrets file does not read: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Default::default()),
            Err(e) => Err(e.to_string()),
        }
    }

    fn keep(&self, all: &std::collections::BTreeMap<String, String>) -> Result<(), String> {
        use std::io::Write as _;
        use std::os::unix::fs::OpenOptionsExt as _;
        let text = serde_json::to_vec(all).map_err(|e| e.to_string())?;
        let tmp = self.0.with_extension("tmp");
        // A fresh file, owner-only: never one already there (a link, or wider modes).
        match std::fs::remove_file(&tmp) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.to_string()),
            _ => {}
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&tmp)
            .map_err(|e| e.to_string())?;
        file.write_all(&text).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, &self.0).map_err(|e| e.to_string())
    }
}

#[cfg(feature = "probe")]
impl SecretStore for StateFileSecrets {
    fn get(&self, account: &str) -> Option<String> {
        let _held = self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        self.all().ok()?.remove(account)
    }
    fn set(&self, account: &str, value: &str) -> Result<(), String> {
        let _held = self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut all = self.all()?;
        all.insert(account.to_owned(), value.to_owned());
        self.keep(&all)
    }
    fn delete(&self, account: &str) -> Result<(), String> {
        let _held = self.1.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut all = self.all()?;
        if all.remove(account).is_some() {
            self.keep(&all)?;
        }
        Ok(())
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex32(text: &str) -> Option<[u8; 32]> {
    if text.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(text.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

impl RemoteStore {
    pub(crate) fn new(secrets: &'static dyn SecretStore, dir: &Path) -> Self {
        Self { secrets, dir: dir.to_owned() }
    }

    fn path(&self) -> PathBuf {
        self.dir.join(FILE)
    }

    /// `remote.json` as it is on disk (empty when absent or unreadable).
    pub(crate) fn file(&self) -> RemoteFile {
        baaz_core::store::read_json(&self.path())
    }

    fn write(&self, file: &RemoteFile) -> Result<(), String> {
        std::fs::create_dir_all(&self.dir).map_err(|e| e.to_string())?;
        let bytes = serde_json::to_vec_pretty(file).map_err(|e| e.to_string())?;
        baaz_core::store::write_atomic(&self.path(), &bytes).map_err(|e| format!("cannot save {FILE}: {e}"))
    }

    fn edit(&self, change: impl FnOnce(&mut RemoteFile)) -> Result<RemoteFile, String> {
        let mut file = self.file();
        change(&mut file);
        self.write(&file)?;
        Ok(file)
    }

    /// The Mac's identity, made and kept on first use.
    pub(crate) fn identity(&self) -> Result<Identity, String> {
        if let Some(seed) = self.secrets.get(IDENTITY).as_deref().and_then(unhex32) {
            return Ok(Identity::from_seed(seed));
        }
        let identity = Identity::generate();
        self.secrets.set(IDENTITY, &hex(&identity.seed()))?;
        Ok(identity)
    }

    /// The relay's enrollment secret, if the person gave one.
    pub(crate) fn enroll(&self) -> Option<String> {
        self.secrets.get(ENROLL).filter(|s| !s.is_empty())
    }

    /// Keeps the relay's address and (when given) its enrollment secret.
    pub(crate) fn set_relay(&self, url: Option<String>, enroll: Option<&str>) -> Result<(), String> {
        if let Some(enroll) = enroll {
            if enroll.is_empty() {
                self.secrets.delete(ENROLL)?;
            } else {
                self.secrets.set(ENROLL, enroll)?;
            }
        }
        self.edit(|f| f.relay_url = url).map(|_| ())
    }

    /// Keeps the phone app's address.
    pub(crate) fn set_app_url(&self, url: Option<String>) -> Result<(), String> {
        self.edit(|f| f.app_url = url).map(|_| ())
    }

    /// Keeps a finished pairing: its key in the secret store first, then its entry.
    pub(crate) fn add_pair(&self, side: &MacSide, now: u64) -> Result<(), String> {
        let secret = PairSecret { k_pair: hex(&side.k_pair), push: None };
        self.secrets.set(&format!("pair:{}", side.pair_id), &serde_json::to_string(&secret).map_err(|e| e.to_string())?)?;
        let meta = PairMeta {
            pair_id: side.pair_id.clone(),
            device_name: side.device_name.clone(),
            paired_at: now,
            token_hash: token_hash(&bearer(&side.relay_token)),
            ..PairMeta::default()
        };
        self.edit(|f| {
            f.pairs.retain(|p| p.pair_id != meta.pair_id);
            f.pairs.push(meta);
        })
        .map(|_| ())
    }

    /// Phones a capture shows: entries only, no keys (probe builds).
    #[cfg(feature = "probe")]
    pub(crate) fn add_capture_pairs(&self, pairs: &[PairMeta]) -> Result<(), String> {
        self.edit(|f| {
            f.pairs.retain(|p| !pairs.iter().any(|q| q.pair_id == p.pair_id));
            f.pairs.extend(pairs.iter().cloned());
        })
        .map(|_| ())
    }

    /// Forgets a phone: its entry first (it stops being allowed), then its key.
    pub(crate) fn remove_pair(&self, pair_id: &str) -> Result<(), String> {
        self.edit(|f| f.pairs.retain(|p| p.pair_id != pair_id))?;
        self.secrets.delete(&format!("pair:{pair_id}"))
    }

    fn secret(&self, pair_id: &str) -> Option<PairSecret> {
        serde_json::from_str(&self.secrets.get(&format!("pair:{pair_id}"))?).ok()
    }

    /// K_pair of a phone that is still paired.
    pub(crate) fn pair_key(&self, pair_id: &str) -> Option<[u8; 32]> {
        if !self.file().pairs.iter().any(|p| p.pair_id == pair_id) {
            return None;
        }
        unhex32(&self.secret(pair_id)?.k_pair)
    }

    /// The phone's push subscription, if it sent one.
    pub(crate) fn push_sub(&self, pair_id: &str) -> Option<PushSub> {
        self.secret(pair_id)?.push
    }

    /// Keeps the phone's push subscription with its key.
    pub(crate) fn set_push_sub(&self, pair_id: &str, sub: PushSub) -> Result<(), String> {
        let mut secret = self.secret(pair_id).ok_or("not paired")?;
        secret.push = Some(sub);
        self.secrets.set(&format!("pair:{pair_id}"), &serde_json::to_string(&secret).map_err(|e| e.to_string())?)
    }

    /// Forgets the phone's push subscription (the push service said it is gone).
    pub(crate) fn drop_push_sub(&self, pair_id: &str) -> Result<(), String> {
        let mut secret = self.secret(pair_id).ok_or("not paired")?;
        if secret.push.take().is_none() {
            return Err("no subscription".into());
        }
        self.secrets.set(&format!("pair:{pair_id}"), &serde_json::to_string(&secret).map_err(|e| e.to_string())?)
    }

    /// Keeps the build hash a phone's hello named. A hello that names none
    /// (the phone had not worked it out in time) keeps the one kept.
    pub(crate) fn set_build(&self, pair_id: &str, build: &str) -> Result<(), String> {
        if build.is_empty() || self.file().pairs.iter().any(|p| p.pair_id == pair_id && p.build == build) {
            return Ok(());
        }
        self.edit(|f| f.pairs.iter_mut().filter(|p| p.pair_id == pair_id).for_each(|p| p.build = build.to_owned())).map(|_| ())
    }

    /// Answers the keep-awake offer, or flips the switch.
    pub(crate) fn set_keep_awake(&self, on: bool) -> Result<(), String> {
        self.edit(|f| f.keep_awake = Some(on)).map(|_| ())
    }

    /// Turns "hide details on the lock screen" on or off.
    pub(crate) fn set_hide_details(&self, on: bool) -> Result<(), String> {
        self.edit(|f| f.hide_details = on).map(|_| ())
    }

    /// Mutes or unmutes a phone's pushes.
    pub(crate) fn set_muted(&self, pair_id: &str, muted: bool) -> Result<(), String> {
        self.edit(|f| f.pairs.iter_mut().filter(|p| p.pair_id == pair_id).for_each(|p| p.muted = muted)).map(|_| ())
    }

    /// Takes frame `(epoch, ctr)` from a phone: refused when replayed, else
    /// the window and last-seen are written before the caller uses the frame.
    pub(crate) fn accept_frame(&self, pair_id: &str, epoch: u64, ctr: u64, now: u64) -> Result<(), FrameRefused> {
        let mut file = self.file();
        let pair = file.pairs.iter_mut().find(|p| p.pair_id == pair_id).ok_or(FrameRefused::Unknown)?;
        pair.window.accept(epoch, ctr, now).map_err(FrameRefused::Replayed)?;
        pair.last_seen = now;
        self.write(&file).map_err(|_| FrameRefused::Unsaved)
    }

    /// The next allow-list: every phone, at a version one higher than the last sent.
    pub(crate) fn next_allow(&self) -> Result<(u64, Vec<AllowEntry>), String> {
        let file = self.edit(|f| f.allow_version += 1)?;
        let entries = file.pairs.iter().map(|p| AllowEntry { pair_id: p.pair_id.clone(), token_hash: p.token_hash.clone() }).collect();
        Ok((file.allow_version, entries))
    }
}

/// Why a frame from a phone was not taken.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum FrameRefused {
    /// No such pairing (removed, or never).
    Unknown,
    Replayed(Replayed),
    /// The window could not be written; unwritten means unused.
    Unsaved,
}

#[cfg(test)]
#[path = "store_tests.rs"]
mod tests;

//! The sim's `--state <dir>`: who this Mac is and what it paired, kept in one
//! JSON file (never the Keychain), so two dirs are two Macs.

use std::path::{Path, PathBuf};

use baaz_remote::pairing::Identity;
use serde::{Deserialize, Serialize};

/// What a sim Mac keeps between runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimState {
    /// The Mac's name, shown on the phone.
    pub name: String,
    /// The Mac's identity seed, hex. A sim's state is test data: real
    /// Macs keep this in the Keychain.
    pub identity: String,
    /// The last allow-list version sent to the relay.
    pub allow_version: u64,
}

/// The state file in `dir`.
pub fn path(dir: &Path) -> PathBuf {
    dir.join("sim-mac.json")
}

impl SimState {
    /// Read `dir`'s state, or a fresh one named `name` (written at once).
    pub fn load_or_create(dir: &Path, name: &str) -> std::io::Result<Self> {
        if let Ok(text) = std::fs::read_to_string(path(dir)) {
            if let Ok(mut state) = serde_json::from_str::<SimState>(&text) {
                if state.identity_seed().is_none() {
                    state.identity = hex(&Identity::generate().seed());
                    state.save(dir)?;
                }
                return Ok(state);
            }
        }
        let state = SimState { name: name.to_owned(), identity: hex(&Identity::generate().seed()), allow_version: 0 };
        state.save(dir)?;
        Ok(state)
    }

    fn identity_seed(&self) -> Option<[u8; 32]> {
        let bytes: Vec<u8> = (0..self.identity.len())
            .step_by(2)
            .map(|i| self.identity.get(i..i + 2).and_then(|b| u8::from_str_radix(b, 16).ok()))
            .collect::<Option<_>>()?;
        bytes.try_into().ok()
    }

    /// This Mac's identity.
    pub fn identity(&self) -> Identity {
        Identity::from_seed(self.identity_seed().unwrap_or_default())
    }

    /// Write the state to `dir`.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = path(dir).with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        std::fs::rename(tmp, path(dir))
    }
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

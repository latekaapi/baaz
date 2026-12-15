//! The sim's `--state <dir>`: who this Mac is and what it paired, kept in one
//! JSON file (never the Keychain), so two dirs are two Macs.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a sim Mac keeps between runs.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SimState {
    /// The Mac's name, shown on the phone.
    pub name: String,
}

/// The state file in `dir`.
pub fn path(dir: &Path) -> PathBuf {
    dir.join("sim-mac.json")
}

impl SimState {
    /// Read `dir`'s state, or a fresh one named `name` (written at once).
    pub fn load_or_create(dir: &Path, name: &str) -> std::io::Result<Self> {
        if let Ok(text) = std::fs::read_to_string(path(dir)) {
            if let Ok(state) = serde_json::from_str(&text) {
                return Ok(state);
            }
        }
        let state = SimState { name: name.to_owned() };
        state.save(dir)?;
        Ok(state)
    }

    /// Write the state to `dir`.
    pub fn save(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        let tmp = path(dir).with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap_or_default())?;
        std::fs::rename(tmp, path(dir))
    }
}

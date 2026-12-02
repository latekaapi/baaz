//! Whose sign-ins a page uses (docs/90 12.7, owner 2 Dec): Browse's, one
//! Browse space's own, or the sessions'. Each is one Chromium profile, so
//! cookies, site storage, cache and saved passwords never cross.
//!
//! On disk a profile is a folder directly in `Browser/Chromium`, beside the
//! engine's own `Default` (Browse's). Chromium opens a profile from disk only
//! there: in a folder deeper down it makes an in-memory one instead, which
//! loses every sign-in at quit.
//!
//! The sessions' folder carries a number, and clearing their sign-ins moves
//! on to the next one ([`renew_sessions`]): Chromium keeps a profile open for
//! the whole run, so its folder cannot be emptied under it. The folder left
//! behind is deleted then, and again at the next launch, before Chromium
//! starts ([`sweep_sessions`]).

use std::path::{Path, PathBuf};

/// What the sessions' profile folder is called, before its number.
const SESSIONS: &str = "Agents-";

/// Whose sign-ins a page uses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignIns {
    /// Browse's: the person's tabs, and the browser chats working in them.
    Browse,
    /// A Browse space that keeps its own (its id).
    Space(String),
    /// The sessions': one for every session, apart from Browse.
    Sessions,
}

impl SignIns {
    /// The profile's folder under `root` ([`root`]); `None` is the engine's
    /// own profile.
    pub fn folder(&self, root: &Path) -> Option<String> {
        match self {
            SignIns::Browse => None,
            SignIns::Space(id) => Some(format!("Space-{}", id.replace(['/', '\\', '.'], "_"))),
            SignIns::Sessions => Some(sessions_folder(root)),
        }
    }
}

/// `Browser/Chromium`: the engine's profiles, inside Baaz's own state folder.
pub fn root() -> PathBuf {
    crate::store::support_dir().join("Browser").join("Chromium")
}

/// The sessions' numbered folders under `root`, oldest first.
fn numbered(root: &Path) -> Vec<(u64, PathBuf)> {
    let mut found: Vec<(u64, PathBuf)> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| Some((entry.file_name().to_str()?.strip_prefix(SESSIONS)?.parse().ok()?, entry.path())))
        .collect();
    found.sort();
    found
}

/// The sessions' profile folder now: the newest, or the first one to make.
pub fn sessions_folder(root: &Path) -> String {
    format!("{SESSIONS}{}", numbered(root).last().map_or(1, |(n, _)| *n))
}

/// Start the sessions on an empty profile: the folder they used until now,
/// for the caller to let go of and delete.
pub fn renew_sessions(root: &Path) -> std::io::Result<String> {
    let old = sessions_folder(root);
    let next = numbered(root).last().map_or(1, |(n, _)| *n) + 1;
    std::fs::create_dir_all(root.join(format!("{SESSIONS}{next}")))?;
    Ok(old)
}

/// Delete every sessions' folder but the newest: what clearing left behind.
pub fn sweep_sessions(root: &Path) {
    let mut found = numbered(root);
    found.pop();
    for (_, path) in found {
        let _ = std::fs::remove_dir_all(path);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-signins-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Every folder is one plain name directly under the root: Chromium keeps
    /// a profile on disk only there.
    #[test]
    fn each_profile_is_its_own_folder_directly_under_the_root() {
        let root = temp("folders");
        assert_eq!(SignIns::Browse.folder(&root), None, "Browse uses the engine's own");
        let sessions = SignIns::Sessions.folder(&root).unwrap();
        let space = SignIns::Space("space-3".into()).folder(&root).unwrap();
        let odd = SignIns::Space("../x".into()).folder(&root).unwrap();
        for name in [&sessions, &space, &odd] {
            assert_eq!(Path::new(name).components().count(), 1, "{name}");
            assert!(!name.starts_with('.') && name != "Default", "{name}");
        }
        assert_ne!(sessions, space);
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Clearing moves the sessions to an empty folder; the old one goes, a
    /// space's and Browse's stay, and the next launch finds the new one.
    #[test]
    fn clearing_moves_on_and_the_sweep_takes_only_what_was_left() {
        let root = temp("renew");
        let first = sessions_folder(&root);
        for name in [first.as_str(), "Space-work", "Default", "Agents-notes"] {
            std::fs::create_dir_all(root.join(name)).unwrap();
            std::fs::write(root.join(name).join("Cookies"), b"x").unwrap();
        }
        assert_eq!(renew_sessions(&root).unwrap(), first);
        let second = sessions_folder(&root);
        assert_ne!(second, first);
        assert!(!root.join(&second).join("Cookies").exists(), "empty");
        sweep_sessions(&root);
        assert!(!root.join(&first).exists(), "the old sign-ins are gone");
        for kept in [second.as_str(), "Space-work", "Default", "Agents-notes"] {
            assert!(root.join(kept).exists(), "{kept} stays");
        }
        assert_eq!(sessions_folder(&root), second, "after the sweep the number is kept");
        let _ = std::fs::remove_dir_all(&root);
    }
}

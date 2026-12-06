//! Locate Muse using its provider declaration and the shared process search path.

#[cfg(test)]
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use crate::client::error::MuseError;

/// The binary this crate spawns.
pub const MUSE_BINARY: &str = "muse";

/// The environment variable that names the `muse` binary directly.
///
/// A file names the binary; a directory names the binary inside it. Either
/// way it must exist to count: a set-but-missing override is a miss, not a
/// fallthrough to `PATH`, so an explicit but wrong path never silently
/// resolves elsewhere.
pub const MUSE_BIN_ENV: &str = "MUSE_BIN";

/// Locate Muse for a client without host Settings.
pub fn resolve_muse_program() -> Option<PathBuf> {
    crate::registry::DESCRIPTOR.resolve(None, provider_runtime::env_path::cli_search()).map(|resolved| resolved.path)
}

/// What a spawn failure says when nothing was found: where it looked, and
/// the override that names the binary directly.
pub fn muse_not_found_message() -> String {
    format!(
        "{MUSE_BINARY} was not found on PATH or in ~/.local/bin, /opt/homebrew/bin, /usr/local/bin (set {MUSE_BIN_ENV} to its path)"
    )
}

pub use provider_runtime::env_path::child_path_value;

pub(crate) fn serve_program(program: &Path, dirs: &[PathBuf]) -> Result<PathBuf, MuseError> {
    provider_runtime::env_path::command_path(program, dirs).ok_or_else(|| {
        MuseError::Io(std::io::Error::new(std::io::ErrorKind::NotFound, muse_not_found_message()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locate(chosen: Option<&Path>, dirs: &[PathBuf], fallbacks: &[PathBuf]) -> Option<PathBuf> {
        provider_runtime::env_path::locate(MUSE_BINARY, chosen.map(|p| (p, provider_runtime::env_path::Found::PathYouSet)), dirs, fallbacks)
            .map(|resolved| resolved.path)
    }

    fn test_root(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!(
            "muse-client-resolve-{}-{}-{}",
            name,
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ))
    }

    fn seeded_binary(dir: &Path, name: &str) -> PathBuf {
        std::fs::create_dir_all(dir).expect("temp dir");
        let path = dir.join(name);
        std::fs::write(&path, "#!/bin/sh\nexit 0\n").expect("seed binary");
        path
    }

    #[test]
    fn the_env_override_names_the_binary_directly() {
        let root = test_root("env-file");
        let file = seeded_binary(&root, MUSE_BINARY);
        let (paths, fallbacks) = (Vec::new(), Vec::new());
        assert_eq!(locate(Some(&file), &paths, &fallbacks), Some(file));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_env_override_names_the_directory_holding_the_binary() {
        let root = test_root("env-dir");
        let expected = seeded_binary(&root, MUSE_BINARY);
        let (paths, fallbacks) = (Vec::new(), Vec::new());
        assert_eq!(locate(Some(&root), &paths, &fallbacks), Some(expected));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_set_but_missing_override_is_a_miss_not_a_fallthrough() {
        let path_dir = test_root("miss-path");
        seeded_binary(&path_dir, MUSE_BINARY);
        let missing = path_dir.join("no-such-dir");
        let fallbacks: Vec<PathBuf> = Vec::new();
        // `PATH` holds `muse`, but the explicit (wrong) override wins and
        // misses: it must not silently resolve elsewhere.
        assert_eq!(
            locate(
                Some(&missing),
                std::slice::from_ref(&path_dir),
                &fallbacks
            ),
            None
        );
        let _ = std::fs::remove_dir_all(&path_dir);
    }

    #[test]
    fn path_lookup_finds_the_binary() {
        let dir = test_root("path-hit");
        let expected = seeded_binary(&dir, MUSE_BINARY);
        let fallbacks: Vec<PathBuf> = Vec::new();
        assert_eq!(
            locate(None, std::slice::from_ref(&dir), &fallbacks),
            Some(expected)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dock_fallbacks_cover_an_empty_path() {
        let home = test_root("dock-home");
        let local_bin = home.join(".local/bin");
        let expected = seeded_binary(&local_bin, MUSE_BINARY);
        // No `PATH` entries at all, as from the Dock: the fallbacks still
        // find it.
        assert_eq!(
            locate(None, &[], &provider_runtime::env_path::fallback_dirs(&home)),
            Some(expected)
        );
        let _ = std::fs::remove_dir_all(&home);
    }

    #[test]
    fn nothing_found_is_none() {
        assert_eq!(locate(None, &[], &[]), None);
        assert_eq!(
            locate(Some(Path::new("/no/such/place")), &[], &[]),
            None
        );
    }

    #[test]
    fn child_path_keeps_current_path_first_then_program_dir_then_fallbacks() {
        let current = vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
        let program = PathBuf::from("/Users/a/.local/bin/muse");
        let fallbacks =
            vec![PathBuf::from("/Users/a/.local/bin"), PathBuf::from("/opt/homebrew/bin")];
        let value = child_path_value(&current, &program, &fallbacks);
        assert_eq!(
            value,
            OsString::from("/usr/bin:/bin:/Users/a/.local/bin:/opt/homebrew/bin")
        );
    }

    #[test]
    fn child_path_deduplicates() {
        let current = vec![PathBuf::from("/usr/bin"), PathBuf::from("/opt/homebrew/bin")];
        let program = PathBuf::from("/usr/bin/muse");
        let fallbacks = vec![PathBuf::from("/opt/homebrew/bin"), PathBuf::from("/usr/local/bin")];
        let value = child_path_value(&current, &program, &fallbacks);
        assert_eq!(value, OsString::from("/usr/bin:/opt/homebrew/bin:/usr/local/bin"));
    }

    #[test]
    fn child_path_bare_program_contributes_no_dir() {
        let current = vec![PathBuf::from("/usr/bin")];
        let value = child_path_value(&current, Path::new("muse"), &[PathBuf::from("/opt/homebrew/bin")]);
        assert_eq!(value, OsString::from("/usr/bin:/opt/homebrew/bin"));
    }

    #[test]
    fn spawn_resolution_finds_a_bare_name_on_path() {
        let dir = test_root("spawn-path");
        let expected = seeded_binary(&dir, MUSE_BINARY);
        let found =
            serve_program(Path::new(MUSE_BINARY), std::slice::from_ref(&dir))
                .expect("found on PATH");
        assert_eq!(found, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_resolution_accepts_an_existing_explicit_path() {
        let dir = test_root("spawn-abs");
        let expected = seeded_binary(&dir, MUSE_BINARY);
        let found = serve_program(&expected, &[]).expect("explicit path");
        assert_eq!(found, expected);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn spawn_resolution_errors_where_it_looked() {
        let err = serve_program(Path::new(MUSE_BINARY), &[]).expect_err("nothing found");
        let text = err.to_string();
        assert!(
            text.contains("muse was not found on PATH or in ~/.local/bin, /opt/homebrew/bin, /usr/local/bin (set MUSE_BIN to its path)"),
            "unexpected message: {text}"
        );
        let missing = PathBuf::from("/no/such/muse-binary");
        let err = serve_program(&missing, &[]).expect_err("explicit path missing");
        assert!(err.to_string().contains("set MUSE_BIN to its path"));
    }
}

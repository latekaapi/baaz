//! Every source file is part of its crate. A split once left
//! `checkpoints/tests.rs` with nothing naming it, and eleven tests stopped
//! running while the suite stayed green (F-242).

use std::path::{Path, PathBuf};

fn sources(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name != "target") {
                sources(&path, out);
            }
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            out.push(path);
        }
    }
}

/// Whether `text` declares `mod name;`, or names `file` in a `#[path]` or an
/// `include!`.
fn declares(text: &str, name: &str, file: &str) -> bool {
    text.lines().map(str::trim).any(|line| {
        let module = line.strip_suffix(';').and_then(|line| line.rsplit_once("mod ").map(|(before, module)| (before, module.trim())));
        module.is_some_and(|(before, module)| !before.contains("//") && module == name)
            || ((line.contains("path = \"") || line.contains("include!(\"")) && line.contains(&format!("{file}\"")))
    })
}

fn orphans_in(crates: &Path, files: &[(PathBuf, String)]) -> Vec<String> {
    files
        .iter()
        .filter(|(path, _)| path.components().any(|part| part.as_os_str() == "src") && path.parent().is_none_or(|dir| !dir.ends_with("bin")))
        .filter(|(path, _)| !["lib.rs", "main.rs", "mod.rs"].iter().any(|root| path.ends_with(root)))
        .filter(|(path, _)| {
            let (dir, name, file) = (path.parent().expect("a folder"), path.file_stem().unwrap_or_default().to_string_lossy(), path.file_name().unwrap_or_default().to_string_lossy());
            let parents = [dir.join("mod.rs"), dir.join("lib.rs"), dir.join("main.rs"), dir.with_extension("rs")];
            !files.iter().any(|(other, text)| (parents.contains(other) || text.contains(&format!("{file}\""))) && declares(text, &name, &file))
        })
        .map(|(path, _)| path.strip_prefix(crates).unwrap_or(path).display().to_string())
        .collect()
}

#[test]
fn the_ratchet_detects_a_planted_orphan() {
    let root = Path::new("crates");
    let mut files = vec![
        (root.join("sample/src/lib.rs"), "// mod sleeper;".to_owned()),
        (root.join("sample/src/sleeper.rs"), "pub fn task() {}".to_owned()),
    ];
    assert_eq!(orphans_in(root, &files), ["sample/src/sleeper.rs"]);
    files[0].1 = "mod sleeper;".to_owned();
    assert!(orphans_in(root, &files).is_empty());
}

#[test]
fn every_source_file_is_compiled() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates/");
    let mut files = Vec::new();
    sources(crates, &mut files);
    let files: Vec<(PathBuf, String)> = files.into_iter().map(|path| (path.clone(), std::fs::read_to_string(path).unwrap_or_default())).collect();
    let orphans = orphans_in(crates, &files);
    assert!(files.len() > 200, "found {} files", files.len());
    assert!(orphans.is_empty(), "no module names these, so nothing in them runs: {orphans:?}");
    assert!(declares("mod tests;", "tests", "tests.rs") && !declares("// mod tests;", "tests", "tests.rs"));
}

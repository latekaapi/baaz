//! Source readers for wiring ratchets and access to the capture entry table.
//! Each test binary compiles its own copy and uses only some of the helpers.
#![allow(dead_code)]

use std::path::{Path, PathBuf};

/// This crate's folder.
pub fn manifest() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// The repository's root, two folders above this crate.
pub fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("crates/").parent().expect("root/").to_path_buf()
}

/// `name` under `src/`; a module the core crates took over
/// is read where it lives now: `browser/x.rs` in `baaz-browser-core`,
/// anything else in `baaz-core`.
pub fn resolve(name: &str) -> PathBuf {
    let app = manifest().join("src").join(name);
    if app.exists() {
        return app;
    }
    match name.strip_prefix("browser/") {
        Some(rest) => manifest().join("../baaz-browser-core/src").join(rest),
        None => manifest().join("../baaz-core/src").join(name),
    }
}

/// The text of `name`, found by [`resolve`].
pub fn source(name: &str) -> String {
    let path = resolve(name);
    std::fs::read_to_string(&path).unwrap_or_else(|_| panic!("source reads: {}", path.display()))
}

/// A module's source as one text: `src/<name>.rs` and every file in
/// `src/<name>/` but its external tests, sorted, so a pin follows the code
/// wherever the module put it.
pub fn module_source(name: &str) -> String {
    let mut text = source(&format!("{name}.rs"));
    if let Ok(dir) = std::fs::read_dir(manifest().join("src").join(name)) {
        let mut files: Vec<_> = dir.flatten().map(|entry| entry.path()).filter(|path| path.extension().is_some_and(|ext| ext == "rs") && !path.ends_with("tests.rs")).collect();
        files.sort();
        for file in files {
            text.push('\n');
            text.push_str(&std::fs::read_to_string(&file).unwrap_or_else(|_| panic!("source reads: {}", file.display())));
        }
    }
    text
}

/// The browser's source files, omitting external unit tests. Read `mod.rs`
/// first, then the rest by name, so a pin follows the function it checks.
pub fn browser_source() -> String {
    let dir = manifest().join("src").join("browser");
    let mut names: Vec<_> = std::fs::read_dir(&dir)
        .expect("src/browser reads")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".rs") && name != "mod.rs" && name != "tests.rs")
        .chain(core_browser_files())
        .collect();
    names.sort();
    std::iter::once("mod.rs".to_owned()).chain(names).map(|name| source(&format!("browser/{name}"))).collect::<Vec<_>>().join("\n")
}

/// The browser module's files that live in `baaz-browser-core`, as paths from `src/browser/` (a name both crates use, like
/// `adblock.rs`, is read from each).
pub fn core_browser_files() -> Vec<String> {
    std::fs::read_dir(manifest().join("../baaz-browser-core/src"))
        .expect("baaz-browser-core/src reads")
        .flatten()
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".rs") && name != "lib.rs")
        .map(|name| format!("../../../baaz-browser-core/src/{name}"))
        .collect()
}

/// Load the capture adapter's entry table without running a capture.
pub fn probe_entries() -> &'static serde_json::Value {
    static ENTRIES: std::sync::OnceLock<serde_json::Value> = std::sync::OnceLock::new();
    ENTRIES.get_or_init(|| {
        let probe = workspace_root().join("scripts/uiprobe.py");
        let output = std::process::Command::new("python3")
            .args(["-B", "-c", r#"
import importlib.util, json, sys
spec = importlib.util.spec_from_file_location("uiprobe", sys.argv[1])
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)
print(json.dumps(module.ENTRIES))
"#])
            .arg(probe)
            .output()
            .expect("load the capture adapter");
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        serde_json::from_slice(&output.stdout).expect("capture entries are JSON")
    })
}

pub fn probe_steps(entry: &str) -> &str {
    let shot = probe_entries()[entry]["shot"].as_array().expect("entry has capture arguments");
    shot.windows(2)
        .find(|pair| pair[0] == "--steps")
        .and_then(|pair| pair[1].as_str())
        .unwrap_or_else(|| panic!("no steps for {entry}"))
}

/// The body of `fn name` inside `text`: from its declaration to the next
/// closing brace at the same 4-space impl indent.
pub fn fn_body<'a>(text: &'a str, name: &str) -> &'a str {
    let marker = format!("fn {name}(");
    let start = text.find(&marker).unwrap_or_else(|| panic!("{name} exists"));
    let rest = &text[start..];
    let end = rest.find("\n    }\n").unwrap_or_else(|| panic!("{name} ends"));
    &rest[..end]
}

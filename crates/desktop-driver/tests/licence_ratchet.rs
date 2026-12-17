//! Licence ratchet: `baaz-desktop` may link cua-driver (MIT) but never its
//! perception code, the ONNX runtime it loads, or an OmniParser model, whose
//! weights are AGPL. cua's own `cua-perception` crate declares MIT, so the
//! guard is by name, read from this workspace's `Cargo.lock`; a second check
//! reads every package's declared licence from `cargo metadata`.

use std::path::Path;
use std::process::Command;

/// Crate names that must never be in the driver's dependency tree.
const FORBIDDEN: &[&str] = &["cua-perception", "ort", "ort-sys", "omniparser"];

/// Name prefixes that must never be in it (`onnxruntime`, `ort-…`, `tract-onnx`…).
const FORBIDDEN_PREFIXES: &[&str] = &["onnx", "ort-", "tract-onnx", "cua-perception"];

/// The forbidden packages named in a `Cargo.lock`'s text, in lock order.
fn forbidden_in(lock: &str) -> Vec<String> {
    lock.lines()
        .filter_map(|line| line.strip_prefix("name = \"")?.strip_suffix('"'))
        .filter(|name| FORBIDDEN.contains(name) || FORBIDDEN_PREFIXES.iter().any(|p| name.starts_with(p)))
        .map(str::to_owned)
        .collect()
}

/// Packages whose declared licence is copyleft (GPL or AGPL; LGPL is allowed)
/// or missing, from `cargo metadata` JSON.
fn copyleft_in(metadata: &serde_json::Value) -> Vec<String> {
    let mut found = Vec::new();
    for package in metadata["packages"].as_array().into_iter().flatten() {
        let name = package["name"].as_str().unwrap_or("?");
        match package["license"].as_str() {
            Some(licence) => {
                let copyleft = licence
                    .split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))
                    .any(|term| term.starts_with("GPL") || term.starts_with("AGPL"));
                if copyleft {
                    found.push(format!("{name}: {licence}"));
                }
            }
            None if package["license_file"].is_string() => found.push(format!("{name}: licence file only, read it")),
            None => found.push(format!("{name}: no licence")),
        }
    }
    found
}

fn lock_text() -> String {
    let lock = Path::new(env!("CARGO_MANIFEST_DIR")).join("Cargo.lock");
    std::fs::read_to_string(&lock).expect("crates/desktop-driver/Cargo.lock")
}

#[test]
fn the_lock_has_no_perception_code() {
    let found = forbidden_in(&lock_text());
    assert!(found.is_empty(), "forbidden in crates/desktop-driver/Cargo.lock: {found:?}");
}

#[test]
fn no_package_declares_a_copyleft_or_missing_licence() {
    let out = Command::new(env!("CARGO"))
        .args(["metadata", "--format-version", "1", "--locked", "--filter-platform", "aarch64-apple-darwin"])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .expect("run cargo metadata");
    assert!(out.status.success(), "cargo metadata: {}", String::from_utf8_lossy(&out.stderr));
    let metadata: serde_json::Value = serde_json::from_slice(&out.stdout).expect("metadata JSON");
    let found = copyleft_in(&metadata);
    assert!(found.is_empty(), "copyleft or unlicensed packages: {found:?}");
}

/// The ratchet's own self-test: planted entries must be caught.
#[test]
fn the_ratchet_catches_planted_entries() {
    let planted = "version = 4\n\n[[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n\n\
                   [[package]]\nname = \"cua-perception\"\nversion = \"0.1.0\"\n\n\
                   [[package]]\nname = \"ort\"\nversion = \"2.0.0\"\n\n\
                   [[package]]\nname = \"onnxruntime-sys\"\nversion = \"0.0.14\"\n\n\
                   [[package]]\nname = \"sort\"\nversion = \"1.0.0\"\n";
    assert_eq!(forbidden_in(planted), ["cua-perception", "ort", "onnxruntime-sys"]);

    let metadata = serde_json::json!({"packages": [
        {"name": "fine", "license": "MIT OR Apache-2.0", "license_file": null},
        {"name": "lgpl-ok", "license": "LGPL-3.0", "license_file": null},
        {"name": "agpl", "license": "AGPL-3.0-only", "license_file": null},
        {"name": "gpl", "license": "MIT OR GPL-2.0", "license_file": null},
        {"name": "nothing", "license": null, "license_file": null},
    ]});
    assert_eq!(copyleft_in(&metadata), ["agpl: AGPL-3.0-only", "gpl: MIT OR GPL-2.0", "nothing: no licence"]);
}

/// The app bundle carries the driver and cua's MIT notice beside it, and a
/// release signs the driver as it signs the bridge; the notice names the
/// same cua revision the driver pins.
#[test]
fn the_bundle_ships_the_driver_with_its_notice_and_release_signs_it() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let read = |path: &str| std::fs::read_to_string(root.join(path)).unwrap_or_else(|err| panic!("{path}: {err}"));
    let bundle = read("../../scripts/bundle.sh");
    for line in [
        r#"cargo build --release --manifest-path "$ROOT/crates/desktop-driver/Cargo.toml" --target-dir "$ROOT/target" $LOCKED"#,
        r#"cp "$ROOT/target/release/baaz-desktop" "$CONTENTS/MacOS/baaz-desktop""#,
        r#"cp "$ROOT/crates/desktop-driver/THIRD_PARTY_NOTICES-cua.md" "$CONTENTS/Resources/THIRD_PARTY_NOTICES-cua.md""#,
    ] {
        assert!(bundle.lines().any(|have| have.trim() == line), "bundle.sh lacks: {line}");
    }
    // Built before the stage is filled, so the copy never finds a stale one.
    let built = bundle.find("crates/desktop-driver/Cargo.toml").expect("built");
    let copied = bundle.find("target/release/baaz-desktop").expect("copied");
    assert!(built < copied);
    let release = read("../../scripts/release.sh");
    assert!(release.lines().any(|line| line.trim() == r#"sign "$contents/MacOS/baaz-desktop""#), "release.sh signs the driver");
    let notice = read("THIRD_PARTY_NOTICES-cua.md");
    assert!(notice.contains("MIT License") && notice.contains("Copyright (c) 2025 Cua AI, Inc."), "the MIT text");
    let manifest = read("Cargo.toml");
    let rev = manifest.split("rev = \"").nth(1).and_then(|rest| rest.split('"').next()).expect("a pinned rev");
    assert!(manifest.matches(&format!("rev = \"{rev}\"")).count() >= 5, "one revision for every cua crate");
    assert!(notice.contains(rev), "the notice names revision {rev}");
}

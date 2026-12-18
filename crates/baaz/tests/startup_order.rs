//! Mapping Chromium (`aui_cef::preload`) swaps the process's malloc zone, so
//! no thread of Baaz's own may be allocating while it happens. The desktop
//! readiness check hashes the bundle on its own thread; started before the
//! preload, it crashed Baaz 8 s after launch on 18 Dec 2026.

#[test]
fn the_desktop_readiness_thread_starts_after_chromium_is_mapped() {
    let main = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/src/main.rs")).unwrap();
    let preload = main.find("aui_cef::preload()").expect("main.rs maps Chromium with aui_cef::preload()");
    let ready = main.find("\"baaz-desktop-ready\"").expect("main.rs starts the baaz-desktop-ready thread");
    assert!(ready > preload, "start the baaz-desktop-ready thread after aui_cef::preload()");
}

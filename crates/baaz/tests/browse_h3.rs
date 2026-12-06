//! The offline scripts for the Browse sidebar and its menu.

mod support;
use support::*;

/// The two probe entries run the sidebar and menu seed steps.
#[test]
fn probe_entries_cover_the_browse_sidebar_and_its_menu() {
    let sidebar = probe_steps("browse-sidebar");
    assert!(sidebar.contains("mode:browse;tab-new:https://example.com/;tab-new:https://rust-lang.org/;tab-pin:2"),
        "the fixture seeds person tabs, a pin and a task folder: {sidebar}");
    assert!(probe_steps("browse-tab-menu").split(';').any(|step| step == "tab-menu:2"));
}

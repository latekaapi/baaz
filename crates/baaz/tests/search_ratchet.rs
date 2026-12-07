//! docs/85 10.8: a palette keystroke never opens the search tables' file
//! (`transcript.db` since docs/87 18.8). The palette's
//! query (`refresh_search` in `search_palette.rs`) reads through the kept
//! connection (`search::with_reader`); no search path in the app opens the
//! file itself.

#[test]
fn the_palette_path_opens_no_connection() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let find = std::fs::read_to_string(root.join("search_palette.rs")).expect("search_palette.rs");
    assert_kept_reader(&find);
    for file in ["search_palette.rs", "app/find.rs", "session/events.rs"] {
        let text = std::fs::read_to_string(root.join(file)).expect("reads");
        assert!(!text.contains("search::open()"), "{file} opens the search file per call");
    }
}

fn assert_kept_reader(find: &str) {
    let start = find.find("fn refresh_search").expect("refresh_search");
    let body = &find[start..start + find[start..].find("\n    }\n").expect("its end")];
    assert!(body.contains("with_reader"), "the palette reads through the kept connection");
    for opener in ["Connection::open", "search::open(", "search::open_at("] {
        assert!(!body.contains(opener), "refresh_search calls {opener}");
    }
}

#[test]
#[should_panic(expected = "refresh_search calls Connection::open")]
fn the_ratchet_detects_a_planted_palette_connection() {
    assert_kept_reader("    fn refresh_search() {\n        with_reader();\n        Connection::open(path);\n    }\n");
}

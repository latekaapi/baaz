use super::*;

/// A-027: with its layer closed the meter is left to the pointer — a
/// hover opens the breakdown with no probe step — and only an open
/// layer pins it.
#[test]
fn the_meter_follows_the_pointer_unless_its_layer_is_open() {
    assert_eq!(meter_pin(false), None, "a pinned `false` turns off the library's hover");
    assert_eq!(meter_pin(true), Some(true));
}

/// The pill clears whatever stands on the composer. Seated on the
/// composer alone it covered the plan banner's words;
/// with nothing there it stays where docs/41 §2.9 has it.
#[test]
fn the_jump_pill_clears_the_stack_over_the_composer() {
    assert_eq!(jump_pill_lift(0.0), 8.0);
    assert_eq!(jump_pill_lift(44.0), 52.0);
}

/// Speed S4: a streamed refresh — the resumed pairing, the resumed
/// clock, the row offset and the card sites kept above the rebuilt
/// turn — leaves exactly what a whole-transcript refresh builds.
#[gpui::test]
fn a_streamed_refresh_matches_a_full_one(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    use super::super::events::bench_support::{capture_events, last_turn_lines, renamed_turn};
    let (mut folder, events) = capture_events("synthetic-stress-300.jsonl");
    let last_turn = last_turn_lines("synthetic-stress-300.jsonl", "t-stress-300");
    let vc = cx.add_empty_window();
    vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: "meta".to_owned(),
            workspace: "/tmp/streamed-refresh".to_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        let view = cx.new(|cx| crate::session::SessionView::new("synthetic-stress-300".to_owned(), host, window, cx));
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(events, cx));
            view.refresh_render_cache(cx);
            // Something sent with an attachment pairs with a user turn.
            let (turn_id, text) = match view.list.cached_turns.iter().find(|turn| matches!(&***turn, Turn::User { .. })).map(|t| &**t) {
                Some(Turn::User { id, text, .. }) => (id.clone(), text.clone()),
                _ => panic!("the capture has a user turn"),
            };
            view.runtime().as_mut(cx).attachments.sent_items.push(crate::sent::SentItem { turn_id, text, annotations: Some(Default::default()), ..Default::default() });
            view.refresh_render_full(None, crate::layout::Layout::get(cx).fold_finished_turns, cx);
            for n in 0..5 {
                for event in renamed_turn(&mut folder, &last_turn, 900 + n) {
                    view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(vec![event], cx));
                    view.refresh_render_cache(cx);
                }
            }
            let streamed = (
                view.list.rows.as_ref().clone(),
                view.list.row_counts.clone(),
                view.list.cached_pending_approval.clone(),
                view.list.sent_pairs.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                view.list.cached_full_output.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                view.list.card_sites.iter().map(|site| (site.turn_ix, site.turn_id.clone(), site.shells.clone())).collect::<Vec<_>>(),
                view.list.cached_turns.len(),
            );
            assert!(!streamed.3.is_empty(), "the sent item paired");
            view.refresh_render_full(None, crate::layout::Layout::get(cx).fold_finished_turns, cx);
            let full = (
                view.list.rows.as_ref().clone(),
                view.list.row_counts.clone(),
                view.list.cached_pending_approval.clone(),
                view.list.sent_pairs.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                view.list.cached_full_output.keys().cloned().collect::<std::collections::BTreeSet<_>>(),
                view.list.card_sites.iter().map(|site| (site.turn_ix, site.turn_id.clone(), site.shells.clone())).collect::<Vec<_>>(),
                view.list.cached_turns.len(),
            );
            assert_eq!(streamed, full);
        });
    });
}

/// an ACP recording (`fixtures/acp/permission.jsonl`) folds
/// through the registry — its provider's own `replay`, no adapter named
/// here — into the blocks the transcript draws, on a session of that
/// provider, and the view draws them.
#[cfg(feature = "probe")]
#[gpui::test]
fn an_acp_recording_renders_its_blocks(cx: &mut gpui::TestAppContext) {
    use aui_protocol::{ApprovalState, Block, ToolKind, ToolStatus};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/acp/permission.jsonl");
    let text = std::fs::read_to_string(&path).expect("the fixture reads");
    let (id, replay) = crate::providers::replay(&text).expect("a registered provider reads the recording");
    assert_eq!(id.as_str(), "acp", "the recording is ACP's own");
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: id.as_str().to_owned(),
            workspace: "/tmp/acp-recording".to_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        let view = cx.new(|cx| crate::session::SessionView::new("acp-recording".to_owned(), host, window, cx));
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.load_replay(replay, cx));
            view.refresh_render_cache(cx);
        });
        view
    });
    vc.update(|_, cx| {
        let view = view.read(cx);
        assert_eq!(view.rt(cx).session_id, "sess-permission", "the view follows the recording's session");
        let turns: Vec<&Turn> = view.list.cached_turns.iter().map(|turn| &**turn).collect();
        assert!(matches!(turns.first(), Some(Turn::User { text, .. }) if text == "Run the test suite."), "{turns:?}");
        let Some(Turn::Assistant { blocks, .. }) = turns.get(1) else { panic!("the agent's turn: {turns:?}") };
        assert!(matches!(&blocks[0], Block::Text { text, streaming: false } if text == "I'll run the tests."), "{blocks:?}");
        assert!(
            matches!(&blocks[1], Block::ToolCall { kind: ToolKind::Shell, status: ToolStatus::Success, target, .. } if target == "cargo test --workspace"),
            "{blocks:?}"
        );
        assert!(
            matches!(&blocks[2], Block::Approval { state: ApprovalState::AllowedOnce { exit_code: 0, .. }, choices, .. } if choices.len() == 3),
            "{blocks:?}"
        );
        assert!(matches!(&blocks[3], Block::Text { text, .. } if text == "All 42 tests pass."), "{blocks:?}");
        assert!(!view.list.rows.is_empty(), "the transcript has rows to draw");
    });
    vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(900.), gpui::px(800.)), |_, _| {
        view.clone().into_any_element()
    });
}

fn workspace() -> PathBuf {
    PathBuf::from("/Users/someone/Projects/baaz")
}

/// A-002: `~/` is the person's home, as a shell would read it — a folder,
/// a file and a `file:line` all expand before the workspace join.
#[test]
fn a_home_relative_link_expands_before_the_workspace_join() {
    let home = Path::new("/Users/someone");
    assert_eq!(
        resolve_link_path_from(&workspace(), "~/Projects/c91-wt", Some(home)),
        PathBuf::from("/Users/someone/Projects/c91-wt")
    );
    assert_eq!(
        resolve_link_path_from(&workspace(), "~/notes/plan.md", Some(home)),
        PathBuf::from("/Users/someone/notes/plan.md")
    );
    assert_eq!(
        resolve_link_path_from(&workspace(), "~/src/main.rs:42", Some(home)),
        PathBuf::from("/Users/someone/src/main.rs")
    );
    assert_eq!(
        resolve_link_path_from(&workspace(), "file://~/a%20b.txt", Some(home)),
        PathBuf::from("/Users/someone/a b.txt")
    );
    // No home known: the link is still not joined under the workspace as `~`.
    assert_eq!(
        resolve_link_path_from(&workspace(), "~/x", None),
        PathBuf::from("/Users/someone/Projects/baaz/~/x")
    );
}

#[test]
fn an_absolute_path_inside_the_workspace_is_used_as_is() {
    assert_eq!(
        resolve_link_path(&workspace(), "/Users/someone/Projects/baaz/assets"),
        PathBuf::from("/Users/someone/Projects/baaz/assets")
    );
}

#[test]
fn a_relative_path_joins_onto_the_workspace() {
    assert_eq!(
        resolve_link_path(&workspace(), "assets/logo.png"),
        PathBuf::from("/Users/someone/Projects/baaz/assets/logo.png")
    );
}

/// Item 4: an absolute path outside the workspace resolves as is — the
/// existence check at open time, not the workspace boundary, decides.
#[test]
fn an_absolute_path_outside_the_workspace_resolves_as_is() {
    assert_eq!(resolve_link_path(&workspace(), "/etc/passwd"), PathBuf::from("/etc/passwd"));
    assert_eq!(resolve_link_path(&workspace(), "/tmp/scratch/note.txt"), PathBuf::from("/tmp/scratch/note.txt"));
}

#[test]
fn dotdot_normalises_lexically_without_rejection() {
    assert_eq!(resolve_link_path(&workspace(), "../outside"), PathBuf::from("/Users/someone/Projects/outside"));
    assert_eq!(
        resolve_link_path(&workspace(), "assets/../../outside"),
        PathBuf::from("/Users/someone/Projects/outside")
    );
    assert_eq!(
        resolve_link_path(&workspace(), "assets/../src/main.rs"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
}

fn tool_block(kind: aui_protocol::ToolKind, status: aui_protocol::ToolStatus) -> Block {
    Block::ToolCall {
        id: "call-1".to_owned(),
        kind,
        verb: "Ran".to_owned(),
        target: "npm test".to_owned(),
        status,
        duration_ms: None,
        body: aui_protocol::ToolBody::Shell { output_lines: Vec::new(), exit_code: None, live: true },
        diff_stat: None,
    }
}

fn approval_block(state: aui_protocol::ApprovalState) -> Block {
    Block::Approval {
        id: "appr-1".to_owned(),
        tool: "Bash".to_owned(),
        command: "rm -rf /tmp/x".to_owned(),
        reason: "clean up".to_owned(),
        cwd: "/tmp".to_owned(),
        capabilities: Vec::new(),
        scope: aui_protocol::ApprovalScope::ThisCommand,
        body_kind: aui_protocol::ApprovalBodyKind::Command,
        state,
        rule: None,
        choices: Vec::new(),
        stages: Vec::new(),
        current_stage: None,
        badges: aui_protocol::ApprovalBadges::default(),
        feedback: None,
        resolved_by: None,
        changes: Vec::new(),
    }
}

#[test]
fn a_pending_approval_outranks_a_running_tool() {
    let blocks = vec![
        tool_block(aui_protocol::ToolKind::Shell, aui_protocol::ToolStatus::Running),
        approval_block(aui_protocol::ApprovalState::Pending),
    ];
    assert_eq!(SessionView::status_phase_for_blocks(&blocks).as_deref(), Some("Waiting for approval…"));
}

#[test]
fn a_running_tool_names_its_family() {
    let blocks = vec![tool_block(aui_protocol::ToolKind::Shell, aui_protocol::ToolStatus::Running)];
    assert_eq!(SessionView::status_phase_for_blocks(&blocks).as_deref(), Some("Running command…"));
    let done = vec![tool_block(aui_protocol::ToolKind::Shell, aui_protocol::ToolStatus::Success)];
    assert_eq!(SessionView::status_phase_for_blocks(&done), None);
}

#[test]
fn a_growing_trace_reads_as_thinking() {
    let blocks = vec![Block::Thinking {
        text: "hmm".to_owned(),
        elapsed_ms: 0,
        summary: None,
        state: aui_protocol::ThinkingState::Thinking,
    }];
    assert_eq!(SessionView::status_phase_for_blocks(&blocks).as_deref(), Some("Thinking…"));
    let settled = vec![Block::Text { text: "done".into(), streaming: false }];
    assert_eq!(SessionView::status_phase_for_blocks(&settled), None);
}

#[test]
fn a_trailing_line_number_is_not_part_of_the_path() {
    assert_eq!(
        resolve_link_path(&workspace(), "src/main.rs:12"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
    assert_eq!(
        resolve_link_path(&workspace(), "/Users/someone/Projects/baaz/src/main.rs:12"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
}

/// B9: `#L…` fragments, `:line` suffixes and `file://` all resolve to
/// the bare path — the viewer hint rides the event, never the path.
#[test]
fn link_suffixes_resolve_to_the_bare_path() {
    assert_eq!(
        resolve_link_path(&workspace(), "src/main.rs#L42"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
    assert_eq!(
        resolve_link_path(&workspace(), "src/main.rs#L10-L20"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
    assert_eq!(
        resolve_link_path(&workspace(), "file:///Users/someone/Projects/baaz/src/main.rs"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
    assert_eq!(
        resolve_link_path(&workspace(), "file:///Users/someone/Projects/baaz/src/main.rs#L42"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
    assert_eq!(
        resolve_link_path(&workspace(), "src/main.rs:42:3"),
        PathBuf::from("/Users/someone/Projects/baaz/src/main.rs")
    );
    // An agent screenshot's link: the URL's escapes decode, a bare path's do not.
    assert_eq!(
        resolve_link_path(&workspace(), "file:///Users/someone/Library/Application%20Support/baaz/agent-shots/shot-1.png"),
        PathBuf::from("/Users/someone/Library/Application Support/baaz/agent-shots/shot-1.png")
    );
    assert_eq!(resolve_link_path(&workspace(), "file:///a/b%2"), PathBuf::from("/a/b%2"));
    assert_eq!(resolve_link_path(&workspace(), "/a/100%20"), PathBuf::from("/a/100%20"));
}

/// B9: the line highlight each suffix form carries (end exclusive).
#[test]
fn link_suffixes_parse_to_line_ranges() {
    assert_eq!(parse_link_lines("src/main.rs#L42"), Some(42..43));
    assert_eq!(parse_link_lines("src/main.rs#L10-L20"), Some(10..21));
    assert_eq!(parse_link_lines("src/main.rs#L10-20"), Some(10..21));
    assert_eq!(parse_link_lines("src/main.rs:42"), Some(42..43));
    assert_eq!(parse_link_lines("src/main.rs:42:3"), Some(42..43));
    assert_eq!(parse_link_lines("file:///x/src/main.rs#L7"), Some(7..8));
    assert_eq!(parse_link_lines("src/main.rs"), None);
    assert_eq!(parse_link_lines("src/main.rs#L"), None);
    assert_eq!(parse_link_lines("src/main.rs#section"), None);
}

/// D6 follow-up (docs/43 §0): a selection in a tool's output quotes as
/// code — its text exactly, language "shell", the turn as its source —
/// and the span stays with the output's owner for the flash.
#[gpui::test]
fn a_selection_in_tool_output_quotes_as_shell_code(cx: &mut gpui::TestAppContext) {
    use aui::transcript::{MessageSelection, SelectionEndpoint, SelectionKey};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: "echo".to_owned(),
            workspace: std::env::temp_dir().to_string_lossy().into_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
    });
    let lines: Vec<String> = vec!["$ cargo test".into(), "\u{1b}[32mok\u{1b}[0m 12 passed".into(), "``` not a fence".into()];
    let text = aui::transcript::output_text(&lines, true);
    let source = crate::transcript::output_source(&text, "shell");
    let owner = crate::transcript::output_owner("t-1", "call-9");
    let start = text.find("ok 12").expect("stripped");
    let end = text.len();
    let span = MessageSelection::new(
        SelectionEndpoint { cell: SelectionKey::new("code0"), offset: start },
        SelectionEndpoint { cell: SelectionKey::new("code0"), offset: end },
    )
    .expect("a span");
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.quote.hold_span(owner.clone(), source.clone(), span.clone());
            view.step_quote(window, cx).expect("a held span quotes");
            let quote = view.rt(cx).attachments.quotes.first().cloned().expect("a quote");
            assert_eq!(quote.text, "ok 12 passed\n``` not a fence", "the output's own text, ANSI stripped, fence kept intact");
            assert_eq!(quote.source.as_deref(), Some("t-1"), "the source is the turn");
            assert_eq!(quote.code, Some(("shell".to_string(), 2)), "a shell code quote of two lines");
            assert_eq!(quote.span.as_ref().map(|(o, _)| o.as_str()), Some(owner.as_str()), "the flash goes to the output");
        })
    });
}

/// A fresh Muse session names no model before its first turn: its
/// catalog lists Muse's models as they are, with no row invented from
/// the provider id (the chip read "muse" with a checked "muse" row).
#[gpui::test]
fn a_fresh_muse_catalog_invents_no_provider_row(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: "muse".to_owned(),
            workspace: std::env::temp_dir().to_string_lossy().into_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
    });
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            let row = |id: &str, default: bool| provider::ModelSummary {
                id: id.to_owned(),
                label: id.to_owned(),
                is_default: default,
                ..Default::default()
            };
            view.runtime().clone().update(cx, |rt, cx| rt.apply_model_catalog(vec![row("spark", false), row("spark-contributor", true)], "meta", cx));
            let ids: Vec<&str> = view.rt(cx).picks.models.iter().map(|m| m.model_id.as_str()).collect();
            assert_eq!(ids, ["spark", "spark-contributor"], "no row for the provider id");
            assert_eq!(view.rt(cx).model_id(), "spark-contributor", "the chip reads the default model");
        })
    });
}

/// A Muse session's history can end on a turn that never finished (a run
/// cut off mid-turn). Reopening it must not read Working: Muse announces
/// its turns, so the view never infers one from the transcript.
#[gpui::test]
fn a_muse_history_turn_that_never_finished_is_not_working(cx: &mut gpui::TestAppContext) {
    use aui_protocol::{Delta, Turn, TurnMeta};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: "muse".to_owned(),
            workspace: std::env::temp_dir().to_string_lossy().into_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
    });
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            assert_eq!(view.rt(cx).provider_kind(), crate::providers::ProviderId::Muse);
            view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(
                vec![provider::ProviderEvent::Deltas {
                    session_id: Some("s-1".to_owned()),
                    deltas: vec![Delta::TurnStarted {
                        turn: Turn::Assistant {
                            id: "a-cut".to_owned(),
                            blocks: Vec::new(),
                            meta: TurnMeta::default(),
                            timestamp: None,
                        },
                    }],
                }],
                cx,
            ));
            assert!(!view.rt(cx).turn.busy(), "a history turn with no end is not work in progress");
            // A live start still is.
            view.runtime().clone().update(cx, |rt, cx| rt.fold_provider_events(
                vec![provider::ProviderEvent::TurnRunning { session_id: "s-1".into(), turn_id: "a-new".into() }],
                cx,
            ));
            assert!(view.rt(cx).turn.busy(), "the announced turn runs");
        })
    });
}

/// docs/43 §0: a sent quote's click scrolls back to its source and
/// flashes the span it was quoted from, once, fading; a quote whose
/// span is unknown (a reopened session) scrolls without a flash.
#[gpui::test]
fn a_sent_quote_flashes_its_source_span_once(cx: &mut gpui::TestAppContext) {
    use aui::transcript::{MessageSelection, SelectionEndpoint, SelectionKey};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: "echo".to_owned(),
            workspace: std::env::temp_dir().to_string_lossy().into_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
    });
    let span = MessageSelection::new(
        SelectionEndpoint { cell: SelectionKey::new("p0"), offset: 2 },
        SelectionEndpoint { cell: SelectionKey::new("p0"), offset: 9 },
    )
    .expect("a span");
    // Quoting keeps the span with the draft …
    vc.update(|window, cx| {
        view.update(cx, |view, cx| view.add_quote_with_span("the words".into(), Some("t-1".into()), None, Some(("t-1".into(), span.clone())), window, cx));
        assert_eq!(view.read(cx).rt(cx).attachments.quotes[0].span.as_ref().map(|(_, s)| s), Some(&span));
    });
    // … and a sent one is remembered by its source and words.
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).attachments.sent_quote_spans.insert(("t-1".into(), "the words".into()), ("t-1".into(), span.clone()));
        })
    });
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.scroll_to_quote("t-1", "the words\n", cx);
            let (turn, flashed, strength) = view.quote.quote_flash_now().expect("the source flashes");
            assert_eq!((turn.as_str(), &flashed), ("t-1", &span));
            assert!(strength > 0.5 && strength <= 1.0, "it starts near full tint: {strength}");
            view.quote.expire_flash_for_test();
            assert!(view.quote.quote_flash_now().is_none(), "once: it ends after the flash");
            view.scroll_to_quote("t-1", "other words", cx);
            assert!(view.quote.quote_flash_now().is_none(), "no span known, no flash");
        })
    });
}

/// lines from the right pane land as a code quote that
/// keeps its location, the chip's caption names the file and lines,
/// and the same lines from another file are a second quote.
#[gpui::test]
fn pane_lines_become_a_located_quote(cx: &mut gpui::TestAppContext) {
    use crate::session::{QuoteLocation, QuoteSide};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: "echo".to_owned(),
            workspace: std::env::temp_dir().to_string_lossy().into_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
    });
    let at = |path: &str| QuoteLocation { path: path.into(), first: 6, last: 8, side: QuoteSide::File };
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.add_quote("a\nb\nc".into(), None, Some(("rust".into(), 3)), Some(at("src/lib.rs")), None, window, cx);
            view.add_quote("a\nb\nc".into(), None, Some(("rust".into(), 3)), Some(at("src/lib.rs")), None, window, cx);
            view.add_quote("a\nb\nc".into(), None, Some(("rust".into(), 3)), Some(at("src/main.rs")), None, window, cx);
        });
        let quotes = view.read(cx).rt(cx).attachments.quotes.clone();
        assert_eq!(quotes.len(), 2, "the same lines from the same file add nothing");
        assert_eq!(quotes[0].location, Some(at("src/lib.rs")));
        assert_eq!(quotes[0].code, Some(("rust".into(), 3)));
        assert_eq!(quotes[0].source, None);
        let chip = aui::composer::ComposerQuote { id: "q".into(), text: "a".into(), code: Some(("rust".into(), 3)), location: quotes[0].location.as_ref().map(|l| l.label().into()), note: None };
        assert_eq!(chip.caption().as_deref(), Some("src/lib.rs:6–8 · 3 lines"));
    });
}

/// the quotes become the composer's drafts and the model's prompt the
/// way 7.1's do: the line comment with its location above the fence.
#[gpui::test]
fn sent_quotes_land_as_drafts_with_their_location(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let host = crate::session::SessionHost {
            provider_id: "echo".to_owned(),
            workspace: std::env::temp_dir().to_string_lossy().into_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-pr".to_owned(), host, window, cx))
    });
    let pr = crate::git_ops::pr_fixture("failing").expect("recorded");
    let check = crate::right_pr::check_quote(&pr.check_list[0]);
    let line = crate::right_pr::comment_quote(pr.comments.iter().find(|c| matches!(c.kind, crate::git_ops::CommentKind::Line { old_side: false, .. })).expect("line"));
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            for q in [check.clone(), line.clone()] {
                // Exactly what the root does with the pane's Quote event.
                view.add_quote(q.text, None, Some((q.lang, q.lines)), q.location, None, window, cx);
            }
        });
        let quotes = view.read(cx).rt(cx).attachments.quotes.clone();
        assert_eq!(quotes.len(), 2);
        assert_eq!((quotes[0].location.clone(), quotes[0].code.clone()), (None, Some(("text".into(), 2))));
        assert_eq!(quotes[1].location, line.location);
        let prompt = super::super::commands::quoted_prompt(&quotes, "Fix these.");
        assert!(prompt.contains("```text\nCheck `test` failed (FAILURE)"), "{prompt}");
        assert!(prompt.contains("A review comment on src/lib.rs, line 7:\n```text\nada commented:"), "{prompt}");
        assert!(prompt.ends_with("Fix these."));
    });
}

/// B9: a plain URL click emits an in-app open, never the system
/// browser; a ⌘-click (and a `mailto:` link) stays external.
#[gpui::test]
fn url_clicks_emit_open_url_with_cmd_staying_external(cx: &mut gpui::TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let root = std::env::temp_dir().join(format!("baaz-link-url-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("probe dir");
    let vc = cx.add_empty_window();
    let view = vc.update(|window, cx| {
        let overlays = cx.new(|_| crate::overlays::Overlays::default());
        let host = crate::session::SessionHost {
            provider_id: "echo".to_owned(),
            workspace: root.to_string_lossy().into_owned(),
            overlays: overlays.clone(),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
    });
    // The subscription outlives the clicks below; emitted events flush
    // when the update that raised them ends.
    let seen: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&seen);
    let _sub = vc.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &crate::session::SessionEvent, _| {
            if let crate::session::SessionEvent::OpenUrl { url, external } = event {
                record.borrow_mut().push((url.clone(), *external));
            }
        })
    });
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.handle_link(LinkTarget::Url("https://example.com/page".to_owned()), false, cx);
            view.handle_link(LinkTarget::Url("https://example.com/cmd".to_owned()), true, cx);
            view.handle_link(LinkTarget::Url("mailto:ada@example.com".to_owned()), false, cx);
        });
    });
    vc.update(|_, _| {
        assert_eq!(
            *seen.borrow(),
            vec![
                ("https://example.com/page".to_owned(), false),
                ("https://example.com/cmd".to_owned(), true),
                ("mailto:ada@example.com".to_owned(), true),
            ],
            "a plain click opens in-app; a ⌘-click and mailto: stay external"
        );
    });
    let _ = std::fs::remove_dir_all(&root);
}

/// B9: a plain path click emits a reveal with the resolved path and
/// its lines; a ⌘-click never emits (it keeps "open in default app").
#[gpui::test]
fn path_clicks_emit_reveal_with_lines(cx: &mut gpui::TestAppContext) {
    use std::cell::RefCell;
    use std::rc::Rc;
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let root = std::env::temp_dir().join(format!("baaz-link-path-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("src")).expect("probe dir");
    std::fs::write(root.join("src").join("main.rs"), "fn main() {}\n").expect("probe file");
    let vc = cx.add_empty_window();
    type Reveals = Vec<(PathBuf, Option<std::ops::Range<u32>>)>;
    let seen: Rc<RefCell<Reveals>> = Rc::new(RefCell::new(Vec::new()));
    let record = Rc::clone(&seen);
    let view = vc.update(|window, cx| {
        let overlays = cx.new(|_| crate::overlays::Overlays::default());
        let host = crate::session::SessionHost {
            provider_id: "echo".to_owned(),
            workspace: root.to_string_lossy().into_owned(),
            overlays: overlays.clone(),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx))
    });
    let _sub = vc.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &crate::session::SessionEvent, _| {
            if let crate::session::SessionEvent::RevealPath { abs, highlight } = event {
                record.borrow_mut().push((abs.clone(), highlight.clone()));
            }
        })
    });
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.handle_link(LinkTarget::Path("src/main.rs#L2".to_owned()), false, cx);
            view.handle_link(LinkTarget::Path("src/main.rs".to_owned()), true, cx);
        });
    });
    vc.update(|_, _| {
        assert_eq!(
            *seen.borrow(),
            vec![(root.join("src").join("main.rs"), Some(2..3))],
            "a plain click reveals with its lines; the ⌘-click emits nothing"
        );
    });
    let opened = OPENED_EXTERNALLY.with(|opened| opened.borrow().clone());
    assert_eq!(opened, vec![root.join("src/main.rs").canonicalize().unwrap()], "the ⌘-click opens in the default app");
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn external_open_checks_the_resolved_workspace_boundary() {
    let base = std::env::temp_dir().join(format!("transcript-open-boundary-{}", uuid::Uuid::new_v4()));
    let project = base.join("project");
    std::fs::create_dir_all(&project).unwrap();
    let outside = base.join("outside.command");
    std::fs::write(&outside, "").unwrap();
    let inside = project.join("document.txt");
    std::fs::write(&inside, "").unwrap();
    let link = project.join("link");
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    assert!(external_open_in_workspace(&project, &inside).is_some());
    assert!(external_open_in_workspace(&project, &outside).is_none());
    assert!(external_open_in_workspace(&project, &link).is_none());
    let alias = base.join("workspace-alias");
    std::os::unix::fs::symlink(&project, &alias).unwrap();
    assert_eq!(external_open_in_workspace(&alias, &alias.join("document.txt")), Some(inside.canonicalize().unwrap()));
    std::fs::remove_dir_all(base).unwrap();
}

/// Item 4: the existence check behind the open decision — a file inside
/// the workspace, a directory, and an absolute path outside it all
/// exist (so they open); only the missing path toasts.
#[test]
fn the_existence_check_covers_files_dirs_and_outside_paths() {
    let root = std::env::temp_dir().join(format!("baaz-link-resolve-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).expect("probe dir");
    std::fs::write(root.join("sub").join("note.txt"), "hi").expect("probe file");
    assert!(std::fs::metadata(resolve_link_path(&root, "sub/note.txt")).is_ok(), "inside file");
    assert!(std::fs::metadata(resolve_link_path(&root, "sub")).is_ok(), "inside dir");
    assert!(std::fs::metadata(resolve_link_path(&root, "/tmp")).is_ok(), "outside dir");
    assert!(std::fs::metadata(resolve_link_path(&root, "sub/gone.txt")).is_err(), "missing file");
    let _ = std::fs::remove_dir_all(&root);
}

#[gpui::test]
fn missing_linked_paths_toast_quietly(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let root = std::env::temp_dir().join(format!("baaz-link-probe-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(root.join("sub")).expect("probe dir");
    let vc = cx.add_empty_window();
    vc.update(|window, cx| {
        let overlays = cx.new(|_| crate::overlays::Overlays::default());
        let host = crate::session::SessionHost {
            provider_id: "echo".to_owned(),
            workspace: root.to_string_lossy().into_owned(),
            overlays: overlays.clone(),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        let view = cx.new(|cx| crate::session::SessionView::new("s-1".to_owned(), host, window, cx));
        let toasts = |cx: &gpui::App| overlays.read(cx).toasts.len();
        view.update(cx, |view, cx| view.reveal_workspace_path("sub/gone.txt", cx));
        view.update(cx, |view, cx| view.reveal_workspace_path("/tmp/definitely-not-here-xyz", cx));
        view.update(cx, |view, cx| view.reveal_workspace_path("sub/gone.txt:12", cx));
        assert_eq!(toasts(cx), 3, "missing paths toast instead of opening");
        // A-031: the toast names where Baaz looked, not the link text.
        let looked = crate::layout::tilde_path(&root.join("sub/gone.txt"));
        assert_eq!(overlays.read(cx).toasts[0].body.as_ref(), format!("No such file: {looked}"));
        assert_eq!(overlays.read(cx).toasts[2].body.as_ref(), format!("No such file: {looked}"));
        for toast in overlays.read(cx).toasts.iter() {
            assert_eq!(toast.title.as_ref(), "Link");
            assert!(
                toast.body.starts_with("No such file: "),
                "quiet missing-file toast, got: {}",
                toast.body
            );
        }
    });
    let _ = std::fs::remove_dir_all(&root);
}

#[test]
fn a_fresh_session_offers_every_provider_as_a_swap() {
    // No turns: every backend is a plain row — picking one swaps the
    // empty session. Ids stay the wire ids the pick handler parses
    // back; only the labels differ per menu state.
    for current in ProviderId::all() {
        let rows = crate::session::pickers::provider_picker_rows(SessionRuntime::provider_rows(current, false));
        assert_eq!(rows.len(), 3);
        for (row, id) in rows.iter().zip(ProviderId::all()) {
            assert_eq!(row.id.as_ref(), id.as_str());
            assert_eq!(row.label.as_ref(), id.label());
        }
    }
}

/// D4 (docs/41 §2.10): the provider picker is the providers only —
/// three rows, each its own name and mark, whether or not the session
/// has turns. Picking another one with turns is the hand-off (the
/// pick, not a row of its own).
#[test]
fn a_session_with_turns_still_lists_providers_only() {
    let rows = crate::session::pickers::provider_picker_rows(SessionRuntime::provider_rows(ProviderId::Muse, true));
    let ids: Vec<&str> = rows.iter().map(|row| row.id.as_ref()).collect();
    assert_eq!(ids, vec!["claude-code", "codex", "muse"], "the one provider order");
    for (row, id) in rows.iter().zip(ProviderId::all()) {
        assert_eq!(row.label.as_ref(), id.label());
    }
}

/// §8's transcript half, against the real render cache: fold the
/// destination's own turns, show the prefix, and read what the frame
/// would draw.
fn handoff_user(id: &str, text: &str) -> aui_protocol::Turn {
    aui_protocol::Turn::User {
        id: id.to_owned(),
        text: text.to_owned(),
        attachments: vec![],
        mentions: vec![],
        timestamp: None,
    }
}

fn handoff_reply(id: &str, text: &str) -> aui_protocol::Turn {
    aui_protocol::Turn::Assistant {
        id: id.to_owned(),
        blocks: vec![aui_protocol::Block::Text { text: text.to_owned(), streaming: false }],
        meta: Default::default(),
        timestamp: None,
    }
}

fn handoff_destination(
    vc: &mut gpui::VisualTestContext,
    session_id: &str,
    provider_id: &str,
) -> gpui::Entity<crate::session::SessionView> {
    vc.update(|window, cx| {
        let overlays = cx.new(|_| crate::overlays::Overlays::default());
        let host = crate::session::SessionHost {
            provider_id: provider_id.to_owned(),
            workspace: "/tmp/ws".to_owned(),
            overlays,
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| crate::session::SessionView::new(session_id.to_owned(), host, window, cx))
    })
}

fn handoff_origin(from: ProviderId) -> crate::handoff::HandoffOrigin {
    crate::handoff::HandoffOrigin {
        source_session: "src-1".to_owned(),
        from,
        from_model: String::new(),
    }
}

fn cached_ids(
    vc: &mut gpui::VisualTestContext,
    view: &gpui::Entity<crate::session::SessionView>,
) -> Vec<String> {
    vc.update(|_, cx| {
        view.read(cx).list.cached_turns.iter().map(|turn| turn.id().to_owned()).collect()
    })
}

fn cached_handoff_dividers(
    vc: &mut gpui::VisualTestContext,
    view: &gpui::Entity<crate::session::SessionView>,
) -> Vec<String> {
    vc.update(|_, cx| {
        view.read(cx)
            .list
            .cached_turns
            .iter()
            .flat_map(|turn| match &**turn {
                aui_protocol::Turn::Assistant { blocks, .. } => blocks.clone(),
                aui_protocol::Turn::User { .. } => vec![],
            })
            .filter_map(|block| match block {
                aui_protocol::Block::Marker { kind: aui_protocol::MarkerKind::HandOff { .. }, text } => {
                    Some(text)
                }
                _ => None,
            })
            .collect()
    })
}

#[gpui::test]
fn a_destination_view_draws_prefix_divider_then_own_turns(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "dest-1", "codex");
    let pack = "Continuing a session handed off from Claude Code. Context follows.";
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
            view.runtime().as_mut(cx).store.apply_deltas(vec![
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                    aui_protocol::Delta::TurnStarted {
                        turn: handoff_reply("a2", "Got it — ready to continue…"),
                    },
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u2", "Keep going") },
                ],
            );
        });
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                handoff_origin(ProviderId::ClaudeCode),
                vec![
                    handoff_user("u1", "Name three ferry routes"),
                    handoff_reply("a1", "Cormorant, Heron, Gull"),
                ],
                crate::handoff_snapshot::divider_text(
                    ProviderId::ClaudeCode,
                    ProviderId::Codex,
                    Some("gpt-5"),
                    Some(2),
                ),
                Some(pack.to_owned()),
                Some("Handed off from Claude Code: the goal".to_owned()),
                cx,
            ));
        });
    });
    assert_eq!(
        cached_ids(vc, &view),
        vec!["u1", "a1", "handoff-divider-dest-1", "u2"],
        "prefix…, one divider, own turns — no user bubble for the pack, \
             and no echo for the pack's one-sentence acknowledgement"
    );
    assert_eq!(
        cached_handoff_dividers(vc, &view),
        vec!["Continued in Codex from Claude Code · gpt-5 · 2 messages carried".to_owned()],
        "the divider says what crossed over"
    );
    // The pack stays in the provider history: the fold still holds it,
    // only the frame does not draw it.
    let folded: Vec<String> = vc.update(|_, cx| {
        view.read(cx)
            .rt(cx).session()
            .map(|s| s.turns.iter().map(|t| t.id().to_owned()).collect())
            .unwrap_or_default()
    });
    assert_eq!(folded, vec!["u-pack", "a2", "u2"]);
}

#[gpui::test]
fn a_replayed_destination_hides_the_pack_by_its_summary(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "dest-r", "codex");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
            view.runtime().as_mut(cx).store.apply_deltas(vec![
                    // A replay substitutes the summary for the whole pack.
                    aui_protocol::Delta::TurnStarted {
                        turn: handoff_user("u-pack", "Handed off from Muse: the goal"),
                    },
                    aui_protocol::Delta::TurnStarted {
                        turn: handoff_reply("a1", "Got it — ready to continue…"),
                    },
                ],
            );
        });
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                handoff_origin(ProviderId::Muse),
                vec![],
                crate::handoff_snapshot::fallback_text(ProviderId::Muse),
                Some("Continuing a session handed off from Muse. Context follows.".to_owned()),
                Some("Handed off from Muse: the goal".to_owned()),
                cx,
            ));
        });
    });
    // The pack bubble hides by its summary — and the acknowledgement
    // answering it hides too, so a replayed destination opens on the
    // divider alone until real turns arrive.
    assert_eq!(cached_ids(vc, &view), vec!["handoff-divider-dest-r"]);
    assert_eq!(
        cached_handoff_dividers(vc, &view),
        vec!["Continued from Muse — earlier turns are in the previous session".to_owned()]
    );
}

#[gpui::test]
fn a_real_first_prompt_is_never_hidden_as_a_pack(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "dest-k", "codex");
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
            view.runtime().as_mut(cx).store.apply_deltas(vec![aui_protocol::Delta::TurnStarted {
                    turn: handoff_user("u1", "A real first prompt"),
                }],
            );
        });
        view.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                handoff_origin(ProviderId::Muse),
                vec![],
                crate::handoff_snapshot::fallback_text(ProviderId::Muse),
                Some("Continuing a session handed off from Muse".to_owned()),
                Some("Handed off from Muse: x".to_owned()),
                cx,
            ));
        });
    });
    assert_eq!(cached_ids(vc, &view), vec!["handoff-divider-dest-k", "u1"]);
}

#[gpui::test]
fn a_two_hop_chain_shows_two_dividers_in_order(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    // B's transcript: A's turns, the A→B divider, B's own reply. C's
    // snapshot is exactly this, so C shows A, divider, B, divider, C.
    let vc = cx.add_empty_window();
    let view_b = handoff_destination(vc, "hop-b", "claude-code");
    vc.update(|_, cx| {
        view_b.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Claude, "m", "/tmp/ws");
            view.runtime().as_mut(cx).store.apply_deltas(vec![aui_protocol::Delta::TurnStarted {
                    turn: handoff_reply("ab", "Got it — ready to continue…"),
                }],
            );
        });
        view_b.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                handoff_origin(ProviderId::Muse),
                vec![
                    handoff_user("ua", "Plan Greyport"),
                    handoff_reply("aa", "Three ferry routes…"),
                ],
                crate::handoff_snapshot::divider_text(
                    ProviderId::Muse,
                    ProviderId::ClaudeCode,
                    None,
                    Some(2),
                ),
                Some("pack-a".to_owned()),
                Some("display-a".to_owned()),
                cx,
            ));
        });
    });
    let prefix_b: Vec<aui_protocol::Turn> = vc.update(|_, cx| {
        view_b.read(cx).list.cached_turns.iter().map(|turn| (**turn).clone()).collect()
    });
    let view_c = handoff_destination(vc, "hop-c", "codex");
    vc.update(|_, cx| {
        view_c.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
            view.runtime().as_mut(cx).store.apply_deltas(vec![aui_protocol::Delta::TurnStarted {
                    turn: handoff_reply("ac", "Got it — ready to continue…"),
                }],
            );
        });
        view_c.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.show_handoff_prefix(
                crate::handoff::HandoffOrigin {
                    source_session: "hop-b".to_owned(),
                    from: ProviderId::ClaudeCode,
                    from_model: String::new(),
                },
                prefix_b,
                crate::handoff_snapshot::divider_text(
                    ProviderId::ClaudeCode,
                    ProviderId::Codex,
                    Some("gpt-5"),
                    Some(1),
                ),
                Some("pack-b".to_owned()),
                Some("display-b".to_owned()),
                cx,
            ));
        });
    });
    assert_eq!(
        cached_ids(vc, &view_c),
        vec!["ua", "aa", "handoff-divider-hop-b", "ab", "handoff-divider-hop-c", "ac"]
    );
    let dividers = cached_handoff_dividers(vc, &view_c);
    assert_eq!(dividers.len(), 2, "one divider per hop");
    assert!(dividers[0].contains("in Claude Code from Muse"), "A→B first, got: {}", dividers[0]);
    assert!(dividers[1].contains("in Codex from Claude Code"), "B→C second, got: {}", dividers[1]);
}

/// A pack turn that ends failed reports its reason — and only its own
/// reply counts: the acknowledgement answering it, or a later turn
/// failing, is never the handoff's failure.
#[gpui::test]
fn a_pack_turn_that_fails_reports_its_reason(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "dest-f", "codex");
    let pack = "Continuing a session handed off from Claude Code. Context follows.";
    let display = "Handed off from Claude Code: the goal";
    let reason = "model `gpt-6-astra` does not exist or you lack access";
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
            // turn/started, then the pack's terminal failure.
            view.runtime().as_mut(cx).store.apply_deltas(vec![
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant {
                            id: "a-pack".to_owned(),
                            blocks: vec![],
                            meta: Default::default(),
                            timestamp: None,
                        },
                    },
                    aui_protocol::Delta::BlockAdded {
                        turn_id: "a-pack".to_owned(),
                        block: aui_protocol::Block::Error {
                            title: "Model error".to_owned(),
                            detail: reason.to_owned(),
                            retryable: false,
                        },
                    },
                ],
            );
        });
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), display.to_owned(), cx)));
    });
    assert_eq!(
        vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
        Some(reason.to_owned()),
        "the failed pack turn reports the turn's reason"
    );
    // Muse folds the short display form, not the full pack:
    // the same failure still reports.
    let view_display = handoff_destination(vc, "dest-fd", "muse");
    vc.update(|_, cx| {
        view_display.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Muse, "m", "/tmp/ws");
            view.runtime().as_mut(cx).store.apply_deltas(vec![
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", display) },
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant {
                            id: "a-pack".to_owned(),
                            blocks: vec![aui_protocol::Block::Error {
                                title: "Model error".to_owned(),
                                detail: reason.to_owned(),
                                retryable: false,
                            }],
                            meta: Default::default(),
                            timestamp: None,
                        },
                    },
                ],
            );
        });
        view_display.update(cx, |view, cx| {
            view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), display.to_owned(), cx))
        });
    });
    assert_eq!(
        vc.update(|_, cx| view_display.read(cx).rt(cx).pack_turn_failed_reason()),
        Some(reason.to_owned()),
        "the display form matches too"
    );
}

/// A pack turn the model acknowledged answers cleanly: no failure to
/// report, and a later turn failing stays that turn's business.
#[gpui::test]
fn an_answered_pack_turn_reports_no_failure(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "dest-ok", "codex");
    let pack = "Continuing a session handed off from Claude Code. Context follows.";
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex, "gpt-5", "/tmp/ws");
            view.runtime().as_mut(cx).store.apply_deltas(vec![
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                    aui_protocol::Delta::TurnStarted {
                        turn: handoff_reply("a-pack", "Got it — ready to continue…"),
                    },
                    // A later turn failing is not the handoff failing.
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u2", "Keep going") },
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant {
                            id: "a2".to_owned(),
                            blocks: vec![aui_protocol::Block::Error {
                                title: "Model error".to_owned(),
                                detail: "overloaded".to_owned(),
                                retryable: true,
                            }],
                            meta: Default::default(),
                            timestamp: None,
                        },
                    },
                ],
            );
        });
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), "display".to_owned(), cx)));
    });
    assert_eq!(
        vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
        None,
        "an answered pack turn reports nothing, whatever later turns do"
    );
}

/// An error card the pack reply answers past is a recoverable card
/// inside a successful reply, not a failed pack turn: only a reply
/// whose last word is the error counts.
#[gpui::test]
fn an_error_card_inside_a_completed_reply_reports_no_failure(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "dest-recoverable", "codex");
    let pack = "Continuing a session handed off from Claude Code. Context follows.";
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex,
                "gpt-5",
                "/tmp/ws",
            );
            view.runtime().as_mut(cx).store.apply_deltas(vec![
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant {
                            id: "a-pack".to_owned(),
                            blocks: vec![
                                aui_protocol::Block::Text {
                                    text: "Got it — picking up the ferry routes.".to_owned(),
                                    streaming: false,
                                },
                                aui_protocol::Block::Error {
                                    title: "Tool error".to_owned(),
                                    detail: "the shell helper stumbled, retrying".to_owned(),
                                    retryable: true,
                                },
                                aui_protocol::Block::Text {
                                    text: "Recovered — ready to continue.".to_owned(),
                                    streaming: false,
                                },
                            ],
                            meta: Default::default(),
                            timestamp: None,
                        },
                    },
                    aui_protocol::Delta::TurnFinished {
                        turn_id: "a-pack".to_owned(),
                        meta: Default::default(),
                    },
                ],
            );
        });
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), "display".to_owned(), cx)));
    });
    assert_eq!(
        vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
        None,
        "a reply that answers past its error card completed; it did not fail"
    );
}

/// A pack reply that ends on its error — even past partial answering
/// text — is a terminal failure: the turn never completed around it.
#[gpui::test]
fn a_pack_reply_ending_on_its_error_reports_its_reason(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "dest-terminal", "codex");
    let pack = "Continuing a session handed off from Claude Code. Context follows.";
    let reason = "model `gpt-6-astra` does not exist or you lack access";
    vc.update(|_, cx| {
        view.update(cx, |view, cx| {
            view.runtime().as_mut(cx).store.ensure_live(aui_protocol::Provider::Codex,
                "gpt-5",
                "/tmp/ws",
            );
            view.runtime().as_mut(cx).store.apply_deltas(vec![
                    aui_protocol::Delta::TurnStarted { turn: handoff_user("u-pack", pack) },
                    aui_protocol::Delta::TurnStarted {
                        turn: aui_protocol::Turn::Assistant {
                            id: "a-pack".to_owned(),
                            blocks: vec![
                                aui_protocol::Block::Text {
                                    text: "Starting on the ferry".to_owned(),
                                    streaming: false,
                                },
                                aui_protocol::Block::Error {
                                    title: "Model error".to_owned(),
                                    detail: reason.to_owned(),
                                    retryable: false,
                                },
                            ],
                            meta: Default::default(),
                            timestamp: None,
                        },
                    },
                    aui_protocol::Delta::TurnFinished {
                        turn_id: "a-pack".to_owned(),
                        meta: Default::default(),
                    },
                ],
            );
        });
        view.update(cx, |view, cx| view.runtime().clone().update(cx, |rt, cx| rt.note_handoff_pack(pack.to_owned(), "display".to_owned(), cx)));
    });
    assert_eq!(
        vc.update(|_, cx| view.read(cx).rt(cx).pack_turn_failed_reason()),
        Some(reason.to_owned()),
        "a reply ending on its error failed, even past partial text"
    );
}

/// B6: opening the `+` menu closes any overlay menu first, so the two
/// never stack. Without the close the old toggle left both open.
#[gpui::test]
fn opening_plus_closes_the_overlay_menu(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "plus-over-overlay", "codex");
    // A chip picker stands open, the way the mode chip leaves it.
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Mode, cx)));
    assert!(
        vc.update(|_, cx| view
            .read(cx)
            .overlays
            .read(cx)
            .menu()
            .is_some_and(|m| m.kind == MenuKind::Mode)),
        "the mode picker opened"
    );
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_plus_menu(cx)));
    let (plus, menu) =
        vc.update(|_, cx| (view.read(cx).plus_open(cx), view.read(cx).overlays.read(cx).menu().is_some_and(|m| m.kind != MenuKind::Plus)));
    assert!(plus, "the `+` menu opened");
    assert!(!menu, "opening `+` closed the overlay menu");
}

/// B6: opening a chip picker closes the `+` menu first, so the two
/// never stack. Without the close the picker opened over plus.
#[gpui::test]
fn opening_a_picker_closes_the_plus_menu(cx: &mut gpui::TestAppContext) {
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let vc = cx.add_empty_window();
    let view = handoff_destination(vc, "picker-over-plus", "codex");
    vc.update(|_, cx| view.update(cx, |view, cx| view.step_plus(cx))).expect("plus toggles");
    assert!(vc.update(|_, cx| view.read(cx).plus_open(cx)), "the `+` menu opened");
    vc.update(|_, cx| view.update(cx, |view, cx| view.toggle_picker(MenuKind::Mode, cx)));
    let (plus, mode) = vc.update(|_, cx| {
        let view = view.read(cx);
        (view.plus_open(cx), view.overlays.read(cx).menu().is_some_and(|m| m.kind == MenuKind::Mode))
    });
    assert!(!plus, "opening the picker closed the `+` menu");
    assert!(mode, "the picker still opened");
}

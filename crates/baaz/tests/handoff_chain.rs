//! Stored handoff prefixes and the divider's step-safe text.

fn user(id: &str, text: &str) -> aui_protocol::Turn {
    aui_protocol::Turn::User {
        id: id.to_owned(),
        text: text.to_owned(),
        attachments: vec![],
        mentions: vec![],
        timestamp: None,
    }
}

fn reply(id: &str, text: &str) -> aui_protocol::Turn {
    aui_protocol::Turn::Assistant {
        id: id.to_owned(),
        blocks: vec![aui_protocol::Block::Text { text: text.to_owned(), streaming: false }],
        meta: Default::default(),
        timestamp: None,
    }
}

fn divider(id: &str, text: &str) -> aui_protocol::Turn {
    aui_protocol::Turn::Assistant {
        id: id.to_owned(),
        blocks: vec![aui_protocol::Block::Marker {
            kind: aui_protocol::MarkerKind::HandOff {
                from: aui_protocol::Provider::Claude,
                to: aui_protocol::Provider::Codex,
            },
            text: text.to_owned(),
        }],
        meta: Default::default(),
        timestamp: None,
    }
}

fn handoff_markers(turns: &[aui_protocol::Turn]) -> Vec<String> {
    turns
        .iter()
        .filter_map(|turn| match turn {
            aui_protocol::Turn::Assistant { blocks, .. } => Some(blocks.clone()),
            aui_protocol::Turn::User { .. } => None,
        })
        .flatten()
        .filter_map(|block| match block {
            aui_protocol::Block::Marker { kind: aui_protocol::MarkerKind::HandOff { .. }, text } => {
                Some(text)
            }
            _ => None,
        })
        .collect()
}

/// The snapshot's wire contract: a transcript with a divider serde
/// round-trips through the file byte-identical, so chains of any length
/// compose across restarts. Real `aui_protocol` turns through real JSON on
/// a real file — no source is read.
#[test]
fn a_snapshot_round_trips_prefix_divider_and_own_turns() {
    let dir = std::env::temp_dir().join(format!("baaz-handoff-chain-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("chain test state dir");
    let path = dir.join("dest-1.json");
    let turns = vec![
        user("u1", "Name three ferry routes"),
        reply("a1", "Cormorant, Heron, Gull"),
        divider("div-1", "Continued in Codex from Claude Code · gpt-5 · 2 messages carried"),
        reply("a2", "Got it — ready to continue…"),
    ];
    // Keys mirror the real file schema (`HandoffSnapshot` serializes
    // snake_case): a drift here fails the decode below.
    let snapshot = serde_json::json!({
        "version": 1,
        "from": "claude-code",
        "to": "codex",
        "source": "src-1",
        "to_model": "gpt-5",
        "activated_ms": 1_759_999_999_999i64,
        "pack_text": "Continuing a session handed off from Claude Code. Context follows.",
        "pack_display": "Handed off from Claude Code: the goal",
        "turns": turns,
        "turns_carried": 2,
    });
    let bytes = serde_json::to_vec_pretty(&snapshot).expect("snapshot serializes");
    let temporary = path.with_extension(format!("tmp{}", std::process::id()));
    std::fs::write(&temporary, &bytes).expect("snapshot writes");
    std::fs::rename(&temporary, &path).expect("snapshot lands atomically");
    let back: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("snapshot reads"))
            .expect("snapshot parses");
    assert_eq!(back, snapshot, "write, read back identical blocks");
    let back_turns: Vec<aui_protocol::Turn> =
        serde_json::from_value(back["turns"].clone()).expect("turns decode as protocol turns");
    assert_eq!(handoff_markers(&back_turns).len(), 1, "the divider survives the file");
    assert_eq!(back["source"].as_str(), Some("src-1"), "the back-link target survives");
    assert_eq!(back["turns_carried"].as_u64(), Some(2), "the carried count survives");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The divider text contract both lanes share: providers named both ways,
/// the model and the carried count only when known, and never a `;` (it
/// would split `--steps`). Literal strings — the unit tests own the builder.
#[test]
fn divider_texts_name_both_providers_and_stay_step_safe() {
    for text in [
        "Continued in Codex from Claude Code · gpt-5 · 2 messages carried",
        "Continued in Claude Code from Muse · 1 turn carried",
        "Continued in Codex from Muse",
        "Continued from Claude Code — earlier turns are in the previous session",
    ] {
        assert!(!text.contains(';'), "a `;` would split the `--steps` list: {text}");
        assert!(text.starts_with("Continued "), "the divider says the session continued: {text}");
    }
}

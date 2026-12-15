//! The turn projection over real Claude Code recordings (spec §1.2): every
//! block kind the fixtures carry projects to its wire kind, tool output is a
//! ≤ 4 KB tail, and a turn over the 96 KiB frame cap loses its largest tool
//! outputs first.

use aui_protocol::{Block, ToolBody, ToolCall, ToolKind, ToolStatus, Turn, TurnMeta};
use baaz_remote::fold::fold_recording;
use baaz_remote::project::{project_turn, FRAME_CAP, OUTPUT_TAIL};
use baaz_remote::wire::{WireBlock, WireTurn};

fn fixture(name: &str) -> Vec<WireTurn> {
    let path = format!("{}/../../fixtures/claude-code/{name}", env!("CARGO_MANIFEST_DIR"));
    let text = std::fs::read_to_string(path).unwrap();
    let session = fold_recording("s", &text).unwrap_or_else(|| panic!("{name} folds"));
    session.turns.iter().map(project_turn).collect()
}

fn kinds(turns: &[WireTurn]) -> Vec<&'static str> {
    turns
        .iter()
        .flat_map(|t| &t.blocks)
        .map(|b| match b {
            WireBlock::Text { .. } => "text",
            WireBlock::Thinking { .. } => "thinking",
            WireBlock::Tool(_) => "tool",
            WireBlock::ToolGroup { .. } => "tool_group",
            WireBlock::Approval { .. } => "approval",
            WireBlock::Question { .. } => "question",
            WireBlock::Plan { .. } => "plan",
            WireBlock::Todo { .. } => "todo",
            WireBlock::Error { .. } => "error",
            WireBlock::Marker { .. } => "marker",
            WireBlock::FileChanges { .. } => "file_changes",
            WireBlock::Goal { .. } => "goal",
            WireBlock::Generic { .. } => "generic",
        })
        .collect()
}

#[test]
fn permission_projects_user_text_and_approval() {
    let turns = fixture("permission.jsonl");
    assert!(turns.iter().all(|t| !t.id.is_empty()), "every turn keeps its id");
    let k = kinds(&turns);
    assert!(k.contains(&"text"), "{k:?}");
    assert!(k.contains(&"approval") && k.contains(&"tool"), "{k:?}");
}

#[test]
fn edit_projects_tools_and_file_changes() {
    let turns = fixture("edit.jsonl");
    let k = kinds(&turns);
    assert!(k.contains(&"tool") || k.contains(&"tool_group"), "{k:?}");
    assert!(k.contains(&"file_changes"), "an edit turn lists its files: {k:?}");
}

#[test]
fn todo_projects_todo_items() {
    let turns = fixture("todo.jsonl");
    let todo = turns.iter().flat_map(|t| &t.blocks).find_map(|b| match b {
        WireBlock::Todo { items } => Some(items),
        _ => None,
    });
    assert!(todo.is_some_and(|items| !items.is_empty()), "{:?}", kinds(&turns));
}

#[test]
fn ask_user_question_projects_question_choices() {
    let turns = fixture("ask-user-question.jsonl");
    let q = turns.iter().flat_map(|t| &t.blocks).find_map(|b| match b {
        WireBlock::Question { choices, prompt, .. } => Some((choices.clone(), prompt.clone())),
        _ => None,
    });
    let (choices, prompt) = q.unwrap_or_else(|| panic!("{:?}", kinds(&turns)));
    assert!(choices.len() >= 2 && !prompt.is_empty());
}

fn shell(id: &str, bytes: usize) -> Block {
    Block::tool_call(ToolCall {
        id: id.into(),
        kind: ToolKind::Shell,
        verb: "Run".into(),
        target: "cargo test".into(),
        status: ToolStatus::Success,
        duration_ms: None,
        body: ToolBody::Shell { output_lines: vec!["x".repeat(bytes)], exit_code: Some(0), live: false },
        diff_stat: None,
    })
}

#[test]
fn tool_output_is_a_bounded_tail() {
    let turn = Turn::Assistant { id: "t".into(), blocks: vec![shell("a", 10_000)], meta: TurnMeta::default(), timestamp: None };
    let wire = project_turn(&turn);
    let WireBlock::Tool(tool) = &wire.blocks[0] else { panic!("{wire:?}") };
    assert!(tool.output_tail.len() <= OUTPUT_TAIL && tool.output_tail.len() > OUTPUT_TAIL / 2);
}

#[test]
fn oversized_turn_truncates_largest_outputs_first() {
    // 10 small outputs, one huge, 29 larger ones: cut to 4 KB tails the turn
    // is ~130 KB, so the cap must cut further — the larger ones, not the small.
    let mut blocks: Vec<Block> = (0..10).map(|i| shell(&format!("s{i}"), 1_000)).collect();
    blocks.push(shell("big", 200_000));
    blocks.extend((0..29).map(|i| shell(&format!("m{i}"), 9_000)));
    blocks.push(Block::text("the summary stays whole"));
    let turn = Turn::Assistant { id: "t".into(), blocks, meta: TurnMeta::default(), timestamp: None };
    let wire = project_turn(&turn);
    let size = serde_json::to_vec(&wire).unwrap().len();
    assert!(size <= FRAME_CAP, "{size} > {FRAME_CAP}");
    assert!(wire.truncated);
    assert!(matches!(wire.blocks.last(), Some(WireBlock::Text { text }) if text == "the summary stays whole"));
    let small = wire.blocks.iter().find_map(|b| match b {
        WireBlock::Tool(t) if t.output_tail.len() == 1_000 => Some(()),
        _ => None,
    });
    assert!(small.is_some(), "the small outputs survive while larger ones are cut");
}

#[test]
fn plan_projects_items_and_state() {
    let turns = fixture("synthetic-plan-approval.jsonl");
    let plan = turns.iter().flat_map(|t| &t.blocks).find_map(|b| match b {
        WireBlock::Plan { items, state, .. } => Some((items.len(), state.clone())),
        _ => None,
    });
    assert!(matches!(plan, Some((n, ref s)) if n > 0 && s == "proposed"), "{:?}", kinds(&turns));
    assert!(!turns.last().unwrap().finished, "a proposed plan keeps the turn open");
}

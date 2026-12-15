//! The turn projection over real Claude Code recordings (spec §1.2): every
//! block kind the fixtures carry projects to its wire kind, tool output is a
//! ≤ 4 KB tail, and a turn over the 96 KiB frame cap loses its largest tool
//! outputs first.

use aui_protocol::{ActivityState, Block, MarkerKind, Step, StepState, ThinkingState, ToolBody, ToolCall, ToolKind, ToolStatus, Turn, TurnMeta};
use baaz_remote::fold::fold_recording;
use baaz_remote::project::{project_turn, OUTPUT_TAIL, THINKING_CHARS, TURN_CAP};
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
    assert!(size <= TURN_CAP, "{size} > {TURN_CAP}");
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

fn assistant(blocks: Vec<Block>) -> Turn {
    Turn::Assistant { id: "t".into(), blocks, meta: TurnMeta::default(), timestamp: None }
}

#[test]
fn thinking_keeps_its_first_400_characters() {
    let long: String = "é".repeat(1000);
    let wire = project_turn(&assistant(vec![Block::Thinking { text: long, elapsed_ms: 0, summary: None, state: ThinkingState::Done }]));
    let WireBlock::Thinking { text } = &wire.blocks[0] else { panic!("{wire:?}") };
    assert_eq!(text.chars().count(), THINKING_CHARS);
}

#[test]
fn goal_error_marker_generic_and_activity_project() {
    let wire = project_turn(&assistant(vec![
        Block::Goal { objective: "Green".into(), status: "active".into(), percent_complete: None, current_work: None, next_work: None },
        Block::Error { title: "Failed".into(), detail: "exit 1".into(), retryable: false },
        Block::Marker { kind: MarkerKind::ContextCompacted, text: String::new() },
        Block::Generic { kind: "web_search".into(), status: "done".into(), text: "Searched".into() },
        Block::Activity {
            steps: vec![Step { verb: "Read".into(), target: "a.rs".into(), state: StepState::Done, result: Some("12 lines".into()) }],
            summary: "Read 1 file".into(),
            elapsed_ms: 0,
            state: ActivityState::Done,
        },
    ]));
    assert_eq!(kinds(std::slice::from_ref(&wire)), ["goal", "error", "marker", "generic", "tool_group"]);
    assert!(wire.failed, "an error block fails the turn");
    assert!(matches!(&wire.blocks[2], WireBlock::Marker { text } if text == "Context compacted"));
    assert!(matches!(&wire.blocks[4], WireBlock::ToolGroup { tools, .. } if tools[0].output_tail == "12 lines"));
}

#[test]
fn a_turn_too_big_without_cuttable_text_still_fits() {
    // Plans and todos have no output to cut: the largest are replaced by a card.
    let items: Vec<String> = (0..3000).map(|i| format!("step {i} of a very long plan that goes on")).collect();
    let blocks = (0..3).map(|i| Block::Plan { id: format!("p{i}"), items: items.clone(), sections: vec![], state: aui_protocol::PlanState::Accepted }).collect();
    let wire = project_turn(&assistant(blocks));
    assert!(serde_json::to_vec(&wire).unwrap().len() <= TURN_CAP);
    assert!(wire.truncated);
}

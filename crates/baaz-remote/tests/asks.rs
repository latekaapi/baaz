//! Asks come from the session's pending cards (spec §1.1): an approval offers
//! exactly the answers `ApprovalOption::of_choices` finds on its card, and a
//! settled card is no longer an ask.

use aui_protocol::Block;
use baaz_remote::asks::pending_asks;
use baaz_remote::fold::fold_recording;
use baaz_remote::wire::{Answer, AskKind, AskOption};

fn lines(name: &str) -> Vec<String> {
    let path = format!("{}/../../fixtures/claude-code/{name}", env!("CARGO_MANIFEST_DIR"));
    std::fs::read_to_string(path).unwrap().lines().map(str::to_owned).collect()
}

/// The recording up to and including its first `can_use_tool` request: the
/// moment the approval waits and nothing has answered it.
fn before_decide(lines: &[String]) -> String {
    let at = lines.iter().position(|l| l.contains("\"control_request\"") && l.contains("can_use_tool")).expect("an ask");
    lines[..=at].join("\n")
}

#[test]
fn permission_approval_is_an_ask_until_decided() {
    let all = lines("permission.jsonl");
    let waiting = fold_recording("s", &before_decide(&all)).unwrap();
    let asks = pending_asks(&waiting);
    assert_eq!(asks.len(), 1, "{asks:?}");
    let ask = &asks[0];
    assert_eq!(ask.kind, AskKind::Approval);
    assert!(!ask.headline.is_empty() && !ask.detail.is_empty());
    // Exactly what the card offers, through the one vocabulary.
    let card_choices = waiting
        .turns
        .iter()
        .flat_map(|t| t.blocks())
        .find_map(|b| match b {
            Block::Approval { id, choices, .. } if *id == ask.id => Some(choices.clone()),
            _ => None,
        })
        .expect("the ask names its card");
    let expected: Vec<AskOption> = provider::ApprovalOption::of_choices(&card_choices)
        .into_iter()
        .map(|o| AskOption { answer: o.answer.into(), choice: o.choice })
        .collect();
    assert_eq!(ask.options, expected);
    assert!(ask.options.iter().any(|o| o.answer == Answer::Once));
    assert!(ask.options.iter().any(|o| o.answer == Answer::Deny));

    let settled = fold_recording("s", &all.join("\n")).unwrap();
    assert_eq!(pending_asks(&settled), vec![], "a decided card is not an ask");
}

#[test]
fn open_question_and_plan_are_asks() {
    let question = fold_recording("s", &lines("ask-user-question.jsonl").join("\n")).unwrap();
    let asks = pending_asks(&question);
    assert!(matches!(asks.as_slice(), [a] if a.kind == AskKind::Question && a.choices.len() >= 2), "{asks:?}");
    let plan = fold_recording("s", &lines("synthetic-plan-approval.jsonl").join("\n")).unwrap();
    let asks = pending_asks(&plan);
    assert!(matches!(asks.as_slice(), [a] if a.kind == AskKind::Plan && !a.detail.is_empty()), "{asks:?}");
}

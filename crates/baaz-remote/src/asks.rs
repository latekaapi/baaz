//! What a session waits on the person for (spec §1.1 `Ask`), read from the
//! session's pending cards — what the view draws — never from a lane's
//! private maps.

use aui_protocol::{ApprovalState, Block, PlanState, Session};

use crate::project::DETAIL_CAP;
use crate::wire::{Ask, AskChoice, AskKind, AskOption};

/// The session's pending asks, oldest first: approvals still `Pending`,
/// questions with no answer, plans still `Proposed`. A card that is being
/// decided (`Approving`) or settled is not an ask.
pub fn pending_asks(session: &Session) -> Vec<Ask> {
    session.turns.iter().flat_map(|turn| turn.blocks()).filter_map(ask_of).collect()
}

/// The ask a block is, when it is one.
pub fn ask_of(block: &Block) -> Option<Ask> {
    match block {
        Block::Approval { id, tool, command, reason, state: ApprovalState::Pending, choices, .. } => Some(approval_ask(
            id,
            crate::project::approval_headline(tool, reason),
            command,
            provider::ApprovalOption::of_choices(choices),
        )),
        Block::Question { id, header, prompt, options, multi, answer: None, .. } => Some(Ask {
            id: id.clone(),
            kind: AskKind::Question,
            headline: if header.trim().is_empty() { "Question".into() } else { header.clone() },
            detail: crate::project::head(prompt, DETAIL_CAP),
            options: Vec::new(),
            choices: options.iter().map(|o| AskChoice { label: o.label.clone() }).collect(),
            multi: *multi,
        }),
        Block::Plan { id, items, state: PlanState::Proposed, .. } => Some(Ask {
            id: id.clone(),
            kind: AskKind::Plan,
            headline: "Plan".into(),
            detail: crate::project::head(&items.join("\n"), DETAIL_CAP),
            options: Vec::new(),
            choices: Vec::new(),
            multi: false,
        }),
        _ => None,
    }
}

/// An approval ask: a transcript card's, or one a provider raised beside
/// the transcript (drawn on the Mac's approvals surface).
pub fn approval_ask(id: &str, headline: String, detail: &str, options: Vec<provider::ApprovalOption>) -> Ask {
    Ask {
        id: id.to_owned(),
        kind: AskKind::Approval,
        headline,
        detail: crate::project::head(detail, DETAIL_CAP),
        options: options.into_iter().map(|option| AskOption { answer: option.answer.into(), choice: option.choice }).collect(),
        choices: Vec::new(),
        multi: false,
    }
}

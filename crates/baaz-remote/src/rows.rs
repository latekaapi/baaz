//! Session rows for the phone's list (spec §1.1 `Row`).

use baaz_core::sidebar::{NeedKind, SessionEntry, SessionState};

use crate::wire::{Ask, AskKind, Need, Row, RowState};

/// Whether the phone may see a row: not hidden, archived or a throwaway side
/// session — the rows a person can see in the window.
///
/// [`SessionEntry::shown`], the rule the window's own counts follow.
pub fn shown(entry: &SessionEntry) -> bool {
    entry.shown()
}

/// The wire row for a sidebar row, or `None` when the phone must never see it.
///
/// State and need follow the sidebar's one rule
/// ([`SessionEntry::session_state`]); a pending plan is told by the
/// session's asks, which the row does not carry: see [`with_asks`].
pub fn project_row(entry: &SessionEntry) -> Option<Row> {
    if !shown(entry) {
        return None;
    }
    Some(row_of(entry))
}

/// The wire row for a row the person can browse for: archived ones too, but
/// never a hidden or throwaway side session.
pub fn browse_row(entry: &SessionEntry) -> Option<Row> {
    if entry.hidden || entry.side_marker {
        return None;
    }
    Some(row_of(entry))
}

fn row_of(entry: &SessionEntry) -> Row {
    let (state, need) = match entry.session_state() {
        SessionState::Working => (RowState::Working, None),
        SessionState::NeedsYou(NeedKind::Approval) => (RowState::NeedsYou, Some(Need::Approval)),
        SessionState::NeedsYou(NeedKind::Question) => (RowState::NeedsYou, Some(Need::Question)),
        SessionState::DoneUnread => (RowState::DoneUnread, None),
        SessionState::Failed => (RowState::Failed, None),
        SessionState::Idle => (RowState::Idle, None),
    };
    Row {
        id: entry.id.clone(),
        title: entry.label.trim().to_owned(),
        project_id: entry.project.clone(),
        provider: serde_json::to_value(entry.provider).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default(),
        state,
        need,
        last_ask: entry.last_ask.clone(),
        updated: u64::try_from(entry.updated.timestamp_millis()).unwrap_or_default(),
        pinned: entry.pinned,
        archived: entry.archived,
        branch: entry.branch.clone().filter(|b| !b.is_empty()),
        turns: entry.turns,
        readable: true,
        unread: entry.unread,
    }
}

/// A row whose session has `asks` pending: a plan waiting on the person makes
/// the row *needs you* with `need: plan` when nothing else already does
/// (the sidebar's state has no plan kind).
pub fn with_asks(mut row: Row, asks: &[Ask]) -> Row {
    if row.state != RowState::NeedsYou && asks.iter().any(|a| a.kind == AskKind::Plan) {
        row.state = RowState::NeedsYou;
        row.need = Some(Need::Plan);
    }
    row
}

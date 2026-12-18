//! The sidebar column as its own view: what it draws, what it owns, and
//! what it asks the root for.
//!
//! [`SidebarPane`] owns the column's own state — the virtual list's scroll
//! position, what the pointer is over, the hover card's arm, the wheel's
//! accumulator, the one-shot reveal, the mode-switch fade, the Pinned
//! section's disclosure — and renders itself from three sources:
//!
//! - the [`SessionList`] model entity, which it subscribes to: a list
//!   change (a row born, a title landing, a pin) re-renders the column from
//!   the list's own event, with no root notify and no frame-time comparison;
//! - the layout global (grouping, sort, summary line, mode, collapse), which
//!   it observes;
//! - [`SidebarFacts`]: what only the root knows (the open session, the
//!   footer's account, the menus standing open, Browse mode's tabs), pushed
//!   by `Harness::compose_sidebar` without notifying the root. The pane
//!   re-renders when they differ from the last ones, never otherwise.
//!
//! It holds no handle to the root. What a person does in the column goes
//! out as a [`SidebarEvent`] the root maps (`Harness::on_sidebar_event`):
//! open, new, rename, pin, archive, project actions, mode switch and every
//! Browse action are the screen's own typed intents
//! ([`SidebarEvent::Intent`]).
//!
//! [`crate::sidebar`] next door is the pure half: rows in, a [`Grouping`] out.
//! The root's half — the facts, the intents' handlers, the hover card it
//! seats beside the column — is `app/sidebar_host.rs`.
//!
//! [`Grouping`]: aui::nav::Grouping

use std::collections::HashMap;
use std::rc::Rc;

use aui::nav::{
    SESSION_DETAIL_GAP, ensure_row_visible, flatten_sidebar, row_index_for_session, sidebar_list_state, GroupAction,
    SidebarRow,
};
use aui::screens::sidebar::{
    list_row_height, screen_item_count, sidebar_screen, Account, AccountStatus, BrowseIntent, BrowseMenu, BrowseMenuTarget, BrowseModel, Bylines,
    EditingState, GroupKey, Mode, NavItem, RowMenuOffers, SidebarIntent, SidebarModel, SortKey, ViewOptions,
};
use aui_icons::IconName;
use aui_tokens::AgentState;
use gpui::{
    div, prelude::*, px, Bounds, Context, Entity, EventEmitter, ListOffset, ListState, Pixels, Render, SharedString,
    Subscription, Task, Window,
};
use gpui_kit::base::input::TextareaState;

use crate::session_list::{ListFacts, SessionList, SessionListEvent};
use crate::sidebar::{Grouping, SessionEntry};
use crate::tier::Tier;
use crate::layout::LayoutGlobal as _;

/// How long the sidebar's new rows take to arrive after a mode switch.
pub(crate) const MODE_FADE: std::time::Duration = std::time::Duration::from_millis(80);

/// What only the root knows and the column draws, pushed by
/// `Harness::compose_sidebar` on every root render. The pane re-renders when
/// these differ from the last ones it drew, and only then: a root notify
/// that changed none of them leaves the cached column alone.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SidebarFacts {
    /// The open session, the awaited click, the drafts and the running
    /// tasks — what the list's visible rows are keyed on.
    pub(crate) list: ListFacts,
    /// The selected row: the chain head of the awaited click, else of the
    /// open session (one identity per chain, Y2a).
    pub(crate) selected: Option<String>,
    /// The current project: a rowless session's reveal falls back to its head.
    pub(crate) current_project: Option<String>,
    /// The footer and its menu (its usage cards only while it is open).
    pub(crate) account: Account,
    /// How many skills are on: the Skills row's count (D54).
    pub(crate) skills_on: usize,
    /// Whether the Skills row shows at all
    /// ([`crate::skills_page::skills_offered`]).
    pub(crate) skills_offered: bool,
    /// The Sessions caption's view menu stands open.
    pub(crate) view_menu_open: bool,
    /// The session whose row menu stands open (its `⋯`, or a right-click).
    pub(crate) row_menu: Option<String>,
    /// What that menu offers for the session.
    pub(crate) row_menu_offers: RowMenuOffers,
    /// Where a right-click opened it; `None` under the row's `⋯`.
    pub(crate) row_menu_at: Option<gpui::Point<Pixels>>,
    /// The open Browse right-click menu: its row stays lit.
    pub(crate) browse_menu: Option<BrowseMenu>,
    /// The session row being renamed in place.
    pub(crate) renaming: Option<String>,
    /// Browse mode's rows, in Browse only (its naming draft left empty: the
    /// field draws itself, so typing never re-renders the column).
    pub(crate) browse: Option<BrowseModel>,
    /// The minute the grouping's elapsed tags read against: its rollover
    /// regroups.
    pub(crate) minute: i64,
}

impl Default for SidebarFacts {
    /// Nothing known yet: the root pushes its facts before the pane's first
    /// render (the root composes the shell before its children draw).
    fn default() -> Self {
        Self {
            list: ListFacts::default(),
            selected: None,
            current_project: None,
            account: Account {
                name: SharedString::default(),
                email: SharedString::default(),
                plan: SharedString::default(),
                initial: SharedString::default(),
                status: AccountStatus::Checking,
                menu_open: false,
                usage: Vec::new(),
            },
            skills_on: 0,
            skills_offered: false,
            view_menu_open: false,
            row_menu: None,
            row_menu_offers: RowMenuOffers::default(),
            row_menu_at: None,
            browse_menu: None,
            renaming: None,
            browse: None,
            minute: 0,
        }
    }
}

/// What the column asks the root for.
#[derive(Clone, Debug)]
pub(crate) enum SidebarEvent {
    /// One of the screen's intents the root acts on: open, new, rename,
    /// pin, archive, project actions, menus, and every Browse action.
    Intent(SidebarIntent),
    /// The person scrolled the column: a group row's menu would mis-seat.
    Scrolled,
    /// The hover card opened or closed: the root seats it beside the column.
    DetailChanged,
    /// A scripted wheel sweep advanced one tick: the root's frame trace
    /// takes its row.
    SweepTick,
}

/// The hover card's state: which row armed it, since when, whether it is
/// past its delay, and the seat. The root draws the card beside the column
/// (`Harness::render_row_detail`); the pane owns the arm.
#[derive(Debug, Default)]
pub(crate) struct RowDetail {
    /// The sidebar row under the pointer, if any: the hover detail's owner.
    /// Written only by the rows' own hover reports
    /// ([`SidebarPane::note_row_hover`]); pane renders never touch it.
    pub(crate) hovered_row: Option<String>,
    /// When the current hover started: the detail opens past
    /// [`aui::nav::SESSION_DETAIL_DELAY`], so a pointer travelling past
    /// rows never flashes the card.
    pub(crate) hover_since: Option<std::time::Instant>,
    /// The hover card is past its delay and showing.
    pub(crate) shown: bool,
    /// Where the showing card seats: the hovered row's own window bounds,
    /// carried by the row's hover report and frozen so the card never chases
    /// the mouse. The seat itself hangs off [`Self::pane_bounds`].
    pub(crate) trigger: Option<Bounds<Pixels>>,
    /// The laid-out pane's window bounds, from its own prepaint: what the
    /// hover card's side seat hangs off (the pane's right edge plus the
    /// card gap).
    pub(crate) pane_bounds: Option<Bounds<Pixels>>,
    /// Capture aid (`row-detail:<id>`): pins the hover card open for one
    /// row, seated at that row's live bounds on every render — free, no
    /// pointer.
    pub(crate) forced: Option<String>,
    /// Hover-trace state (`BAAZ_HOVER_TRACE=1`, diagnosis only): the last
    /// card result the root drew, so the trace logs only on change.
    pub(crate) trace_last_shown: Option<bool>,
}

/// The sidebar column's view.
pub(crate) struct SidebarPane {
    /// The rows: subscribed, so a list change re-renders the column.
    list: Entity<SessionList>,
    /// The inline rename field (shared with the header's project rename).
    rename: Entity<TextareaState>,
    /// What the root last pushed ([`SidebarFacts`]).
    facts: SidebarFacts,
    /// The divider's width and whatever drag is in flight over it: the
    /// pane owns it, so a drag redraws the column (and the shell around it,
    /// an ancestor) without the root.
    pub(crate) resize: crate::resize::ResizeDrag,
    /// The sessions list's scroll state: the caller-owned `ListState` the
    /// virtualised sidebar lays out through. Kept in sync with the
    /// flattened rows on every render by [`Self::sync_list`]: `reset` after
    /// a regroup or filter change, `splice` after a local insert or remove,
    /// `remeasure_items` after a text-only height change — `item_count`
    /// always equals the flattened length.
    pub(crate) list_state: ListState,
    /// What the pointer is over, as the screen reports it: a session id, a
    /// Browse tab key, or a reserved chrome key. The row's trailing slot
    /// swaps to its actions on it.
    pub(crate) hovered: Option<String>,
    /// The project head the pointer is over: it shows its actions.
    hovered_group: Option<String>,
    /// Whether the Projects header shows its actions (hovered).
    hovered_projects_header: bool,
    /// Whether Browse's Today header shows its actions (hovered).
    hovered_today_header: bool,
    /// Whether the Pinned section is open.
    pinned_open: bool,
    /// The flattened rows the list state was last synced to: the pane
    /// re-flattens per render (an index walk, no summaries cloned) and
    /// splices the difference, so a regroup is the only sync that drops
    /// the offset.
    pub(crate) prev_rows: Vec<SidebarRow>,
    /// The grouping those rows were flattened from, behind its cached
    /// `Rc`: a new pointer with equal rows means text changed under stable
    /// rows, which is what asks for `remeasure_items`.
    prev_grouping: Option<Rc<Grouping>>,
    /// The regroup key the list was last reset for.
    prev_regroup: Option<SidebarRegroupKey>,
    /// The wheel's input side: what a scripted sweep pushes and the render
    /// drains, once per frame.
    wheel: SidebarWheelState,
    /// Whether the user has scrolled the sidebar since the reveal was last
    /// armed. A reveal never moves a user-scrolled list: a wheel sets this,
    /// arming clears it, and no reveal installs while it holds.
    pub(crate) user_scrolled: bool,
    /// The pending "ensure visible" row id (`scrollIntoView({ block:
    /// "nearest" })` semantics). Armed only by outside-the-sidebar
    /// activations — the palette, New session / `+`, fork, boot
    /// `--session`, the `open:` step ([`Self::set_reveal`]) — and consumed
    /// once the row reports visible. A sidebar click never arms it (the
    /// clicked row is under the cursor, hence visible), and neither does a
    /// list refresh, a regroup, a user scroll or a resize drag.
    pub(crate) reveal: Option<String>,
    /// An id [`Self::reveal`] named that has no row yet, and how many
    /// consecutive reveal attempts it has missed on (owner round 6, part C4
    /// review #1): a draft before its first send, a fork before
    /// `load_sessions`'s reply lands. Distinct from "nowhere to go" (a
    /// known session whose landing row genuinely cannot be found), which
    /// still gives up on the first miss — this one waits up to
    /// [`REVEAL_UNKNOWN_FRAMES`] attempts for the row to be born.
    pub(crate) reveal_unknown: Option<(String, u32)>,
    /// When the last mode switch happened: the new rows fade in over 80 ms
    /// from it (FF's swap arrival).
    mode_fade_since: Option<std::time::Instant>,
    /// A frame-paced wheel sweep in flight (`sidebar-scroll-sweep:` step):
    /// the in-process fallback for a real `CGEvent` gesture the
    /// environment cannot deliver. Advanced once per pane render.
    scroll_sweep: Option<crate::resize::ScrollSweep>,
    /// The hover card's arm and seat ([`RowDetail`]).
    pub(crate) detail: RowDetail,
    /// Every project group row's `…` seat, keyed by group id: where the
    /// pointer stood when it opened the row's project menu. Entries are
    /// kept, so a menu opened for a since-scrolled group still seats.
    pub(crate) group_menu_bounds: HashMap<String, Bounds<Pixels>>,
    /// The hover card's delay timer; replacing it cancels the last one.
    hover_timer: Option<Task<()>>,
    /// The reveal's wake-up outside the draw (see [`Self::reveal_row`]).
    reveal_poke: Option<Task<()>>,
    /// The list subscription and the layout observer.
    _subscriptions: Vec<Subscription>,
    /// This pane's own renders, for the tests that prove what re-renders it
    /// (the process-wide counters above are shared across parallel tests).
    #[cfg(feature = "probe")]
    #[cfg(test)]
    pub(crate) renders: u64,
}

impl EventEmitter<SidebarEvent> for SidebarPane {}

/// Sidebar-pane renders since process start: the
/// sidebar analogue of `WHEEL_SCROLL_BYS`. Relaxed atomics, drained per
/// `sidebar-wheel:` log line, so a burst's pane/root renders per event are
/// readable off a scripted run.
static SIDEBAR_PANE_RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static BAAZ_ROOT_RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "probe")]
/// Drain the pane-render count above, for the `sidebar-wheel:` report.
pub(crate) fn take_sidebar_pane_renders() -> u64 {
    SIDEBAR_PANE_RENDERS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// Pane rebuilds since the last traced root tick:
/// a dedicated counter so the frame trace's per-row drain never steals from
/// the `sidebar-wheel:`/`resize-sweep:` steps' own accumulation, which spans
/// many ticks between their own explicit drains.
static TRACE_PANE_TICKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Drain the trace-only pane count above, for one frame-trace row.
pub(crate) fn take_trace_pane_ticks() -> u64 {
    TRACE_PANE_TICKS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

#[cfg(feature = "probe")]
/// Drain the root-render count below, for the `sidebar-wheel:` report.
pub(crate) fn take_baaz_root_renders() -> u64 {
    BAAZ_ROOT_RENDERS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// How long a sidebar wheel gesture stays open after its last event
///: the momentum tail arrives at 60 Hz, so 150 ms
/// covers a missed sample. Deliberately the same 150 ms the transcript
/// keeps; while it is in the future the pane presents every tick and no
/// reveal may move the list.
const SIDEBAR_GESTURE_HORIZON: std::time::Duration = std::time::Duration::from_millis(150);

/// How many consecutive reveal misses an id with no row yet
/// gets before the reveal gives up: a
/// bound, not a real deadline — the row-birth sites (the `turn/started`
/// local-row insert, a `load_sessions` reply) already invalidate the list,
/// so a normal wait is one or two attempts; this only guards against an id
/// that never arrives at all (a failed fork, a send that never lands).
pub(crate) const REVEAL_UNKNOWN_FRAMES: u32 = 120;

/// Steer the sidebar list toward row `ix`; returns whether it jumped.
///
/// `ensure_row_visible` (gpui's `scroll_to_reveal_item`) steers by the
/// heights the list has measured: a target far below everything measured
/// moved the top a few rows per frame, and the target itself read "not laid
/// out", so the reveal stalled with the row out of sight (an imported
/// session near the bottom of a 2,400-row Unfiled). Such a
/// target is placed by index instead, which needs no measurement; the next
/// frame measures it.
///
/// The jump runs only for a *truly far* row: one with more than a
/// viewport of unmeasured rows above it. A row just born by a first send
/// (spliced in, not laid out yet) or one just off screen sits next to
/// measured rows and takes the measured steer. A jump put that row at the
/// very top and hid its project head above the viewport. When it does jump, the top is the row's group head if the head and
/// the row fit in one viewport, else the row lands at the viewport's
/// bottom ([`reveal_top`]).
///
/// A row at or above the top of the viewport is placed by index too (it
/// is known to be there whatever is measured), bringing its head along when
/// both fit — also when the top itself is not measured. An outside
/// activation re-lays the list out on the very render it arms the reveal
/// (the open row's project gains the current mark, a rescued row moves), so
/// the top it stands on is often unmeasured then; that used to fall back to
/// gpui's `scroll_to_reveal_item`, which puts a row above the top on the
/// top edge with its head hidden above it, and the reveal consumed there
///. `row` is the list's row pitch, the viewport's
/// measure while the top has none. Only a list never laid out (a fresh
/// one) steers by measurement alone.
fn steer_to_row(list: &gpui::ListState, rows: &[SidebarRow], ix: usize, row: Pixels) -> bool {
    let top = list.logical_scroll_top();
    let viewport = list.viewport_bounds().size.height;
    if viewport <= px(0.0) {
        ensure_row_visible(list, ix);
        return false;
    }
    let top_bounds = list.bounds_for_item(top.item_ix);
    let pitch = top_bounds.map_or(row, |bounds| bounds.size.height).max(px(1.0));
    let fits = ((viewport / pitch).floor() as usize).max(1);
    if ix <= top.item_ix {
        let to = reveal_top(rows, ix, fits, false);
        if to != top.item_ix || top.offset_in_item > px(0.0) {
            list.scroll_to(gpui::ListOffset { item_ix: to, offset_in_item: px(0.0) });
            return true;
        }
    }
    if top_bounds.is_some() && ix > top.item_ix && list.bounds_for_item(ix).is_none() {
        let near = (ix.saturating_sub(fits).max(top.item_ix)..ix).any(|i| list.bounds_for_item(i).is_some());
        if !near {
            let to = reveal_top(rows, ix, fits, true);
            list.scroll_to(gpui::ListOffset { item_ix: to, offset_in_item: px(0.0) });
            return true;
        }
    }
    ensure_row_visible(list, ix);
    false
}

/// The row a reveal of row `ix` puts at the top of the viewport when it
/// moves by index, `fits` rows to a viewport: the row's group head (the
/// nearest project, status, date or Pinned header at or above it) when the
/// head and the row fit together; otherwise the row itself when coming
/// from below (`from_above` false: the row lands on the top edge, the least
/// distance) or the row `fits - 1` above it when jumping down (the row
/// lands at the bottom, as near its head as the viewport allows). Pure, so
/// tests pin it without a window.
pub(crate) fn reveal_top(rows: &[SidebarRow], ix: usize, fits: usize, from_above: bool) -> usize {
    let ix = ix.min(rows.len().saturating_sub(1));
    let head = rows[..=ix].iter().rposition(|row| {
        matches!(
            row,
            SidebarRow::ProjectHead { .. }
                | SidebarRow::StatusHeader { .. }
                | SidebarRow::DateHeader { .. }
                | SidebarRow::PinnedHeader
        )
    });
    match head {
        Some(head) if ix - head < fits => head,
        _ if from_above => (ix + 1).saturating_sub(fits),
        _ => ix,
    }
}

/// The bookkeeping [`SidebarPane::reveal_row`] does for an unknown
/// reveal id, pulled out pure so it is unit-testable without a window
///: a miss for the *same* id the
/// previous call saw extends its streak; a miss for a *different* id (a
/// fresh arm since) starts a new one at 1.
fn next_reveal_unknown_streak(current: Option<(String, u32)>, reveal_id: &str) -> (String, u32) {
    match current {
        Some((id, streak)) if id == reveal_id => (id, streak + 1),
        _ => (reveal_id.to_owned(), 1),
    }
}

/// Whether a missed reveal stays armed: only while its id is the open
/// session's and the window holds no row for it yet (a brand-new session
/// before its first send). Pure, so tests pin the boundary without a
/// window; [`SidebarPane::reveal_row`] reads it on every miss.
pub(crate) fn rowless_reveal_stays_armed(
    active_id: Option<&str>,
    reveal_id: &str,
    known: bool,
) -> bool {
    active_id == Some(reveal_id) && !known
}

/// The group head (or header) row for a session with no session row: a
/// closed group holds its sessions out of the flattened model. Pure — the
/// pane passes the list's stores — so tests drive each trigger's scroll
/// target without a window.
///
/// A rowless session still names its project: the override Baaz files for
/// a draft before its first send, then the provider-lane record, then the
/// current project (a new session starts in it) — before giving up. The
/// head is revealed, never auto-expanded.
pub(crate) fn reveal_head_row(
    sessions: &[SessionEntry],
    overrides: &crate::sessions::Overrides,
    current_project: Option<&str>,
    rows: &[SidebarRow],
    grouping: &Grouping,
    reveal_id: &str,
) -> Option<usize> {
    match grouping {
        Grouping::Project(groups) => {
            let project = crate::sidebar::rowless_session_project(
                reveal_id,
                sessions,
                overrides,
            )
            .or_else(|| current_project.map(str::to_owned))?;
            let group = groups.iter().position(|g| g.id.as_ref() == project)?;
            rows.iter().position(|row| matches!(row, SidebarRow::ProjectHead { group: g } if *g == group))
        }
        Grouping::Date(groups) => {
            let bucket = groups
                .iter()
                .position(|group| group.sessions.iter().any(|s| s.id.as_ref() == reveal_id))?;
            let pinned = groups[bucket].sessions.iter().all(|s| s.pinned);
            rows.iter().position(|row| match row {
                SidebarRow::DateHeader { group: g, .. } if *g == bucket => true,
                SidebarRow::PinnedHeader if pinned => true,
                _ => false,
            })
        }
        Grouping::Status(groups) => {
            let group = groups
                .iter()
                .position(|group| group.sessions.iter().any(|s| s.id.as_ref() == reveal_id))?;
            rows.iter().position(|row| matches!(row, SidebarRow::StatusHeader { group: g } if *g == group))
        }
    }
}

/// Sidebar drains actually applied since process start:
/// one per frame that had accumulated travel, against one offset write per
/// event before. Drained per `sidebar-wheel:` line, like `take_wheel_scroll_bys`.
static SIDEBAR_WHEEL_DRAINS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

#[cfg(feature = "probe")]
/// Drain the applied-drain count above, for the `sidebar-wheel:` report.
pub(crate) fn take_sidebar_wheel_drains() -> u64 {
    SIDEBAR_WHEEL_DRAINS.swap(0, std::sync::atomic::Ordering::Relaxed)
}

/// The sidebar wheel's input-side state: what a scripted sweep pushes and
/// the pane's render applies. Plain state on the pane: the push is a pane
/// update, which never re-enters the root.
#[derive(Debug, Default)]
pub(crate) struct SidebarWheelState {
    /// Wheel travel accumulated since the last sidebar frame, in pixels.
    /// The push only adds; the drain takes it whole.
    pending: Pixels,
    /// How long the current gesture stays open after its last event.
    gesture_until: Option<std::time::Instant>,
    /// A wheel landed since the last frame: the armed reveal (if any) is
    /// stale and the scrolled-since-armed bit wants setting.
    scrolled: bool,
}

/// Count one `Harness::render`. Called first in the root render, beside the
/// whole-frame instrument's start.
pub(crate) fn note_baaz_render() {
    BAAZ_ROOT_RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// What a regroup or filter change looks like to the virtual list (owner
/// round 6): the grouping mode and the two list-management toggles.
/// [`SidebarPane::sync_list`] resets the list state when this changes
/// and splices everything else, so group open/close and fold expand keep
/// the offset.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) struct SidebarRegroupKey {
    group_by: crate::layout::GroupBy,
    sort_by: crate::layout::SortBy,
    show_empty: bool,
    show_archived: bool,
    /// The summary line changes every session row's height: the list's
    /// measured heights are stale, so it resets like a regroup.
    summary_line: bool,
}

/// The hover card's seated anchor for a row: the sidebar pane's right edge
/// plus the card gap, top-aligned with the row — regardless of where in the
/// row the pointer is, so the card never overlaps the sidebar. `None` before
/// the pane's first prepaint lays its edge out. The vertical clamp (a bottom
/// row's card shifting up to stay inside the window) rides in the seat
/// element's own window fit.
pub(crate) fn row_detail_seat(
    sidebar: &Option<Bounds<Pixels>>,
    row: &Bounds<Pixels>,
) -> Option<gpui::Point<Pixels>> {
    let edge = (*sidebar)?;
    Some(gpui::point(edge.origin.x + edge.size.width + px(SESSION_DETAIL_GAP), row.origin.y))
}

impl SidebarPane {
    /// The id the pane hands the virtual list.
    pub(crate) const SIDEBAR_VIEW_ID: &'static str = "sessions";

    /// The editor shared by the sidebar and header.
    pub(crate) fn rename_input(&self) -> &Entity<TextareaState> {
        &self.rename
    }

    pub(crate) fn for_window(list: Entity<SessionList>, width: f32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        // A long name scrolls under the caret on one line.
        let rename = cx.new(|cx| {
            let mut state = aui::composer::composer_state_rows("Name this session", 1, 1, window, cx);
            state.set_soft_wrap(false, window, cx);
            state
        });
        Self::new(list, rename, width, cx)
    }

    /// The column over `list` at the restored width, with its rename input.
    pub(crate) fn new(list: Entity<SessionList>, rename: Entity<TextareaState>, width: f32, cx: &mut Context<Self>) -> Self {
        let subscriptions = vec![
            // A list change re-renders the column from the list's own
            // event. An event, not a notify: gpui-pre drops an observer's
            // notify raised inside a draw, while an event always reaches
            // its subscribers once the draw is over.
            cx.subscribe(&list, |_, _, _: &SessionListEvent, cx| cx.notify()),
            cx.subscribe(&rename, |_, _, event: &gpui_kit::base::input::InputEvent, cx| {
                if matches!(event, gpui_kit::base::input::InputEvent::Change) {
                    cx.notify();
                }
            }),
            // The window preferences the column draws (grouping, sort,
            // summary line, mode, collapse) live in the layout global: a
            // change re-renders the cached pane with no notify at the write.
            cx.observe_global::<crate::layout::LayoutStore>(|_, cx| cx.notify()),
        ];
        Self {
            list,
            rename,
            facts: SidebarFacts::default(),
            resize: crate::resize::ResizeDrag::restored(width),
            list_state: sidebar_list_state(0),
            hovered: None,
            hovered_group: None,
            hovered_projects_header: false,
            hovered_today_header: false,
            pinned_open: true,
            prev_rows: Vec::new(),
            prev_grouping: None,
            prev_regroup: None,
            wheel: SidebarWheelState::default(),
            user_scrolled: false,
            reveal: None,
            reveal_unknown: None,
            mode_fade_since: None,
            scroll_sweep: None,
            detail: RowDetail::default(),
            group_menu_bounds: HashMap::new(),
            hover_timer: None,
            reveal_poke: None,
            _subscriptions: subscriptions,
            #[cfg(feature = "probe")]
            #[cfg(test)]
            renders: 0,
        }
    }

    /// Take what the root knows this frame. Never notifies the root; it
    /// notifies the pane only when the facts differ from the last ones —
    /// answering whether they did. Called from the root's render: a notify
    /// raised inside the draw lands on the next frame, so the caller asks
    /// for one.
    pub(crate) fn push_facts(&mut self, facts: SidebarFacts, cx: &mut Context<Self>) -> bool {
        if self.facts == facts {
            return false;
        }
        self.facts = facts;
        cx.notify();
        true
    }

    /// Arm the one-shot reveal for `id`, an outside activation, or clear
    /// any armed one (`None`: a quiet click). A `fresh` arm owns the list
    /// again: the next user scroll disarms it.
    pub(crate) fn set_reveal(&mut self, id: Option<String>, fresh: bool, cx: &mut Context<Self>) {
        if id.is_none() && self.reveal.is_none() && self.reveal_unknown.is_none() {
            return;
        }
        if fresh && id.is_some() {
            self.user_scrolled = false;
        }
        self.reveal = id;
        self.reveal_unknown = None;
        cx.notify();
    }

    /// The press on the divider: arm the drag from the grab point. A drag
    /// owns the list like a wheel gesture does: an armed reveal is
    /// disarmed, and none installs while it is in flight.
    pub(crate) fn begin_resize(&mut self, x: f32, cx: &mut Context<Self>) {
        self.user_owns_list();
        self.resize.begin(x);
        cx.notify();
    }

    /// A move with the button held: the divider follows, clamped.
    pub(crate) fn drag_resize(&mut self, x: f32, cx: &mut Context<Self>) {
        if self.resize.drag_to(x) {
            cx.notify();
        }
    }

    /// The release, wherever it lands: disarm, settle, persist. The write
    /// is a layout-global update, whose observers (this pane, the root)
    /// redraw.
    pub(crate) fn end_resize(&mut self, cx: &mut Context<Self>) {
        if self.resize.end() {
            self.resize.persist(cx);
        }
    }

    /// The window went inactive mid-drag: a release outside it never reaches
    /// the overlay, so a pointer drag settles where it stands (a scripted
    /// one has no pointer, and only its own `resize-end` settles it).
    pub(crate) fn settle_resize_on_deactivate(&mut self, cx: &mut Context<Self>) {
        if self.resize.active && !self.resize.scripted {
            self.resize.active = false;
            self.resize.persist(cx);
        }
    }

    #[cfg(feature = "probe")]
    /// `sidebar-width:` — a width settled like a released drag, minus the
    /// pointer (persisted: the layout global's observers redraw).
    pub(crate) fn settle_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.resize.width = aui::shell::clamp_sidebar_width(width);
        self.resize.active = false;
        self.resize.persist(cx);
    }

    #[cfg(feature = "probe")]
    /// `resize-begin` steps: the drag has no pointer behind it.
    pub(crate) fn mark_resize_scripted(&mut self) {
        self.resize.scripted = true;
    }

    #[cfg(feature = "probe")]
    /// Start a frame-paced width sweep (`resize-sweep:`): it owns the list
    /// like a drag and never persists.
    pub(crate) fn start_resize_sweep(&mut self, sweep: crate::resize::ResizeSweep, cx: &mut Context<Self>) {
        self.user_owns_list();
        self.resize.sweep = Some(sweep);
        self.resize.active = true;
        self.resize.scripted = true;
        cx.notify();
    }

    #[cfg(feature = "probe")]
    /// One sweep tick: the divider marches one step. Answers the new width
    /// and whether the sweep is over (at the target, when the clamp stops
    /// progress, or past any reasonable drag), or `None` when no sweep
    /// runs. Over, it settles without persisting.
    pub(crate) fn tick_resize_sweep(&mut self, cx: &mut Context<Self>) -> Option<(f32, bool)> {
        let from = self.resize.width;
        let sweep = self.resize.sweep.as_mut()?;
        let next = sweep.advance(from);
        let done = next == from || next == sweep.target || sweep.ticks > 10_000;
        self.resize.width = next;
        if done {
            self.resize.sweep = None;
            self.resize.active = false;
            self.resize.scripted = false;
        }
        cx.notify();
        Some((next, done))
    }

    /// The person owns the list (a divider drag, a scripted sweep): any
    /// armed reveal is disarmed and none reinstalls until the next arm.
    pub(crate) fn user_owns_list(&mut self) {
        self.reveal = None;
        self.reveal_unknown = None;
        self.user_scrolled = true;
    }

    /// A provisional session id became a real one: an armed reveal follows it.
    pub(crate) fn rekey_reveal(&mut self, old: &str, new: &str) {
        if self.reveal.as_deref() == Some(old) {
            self.reveal = Some(new.to_owned());
        }
        if let Some((id, _)) = self.reveal_unknown.as_mut().filter(|(id, _)| id == old) {
            *id = new.to_owned();
        }
    }

    /// The sessions list's current scroll position: what `sidebar-wheel:`
    /// and the resize drag log sample. The list walks down as `item_ix`
    /// grows, with `offset_in_item` the pixels into that row — the sidebar
    /// analogue of `SessionView::bench_list_top`.
    pub(crate) fn list_top(&self) -> ListOffset {
        self.list_state.logical_scroll_top()
    }

    /// Whether a sidebar wheel gesture is in flight: an event landed within
    /// the horizon. While this holds the pane presents every tick and no
    /// reveal installs.
    pub(crate) fn gesture_active(&self) -> bool {
        self.wheel.gesture_until.is_some_and(|until| std::time::Instant::now() < until)
    }

    /// Start the mode switch's fade: the new rows arrive over [`MODE_FADE`].
    /// No notify: the switch itself is a layout write, which the pane
    /// observes.
    pub(crate) fn start_mode_fade(&mut self, at: std::time::Instant) {
        self.mode_fade_since = Some(at);
    }

    #[cfg(feature = "probe")]
    /// Start a frame-paced wheel sweep (`sidebar-scroll-sweep:`).
    pub(crate) fn start_scroll_sweep(&mut self, sweep: crate::resize::ScrollSweep, cx: &mut Context<Self>) {
        self.scroll_sweep = Some(sweep);
        cx.notify();
    }

    /// Push one sweep delta into the accumulator: the same three writes a
    /// real wheel gesture makes — accumulate, re-arm the gesture horizon,
    /// mark scrolled — so a sweep tick is indistinguishable from a real
    /// wheel event to everything downstream (the drain, the reveal disarm,
    /// the trace).
    fn push_wheel(&mut self, dy: f32) {
        self.wheel.pending += px(dy);
        self.wheel.gesture_until = Some(std::time::Instant::now() + SIDEBAR_GESTURE_HORIZON);
        self.wheel.scrolled = true;
    }

    /// Advance a scripted sweep one tick, asking for the next frame while it
    /// runs; the root's frame trace takes its row per tick.
    fn advance_sweep(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sweep) = self.scroll_sweep.as_mut() else { return };
        match sweep.advance() {
            Some(dy) => {
                self.push_wheel(dy);
                aui_motion::request_frame(window);
                cx.emit(SidebarEvent::SweepTick);
            }
            None => self.scroll_sweep = None,
        }
    }

    /// A real wheel event over the sidebar: the person scrolled. Disarms any
    /// armed reveal and marks the list user-scrolled until the next
    /// activation, and dismisses the group menu and the hover card.
    pub(crate) fn note_wheel(&mut self, cx: &mut Context<Self>) {
        self.reveal = None;
        self.reveal_unknown = None;
        self.user_scrolled = true;
        cx.emit(SidebarEvent::Scrolled);
        self.close_row_detail(cx);
    }

    /// Apply the wheel's input: take the accumulated travel into exactly
    /// one `ListState::scroll_by` per frame, disarm any armed reveal (the
    /// user's scroll wins), and mark scrolled-since-armed so none reinstalls
    /// until the next activation. Called once per pane render, before the
    /// list lays out — the sidebar twin of `SessionView::drain_pending_wheel`.
    /// Returns whether the user scrolled this frame: a scroll dismisses an
    /// open group menu (the calm option) and is what the `sbwheel` probe
    /// line reports.
    fn drain_wheel(&mut self) -> bool {
        let pending = std::mem::replace(&mut self.wheel.pending, px(0.0));
        let scrolled = std::mem::replace(&mut self.wheel.scrolled, false);
        if scrolled {
            self.reveal = None;
            self.reveal_unknown = None;
            self.user_scrolled = true;
        }
        if pending == px(0.0) {
            return scrolled;
        }
        // The transcript's sign: a positive wheel delta climbs toward the
        // head, so the pixel walk takes it negated.
        self.list_state.scroll_by(-pending);
        SIDEBAR_WHEEL_DRAINS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        scrolled
    }

    /// Every intent the screen reports. What is the column's own — hover,
    /// the Pinned disclosure, the hover card, a group menu's seat — it
    /// settles here; everything else goes to the root as
    /// [`SidebarEvent::Intent`].
    pub(crate) fn intent(&mut self, intent: SidebarIntent, window: &mut Window, cx: &mut Context<Self>) {
        // What the pointer is over is the column's alone: settled here,
        // never sent on, and a redraw only when it moved. `(redraw, mine)`.
        let (redraw, mine) = match &intent {
            SidebarIntent::Hover(id, bounds) => {
                let id = id.as_ref().map(|id| id.to_string());
                let moved = self.hovered != id;
                if moved {
                    // The hover card follows session rows only: leaving one
                    // disarms it, entering one arms the delay with the row's
                    // bounds (the card seats beside the pane at its top).
                    if let Some(previous) = self.hovered.take() {
                        self.note_row_hover(previous, false, None, cx);
                    }
                    if let Some(next) = id.clone().filter(|id| self.list.read(cx).has_row(id)) {
                        self.note_row_hover(next, true, *bounds, cx);
                    }
                    self.hovered = id;
                }
                (moved, true)
            }
            SidebarIntent::HoverGroup(id) => {
                let id = id.as_ref().map(|id| id.to_string());
                (std::mem::replace(&mut self.hovered_group, id.clone()) != id, true)
            }
            SidebarIntent::HoverProjectsHeader(on) => {
                (std::mem::replace(&mut self.hovered_projects_header, *on) != *on, true)
            }
            SidebarIntent::Browse(BrowseIntent::HoverTodayHeader(on)) => {
                (std::mem::replace(&mut self.hovered_today_header, *on) != *on, true)
            }
            // The Pinned disclosure is the column's own; the root still
            // hears the intent (any intent but the menus' closes them).
            SidebarIntent::TogglePinned => {
                self.pinned_open = !self.pinned_open;
                (true, false)
            }
            // A click is the row's, not the card's: it dismisses the hover
            // card, and the scripted pin with it.
            SidebarIntent::Select(_) | SidebarIntent::RowAction(..) => {
                self.close_row_detail(cx);
                self.detail.forced = None;
                (false, false)
            }
            // The screen reports no bounds for a group head's `…`; the
            // pointer stands on it at the click, so its project menu seats
            // there (a keyboard open seats wherever the pointer is).
            SidebarIntent::GroupAction(id, GroupAction::Menu) => {
                let at = window.mouse_position();
                self.group_menu_bounds.insert(id.to_string(), Bounds::new(at, gpui::size(px(1.0), px(1.0))));
                (false, false)
            }
            _ => (false, false),
        };
        if redraw {
            cx.notify();
        }
        if !mine {
            cx.emit(SidebarEvent::Intent(intent));
        }
    }

    #[cfg(feature = "probe")]
    /// `sidebar-hover:<id>`: stand the pointer state on `id`'s row, as its
    /// own hover report would (the hover card is not armed). An id with no
    /// session fails the step.
    pub(crate) fn hover_step(&mut self, id: &str, cx: &mut Context<Self>) -> crate::steps::StepResult {
        if !self.list.read(cx).has_row(id) {
            return Err(format!("no session row `{id}`"));
        }
        self.hovered = Some(id.to_owned());
        cx.notify();
        Ok(())
    }

    /// Fold one row hover report into the hover card's state: entering a
    /// new row arms the card's delay and seats it from the row's own bounds
    /// — never the pointer — leaving the armed row closes it, and anything
    /// else changes nothing. This is the only writer: pane renders never
    /// touch the hover state, so a render can neither arm nor disarm a row.
    /// Entering never redraws (nothing shows until the delay elapses); the
    /// timer says [`SidebarEvent::DetailChanged`] when the card opens, and
    /// leaving says it when an open card closes — the root draws the card.
    pub(crate) fn note_row_hover(
        &mut self,
        id: String,
        hovered: bool,
        row: Option<Bounds<Pixels>>,
        cx: &mut Context<Self>,
    ) {
        if hovered {
            if self.detail.hovered_row.as_deref() == Some(id.as_str()) {
                crate::hover_trace!("note id={id} entered already-armed");
                return;
            }
            let Some(row) = row else {
                crate::hover_trace!("note id={id} entered no-bounds");
                return;
            };
            // The seated anchor the card opens at: the sidebar's right edge
            // plus the card gap, top-aligned with the row.
            match row_detail_seat(&self.detail.pane_bounds, &row) {
                Some(seat) => crate::hover_trace!(
                    "note id={id} entered arm seat={:.0},{:.0}",
                    f32::from(seat.x),
                    f32::from(seat.y)
                ),
                None => crate::hover_trace!(
                    "note id={id} entered arm no-sidebar-edge row={:.0},{:.0}",
                    f32::from(row.origin.x),
                    f32::from(row.origin.y)
                ),
            }
            self.detail.hovered_row = Some(id.clone());
            self.detail.hover_since = Some(std::time::Instant::now());
            self.detail.shown = false;
            self.detail.trigger = Some(row);
            self.hover_timer = Some(cx.spawn(async move |this, cx| {
                cx.background_executor().timer(aui::nav::SESSION_DETAIL_DELAY).await;
                let _ = this.update(cx, |pane, cx| {
                    let matches = pane.detail.hovered_row.as_deref() == Some(&id);
                    if matches && !pane.detail.shown {
                        pane.detail.shown = true;
                        cx.emit(SidebarEvent::DetailChanged);
                    }
                    crate::hover_trace!("timer src=note id={id} matches={matches} shown={}", pane.detail.shown);
                });
            }));
            return;
        }
        if self.detail.hovered_row.as_deref() == Some(id.as_str()) {
            crate::hover_trace!("note id={id} left close shown={}", self.detail.shown);
            self.close_row_detail(cx);
            cx.emit(SidebarEvent::DetailChanged);
        } else {
            crate::hover_trace!("note id={id} left ignored armed={:?}", self.detail.hovered_row);
        }
    }

    /// Close the hover card: pointer left, wheel moved, row clicked, card
    /// clicked. The scripted pin ([`RowDetail::forced`]) is not hover state
    /// and survives this; clicks clear it where they land. A card that was
    /// showing says so, so the root redraws without it.
    pub(crate) fn close_row_detail(&mut self, cx: &mut Context<Self>) {
        let was_shown = self.detail.shown;
        self.detail.hovered_row = None;
        self.detail.hover_since = None;
        self.detail.shown = false;
        self.detail.trigger = None;
        self.hover_timer = None;
        if was_shown {
            cx.emit(SidebarEvent::DetailChanged);
        }
    }

    /// What a regroup or filter change looks like to the virtual list: the
    /// mode and the two list-management toggles. Group open/close and
    /// fold expand are NOT in the key — they splice like any other local
    /// insert or remove, so the offset survives them. Compared on every
    /// render before anything draws; a change resets the list state to the
    /// flattened length.
    fn regroup_key(&self, cx: &gpui::App) -> SidebarRegroupKey {
        let list = self.list.read(cx);
        SidebarRegroupKey {
            group_by: SessionList::effective_group_by(cx),
            sort_by: crate::layout::Layout::get(cx).sort_by,
            show_empty: list.show_empty,
            show_archived: list.show_archived,
            summary_line: crate::layout::Layout::get(cx).summary_line,
        }
    }

    /// Keep the caller-owned list state on the flattened rows: re-flattened
    /// per render; `reset` after a regroup or filter change (the one sync
    /// that drops the offset — the old offset is meaningless against a
    /// rebuilt model), `splice` after a local insert or remove (open/close,
    /// fold expand, sessions arriving or leaving), `remeasure_items` after a
    /// text-only height change (same rows, new grouping pointer). A mismatch
    /// never panics in the list — it paints blanks past the model — so the
    /// debug assertion below is the contract, not a guardrail.
    /// The window bounds of the row for session `id`, while that row is laid
    /// out (a scrolled-out row has none). The capture aids that pin or fire
    /// the hover card (`row-detail:`, `hover:`) seat it here: the library's
    /// "selected row prepainted" report is not wired through the sidebar
    /// screen (Stage 4.7 dropped the host's copy of it), so nothing else ever
    /// recorded these bounds and the pinned card could never draw.
    #[cfg(feature = "probe")]
    pub(crate) fn row_bounds(&self, id: &str) -> Option<Bounds<Pixels>> {
        let grouping = self.prev_grouping.as_ref()?;
        let ix = row_index_for_session(&self.prev_rows, grouping, &SharedString::from(id.to_owned()))?;
        self.list_state.bounds_for_item(ix)
    }

    /// 8.11: for session `id`'s row, whether it and its group head
    /// are on screen (`None` while either has no layout answer).
    #[cfg(test)]
    pub(crate) fn row_and_head_on_screen(&self, id: &str) -> Option<(bool, bool)> {
        let grouping = self.prev_grouping.as_ref()?;
        let ix = row_index_for_session(&self.prev_rows, grouping, &SharedString::from(id.to_owned()))?;
        let head = reveal_top(&self.prev_rows, ix, usize::MAX, false);
        let shown = |i: usize| -> Option<bool> {
            Some(!self.list_state.item_is_above_viewport(i)? && !self.list_state.item_is_below_viewport(i)?)
        };
        Some((shown(ix)?, shown(head)?))
    }

    pub(crate) fn sync_list(&mut self, rows: &[SidebarRow], grouping: &Rc<Grouping>, cx: &gpui::App) {
        // The splice below tracks the top item by index, so rows inserted
        // above carry a steered or parked top away from its row; repaired
        // after the sync, once the new rows are in.
        let top_before = self.list_state.logical_scroll_top();
        // The render bends the count to the screen's skeleton rows while
        // loading; put the state back on the previous flattened rows so the
        // splice below diffs against what the list really holds.
        if self.list_state.item_count() != self.prev_rows.len() {
            self.list_state.reset(self.prev_rows.len());
        }
        let key = self.regroup_key(cx);
        if self.prev_regroup.as_ref() != Some(&key) {
            self.list_state.reset(rows.len());
            self.prev_regroup = Some(key);
        } else if rows != self.prev_rows.as_slice() {
            // The common prefix and suffix stay; the middle was swapped.
            // Moves degrade to remove-plus-insert, which still lands the
            // count exactly — only the preserved offset approximates.
            let prev = &self.prev_rows;
            let mut prefix = 0usize;
            while prefix < prev.len() && prefix < rows.len() && prev[prefix] == rows[prefix] {
                prefix += 1;
            }
            let mut suffix = 0usize;
            while suffix < prev.len() - prefix
                && suffix < rows.len() - prefix
                && prev[prev.len() - 1 - suffix] == rows[rows.len() - 1 - suffix]
            {
                suffix += 1;
            }
            self.list_state.splice(prefix..prev.len() - suffix, rows.len() - prefix - suffix);
        } else if self.prev_grouping.as_ref().is_none_or(|cached| !Rc::ptr_eq(cached, grouping)) {
            // Same rows, rebuilt grouping: text moved under stable rows
            // (a rename, a new left line, a branch appearing), so cached
            // heights may lie. Remeasure the window the list asks for.
            if !rows.is_empty() {
                self.list_state.remeasure_items(0..rows.len());
            }
        }
        self.prev_rows = rows.to_vec();
        self.prev_grouping = Some(Rc::clone(grouping));
        debug_assert_eq!(
            self.list_state.item_count(),
            rows.len(),
            "sidebar list out of sync: {} items for {} rows",
            self.list_state.item_count(),
            rows.len()
        );
        self.repair_scroll(top_before, rows, grouping, cx);
    }

    /// Whether the list may move on its own: never under a user scroll, a
    /// gesture or a divider drag.
    fn list_is_free(&self) -> bool {
        !self.user_scrolled && !self.gesture_active() && !self.resize.active
    }

    /// Re-anchor the scroll position after [`Self::sync_list`] spliced:
    /// gpui's splice keeps the top *item by index*, so rows the staged boot
    /// loads insert above carry a steered or parked top away from where it
    /// belongs. While the user has not scrolled, an armed reveal re-steers
    /// to its row by id (a reveal for an id with no row waits without moving
    /// anything), and a top-parked list with nothing to steer to stays
    /// parked at row 0. A user-scrolled, gesture-driven or resizing list is
    /// never touched — same gate as the render.
    fn repair_scroll(&mut self, before: ListOffset, rows: &[SidebarRow], grouping: &Grouping, cx: &gpui::App) {
        if !self.list_is_free() {
            return;
        }
        if let Some(reveal_id) = self.reveal.clone() {
            let wanted = SharedString::from(reveal_id.as_str());
            let target = row_index_for_session(rows, grouping, &wanted)
                .or_else(|| self.head_row(rows, grouping, &reveal_id, cx));
            if let Some(ix) = target {
                steer_to_row(&self.list_state, rows, ix, list_row_height(cx));
                return;
            }
            // No row (yet): the wait itself must not move the list, nor let
            // the splice carry a parked top away under it.
        }
        if before.item_ix == 0 && before.offset_in_item == px(0.0) {
            let after = self.list_state.logical_scroll_top();
            if after.item_ix != 0 || after.offset_in_item != px(0.0) {
                ensure_row_visible(&self.list_state, 0);
            }
        }
    }

    /// The group head (or header) row for a session with no session row: a
    /// closed group holds its sessions out of the flattened model. Mirrors
    /// the old current-group fallback — reveal the head, never auto-expand.
    fn head_row(&self, rows: &[SidebarRow], grouping: &Grouping, reveal_id: &str, cx: &gpui::App) -> Option<usize> {
        let list = self.list.read(cx);
        reveal_head_row(
            &list.sessions,
            &list.overrides,
            self.facts.current_project.as_deref(),
            rows,
            grouping,
            reveal_id,
        )
    }

    /// Steer the virtual list to the outside-activated session so its row
    /// shows whole — a near row below by the measured steer, which moves the
    /// least distance; a row above the viewport or a truly far one by index,
    /// with its group head on top when both fit, so a reveal never hides
    /// the head above its row ([`steer_to_row`]). The target is the row
    /// itself when the flattened model has one — folds rescue held-back rows for the
    /// pending target, so no expansion dance — else its group head for a
    /// closed group (never auto-expanded, like before) or for a rowless
    /// session whose project resolves past the rows (a draft before its
    /// first send reveals its project head), else wait for an id with no
    /// row yet (a fork before `load_sessions`'s reply lands) up to
    /// [`REVEAL_UNKNOWN_FRAMES`] attempts, else clear a flag with nowhere
    /// to go (a *known* session that still has no landing row gives up on
    /// the first miss, same as before — only an unrecognised id gets the
    /// grace period; the rowless *active* session never gives up while it
    /// stays open). A sidebar click never sets the flag; wheel and resize
    /// disarm it. Called on every render while armed, until the row reports
    /// visible once the rows have settled (`sessions_loaded`): before the
    /// first layout the viewport is unknown and the steer is a no-op, and a
    /// fully visible row moves nothing.
    fn reveal_row(&mut self, rows: &[SidebarRow], grouping: &Grouping, reveal_id: &str, cx: &mut Context<Self>) {
        let wanted = SharedString::from(reveal_id);
        // A pinned session sits in the Pinned section above the list, always
        // in view: its reveal is done, and its project head is never the
        // target (it used to land there, the row being lifted out).
        let pinned = self.list.read(cx).pinned(&self.facts.list, cx);
        if pinned.iter().any(|row| row.id == wanted) {
            self.reveal = None;
            self.reveal_unknown = None;
            return;
        }
        let target = row_index_for_session(rows, grouping, &wanted)
            .or_else(|| self.head_row(rows, grouping, reveal_id, cx));
        let Some(ix) = target else {
            // The rowless active session keeps its arm: a brand-new session
            // has no row until its first send, and the reveal falls back to
            // its project head only once the head resolves — disarming here
            // would strand the scroll-follow before the row is born. Any
            // other miss disarms or streaks as before; a later switch, a
            // quiet click or a user scroll still clears the arm.
            let known = self.list.read(cx).has_row(reveal_id);
            if rowless_reveal_stays_armed(self.facts.list.active.as_deref(), reveal_id, known) {
                self.reveal_unknown = None;
                return;
            }
            if known {
                // A known session with nowhere to go: a waiting flag
                // outlives its activation and can move a list the user
                // scrolled meanwhile.
                self.reveal = None;
                self.reveal_unknown = None;
                return;
            }
            // An id this window has never listed: most likely its row is
            // simply not born yet. The sites that create it (the
            // `turn/started` local-row insert, a `load_sessions` reply)
            // invalidate the list, which brings this function around again
            // with fresh rows — so waiting here costs nothing extra, just a
            // bound so a reveal for an id that never arrives (a failed
            // fork, a send that never lands) cannot spin forever.
            let (id, streak) = next_reveal_unknown_streak(self.reveal_unknown.take(), reveal_id);
            self.reveal_unknown = Some((id, streak));
            if streak > REVEAL_UNKNOWN_FRAMES {
                self.reveal = None;
                self.reveal_unknown = None;
            }
            return;
        };
        self.reveal_unknown = None;
        // A steer that moves the list under an open group menu mis-seats
        // it: dismiss first, like a user scroll does.
        let steers = self.list_state.item_is_above_viewport(ix) == Some(true)
            || self.list_state.item_is_below_viewport(ix) == Some(true);
        if steers {
            cx.emit(SidebarEvent::Scrolled);
        }
        let jumped = steer_to_row(&self.list_state, rows, ix, list_row_height(cx));
        let above = self.list_state.item_is_above_viewport(ix);
        let below = self.list_state.item_is_below_viewport(ix);
        if above == Some(false) && below == Some(false) {
            // The row is on screen — but while the first `session/list` is
            // still landing, later stages reindex around it and the splice
            // carries the steered top away (see `repair_scroll`, which
            // tracks the row by id meanwhile): stay armed until the rows
            // settle. No poke meanwhile — nothing is outstanding.
            if self.list.read(cx).sessions_loaded {
                self.reveal = None;
            }
        } else if (above.is_none() || below.is_none()) && !jumped {
            // The list has not laid out yet: a degenerate zero-height
            // sidebar rect would otherwise have every pane render spawn
            // another poke, which renders, which pokes again, forever —
            // `bench-idle` never settling. Leave the flag armed with nothing
            // scheduled; whatever eventually lays the list out (a resize, a
            // normal render) brings this function around again.
        } else {
            // The steer above only stages the list's pending scroll: no
            // frame applies it on its own (a cached pane runs none), and a
            // notify from inside the draw schedules nothing — so wake the
            // pane from a task outside the draw. The poke stops the frame
            // the row reports visible (the flag consumes above), so a
            // settled list never spins.
            self.reveal_poke = Some(cx.spawn(async move |this, cx| {
                let _ = this.update(cx, |_, cx| cx.notify());
            }));
        }
    }

    /// The screen's model: the grouping and pinned rows from the list, the
    /// nav rows, the selection and rename, the hover facts the intents
    /// write, the view options from the list's filters, the account and
    /// Browse mode's rows from the root's facts.
    pub(crate) fn model(&self, cx: &gpui::App) -> SidebarModel {
        let list = self.list.read(cx);
        let facts = &self.facts;
        let layout = crate::layout::Layout::get(cx);
        let editing = facts.renaming.clone().map(|session| EditingState {
            session: session.into(),
            draft: self.rename.read(cx).value().to_string().into(),
        });
        // The Skills row wears the on-count (D54): how many skills are on;
        // the screen draws none at zero. It shows only while the
        // Skills page works ([`crate::skills_page::skills_offered`], rule
        // 13). Automations is gone until the feature exists (plan stage P).
        let mut nav = vec![NavItem { id: NAV_PROJECTS.into(), label: "Add project".into(), icon: IconName::Folder, count: None, active: false, disabled: false }];
        if facts.skills_offered {
            nav.push(NavItem { id: NAV_SKILLS.into(), label: "Skills".into(), icon: IconName::Slash, count: Some(facts.skills_on as u32), active: false, disabled: false });
        }
        // "Needs you" (task 3.4) is always first among the nav rows, so the
        // rows below never jump as sessions start and stop waiting (owner,
        // 18 Dec 2026). With nothing waiting and its filter off it is
        // disabled: muted, no count, no click. While its filter is on it
        // stays live, so it can be turned off when the last one is answered.
        let waiting = crate::attention::waiting(list.visible(&facts.list, cx).iter()).len();
        let filter = crate::attention::Notifier::filter_on(cx);
        nav.insert(0, NavItem { id: NAV_NEEDS_YOU.into(), label: "Needs you".into(), icon: IconName::Bell, count: Some(waiting as u32), active: filter, disabled: waiting == 0 && !filter });
        let group_by = match SessionList::effective_group_by(cx) {
            crate::layout::GroupBy::Project => GroupKey::Project,
            crate::layout::GroupBy::Date => GroupKey::Date,
        };
        let sort_by = match layout.sort_by {
            crate::layout::SortBy::Recent => SortKey::Recent,
            crate::layout::SortBy::Created => SortKey::Created,
            crate::layout::SortBy::Name => SortKey::Name,
        };
        let mode = match layout.mode {
            crate::layout::Mode::Sessions => Mode::Sessions,
            crate::layout::Mode::Browse => Mode::Browse,
        };
        // Browse's rows as the root pushed them, with what the column owns:
        // the Today header's hover and the naming field's live draft.
        let browse = (mode == Mode::Browse).then(|| facts.browse.clone()).flatten().map(|mut browse| {
            browse.hovered_today_header = self.hovered_today_header;
            if let Some(editing) = browse.editing.as_mut() {
                editing.draft = self.rename.read(cx).value().to_string().into();
            }
            browse
        });
        SidebarModel {
            mode,
            search: None,
            nav,
            pinned: (*list.pinned(&facts.list, cx)).clone(),
            pinned_open: self.pinned_open,
            grouping: list.grouping(&facts.list, cx),
            selected: facts.selected.clone().map(SharedString::from),
            // The row a right-click menu belongs to stays lit while it is open
            // (canvas Menus board).
            hovered: match facts.browse_menu.as_ref().map(|menu| &menu.target) {
                Some(BrowseMenuTarget::Tab { id, .. }) if mode == Mode::Browse => Some(id.clone()),
                Some(BrowseMenuTarget::Folder(id)) if mode == Mode::Browse => Some(format!("folder-{id}").into()),
                Some(BrowseMenuTarget::TaskFolder { session, .. }) if mode == Mode::Browse => {
                    Some(format!("folder-{session}").into())
                }
                // A session row's menu (its `⋯` or a right-click) keeps its
                // row lit too, wherever the pointer went.
                _ if mode == Mode::Sessions && facts.row_menu.is_some() => facts.row_menu.clone().map(SharedString::from),
                _ => self.hovered.clone().map(SharedString::from),
            },
            hovered_group: self.hovered_group.clone().map(SharedString::from),
            hovered_projects_header: self.hovered_projects_header,
            highlighted: None,
            editing,
            row_menu: facts.row_menu.clone().map(SharedString::from),
            row_menu_offers: facts.row_menu_offers.clone(),
            row_menu_at: facts.row_menu_at,
            loading: list.loading(),
            view_menu_open: facts.view_menu_open,
            view_options: ViewOptions {
                group_by,
                sort_by,
                show_empty: list.show_empty,
                show_archived: list.show_archived,
                search_all_projects: layout.search_all_projects,
            },
            // Settings › Sidebar › "Show a summary line".
            bylines: if layout.summary_line { Bylines::Summary } else { Bylines::Off },
            account: facts.account.clone(),
            browse,
        }
    }
}

impl Render for SidebarPane {
    /// The sidebar column as the library's v2 screen (D3): a
    /// [`SidebarModel`] built on every pane render, the screen's intents
    /// routed through [`SidebarPane::intent`]. The pane owns the one
    /// `ListState` the screen renders through, created once and kept; it
    /// resets on a regroup ([`SidebarPane::sync_list`]) and matches
    /// `screen_item_count` otherwise.
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        SIDEBAR_PANE_RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        #[cfg(feature = "probe")]
        #[cfg(test)]
        {
            self.renders += 1;
        }
        if crate::session::frame_trace_enabled() {
            TRACE_PANE_TICKS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        // One travel per frame (the scripted sweep feeds the accumulator;
        // a real wheel scrolls the library list directly).
        self.advance_sweep(window, cx);
        let user_scrolled = self.drain_wheel();
        if user_scrolled {
            cx.emit(SidebarEvent::Scrolled);
            self.close_row_detail(cx);
        }
        if self.gesture_active() {
            aui_motion::request_frame(window);
        }
        static FIRST_ROWS_DONE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
        let (visible_len, loading) = {
            let list = self.list.read(cx);
            (list.visible(&self.facts.list, cx).len(), list.loading())
        };
        if !loading && visible_len > 0 && !FIRST_ROWS_DONE.swap(true, std::sync::atomic::Ordering::Relaxed) {
            crate::log::boot_mark(&format!("first-rows-painted rows={visible_len}"));
        }
        // The cached grouping (pinned rows lifted out of it) and its
        // flattened rows: the caller-owned list state is synced to their
        // length — `reset` after a regroup, `splice` after a local insert.
        let grouping = self.list.read(cx).grouping(&self.facts.list, cx);
        let rows = flatten_sidebar(&grouping, false);
        let model = self.model(cx);
        // Browse draws no session list: leave its state (and its scroll
        // offset) exactly as Sessions left it, so switching back lands where
        // the person was. Sessions syncs it to the rows; while loading the
        // screen draws skeleton rows the grouping does not have, and the
        // state follows the screen's count.
        if model.mode == Mode::Sessions {
            self.sync_list(&rows, &grouping, cx);
            let count = screen_item_count(&model);
            if self.list_state.item_count() != count {
                self.list_state.reset(count);
            }
        }
        // The one-shot reveal: outside activations only, never during a
        // gesture, a user scroll or a resize drag.
        if model.mode == Mode::Sessions && self.list_is_free() {
            if let Some(reveal_id) = self.reveal.clone() {
                self.reveal_row(&rows, &grouping, &reveal_id, cx);
            }
        }
        let pane = cx.entity().downgrade();
        let screen = sidebar_screen(Self::SIDEBAR_VIEW_ID, model, self.list_state.clone())
            .width(px(self.resize.width))
            .rename_textarea(&self.rename)
            // v3: the sidebar has no ground of its own — on the frame in the
            // column, on Floating in the peek card; the shell's bar carries
            // the toggle and the switch.
            .transparent()
            // Browse's right-click menus draw in the overlay window, over the
            // native page (`overlay.rs`).
            .external_menus(true)
            .on_intent(move |intent, window, cx| {
                let _ = pane.update(cx, |pane, cx| pane.intent(intent, window, cx));
            });
        // The pane's own rect, once per frame: the hover card's side seat
        // hangs off its right edge.
        let pane_report = cx.entity().downgrade();
        let wheel = cx.entity().downgrade();
        // A mode switch: the new rows arrive on FF's swap timing (80 ms
        // ease-out), the one motion the Sessions | Browse switch has beside
        // its indicator's slide. The pane is cached, so it asks for its own
        // next frame until the fade has run.
        let fade = match self.mode_fade_since {
            Some(since) => {
                let k = (cx.background_executor().now().duration_since(since).as_secs_f32() / MODE_FADE.as_secs_f32()).clamp(0.0, 1.0);
                if k < 1.0 {
                    aui_motion::request_frame(window);
                } else {
                    self.mode_fade_since = None;
                }
                aui_tokens::Easing::OUT.sample(k)
            }
            None => 1.0,
        };
        div()
            .size_full()
            .opacity(fade)
            // A real wheel over the sidebar is the person's scroll: it
            // disarms a pending reveal (theirs wins) and dismisses the group
            // menu and the hover card, like the scripted sweep does. The
            // library list scrolls itself; this only listens.
            .on_scroll(move |_, _, cx| {
                let _ = wheel.update(cx, |pane, cx| pane.note_wheel(cx));
            })
            .on_children_prepainted(move |bounds, _, cx| {
                if let Some(first) = bounds.first() {
                    let bounds = *first;
                    let _ = pane_report.update(cx, |pane, _| pane.detail.pane_bounds = Some(bounds));
                }
            })
            .child(screen)
    }
}

/// The billing-tier provider's plan label (`ProviderTrait::BillingTier`)
/// for the footer and its menu, or `None` while
/// the tier is unknown: the footer never reads "Plan unknown".
pub(crate) fn tier_plan_label(tier: Option<&Tier>) -> Option<String> {
    match tier {
        Some(Tier::Unavailable(_)) | None => None,
        Some(tier) => Some(tier.footer_label()),
    }
}

/// The nav row ids the screen reports back through `SidebarIntent::Nav`.
pub(crate) const NAV_PROJECTS: &str = "projects";
pub(crate) const NAV_SKILLS: &str = "skills";
/// The sidebar's "Needs you" filter row (task 3.4).
pub(crate) const NAV_NEEDS_YOU: &str = "needs-you";

/// A Browse tab's id as the screen's stable row key, and back.
pub(crate) fn browse_tab_key(id: crate::browser::TabId) -> String {
    format!("tab-{}", id.0)
}

pub(crate) fn browse_tab_id(key: &str) -> Option<crate::browser::TabId> {
    key.strip_prefix("tab-")?.parse().ok().map(crate::browser::TabId)
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod tests;

/// The footer's `(name, email, initial, plan, tile)`: the connected account
/// of `preferred` (the new-session provider), else of the first connected
/// enabled provider in the one provider order; "Checking providers…" while nothing
/// has been probed (the tile spins); "No provider connected" otherwise (the
/// tile's amber dot: the provider problem). Muse is one
/// provider among three here, never the app's account. Pure, so tests
/// drive it.
pub(crate) fn footer_identity(
    statuses: &[crate::provider_status::ProviderStatus],
    preferred: &str,
    muse_plan: impl Fn() -> String,
) -> (String, String, String, String, AccountStatus) {
    use crate::provider_status::{Auth as ProviderAuth, Headline};
    use crate::providers::ProviderId;
    let connected = |status: &&crate::provider_status::ProviderStatus| {
        status.enabled && matches!(status.auth, ProviderAuth::SignedIn { .. })
    };
    let chosen = statuses
        .iter()
        .filter(connected)
        .find(|status| status.provider.as_str() == preferred)
        .or_else(|| ProviderId::all().into_iter().find_map(|id| statuses.iter().filter(connected).find(|s| s.provider == id)));
    if let Some(status) = chosen {
        if let ProviderAuth::SignedIn { email, plan, .. } = &status.auth {
            let name = email.clone().unwrap_or_else(|| status.provider.label().to_owned());
            let initial = name.chars().next().map(|c| c.to_uppercase().to_string()).unwrap_or_default();
            // The billing-tier provider's plan reads its tier card first.
            let plan = if status.provider.has(provider::ProviderTrait::BillingTier) {
                Some(muse_plan()).filter(|label| !label.is_empty()).or_else(|| plan.clone())
            } else {
                plan.clone()
            };
            return (name, email.clone().unwrap_or_default(), initial, plan.unwrap_or_default(), AccountStatus::Ready);
        }
    }
    let checking = statuses.iter().filter(|s| s.enabled).all(|s| s.headline() == Headline::Checking);
    let (name, tile) = if checking && !statuses.is_empty() {
        ("Checking providers…", AccountStatus::Checking)
    } else {
        ("No provider connected", AccountStatus::Attention)
    };
    (name.to_owned(), String::new(), "?".to_owned(), String::new(), tile)
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod footer_identity_tests {
    use super::footer_identity;
    use aui::screens::sidebar::AccountStatus;
    use crate::provider_status::{Auth, Installed, ProviderStatus};
    use crate::providers::ProviderId;

    fn status(id: ProviderId, auth: Auth) -> ProviderStatus {
        let mut status = ProviderStatus::checking(id);
        status.installed = Installed::yes("1.0", "/bin/x");
        status.auth = auth;
        status.checked_at = Some(1);
        status
    }

    fn signed_in(email: &str, plan: &str) -> Auth {
        Auth::SignedIn { email: Some(email.into()), plan: Some(plan.into()), method: None, source: None }
    }

    /// Muse signed out, Claude Code and Codex connected: the footer names
    /// the new-session provider's account, not "Not signed in".
    #[test]
    fn a_signed_out_muse_is_not_the_apps_account() {
        let statuses = [
            status(ProviderId::Muse, Auth::SignedOut),
            status(ProviderId::ClaudeCode, signed_in("ada@example.com", "Claude Max")),
            status(ProviderId::Codex, signed_in("bo@example.com", "prolite")),
        ];
        let (name, _, initial, plan, tile) = footer_identity(&statuses, "codex", String::new);
        assert_eq!((name.as_str(), initial.as_str(), plan.as_str()), ("bo@example.com", "B", "prolite"));
        assert_eq!(tile, AccountStatus::Ready);
        let (name, ..) = footer_identity(&statuses, "muse", String::new);
        assert_eq!(name, "ada@example.com", "a signed-out preferred provider falls through to the first connected");
    }

    #[test]
    fn nothing_connected_says_so_without_naming_a_provider() {
        let statuses = [status(ProviderId::Muse, Auth::SignedOut), status(ProviderId::Codex, Auth::SignedOut)];
        let none = footer_identity(&statuses, "muse", String::new);
        assert_eq!((none.0.as_str(), none.4), ("No provider connected", AccountStatus::Attention), "the amber dot, never a red tile");
        let checking = [ProviderStatus::checking(ProviderId::Muse), ProviderStatus::checking(ProviderId::Codex)];
        let probing = footer_identity(&checking, "muse", String::new);
        assert_eq!((probing.0.as_str(), probing.4), ("Checking providers…", AccountStatus::Checking), "the tile spins");
    }
}


/// A task folder's state and face (owner 8 Nov: round faces
/// with the word): needs you, then paused while the person drives, then
/// typing or reading while it works, else done.
pub(crate) fn task_face_for(waiting: bool, held: bool, running: bool, typing: bool) -> (AgentState, aui::browse::TaskFace) {
    use aui::browse::TaskFace;
    if waiting {
        (AgentState::Waiting, TaskFace::NeedsYou)
    } else if held {
        (AgentState::Running, TaskFace::Paused)
    } else if running && typing {
        (AgentState::Running, TaskFace::Typing)
    } else if running {
        (AgentState::Running, TaskFace::Reading)
    } else {
        (AgentState::Idle, TaskFace::Done)
    }
}

#[cfg(feature = "probe")]
#[cfg(test)]
mod task_face_tests {
    use super::task_face_for;
    use aui::browse::TaskFace;

    #[test]
    fn needs_you_wins_then_paused_then_work_then_done() {
        assert_eq!(task_face_for(true, true, true, true).1, TaskFace::NeedsYou);
        assert_eq!(task_face_for(false, true, true, true).1, TaskFace::Paused);
        assert_eq!(task_face_for(false, false, true, true).1, TaskFace::Typing);
        assert_eq!(task_face_for(false, false, true, false).1, TaskFace::Reading);
        assert_eq!(task_face_for(false, false, false, false).1, TaskFace::Done);
        assert_eq!(TaskFace::Done.status_word(), "done");
    }
}

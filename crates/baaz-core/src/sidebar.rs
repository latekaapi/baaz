//! The sessions sidebar's model (spec §3.7).
//!
//! `session/list` filtered to the workspace gives identity and timestamps;
//! `~/.local/share/muse/session-index.db` gives the words a person can read.
//! This module joins the two into [`SessionEntry`] rows: their state, words,
//! order, chains and buckets. The app's `sidebar` module projects them onto
//! the library's rows and groupings (`SessionSummary`, `Grouping`).
//!
//! Everything here is pure: a list in, rows out. The application owns the
//! fetching.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Local, TimeZone, Utc};

use crate::index::IndexEntry;
use crate::list_cache::ListedRow;
use crate::providers::ProviderId;
use provider::facts::Attention;
#[cfg(test)]
use crate::projects::Projects;
use crate::sessions::SessionMeta;

/// What a session with nothing to be called is called.
///
/// The last resort, and what a whole sidebar reads when every step before it
/// comes up empty. Each of those steps is a real fact about the session.
pub const UNNAMED: &str = "New session";

/// The label the header crumb and the window title show for a row: while a
/// generated title is in flight and the session has no better name yet,
/// the pending placeholder — otherwise the row's own label. A session that
/// already reads from its first prompt keeps that prompt; only an untitled
/// row borrows the placeholder, so the crumb never flickers between two
/// real labels.
pub fn display_label(label: &str, title_pending: bool) -> &str {
    if title_pending && label == UNNAMED {
        PLACEHOLDER_NAMING
    } else {
        label
    }
}

/// The second line while a generated title is still being written.
pub const PLACEHOLDER_NAMING: &str = "Naming this session…";

/// What a session is doing, from the person's side (task 3.1): the one
/// answer [`SessionEntry::session_state`] gives, read by the row's mark, its
/// words, the project header and (stage 3) notifications and the badge.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionState {
    /// A turn is running and nothing waits on the person.
    Working,
    /// The session cannot go on without the person.
    NeedsYou(NeedKind),
    /// A turn finished and the person has not read it to the end.
    DoneUnread,
    /// The last turn ended in an error.
    Failed,
    /// Nothing to report.
    Idle,
}

impl SessionState {
    /// How strongly a project header must show this state when it rolls
    /// several sessions up (task 3.2): what needs the person first, then
    /// what went wrong, then what is running, then what is unread.
    fn strength(self) -> u8 {
        match self {
            SessionState::NeedsYou(_) => 4,
            SessionState::Failed => 3,
            SessionState::Working => 2,
            SessionState::DoneUnread => 1,
            SessionState::Idle => 0,
        }
    }

}

/// The strongest state among `rows`, or `None` when every one is idle (or
/// there are none): a project header rolls its sessions up to this.
pub fn strongest_state<'a>(rows: impl IntoIterator<Item = &'a SessionEntry>) -> Option<SessionState> {
    rows.into_iter().map(SessionEntry::session_state).filter(|s| *s != SessionState::Idle).max_by_key(|s| s.strength())
}

/// What a [`SessionState::NeedsYou`] session waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NeedKind {
    /// A tool call waits for an approval.
    Approval,
    /// A question waits for an answer.
    Question,
}

/// One row of the sidebar, joined from the wire, the local index and
/// Baaz's own overrides.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionEntry {
    /// The Muse session id.
    pub id: String,
    /// What to call it: see [`SessionEntry::join`].
    pub label: String,
    /// Last activity, as a local time.
    pub updated: DateTime<Local>,
    /// When the session was created: the Sort by "Created" key.
    pub created: DateTime<Local>,
    /// Whether this host reports the session as running.
    pub running: bool,
    /// Completed turns, shown on the meta line.
    pub turns: u64,
    /// Hidden from this window's list: a side session, a browser chat, one
    /// another client made, or an empty one "Clear empty sessions" took out.
    pub hidden: bool,
    /// Pinned to the top of the date view, in its own group.
    pub pinned: bool,
    /// Archived out of the list (Settings › Archived brings it back; the
    /// view menu's "Show archived" lists it).
    pub archived: bool,
    /// The muted second line: the last summary when one exists, else the
    /// first prompt — but only when the row's label does not already say it
    /// (a user-given name, or a Muse title that is not that prompt retold).
    /// Otherwise the row carries the turns meta alone, never a repeated
    /// first line.
    pub description: String,
    /// A `--replay` capture, labelled by file rather than by the index. No
    /// store source speaks for its label, so a rejoin keeps it.
    pub replayed: bool,
    /// Which provider serves this session. The app's `SessionRow::summary` turns it into
    /// the row's provider mark, and the list merge keeps the rows of
    /// providers that keep no list of their own
    /// ([`provider::ProviderTrait::NativeSessionList`]) — a listing never names them.
    pub provider: ProviderId,
    /// Named with `/name` or the row's pencil. A named session with no turns
    /// is somebody's draft, not noise, so the empty filter leaves it alone.
    pub named: bool,
    /// Whether anything but the fallback was found, which is what tells the
    /// application a `session/read` is worth making (finding F10).
    pub needs_title: bool,
    /// Set at join time when the wire (or the index) itself marks this row
    /// as one of Baaz's throwaway title/summary side sessions — the
    /// side-session prompt prefix or the side workspace — with no local
    /// record — or, the same way, as a session another client made
    /// ([`made_by_another_client`]). What keeps such a row hidden across a restart, a scratch
    /// state dir, a relay lane, or a store that never saw it start:
    /// `hidden` is re-derived from this flag on every join and rejoin, and
    /// the app's side-session checks read it beside the explicit record.
    pub side_marker: bool,
    /// A generated title is in flight for this session (auto-titles): the
    /// second line reads the pending placeholder until it lands. Owned by
    /// the titler, which sets it on `turn/started` and clears it on harvest,
    /// timeout or failure; the ladder below reads it, nothing else writes it.
    pub title_pending: bool,
    /// The user's last request in this session, as the free byline excerpt
    /// saw it: the ask half of the two-line byline (auto-summaries). `None`
    /// is "no byline yet" — the ladder falls through to the preview text.
    /// Owned by the byline recorder; the ladder below reads it.
    pub last_ask: Option<String>,
    /// The row's own derived workspace branch (`Session.branch`, muse 1.2.1),
    /// shown on the meta line. The live-change signal stays
    /// `session/branchChanged`; this is the index's last derived value.
    pub branch: Option<String>,
    /// How many commands this session's agent started in Baaz's terminal
    /// still run. Stamped by the window from the terminal
    /// host's task book on every list build — never stored, never on the
    /// wire — and read by the app's `SessionEntry::summary` for the row's
    /// "N commands".
    pub tasks_running: u32,
    /// The other Mac app this session's agent is using through Baaz's
    /// desktop tools, from its first act until its turn ends. Stamped by
    /// the window on every list build — never stored, never on the wire —
    /// and read by the app's row status (`using <App>`).
    pub using_app: Option<String>,
    /// How many web pages (tabs of its own) this session owns. Stamped by the window from the browser's tab ownership on
    /// every list build — never stored, never on the wire — and read by the
    /// app's `SessionEntry::summary` for the row's "N pages".
    pub pages: u32,
    /// The pull request of this row's branch, when the
    /// Changes pane has read one for the row's folder and branch. Stamped
    /// by the window from the session list's PR book on every list build
    /// — never stored, never on the wire — and read by the app's
    /// `SessionEntry::summary`, where it rides the branch.
    pub pull_request: Option<crate::git_ops::RowPr>,
    /// The latest message another session sent this one that the person has
    /// not read yet, as its row's context line says it ("Message from
    /// `<session>` · `<first line>`"). Stamped by the window from
    /// the session list's marks on every list build — never stored, never
    /// on the wire — and read by the app's `SessionEntry::summary`.
    pub message: Option<String>,
    /// Placed locally at `session/start`: the wire lists a session only
    /// after its log flushes on `turn/completed`, so the window holds this
    /// row meanwhile. [`merge_session_list`] keeps it until the wire lists
    /// its id, then the joined wire row replaces it.
    pub local: bool,
    /// Provisional: built from the local index before `session/list` lands,
    /// carrying only what the index knows (a label and a time) — never turn
    /// counts, running state or the status verb. The app's `SessionRow::summary` leaves the
    /// status line unset for these rows (the library renders that as empty
    /// space at the same height), and the first `session/list` reply replaces
    /// them wholesale. Exempt from the empty filter: their emptiness is
    /// unknown, and filtering on it would keep the sidebar empty until the
    /// wire answers — but only labelled index entries ever become provisional,
    /// which is what keeps the index's own zero-turn rows out.
    pub provisional: bool,
    /// The row's turn count is not known yet: a boot row built from the
    /// index alone, which knows no turn count, so the empty filter leaves
    /// it alone. A boot row joined from the saved `session/list` knows its
    /// turns and is filtered like the row the reply will bring.
    pub turns_unknown: bool,
    /// The row's `workspace_root`: canonicalized when the path exists,
    /// verbatim otherwise. What project resolution reads — never the current
    /// project, so a worktree session keeps its own folder.
    pub workspace: Option<String>,
    /// The resolved project id: the stored one when it still names a
    /// project, else the adoption whose root equals [`Self::workspace`].
    /// `None` is unfiled.
    pub project: Option<String>,
    /// The resolved project's display name, for the context line's
    /// `project · branch` fallback. Resolved beside [`Self::project`];
    /// `None` renders the branch alone (or empty space with neither).
    pub project_name: Option<String>,
    /// What waits on the person (the listing's or a status broadcast's
    /// attention): a pending approval or question parked on a session other
    /// than the open one. Absence is a non-assertion — nothing pending, or
    /// a row whose pending source declined to answer.
    pub attention: Vec<Attention>,
    /// The pending approval's exact command, when the open session holds
    /// one: the context line's first priority, and what the status line's
    /// `Needs approval` stands on. The wire carries flags only, never text,
    /// so this is live from the open view's fold and `None` everywhere
    /// else — a closed session with the flag still reads `Needs approval`,
    /// over its byline.
    pub approval_command: Option<String>,
    /// The pending question's prompt, when the open session holds one: the
    /// context line when no approval is pending, and the `Asked` status
    /// line's quoted words. Live from the open view's fold, like
    /// [`Self::approval_command`].
    pub pending_question: Option<String>,
    /// When the running turn started, for the `Working` status line's
    /// elapsed (`Working · 14m`). Set on `turn/started`, overtaken by the
    /// next `session/list` rejoin; `None` falls back to [`Self::updated`].
    pub turn_started: Option<DateTime<Local>>,
    /// The last turn's terminal error message, when it failed: what the
    /// `Failed` status line stands on. Recorded from `turn/completed`'s
    /// `error` (terminal `"failed"`), cleared by the next turn's start or
    /// its success.
    pub last_error: Option<String>,
    /// A turn finished here while nobody was reading it: set when a turn
    /// ends anywhere but the open session scrolled to its end, cleared when
    /// that session is opened and read to its end (task 3.1). Persisted in
    /// the cache half of the store (`SessionMeta::unread`); losing it reads
    /// as "nothing unread", never as everything unread.
    pub unread: bool,
}

/// The row's time: content activity, never the server's resume-stamped clock.
/// muse bumps `session/list`'s `updated_at` on `session/resume` — the leased
/// touch that regenerates the view sidecar — which dragged a merely-opened
/// row to the top reading "now". `last_activity_at` (muse 1.3.0) moves only
/// on content and never precedes `created_at`, so the row sorts and reads by
/// it; with no content record yet it falls back to `created_at`, which a
/// resume cannot advance either. `updated_at` stays deliberately unread.
fn activity_time(session: &ListedRow) -> DateTime<Local> {
    session
        .last_activity_at
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(parse_time)
        .unwrap_or_else(|| parse_time(&session.created_at))
}

/// A Muse row's label, best first — the one ladder the list join, the boot
/// rows and the app's `Harness::rejoin` all read, so a row never reads
/// one thing before the list lands and another after it (and its search
/// row is not rewritten each time it flips — 63 rows a launch on the
/// owner's store, docs/51 §8). `wire` is the `session/list` row when one is
/// known; see [`SessionEntry::join`] for the order and why.
pub fn label_ladder<'a>(
    meta: Option<&'a SessionMeta>,
    wire: Option<&'a ListedRow>,
    index: Option<&'a IndexEntry>,
) -> Option<&'a str> {
    fn pick(value: Option<&str>) -> Option<&str> {
        value.map(str::trim).filter(|s| !s.is_empty())
    }
    let stored = meta.map(crate::titles::TitleSources::of).unwrap_or_default();
    // Muse's own `name` is not here: Muse 1.4 gives every session a random
    // two-word name ("flax-deneb") and the list never says which were typed
    // by a person, so a name there labelled every untitled row with noise
    // (owner, 2026-11-12). Baaz's own rename is `meta.name`, above.
    //
    // The provider's title and the first prompt come as a pair from the
    // freshest reader that says either: the wire row, else Muse's index (a
    // cached copy, older than the wire), else the stored row. A first
    // message from a lead or from Baaz labels the row by its own words
    // (docs/90 5.4).
    let wire_pair = (
        pick(wire.and_then(|w| w.title.as_deref())),
        pick(wire.and_then(|w| w.first_user_prompt.as_deref()).map(crate::origin::words)),
    );
    let index_pair = (
        pick(index.map(|i| i.title.as_str())).filter(|t| !t.eq_ignore_ascii_case(UNNAMED)),
        pick(index.and_then(|i| i.first_user_prompt.as_deref())),
    );
    let (provider, first_prompt) = [wire_pair, index_pair]
        .into_iter()
        .find(|pair| pair.0.is_some() || pair.1.is_some())
        .unwrap_or((stored.provider, stored.first_prompt));
    let sources = crate::titles::TitleSources { provider, first_prompt, ..stored };
    crate::titles::shown_title(&sources).map(|(_, title)| title)
}

/// Whether Muse's index says another client made this session — the `muse`
/// CLI (a `muse exec` script, a relay lane, a terminal session) or another
/// app — and nothing in Baaz's store says the person has used it here.
///
/// Muse keeps one session list for every client on the Mac, so without this
/// Baaz drew all of them: 2,874 rows on the owner's Mac on 12 Nov 2026, of
/// which Baaz made 187 and a scripted exam run 1,450. Claude Code and Codex
/// only ever show what Baaz started or the person imported; this puts Muse on
/// the same footing. Such a row is treated like a side session: no row, no
/// search entry, no title call.
///
/// Unknown never hides: an older Muse or a cache from before the field
/// reads `created_by: None` and keeps today's behaviour.
///
/// A session in a temp folder is a scripted or disposable run whoever made
/// it — the rule Import applies to Claude Code and Codex (`import::under_temp`)
/// — except the running Baaz's own state dir, so a check run still lists
/// what it starts. A person's own session without a project runs in
/// `~/baaz-sessions`, never a temp folder.
pub fn made_by_another_client(index: Option<&IndexEntry>, workspace: Option<&str>, meta: Option<&SessionMeta>) -> bool {
    let other_client = index.and_then(|i| i.created_by.as_deref()).is_some_and(|creator| !is_baaz_client(creator));
    if !other_client && !workspace.is_some_and(is_scripted_root) {
        return false;
    }
    !used_here(meta)
}

/// Whether the person has adopted this session in Baaz: named, pinned, put
/// in a project, titled or handed off. A recorded byline is no evidence —
/// until 12 Nov 2026 merely opening a row wrote one, so the exam runs the
/// owner clicked to ask about carried one.
pub fn used_here(meta: Option<&SessionMeta>) -> bool {
    meta.is_some_and(|m| {
        let set = |v: &Option<String>| v.as_deref().is_some_and(|s| !s.trim().is_empty());
        m.pinned
            || set(&m.name)
            || set(&m.project)
            || set(&m.generated_title)
            || set(&m.handoff_from)
            || set(&m.handoff_to)
    })
}

/// Whether Baaz's own store holds a session its provider lists (Muse) —
/// the one rule that puts a Muse row in the sidebar, search and the
/// Add-project suggestions (docs/90 9.1, D21): Baaz made it or adopted it
/// in this state (`recorded`: a provider record, written when Baaz creates
/// a session or opens it by id), or the person gave it
/// facts here ([`used_here`]). Muse's own index — every client's sessions
/// on the Mac, kept across a wiped Baaz state — is never enough: a fresh
/// state shows nothing it did not make, the footing Claude Code and Codex
/// were always on.
pub fn held_here(recorded: bool, meta: Option<&SessionMeta>) -> bool {
    recorded || used_here(meta)
}

/// The folders the shown sessions ran in that no project holds, newest
/// first, with how many shown sessions ran there: what the Add-project
/// palette suggests. Only rows the sidebar shows count,
/// so a folder seen only in another client's (or a wiped install's)
/// sessions is never offered.
pub fn shown_workspaces(rows: &[SessionEntry]) -> Vec<(String, usize)> {
    let mut by_root: HashMap<&str, (usize, DateTime<Local>)> = HashMap::new();
    for row in rows.iter().filter(|row| row.project.is_none() && !row.hidden && !row.side_marker) {
        let Some(root) = row.workspace.as_deref() else { continue };
        let slot = by_root.entry(root).or_insert((0, row.updated));
        slot.0 += 1;
        slot.1 = slot.1.max(row.updated);
    }
    let mut out: Vec<(&str, usize, DateTime<Local>)> =
        by_root.into_iter().map(|(root, (count, newest))| (root, count, newest)).collect();
    out.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.0.cmp(b.0)));
    out.into_iter().map(|(root, count, _)| (root.to_owned(), count)).collect()
}

/// Whether `root` is a temp folder (or under one) other than this run's own
/// state dir.
fn is_scripted_root(root: &str) -> bool {
    static ROOTS: std::sync::OnceLock<Vec<String>> = std::sync::OnceLock::new();
    let roots = ROOTS.get_or_init(crate::import::temp_roots);
    if !crate::import::under_temp(root, roots) {
        return false;
    }
    let own = crate::projects::canonical_cached(&crate::store::support_dir().to_string_lossy());
    let here = crate::projects::canonical_cached(root);
    !(here == own || here.starts_with(&format!("{}/", own.trim_end_matches('/'))))
}

/// The `clientInfo.name`s Baaz has started Muse sessions under: `baaz`
/// ([`crate::conn::CLIENT_NAME`]), its check and test builds (`baaz_check`,
/// `baaz_t2`) and its first name, `harness`.
fn is_baaz_client(name: &str) -> bool {
    name.starts_with(crate::conn::CLIENT_NAME) || name == "harness"
}

impl SessionEntry {
    /// A row a person can see: not hidden, archived or a throwaway side
    /// session. The one rule for what the window counts and announces and
    /// what a paired phone is ever sent.
    pub fn shown(&self) -> bool {
        !self.hidden && !self.archived && !self.side_marker
    }

    #[cfg(feature = "probe")]
    /// Join one `session/list` row with what the index and the store know.
    ///
    /// The title, best first (finding F10). Since muse 1.2.1 the row itself
    /// carries what only the index used to know, so the row's own copies come
    /// before the index's — and the index stays as the fallback for older
    /// rows whose list entries predate the derivation:
    ///
    /// 1. the name someone gave it with `/name` or the row's pencil;
    /// 2. the automatically generated title;
    /// 3. the row's own `title`;
    /// 4. the row's own `first_user_prompt`;
    /// 5. the index's generated `title`;
    /// 6. the index's `first_user_prompt`;
    /// 7. the transcript's first user prompt — else its first `userShell`
    ///    command when the session has no user text at all — cached in the
    ///    store by the application after a `session/read` or straight from
    ///    the open transcript;
    /// 8. [`UNNAMED`].
    ///
    /// Muse's served `name` and the index's `session_name` are never a label:
    /// Muse 1.4 names every session at random and says nowhere which names a
    /// person chose.
    ///
    /// The session id is never a title. "Session 01a081ef" tells a person
    /// nothing they can act on, and it reads like something went wrong.
    pub fn join(
        session: &ListedRow,
        index: Option<&IndexEntry>,
        meta: Option<&SessionMeta>,
        projects: &crate::projects::Projects,
    ) -> Self {
        Self::join_cached(session, index, meta, projects, &mut crate::projects::CanonicalCache::default())
    }

    /// [`Self::join`], reading every workspace root through `cache` so a
    /// refresh of many rows sharing few roots pays one `canonicalize` per
    /// distinct root. Row-for-row identical to [`Self::join`]: the cache is
    /// a pure memo within the pass.
    pub fn join_cached(
        session: &ListedRow,
        index: Option<&IndexEntry>,
        meta: Option<&SessionMeta>,
        projects: &crate::projects::Projects,
        cache: &mut crate::projects::CanonicalCache,
    ) -> Self {
        let name = meta.and_then(|m| m.name.as_deref()).map(str::trim).filter(|s| !s.is_empty());
        let label = label_ladder(meta, Some(session), index);
        // A user-given name always earns the first prompt below it; any other
        // label earns it only when it does not already say it (see
        // `describe`): Muse writes whole first prompts into the index title,
        // and Baaz's derived title is cut from the prompt the same
        // way, so comparing the fallthrough alone misses both.
        let user_named = name.is_some();
        let text = label.unwrap_or(UNNAMED);
        let workspace = session.workspace_root.as_deref().map(|root| cache.get(root));
        // A missing root resolves nowhere: the row falls back to "Other
        // workspaces" while the adoption stays in the store.
        let resolved = projects.resolve_available_cached(
            session.workspace_root.as_deref(),
            meta.and_then(|m| m.project.as_deref()),
            cache,
        );
        let project = resolved.as_ref().map(|p| p.id.clone());
        let project_name = resolved.as_ref().map(|p| p.name.clone());
        // A side session hides from the wire alone: the prompt prefix or
        // the side workspace marks it with no local record, so one started
        // by any other state dir never draws a row here.
        let side_marker = crate::titles::looks_like_side_session(
            session.first_user_prompt.as_deref(),
            session.workspace_root.as_deref(),
        ) || made_by_another_client(index, session.workspace_root.as_deref(), meta);
        Self {
            id: session.session_id.clone(),
            label: one_line(text),
            updated: activity_time(session),
            created: parse_time(&session.created_at),
            running: session.running(),
            // A destination's wire count includes its hidden pack
            // exchange; the row matches the transcript (§8.4).
            turns: visible_turns(
                session.turn_count,
                meta.and_then(|m| m.handoff_from.as_deref()).map(str::trim).is_some_and(|s| !s.is_empty()),
            ),
            hidden: meta.is_some_and(|m| m.hidden) || side_marker,
            pinned: meta.is_some_and(|m| m.pinned),
            archived: meta.is_some_and(|m| m.archived),
            description: with_handoff_origin(
                describe(meta, index, text, user_named),
                meta.and_then(|m| m.handoff_from_provider.as_deref()),
            ),
            last_ask: meta
                .and_then(|m| m.last_ask.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            replayed: false,
            provider: ProviderId::native_lister(),
            named: name.is_some(),
            needs_title: label.is_none(),
            side_marker,
            title_pending: false,
            local: false,
            provisional: false,
            turns_unknown: false,
            workspace,
            project,
            project_name,
            attention: session.attention(),
            approval_command: None,
            pending_question: None,
            turn_started: None,
            // The last turn's terminal error, persisted across restarts: a
            // failure Baaz recorded (see `apply_turn_outcome`) still
            // reads `Failed` after one.
            last_error: meta
                .and_then(|m| m.last_error.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            unread: meta.is_some_and(|m| m.unread),
            branch: session.branch.clone(),
            tasks_running: 0,
            using_app: None,
            pages: 0,
            pull_request: None,
            message: None,
        }
    }

    /// One provisional row from the local index, before `session/list` lands.
    ///
    /// Only what the index knows: the label through [`IndexEntry::label`]'s
    /// own ladder (no second ladder invented here), the time from
    /// `updated_at_us`, and the workspace for project resolution. The store
    /// overrides that the real rows get (hidden / pinned / archived, the
    /// name, the byline halves) apply here too, so a hidden session never
    /// flashes into view. Everything the wire owns stays at its zero value —
    /// `turns: 0`, idle, no attention, no branch, no error — and
    /// the app's `SessionRow::summary` leaves the status line unset for these rows, so
    /// none of those zeroes ever renders.
    ///
    /// `None` (no row) when the index entry carries no label: with no name,
    /// no title and no first prompt the row would read [`UNNAMED`] with an
    /// unknown turn count, and the empty filter would hide it the moment the
    /// wire answered — the index's own zero-turn rows are exactly these, so
    /// leaving them out keeps the provisional list close to the real one.
    ///
    /// `needs_title` stays false on purpose: nothing may spend a
    /// `session/read` on a row the wire has not listed yet, and a read now
    /// would mark the id titled so the real row never earned one either.
    pub fn provisional(
        session_id: &str,
        index: &IndexEntry,
        meta: Option<&SessionMeta>,
        projects: &crate::projects::Projects,
        cache: &mut crate::projects::CanonicalCache,
    ) -> Option<Self> {
        let name = meta.and_then(|m| m.name.as_deref()).map(str::trim).filter(|s| !s.is_empty());
        let text = label_ladder(meta, None, Some(index))?;
        let user_named = name.is_some();
        let updated = index
            .updated_at_us
            .and_then(DateTime::from_timestamp_micros)
            .map(|t| t.with_timezone(&Local))
            .unwrap_or_else(|| Local.from_utc_datetime(&DateTime::<Utc>::UNIX_EPOCH.naive_utc()));
        let workspace = index.workspace_root.as_deref().map(|root| cache.get(root));
        let resolved = projects.resolve_available_cached(
            index.workspace_root.as_deref(),
            meta.and_then(|m| m.project.as_deref()),
            cache,
        );
        let project = resolved.as_ref().map(|p| p.id.clone());
        let project_name = resolved.as_ref().map(|p| p.name.clone());
        // Same wire-alone rule as the joined rows, from what the index
        // knows — so a side session never flashes into view before the
        // wire answers either.
        let side_marker = crate::titles::looks_like_side_session(
            index.first_user_prompt.as_deref(),
            index.workspace_root.as_deref(),
        ) || made_by_another_client(Some(index), index.workspace_root.as_deref(), meta);
        Some(Self {
            id: session_id.to_owned(),
            label: one_line(text),
            updated,
            created: updated,
            running: false,
            turns: 0,
            hidden: meta.is_some_and(|m| m.hidden) || side_marker,
            pinned: meta.is_some_and(|m| m.pinned),
            archived: meta.is_some_and(|m| m.archived),
            description: with_handoff_origin(
                describe(meta, Some(index), text, user_named),
                meta.and_then(|m| m.handoff_from_provider.as_deref()),
            ),
            last_ask: meta
                .and_then(|m| m.last_ask.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            replayed: false,
            provider: ProviderId::native_lister(),
            named: name.is_some(),
            needs_title: false,
            side_marker,
            title_pending: false,
            local: false,
            provisional: true,
            turns_unknown: true,
            workspace,
            project,
            project_name,
            attention: Vec::new(),
            approval_command: None,
            pending_question: None,
            turn_started: None,
            last_error: meta
                .and_then(|m| m.last_error.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            unread: meta.is_some_and(|m| m.unread),
            branch: None,
            tasks_running: 0,
            using_app: None,
            pages: 0,
            pull_request: None,
            message: None,
        })
    }

    /// One provider-lane row from the local record, joined with Baaz's own
    /// overrides exactly like a wire row: the name, the generated title,
    /// the byline halves and the hidden/pinned/archived flags all read the
    /// same store a muse row reads — only identity, workspace and recency
    /// come from the provider record, because `session/list` never names
    /// these sessions.
    ///
    /// The label is the session row's own title ([`SessionMeta::title`]:
    /// the name someone gave it, the chain's title, the generated title,
    /// the provider's own ack title, the first prompt this app sent, the
    /// transcript-derived title), else [`UNNAMED`]. `needs_title` stays
    /// false on purpose: the derived title for these rows is the first
    /// prompt, already held, and no `session/read` may ever spend itself on
    /// an id the muse wire never listed.
    pub fn provider_row(
        record: &crate::provider_sessions::ProviderSessionRecord,
        meta: Option<&SessionMeta>,
        projects: &crate::projects::Projects,
    ) -> Option<Self> {
        // A record naming a provider this build does not register is not
        // listed — never shown as some other provider's session.
        let provider = ProviderId::parse_known(&record.provider)?;
        let name = meta.and_then(|m| m.name.as_deref()).map(str::trim).filter(|s| !s.is_empty());
        let label = meta.and_then(SessionMeta::title);
        let user_named = name.is_some();
        let text = label.unwrap_or(UNNAMED);
        let updated = DateTime::from_timestamp_millis(record.updated_ms)
            .map(|t| t.with_timezone(&Local))
            .unwrap_or_else(crate::clock::now_local);
        // The record's own open time, so Sort by Created holds still while
        // its turns move `updated`; a record with none falls back to it.
        let created = Some(record.created_ms)
            .filter(|ms| *ms > 0)
            .and_then(DateTime::from_timestamp_millis)
            .map(|t| t.with_timezone(&Local))
            .unwrap_or(updated);
        let workspace = record.workspace.as_deref().map(crate::projects::canonical_cached);
        let stored_project = meta.and_then(|m| m.project.as_deref());
        let resolved = projects.resolve_available(record.workspace.as_deref(), stored_project);
        let project = resolved.as_ref().map(|p| p.id.clone());
        let project_name = resolved.as_ref().map(|p| p.name.clone());
        Some(Self {
            id: record.session_id.clone(),
            label: one_line(text),
            updated,
            created,
            running: false,
            // A destination's record counts its hidden pack
            // acknowledgement; the row matches the transcript (§8.4). A
            // lone destination row reads this too, wherever it is shown.
            turns: visible_turns(
                record.turns,
                meta.and_then(|m| m.handoff_from.as_deref()).map(str::trim).is_some_and(|s| !s.is_empty()),
            ),
            hidden: meta.is_some_and(|m| m.hidden),
            pinned: meta.is_some_and(|m| m.pinned),
            archived: meta.is_some_and(|m| m.archived),
            description: with_handoff_origin(
                describe(meta, None, text, user_named),
                meta.and_then(|m| m.handoff_from_provider.as_deref()),
            ),
            last_ask: meta
                .and_then(|m| m.last_ask.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            replayed: false,
            provider,
            named: name.is_some(),
            needs_title: false,
            side_marker: false,
            title_pending: false,
            local: false,
            provisional: false,
            turns_unknown: false,
            workspace,
            project,
            project_name,
            attention: Vec::new(),
            approval_command: None,
            pending_question: None,
            turn_started: None,
            last_error: meta
                .and_then(|m| m.last_error.as_deref())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
            unread: meta.is_some_and(|m| m.unread),
            branch: None,
            tasks_running: 0,
            using_app: None,
            pages: 0,
            pull_request: None,
            message: None,
        })
    }

    #[cfg(feature = "probe")]
    /// The one row a `--replay` window shows: the capture it is reading.
    ///
    /// It is labelled by the file rather than by the index, because a replayed
    /// session is not one this host ever ran and the index has nothing to say
    /// about it. The timestamp is the deterministic clock, so two runs label
    /// the row the same way (see [`grouping_now`]). Its workspace is the
    /// capture's own `workspace_root`, so it groups where a live session of
    /// that root would.
    pub fn replayed(session_id: &str, capture: &std::path::Path, projects: &crate::projects::Projects) -> Self {
        let label = capture.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "capture".to_owned());
        let workspace = replay_workspace(capture).map(|root| crate::projects::canonical_str(&root));
        let resolved = workspace
            .as_deref()
            .and_then(|root| projects.resolve_available(Some(root), None));
        let project = resolved.as_ref().map(|p| p.id.clone());
        let project_name = resolved.as_ref().map(|p| p.name.clone());
        // A capture is labelled by file, never by the wire — but its
        // workspace still speaks: the same wire-alone rule as live rows.
        let side_marker = crate::titles::looks_like_side_session(None, workspace.as_deref());
        Self {
            id: session_id.to_owned(),
            label,
            updated: crate::clock::now_local(),
            created: crate::clock::now_local(),
            running: false,
            turns: 0,
            hidden: side_marker,
            pinned: false,
            archived: false,
            description: String::new(),
            replayed: true,
            provider: ProviderId::native_lister(),
            named: false,
            needs_title: false,
            side_marker,
            title_pending: false,
            last_ask: None,
            local: false,
            provisional: false,
            turns_unknown: false,
            workspace,
            project,
            project_name,
            attention: Vec::new(),
            approval_command: None,
            pending_question: None,
            turn_started: None,
            last_error: None,
            unread: false,
            branch: None,
            tasks_running: 0,
            using_app: None,
            pages: 0,
            pull_request: None,
            message: None,
        }
    }

    /// Whether this row is noise: no turns yet, not running, and nobody named
    /// it. **A new session has no row at all until its first message is
    /// sent** — this holds even for the session that is currently open (owner
    /// round: v0.1 prep task 3). It used to exempt the open session so a
    /// fresh draft stayed visible while being typed into, which is what made
    /// this row noise-free under muse 1.2.1 (the wire never listed a
    /// zero-turn session at all, so the exemption never fired for anything
    /// the person had not already typed a name into). muse 1.3.0 lists a
    /// zero-turn session like any other, and `load_sessions` merges
    /// `session/list` unfiltered — so the exemption started firing on every
    /// brand-new session the moment it opened, putting an "untitled, 0
    /// turns" row in the sidebar before a single word was sent. The reveal on
    /// first send still works without the exemption: [`local_started_row`]
    /// marks its row `running: true`, which already fails this check on its
    /// own.
    ///
    /// A row with a recorded ask has been sent to, and is never noise even
    /// at zero turns: a first turn that never settled (a dead permission
    /// channel, a crash) leaves `turns` at 0 once `running` reads false,
    /// and the row used to vanish under the person's feet (live,
    /// 2026-10-16). [`sent_to`] reads the same evidence off the stores.
    pub fn is_empty(&self) -> bool {
        self.turns == 0
            && !self.running
            && !self.named
            && self.last_ask.as_deref().map(str::trim).is_none_or(str::is_empty)
    }

    /// The session's one state (task 3.1): every mark, word and count that
    /// says what a session is doing reads this, so the dot and the text can
    /// no longer disagree. Total and ordered:
    ///
    /// 1. waiting on a person beats everything — an approval mid-turn is
    ///    `NeedsYou(Approval)`, never `Working` (the audit's "running dot +
    ///    needs approval text" row); an approval beats a question;
    /// 2. a running turn is `Working`;
    /// 3. the last turn's terminal error is `Failed`;
    /// 4. a turn that finished while nobody read it is `DoneUnread`;
    /// 5. anything else is `Idle`.
    pub fn session_state(&self) -> SessionState {
        if self.needs_approval() {
            SessionState::NeedsYou(NeedKind::Approval)
        } else if self.asked() {
            SessionState::NeedsYou(NeedKind::Question)
        } else if self.running {
            SessionState::Working
        } else if self.last_error.as_deref().map(str::trim).is_some_and(|s| !s.is_empty()) {
            SessionState::Failed
        } else if self.unread {
            SessionState::DoneUnread
        } else {
            SessionState::Idle
        }
    }

    /// The pending approval's command, trimmed, when the open session holds
    /// one.
    pub fn approval_text(&self) -> Option<&str> {
        self.approval_command.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }

    /// The pending question's prompt, trimmed, when the open session holds
    /// one.
    pub fn question_text(&self) -> Option<&str> {
        self.pending_question.as_deref().map(str::trim).filter(|s| !s.is_empty())
    }

    /// Fold a `session/statusChanged` broadcast into the row: the load state
    /// after the transition, and the attention flags after it. The flags
    /// ride present-only-when-nonempty, so an absent list clears — the
    /// broadcast is the whole truth, not a delta.
    pub fn apply_status_changed(&mut self, running: bool, attention: &[Attention]) {
        self.running = running;
        self.attention = attention.to_vec();
    }

    /// Fold a `turn/completed` terminal into the row: a failed turn records
    /// its error message for the `Failed` state; any other terminal stands
    /// a recorded error down (a retry's start clears it sooner, in
    /// `sync_row_live`). Blank messages record nothing.
    pub fn apply_turn_outcome(&mut self, failed: bool, error: Option<&str>) {
        if failed {
            if let Some(message) = error.map(str::trim).filter(|s| !s.is_empty()) {
                self.last_error = Some(message.to_owned());
            }
        } else if self.last_error.is_some() {
            self.last_error = None;
        }
    }

    /// Whether the row waits on a person for an approval: a live command on
    /// the open session, or the wire's `approvalPending` flag on any other.
    /// Unknown flag values never count (the schema declares the domain
    /// open; a future kind is not an approval).
    pub fn needs_approval(&self) -> bool {
        self.approval_text().is_some() || self.attention.contains(&Attention::ApprovalPending)
    }

    /// Whether the row asked a question: a live prompt on the open session,
    /// or the wire's `inputPending` flag on any other. Like
    /// [`Self::needs_approval`], unknown flags never count.
    pub fn asked(&self) -> bool {
        self.question_text().is_some() || self.attention.contains(&Attention::InputPending)
    }
}

#[cfg(feature = "probe")]
/// The `workspace_root` a `--replay` capture ran in: the first `session/…`
/// line's, or `None` when it carries none.
///
/// Captures are JSON-RPC with a direction prefix (`-->` for what the client
/// sent, `<--` for what the server said). The workspace travels in the known
/// shapes — `session/start`'s params, `session/started`'s session object, a
/// `session/branchChanged` observation — and only the first `session/…` line
/// counts: a capture is one session's story, and its root is where that story
/// starts. Best-effort like every file read: an unreadable capture is a row
/// with no workspace, never an error.
pub fn replay_workspace(capture: &std::path::Path) -> Option<String> {
    let text = std::fs::read_to_string(capture).ok()?;
    for line in text.lines() {
        let line = line.trim().trim_start_matches("-->").trim_start_matches("<--").trim();
        let value: serde_json::Value = serde_json::from_str(line).ok()?;
        if value.get("method").and_then(|m| m.as_str()).is_none_or(|m| !m.starts_with("session/")) {
            continue;
        }
        let params = value.get("params")?;
        for shape in [
            params.pointer("/session/workspaceRoot"),
            params.pointer("/session/workspace_root"),
            params.get("workspaceRoot"),
            params.get("workspace_root"),
        ] {
            if let Some(root) = shape.and_then(|v| v.as_str()).map(str::trim).filter(|s| !s.is_empty()) {
                return Some(root.to_owned());
            }
        }
        return None;
    }
    None
}

/// Merge a `session/list` reply with the rows the window placed locally.
///
/// A new session is listed only after its log flushes on `turn/completed`,
/// so the window holds a local row meanwhile: locals whose id the reply
/// does not contain survive (appended, still local), and a local whose id
/// is listed is dropped — the joined wire row already replaced it. The
/// visible list sorts newest-first downstream, so no order is promised here.
/// The row a `turn/started` inserts for a draft that never had one: the
/// first accepted turn makes the session real, titled from its prompt and
/// newest-dated, so the downstream newest-first sort puts it at the top of
/// its project group until the wire lists it.
pub fn local_started_row(
    session_id: &str,
    label: String,
    project: Option<String>,
    workspace: Option<String>,
    updated: DateTime<Local>,
) -> SessionEntry {
    SessionEntry {
        id: session_id.to_owned(),
        label,
        updated,
        created: updated,
        running: true,
        turns: 0,
        hidden: false,
        pinned: false,
        archived: false,
        description: String::new(),
        replayed: false,
        provider: ProviderId::native_lister(),
        named: false,
        needs_title: false,
        side_marker: false,
        title_pending: false,
        last_ask: None,
        local: true,
        provisional: false,
        turns_unknown: false,
        workspace,
        project,
        project_name: None,
        attention: Vec::new(),
        approval_command: None,
        pending_question: None,
        turn_started: Some(updated),
        last_error: None,
        unread: false,
        branch: None,
        tasks_running: 0,
        using_app: None,
        pages: 0,
        pull_request: None,
        message: None,
    }
}

/// Whether `session_id` has ever been sent to, by the stores' own
/// record: a byline ask in the overrides, or the first prompt a provider
/// lane noted on admission. Either means a person typed into it, so the
/// empty filter keeps its row even while `turns` still reads 0 — the
/// admission writes the first prompt before any turn settles.
pub fn sent_to(session_id: &str, overrides: &crate::sessions::Overrides) -> bool {
    let said = |value: Option<&str>| value.map(str::trim).is_some_and(|s| !s.is_empty());
    said(overrides.get(session_id).and_then(|m| m.last_ask.as_deref()))
        || said(overrides.get(session_id).and_then(|m| m.first_prompt.as_deref()))
}

/// The prompt a send may title `session_id`'s row from: none once a
/// generated title stands. [`first_send_update`] titles any zero-turn row
/// from its send, and a first turn that never settled keeps the row at
/// zero turns — so a retry (which resends the first prompt) put the raw
/// prompt back over the generated title, in the row and in the header that
/// reads it (live, 2026-10-16). The store's ladder ranks the generated
/// title above the prompt; a send must not reorder it.
pub fn send_title<'a>(session_id: &str, prompt: Option<&'a str>, overrides: &crate::sessions::Overrides) -> Option<&'a str> {
    let generated = overrides
        .get(session_id)
        .and_then(|m| m.generated_title.as_deref())
        .map(str::trim)
        .is_some_and(|s| !s.is_empty());
    // A worker's brief names its row by its task, never by its frame.
    prompt.filter(|_| !generated).map(crate::origin::words)
}

/// What `turn/started` does to a session's row that already existed with no
/// turns — muse 1.3.0 lists a zero-turn session in `session/list` like any
/// other row (see [`SessionEntry::is_empty`]'s doc), so the draft a first
/// send makes real is, as of that muse, already a wire entry rather than the
/// rowless gap [`local_started_row`] used to fill; the same can happen to a
/// `local` placeholder row too, if one was already sitting in the list under
/// an older path. Either shape is invisible until this runs: mark it
/// running, title it from the prompt when it carries no name of its own yet,
/// and date it `now` so the newest-first sort puts it at the top of its
/// project group — the same three facts [`local_started_row`] starts a fresh
/// row with.
///
/// A session that already has turns is never a first send — it is a later
/// turn on a session whose row is already showing — so it is left untouched
/// and this returns `false`. The caller reads the return to decide whether
/// the list needs invalidating and the sidebar reveal re-arming.
pub fn first_send_update(
    entry: &mut SessionEntry,
    prompt: Option<&str>,
    now: DateTime<Local>,
    handoff_dest: bool,
) -> bool {
    if entry.turns > 0 {
        return false;
    }
    entry.running = true;
    // A handoff destination is never titled from a send: the pack submit
    // reveals the row, and the destination's first real message keeps the
    // chain title (`docs/22-handoff.md` §8, Y2a). Any other session is
    // titled from its own words — even when they start with "Handed off
    // from ": only a handoff destination ever has a pack turn (Y2a3).
    if !handoff_dest && !entry.named {
        if let Some(prompt) = prompt.map(str::trim).filter(|p| !p.is_empty()) {
            entry.label = one_line(prompt);
        }
    }
    entry.updated = now;
    entry.turn_started = Some(now);
    entry.last_error = None;
    true
}

/// Whether `text` is a handoff pack turn or its short display summary: the
/// full pack starts with the pack header (`PACK_HEAD_PREFIX`), the bubble
/// with "Handed off from …" (`handoff::display_text`). A text match alone,
/// never a verdict: only a handoff destination ever has a pack turn, so
/// callers check [`is_handoff_dest`] first so that
/// a normal message starting with that phrase keeps its title and byline.
pub fn is_pack_text(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with(crate::handoff_snapshot::PACK_HEAD_PREFIX) || t.starts_with("Handed off from ")
}

/// The byline halves that land: the pack turn and its acknowledgement are
/// the handoff speaking, so when the newest ask is the destination's pack,
/// neither half lands (`record_last_summary`, Y2a). Any other session's
/// words land untouched, even pack-shaped ones (Y2a3).
pub fn byline_landable(
    summary: Option<String>,
    ask: Option<String>,
    newest_ask_is_pack: bool,
) -> (Option<String>, Option<String>) {
    match ask {
        Some(_) if newest_ask_is_pack => (None, None),
        _ => (summary, ask),
    }
}

/// Whether `id` was born from a handoff.
pub fn is_handoff_dest(id: &str, overrides: &crate::sessions::Overrides) -> bool {
    handoff_from_of(id, overrides).is_some()
}

/// The persisted chain title for `id`.
pub fn handoff_title_of(id: &str, overrides: &crate::sessions::Overrides) -> Option<String> {
    overrides
        .get(id)
        .and_then(|m| m.handoff_title.clone())
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty())
}

pub fn merge_session_list(wire: Vec<SessionEntry>, existing: &[SessionEntry]) -> Vec<SessionEntry> {
    let mut merged = wire;
    let listed: std::collections::HashSet<String> = merged.iter().map(|entry| entry.id.clone()).collect();
    // Local rows survive until the wire lists them — and provider-lane rows
    // survive every merge, because `session/list` never lists them: their
    // only record is the local one.
    merged.extend(
        existing
            .iter()
            .filter(|entry| (entry.local || !entry.provider.has(provider::ProviderTrait::NativeSessionList)) && !listed.contains(&entry.id))
            .cloned(),
    );
    merged
}

/// Whether a `session/list` reply changes nothing on screen: every listed
/// row (locals aside — they are the window's own and survive any merge)
/// already matches, in order. Provisional rows never match: they carry the
/// provisional flag and no wire facts, so the first reply after the index
/// always applies wholesale. The caller ANDs the list-having-landed bit —
/// the first reply applies even against an empty list.
pub fn list_apply_unchanged(existing: &[SessionEntry], wire: &[SessionEntry]) -> bool {
    // Provider-lane rows are the window's own, like locals: the wire never
    // lists them, so they never count toward (or against) a match.
    let listed: Vec<&SessionEntry> =
        existing.iter().filter(|entry| !entry.local && entry.provider.has(provider::ProviderTrait::NativeSessionList)).collect();
    listed.len() == wire.len() && listed.iter().zip(wire.iter()).all(|(a, b)| a == &b)
}

// A handoff chain is one sidebar row (`docs/22-handoff.md` §8).
//
// Sessions linked by `handoff_to` / `handoff_from` — each half on its own
// session's facts, whatever the provider — form a chain whose head (no
// `handoff_to`) is the only listed row. The helpers
// below are pure: links in, rows out. The application owns fetching and
// opening, like everything else in this module.
//
// A link counts only when its destination is a known session (a record or
// facts) or a row: a dangling `handoff_to` (destination missing) keeps the source
// listed, exactly like an unlinked session.

/// The `handoff_to` half for one id.
fn handoff_to_of(id: &str, overrides: &crate::sessions::Overrides) -> Option<String> {
    overrides
        .get(id)
        .and_then(|meta| meta.handoff_to.clone())
        .map(|dest| dest.trim().to_owned())
        .filter(|dest| !dest.is_empty() && dest != id)
}

/// The `handoff_from` half for one id.
fn handoff_from_of(id: &str, overrides: &crate::sessions::Overrides) -> Option<String> {
    overrides
        .get(id)
        .and_then(|meta| meta.handoff_from.clone())
        .map(|source| source.trim().to_owned())
        .filter(|source| !source.is_empty() && source != id)
}

/// One build of the handoff chains over full storage: every known id
/// (both stores plus the rows) resolved to its head, and every head to its
/// sorted members. Built once per storage change and shared by the head,
/// member and view lookups — never rebuilt per frame or per row (Y2a3).
///
/// A link counts only when its destination is known (a record in either
/// store, or a built row): a dangling `handoff_to` keeps the source
/// listed, exactly like an unlinked session. Cycles stop the walk rather
/// than hanging the list build on a corrupt store.
#[derive(Clone, Debug, Default)]
pub struct ChainIndex {
    /// Every known id to its chain head. An id nothing knows is absent:
    /// callers read it as its own singleton head.
    heads: HashMap<String, String>,
    /// Every head to its sorted members. Heads with no other member are
    /// absent: callers read them as their own singleton chain.
    members: HashMap<String, Vec<String>>,
}

impl ChainIndex {
    /// Resolve every chain in one pass over the links.
    pub fn build(
        provider_sessions: &crate::provider_sessions::ProviderSessionStore,
        overrides: &crate::sessions::Overrides,
        entries: &[SessionEntry],
    ) -> Self {
        let mut known: HashSet<String> = provider_sessions.keys().cloned().collect();
        known.extend(overrides.keys().cloned());
        known.extend(entries.iter().map(|entry| entry.id.clone()));
        // The live `handoff_to` step for one id: the destination when the
        // link names another known session, else the walk stops here.
        let step = |id: &str| -> Option<String> {
            let next = handoff_to_of(id, overrides)?;
            (next != id && known.contains(&next)).then_some(next)
        };
        let mut heads: HashMap<String, String> = HashMap::with_capacity(known.len());
        // One sorted pass, so every shared prefix walk compresses the same
        // way whatever order the rows arrived in.
        let mut ids: Vec<&String> = known.iter().collect();
        ids.sort();
        for id in ids {
            if heads.contains_key(id.as_str()) {
                continue;
            }
            // The walk from this id, with its own cycle guard.
            let mut trail: Vec<String> = Vec::new();
            let mut seen: HashSet<String> = HashSet::new();
            let mut cursor = id.clone();
            loop {
                if let Some(settled) = heads.get(cursor.as_str()) {
                    let head = settled.clone();
                    for walked in trail {
                        heads.insert(walked, head.clone());
                    }
                    break;
                }
                if !seen.insert(cursor.clone()) {
                    // A cycle: every id on it is its own stop, so the rows
                    // list rather than collapse or loop.
                    for walked in &trail {
                        heads.entry(walked.clone()).or_insert_with(|| walked.clone());
                    }
                    heads.entry(cursor.clone()).or_insert_with(|| cursor.clone());
                    break;
                }
                trail.push(cursor.clone());
                match step(&cursor) {
                    Some(next) => cursor = next,
                    None => {
                        for walked in trail {
                            heads.insert(walked, cursor.clone());
                        }
                        break;
                    }
                }
            }
        }
        let mut members: HashMap<String, Vec<String>> = HashMap::new();
        for (id, head) in &heads {
            members.entry(head.clone()).or_default().push(id.clone());
        }
        for chain in members.values_mut() {
            chain.sort();
        }
        // Singletons carry no information: drop them so the view's
        // collapsible check reads the map directly.
        members.retain(|head, chain| !(chain.len() == 1 && head == &chain[0]));
        Self { heads, members }
    }

    /// Whether `id` names a session the list could show: a record in
    /// either store, or a row already built.
    pub fn contains(&self, id: &str) -> bool {
        self.heads.contains_key(id)
    }

    /// Follow `handoff_to` from `id` to the chain head. An unknown id
    /// resolves to itself, so callers act on the id they were given.
    pub fn head(&self, id: &str) -> String {
        self.heads.get(id).cloned().unwrap_or_else(|| id.to_owned())
    }

    /// Every member of `id`'s chain, sorted, so archive and rename batches
    /// over it are deterministic. An unlinked id yields itself alone.
    pub fn members(&self, id: &str) -> Vec<String> {
        let head = self.head(id);
        self.members.get(&head).cloned().unwrap_or_else(|| vec![head])
    }
}

/// Follow `handoff_to` from `id` to the chain head: the first id with no live
/// link onward. A dangling destination (nothing known under it) stops the
/// walk, so its source stays listed; a cycle stops too, rather than hanging
/// the list build on a corrupt store.
#[cfg(any(test, feature = "test-support"))]
pub fn chain_head(
    id: &str,
    provider_sessions: &crate::provider_sessions::ProviderSessionStore,
    overrides: &crate::sessions::Overrides,
    entries: &[SessionEntry],
) -> String {
    ChainIndex::build(provider_sessions, overrides, entries).head(id)
}

/// Every member of `id`'s chain, tail first: all known ids (both stores plus
/// the rows) that resolve to the same head. Sorted, so archive and rename
/// batches over it are deterministic. An unlinked id yields itself alone.
#[cfg(any(test, feature = "test-support"))]
pub fn chain_members(
    id: &str,
    provider_sessions: &crate::provider_sessions::ProviderSessionStore,
    overrides: &crate::sessions::Overrides,
    entries: &[SessionEntry],
) -> Vec<String> {
    ChainIndex::build(provider_sessions, overrides, entries).members(id)
}

/// Collapse the rows to one per chain, preserving order: a session whose link
/// points at a live destination is not listed, and its head is emitted where
/// the chain's first member stands — so on activation the destination row
/// takes the source row's place rather than jumping elsewhere. A headless
/// chain (the head has no row yet) is left alone; the next list build heals
/// it once the head's row arrives.
///
/// The head row keeps its own `updated`, provider badge and flags; its label
/// is the chain's original title (the tail member's row) unless the head was
/// user-renamed, and its turn count is the chain's visible total — each
/// member row already hides its pack exchange ([`visible_turns`]), so the
/// plain sum matches the transcript.
/// Walk `handoff_from` back from the head to the tail member: the chain's
/// first session, whose title the collapsed row keeps. Stops at an unknown
/// source or a cycle; `None` when the head itself names no source.
fn chain_tail(head: &str, overrides: &crate::sessions::Overrides, index: &ChainIndex) -> Option<String> {
    let mut tail = head.to_owned();
    let mut seen = HashSet::from([tail.clone()]);
    let mut found = false;
    while let Some(source) = handoff_from_of(&tail, overrides) {
        if !index.contains(&source) || !seen.insert(source.clone()) {
            break;
        }
        tail = source;
        found = true;
    }
    found.then_some(tail)
}

/// The turn count the sidebar shows for a row: the transcript hides the
/// handoff pack exchange (the pack's user turn plus its one-sentence
/// acknowledgement), while the stores count the acknowledgement as a
/// settled turn. A member born from a handoff therefore reads one turn
/// high until this subtracts it (`docs/22-handoff.md` §8.4).
pub fn visible_turns(turns: u64, has_handoff_from: bool) -> u64 {
    if has_handoff_from { turns.saturating_sub(1) } else { turns }
}

/// Whether `id` carries a handoff link in either direction. Blank links read
/// as none, like [`handoff_to_of`] treats them.
fn has_handoff_link(id: &str, overrides: &crate::sessions::Overrides) -> bool {
    handoff_to_of(id, overrides).is_some()
        || handoff_from_of(id, overrides).is_some()
}

/// Whether settling `id` can change the chain collapse: the touched session
/// carries a handoff link, or is the endpoint of another session's link.
/// What keeps an unlinked settle on the O(1) row refresh instead of the
/// full clone + scan (`docs/22-handoff.md` §8.4).
///
pub fn needs_collapse(id: &str, overrides: &crate::sessions::Overrides) -> bool {
    if has_handoff_link(id, overrides) {
        return true;
    }
    // The touched id may carry no link itself and still anchor a chain:
    // another session names it as its handoff source or destination.
    fn names(id: &str, link: Option<&str>) -> bool {
        link.map(str::trim).is_some_and(|target| target == id)
    }
    overrides
        .values()
        .any(|meta| names(id, meta.handoff_to.as_deref()) || names(id, meta.handoff_from.as_deref()))
}

#[cfg(any(test, feature = "test-support"))]
pub fn collapse_handoff_chains(
    entries: Vec<SessionEntry>,
    provider_sessions: &crate::provider_sessions::ProviderSessionStore,
    overrides: &crate::sessions::Overrides,
) -> Vec<SessionEntry> {
    // One index build for the whole view: every row reads its head from
    // the same map, never a walk per row (Y2a3).
    let index = ChainIndex::build(provider_sessions, overrides, &entries);
    collapse_with_index(entries, &index, overrides)
}

/// Collapse the rows against a caller-held [`ChainIndex`]: the same
/// one-row-per-chain view, without rebuilding the map. The frame's cached
/// index serves the collapse and the selection heads together, so the view
/// costs one build per storage change (Y2a3).
pub fn collapse_with_index(
    entries: Vec<SessionEntry>,
    index: &ChainIndex,
    overrides: &crate::sessions::Overrides,
) -> Vec<SessionEntry> {
    let heads: Vec<String> = entries.iter().map(|entry| index.head(&entry.id)).collect();
    let mut by_head: HashMap<String, Vec<usize>> = HashMap::new();
    for (ix, head) in heads.iter().enumerate() {
        by_head.entry(head.clone()).or_default().push(ix);
    }
    // Collapsible: more than one row resolving to a head that itself has a
    // row. Singletons already read as themselves; a headless chain waits for
    // the head's row to arrive.
    let collapsible: HashSet<String> = by_head
        .iter()
        .filter(|(head, ixs)| ixs.len() > 1 && ixs.iter().any(|ix| entries[*ix].id == **head))
        .map(|(head, _)| head.clone())
        .collect();
    if collapsible.is_empty() {
        return entries;
    }
    // The collapsed head rows, built before the rows move (Y2a: one
    // identity per chain). The head's own row keeps its provider badge;
    // the display derives from the whole chain: the title ladder (a user
    // rename of the head, else the persisted `handoff_title`, else the
    // tail member's row label, else the head's own label), the summed
    // visible turns, the newest time, pinned/archived ORed across members
    // (copied at activation, so usually already on the head), and
    // needs-you attention ORed across members. Pure and idempotent: a
    // second run over collapsed rows changes nothing, whatever order the
    // rows arrived in.
    let mut collapsed: HashMap<String, SessionEntry> = HashMap::new();
    for head in &collapsible {
        let mut row = entries.iter().find(|entry| entry.id == *head).expect("collapsible heads have a row").clone();
        if !row.named {
            if let Some(kept) = handoff_title_of(head, overrides) {
                row.label = one_line(&kept);
            } else {
                let original = chain_tail(head, overrides, index)
                    .filter(|tail| tail != head)
                    .and_then(|tail| entries.iter().find(|entry| entry.id == tail).map(|tail_row| tail_row.label.clone()));
                if let Some(original) = original {
                    row.label = original;
                }
            }
        }
        row.turns = by_head[head].iter().map(|ix| entries[*ix].turns).sum();
        let mut newest = row.updated;
        let mut running = row.running;
        let mut turn_started = row.turn_started;
        let mut pinned = row.pinned;
        let mut archived = row.archived;
        let mut attention = row.attention.clone();
        let mut approval = row.approval_command.clone();
        let mut question = row.pending_question.clone();
        for ix in &by_head[head] {
            let member = &entries[*ix];
            if member.updated > newest {
                newest = member.updated;
            }
            // A live turn on any member shows on the one row: the head
            // would otherwise read idle while its chain works (Y2a3).
            running |= member.running;
            if turn_started.is_none_or(|started| member.turn_started.is_some_and(|cand| cand > started)) {
                turn_started = member.turn_started;
            }
            pinned |= member.pinned;
            archived |= member.archived;
            for flag in &member.attention {
                if !attention.contains(flag) {
                    attention.push(flag.clone());
                }
            }
            if approval.is_none() {
                approval = member.approval_command.clone();
            }
            if question.is_none() {
                question = member.pending_question.clone();
            }
        }
        row.updated = newest;
        row.running = running;
        row.turn_started = turn_started;
        row.pinned = pinned;
        row.archived = archived;
        row.attention = attention;
        row.approval_command = approval;
        row.pending_question = question;
        collapsed.insert(head.clone(), row);
    }
    let mut emitted: HashSet<String> = HashSet::new();
    let mut out = Vec::with_capacity(entries.len());
    for (ix, entry) in entries.into_iter().enumerate() {
        let head = heads[ix].clone();
        if !collapsible.contains(&head) {
            out.push(entry);
            continue;
        }
        if !emitted.insert(head.clone()) {
            continue;
        }
        out.push(collapsed.remove(&head).expect("collapsible heads are prebuilt"));
    }
    out
}

/// The single "now" a grouping is built against.
///
/// Under `BAAZ_DETERMINISTIC=1` it is the newest `updated` in the data, so
/// the newest row reads "now" however old the fixture is and two runs group
/// and label identically.
///
/// One clock per grouping, never one per row (findings `performance-6`,
/// `support-3`), and the window keys its grouping cache on the minute of it
/// (finding `support-2`), which is the finest thing an elapsed tag says.
pub fn grouping_now(entries: &[SessionEntry]) -> DateTime<Local> {
    if crate::runtime::clock().is_frozen() {
        entries.iter().map(|e| e.updated).max().unwrap_or_else(crate::clock::now_local)
    } else {
        Local::now()
    }
}

/// The unfiled group id: sessions whose workspace no adoption holds —
/// the default workspace's own, and any root Muse ran in elsewhere.
/// Always last and muted; open unless the person closed it.
///
/// The id stays `"other"` so a stored fold state keeps working.
pub const OTHER_GROUP: &str = "other";

/// What that group is called. Everything not filed under a project is in it,
/// which is what the word has to carry.
pub const UNFILED_LABEL: &str = "Unfiled";

/// How many of a project's newest unpinned sessions a folded group shows.
///
/// Pinned rows always show and never count toward this; the open session is
/// appended past it when it would otherwise be cut.
pub const VISIBLE_RECENT: usize = 5;

/// What the project grouping shows beyond the rows: which groups stand
/// closed, which folded groups stand expanded, which session is open, and
/// which session the UI is pointed at (neither is ever held back).
pub struct GroupView<'a> {
    /// Group ids standing closed (`"other"` starts closed).
    pub closed: &'a HashSet<String>,
    /// Project-group ids whose held-back rows stand shown.
    pub expanded: &'a HashSet<String>,
    /// The open session's id, if any.
    pub active: Option<&'a str>,
    /// The open session's project, when it has no row in `entries` (a
    /// brand-new session before its first send): resolved by the caller
    /// through [`rowless_session_project`], so the session's project still
    /// counts as current. `None` when the session has a row (its project
    /// reads from the row) or when no session is open.
    pub active_project: Option<&'a str>,
    /// The click's target: `resume` names it before any view exists (and on
    /// a client-less run no view ever comes), so without the rescue below
    /// the highlight it earned would sit behind "Show N more" unseen.
    pub pending: Option<&'a str>,
}

/// Orders a group's rows: pinned first, then by `order` — latest activity,
/// newest created, or title (case-insensitive, ties by activity).
pub fn sort_rows<E: std::borrow::Borrow<SessionEntry>>(rows: &mut [E], order: crate::layout::SortBy) {
    use crate::layout::SortBy;
    match order {
        SortBy::Recent => rows.sort_by_key(|e| (!e.borrow().pinned, std::cmp::Reverse(e.borrow().updated))),
        SortBy::Created => rows.sort_by_key(|e| (!e.borrow().pinned, std::cmp::Reverse(e.borrow().created))),
        SortBy::Name => rows.sort_by_cached_key(|e| (!e.borrow().pinned, e.borrow().label.to_lowercase(), std::cmp::Reverse(e.borrow().updated))),
    }
}

/// The last path component of a workspace root, for the unfiled
/// rows' repo tag — and the search palette's badge for sessions no project
/// holds. A root with no final component names itself whole rather than
/// tagging nothing.
pub fn workspace_folder(workspace: &str) -> String {
    std::path::Path::new(workspace)
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| workspace.to_owned())
}

/// Which date header a moment belongs under, on the calendar and not on a
/// rolling 24 hours: something from 00:30 this morning is "Today" at 23:00.
pub fn bucket(at: DateTime<Local>, now: DateTime<Local>) -> &'static str {
    let days = now.date_naive().num_days_from_ce() - at.date_naive().num_days_from_ce();
    match days {
        d if d <= 0 => "Today",
        1 => "Yesterday",
        2..=6 => "This week",
        7..=30 => "This month",
        _ => "Earlier",
    }
}

/// `now`, `14m`, `2h`, `3d` — the elapsed tag at the end of a session row,
/// against an explicit clock so one frame reads it once.
pub fn elapsed_at(at: DateTime<Local>, now: DateTime<Local>) -> String {
    let seconds = (now - at).num_seconds().max(0);
    match seconds {
        s if s < 60 => "now".into(),
        s if s < 3_600 => format!("{}m", s / 60),
        s if s < 86_400 => format!("{}h", s / 3_600),
        s => format!("{}d", s / 86_400),
    }
}

/// What the row's muted second line says: the summary the last completed
/// turn left behind; without one, the index's first prompt — but only when
/// the row's label is a user-given name (`user_named`) or a Muse-provided
/// title that is not a prefix or an elision of that prompt (see
/// `echoes_prompt`). Otherwise there is no second line at all: the turns
/// meta speaks for the row. The row's own cap bounds whatever is shown.
/// A handoff destination row's byline origin: "from `<Provider>`", joined
/// onto whatever the row already says — or the whole byline when it says
/// nothing. `provider` is the source session's wire id; an id no
/// registered provider answers to names no origin.
pub fn with_handoff_origin(base: String, provider: Option<&str>) -> String {
    let Some(wire) = provider.map(str::trim).filter(|s| !s.is_empty()) else { return base };
    let Ok(from) = crate::providers::ProviderId::resolve(wire) else { return base };
    let from = format!("from {}", from.label());
    if base.trim().is_empty() { from } else { format!("{base} · {from}") }
}

pub fn describe(
    meta: Option<&SessionMeta>,
    index: Option<&IndexEntry>,
    label: &str,
    user_named: bool,
) -> String {
    let summary = meta.and_then(|m| m.last_summary.as_deref()).map(str::trim).filter(|s| !s.is_empty());
    if let Some(summary) = summary {
        return one_line(summary);
    }
    let prompt = index.and_then(|i| i.first_user_prompt.as_deref()).map(str::trim).filter(|s| !s.is_empty());
    let Some(prompt) = prompt else { return String::new() };
    if user_named || !echoes_prompt(label, prompt) {
        return one_line(prompt);
    }
    String::new()
}

/// Whether a row label already says the first prompt: the label, normalised
/// (lowercased, whitespace collapsed, a trailing elision trimmed), matches
/// the prompt's normalised first 40 chars in full. Catches the prompt itself,
/// a Muse index title that is the whole prompt, and a derived title elided
/// from it — all three read as the same words twice when the prompt follows.
fn echoes_prompt(label: &str, prompt: &str) -> bool {
    // Only the first 40 characters are compared, so a whole-word prefix
    // comfortably past that is all either side needs (see
    // [`flattened_prefix`]); lowercasing a prefix cut at a word boundary
    // reads the same as lowercasing the whole. The label's trailing
    // elision trim reaches the first 40 only when everything past the
    // prefix is trimmable, so a cut label takes the full path exactly then.
    fn norm(text: &str) -> String {
        text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
    }
    fn first_40(text: &str) -> String {
        text.chars().take(40).collect()
    }
    let label: String = match flattened_prefix(label, 64) {
        (prefix, Some(end))
            if !label[end..].chars().all(|c| c.is_whitespace() || matches!(c, '\u{2026}' | '.')) =>
        {
            first_40(&prefix.to_lowercase())
        }
        _ => first_40(norm(label).trim_end_matches(['\u{2026}', '.', ' '])),
    };
    if label.is_empty() {
        return false;
    }
    let prompt = first_40(&flattened_prefix(prompt, 64).0.to_lowercase());
    prompt.starts_with(&label)
}

/// An RFC3339 instant as a local time; anything unparseable is the epoch, which
/// sorts to the bottom rather than pretending to be now.
fn parse_time(rfc3339: &str) -> DateTime<Local> {
    DateTime::parse_from_rfc3339(rfc3339)
        .map(|t| t.with_timezone(&Local))
        .unwrap_or_else(|_| Local.from_utc_datetime(&DateTime::<Utc>::UNIX_EPOCH.naive_utc()))
}

/// Sidebar rows are one line: a prompt's newlines become spaces and a very long
/// one is cut where the row would truncate it anyway. The one truncation
/// convention: derived titles reuse it rather than cutting their own way.
pub fn one_line(text: &str) -> String {
    let (flattened, cut) = flattened_prefix(text, 80);
    if cut.is_none() {
        return flattened;
    }
    flattened.chars().take(79).collect::<String>() + "\u{2026}"
}

/// `text` with its whitespace runs collapsed to single spaces, built a word
/// at a time and stopped once it holds more than `chars` characters; the
/// byte offset where the unread remainder starts comes back when it
/// stopped early. The prefix is exactly the start of the fully flattened
/// text, so callers that only read the first few dozen characters never
/// flatten a whole transcript-sized prompt: every list join and rejoin
/// runs this per row, and flattening ~2,600 whole prompts was most of a
/// 600–800 ms frozen window per `session/list` reply.
fn flattened_prefix(text: &str, chars: usize) -> (String, Option<usize>) {
    let mut out = String::new();
    let mut count = 0usize;
    for word in text.split_whitespace() {
        if count > 0 {
            out.push(' ');
            count += 1;
        }
        out.push_str(word);
        count += word.chars().count();
        if count > chars {
            let end = word.as_ptr() as usize - text.as_ptr() as usize + word.len();
            return (out, Some(end));
        }
    }
    (out, None)
}

/// The hover card's title budget: the card clamps to three laid-out lines
/// itself (agentic-ui v0.3.15), and this char budget keeps one long line
/// from ever reaching it unclamped. Row labels already pass through
/// [`one_line`], so this only ever bites on labels built another way.
pub fn hover_title(label: &str) -> String {
    const BUDGET: usize = 160;
    let flattened: String = label.split_whitespace().collect::<Vec<_>>().join(" ");
    if flattened.chars().count() <= BUDGET {
        return flattened;
    }
    flattened.chars().take(BUDGET - 1).collect::<String>() + "\u{2026}"
}

/// The project a rowless session belongs to: its built row first, then
/// Baaz's own override (drafts file their project before their first
/// send), then the provider-lane record, else nothing. What marks the
/// rowless active session's project current and what the scroll-follow
/// falls back to when the session has no row yet.
pub fn rowless_session_project(
    session_id: &str,
    entries: &[SessionEntry],
    overrides: &crate::sessions::Overrides,
) -> Option<String> {
    entries
        .iter()
        .find(|e| e.id == session_id)
        .and_then(|e| e.project.clone())
        .or_else(|| overrides.get(session_id).and_then(|m| m.project.clone()))
        .map(|p| p.trim().to_owned())
        .filter(|p| !p.is_empty())
}


#[cfg(test)]
pub mod tests;

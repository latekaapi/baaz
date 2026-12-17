//! The `baaz-remote/1` wire: every message a Mac and a phone exchange inside a
//! sealed frame (spec §1.1). JSON, tagged by `"t"`, snake_case.
//!
//! Within `/1` changes are additive only: every struct reads missing fields
//! as their default, an unknown `t` decodes as `Unknown` (counted and
//! ignored), an unknown op as `Unsupported`, and an unknown block kind as
//! `Generic`. A breaking change is `/2`.

use serde::{Deserialize, Serialize};

/// The protocol name both hellos carry.
pub const PROTO: &str = "baaz-remote/1";
/// The lowest and highest protocol versions this build speaks.
pub const MIN_VERSION: u32 = 1;
/// See [`MIN_VERSION`].
pub const MAX_VERSION: u32 = 1;

/// The highest version both ends speak, or `None` (an `error{code:"version"}`).
pub fn negotiate(their_min: u32, their_max: u32) -> Option<u32> {
    let top = their_max.min(MAX_VERSION);
    (top >= their_min.max(MIN_VERSION)).then_some(top)
}

/// A message from a Mac to a phone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum MacMsg {
    Hello(MacHello),
    ListSnapshot(ListSnapshot),
    ListDelta(ListDelta),
    SessSnapshot(SessSnapshot),
    SessDelta(SessDelta),
    DiffFiles(DiffFiles),
    DiffFile(DiffFile),
    Ack(Ack),
    Error(WireError),
    BrowsePage(BrowsePage),
    SessOlder(SessOlder),
    /// A `t` this build does not know: ignored and counted.
    #[serde(other)]
    Unknown,
}

/// A message from a phone to a Mac.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum PhoneMsg {
    Hello(PhoneHello),
    Subscribe(Subscribe),
    Unsubscribe(Unsubscribe),
    Cmd(Cmd),
    PushSub(PushSub),
    Bye(Bye),
    Browse(Browse),
    Older(Older),
    /// A `t` this build does not know: ignored and counted.
    #[serde(other)]
    Unknown,
}

/// The Mac this is, in its hello.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MacInfo {
    pub name: String,
    pub baaz_version: String,
}

/// The Mac's hello: versions, who it is, where its streams stand, its clock.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MacHello {
    pub proto: String,
    pub min: u32,
    pub max: u32,
    pub mac: MacInfo,
    /// At most [`crate::stream::EPOCH_MAX`], so a JavaScript phone holds it exactly.
    pub stream_epoch: u64,
    pub list_seq: u64,
    /// The Mac's clock in ms: the phone offsets its `issued_at` by the
    /// difference, so a skewed phone clock still works.
    pub now: u64,
    /// What this Mac serves beyond the first protocol ([`FEATURES`]): the
    /// phone shows a feature only when its Mac lists it.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub features: Vec<String>,
}

/// Features a Mac may list in its hello.
pub const FEATURES: [&str; 5] = ["browse", "older", "manage", "controls", "diff"];

/// What the phone holds of a stream: its epoch and last seq.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Have {
    pub epoch: u64,
    pub seq: u64,
}

/// What the phone holds, sent in its hello.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct HaveList {
    pub list: Option<Have>,
}

/// The phone, in its hello.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceInfo {
    pub name: String,
    /// The phone app's build hash (SHA-256 over every file it serves), shown
    /// on the Mac's Devices page; empty when the phone could not work it out.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub build: String,
}

/// The phone's hello.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PhoneHello {
    pub proto: String,
    pub min: u32,
    pub max: u32,
    pub device: DeviceInfo,
    pub have: HaveList,
}

/// What a session row says it is doing, from the person's side.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RowState {
    Working,
    NeedsYou,
    DoneUnread,
    Failed,
    #[default]
    #[serde(other)]
    Idle,
}

/// What a `needs_you` row waits for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Need {
    Approval,
    Question,
    Plan,
    /// A need this build does not know.
    #[serde(other)]
    Other,
}

/// One session row of the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Row {
    pub id: String,
    pub title: String,
    pub project_id: Option<String>,
    pub provider: String,
    pub state: RowState,
    pub need: Option<Need>,
    pub last_ask: Option<String>,
    /// Last activity, ms since the epoch.
    pub updated: u64,
    pub pinned: bool,
    pub archived: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub branch: Option<String>,
    /// Completed turns.
    #[serde(skip_serializing_if = "is_zero")]
    pub turns: u64,
    /// Whether the phone can open it now: a session the Mac has no way to
    /// read without running a turn says so instead.
    #[serde(skip_serializing_if = "is_true")]
    pub readable: bool,
    /// Finished since the person last looked.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub unread: bool,
}

impl Default for Row {
    fn default() -> Self {
        Self {
            id: String::new(),
            title: String::new(),
            project_id: None,
            provider: String::new(),
            state: RowState::Idle,
            need: None,
            last_ask: None,
            updated: 0,
            pinned: false,
            archived: false,
            branch: None,
            turns: 0,
            readable: true,
            unread: false,
        }
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn is_true(b: &bool) -> bool {
    *b
}


/// A project the phone can start a session in.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Project {
    pub id: String,
    pub name: String,
    /// The folder's own name, never its path.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub folder: String,
    /// Shown sessions in it, archived ones not counted.
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub sessions: u32,
    /// Of those, how many need the person.
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub needs_you: u32,
    /// Its last activity, ms since the epoch.
    #[serde(skip_serializing_if = "is_zero")]
    pub updated: u64,
}

fn is_zero_u32(n: &u32) -> bool {
    *n == 0
}

/// A provider the phone can start a session on, and what it can do.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ProviderInfo {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    /// Capability-gated ops this provider supports (`plan`, `stop`, `models`):
    /// an op absent here is never offered.
    pub caps: Vec<String>,
    /// What a new session on it may start with (`models` only with the
    /// `models` cap; `modes` never holds Full access).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Choice>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<Choice>,
}

/// The live list, in parts: rows that are not idle and the newest idle
/// ones ([`crate::endpoint::IDLE_ROWS`]); every part fits a frame. Projects
/// and providers ride in part 0. An older phone reads one part as the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListSnapshot {
    pub stream_epoch: u64,
    pub seq: u64,
    pub part: u32,
    pub parts: u32,
    pub rows: Vec<Row>,
    pub projects: Vec<Project>,
    pub providers: Vec<ProviderInfo>,
}

/// One change to the list.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ListOp {
    RowUpsert { row: Row },
    RowRemoved { id: String },
    /// Every project again, its counts changed.
    Projects { projects: Vec<Project> },
    /// Every provider again: what a new session may start with changed
    /// (a live session listed its models, a provider was turned on).
    Providers { providers: Vec<ProviderInfo> },
    #[serde(other)]
    Unknown,
}

impl Default for ListSnapshot {
    fn default() -> Self {
        Self { stream_epoch: 0, seq: 0, part: 0, parts: 1, rows: Vec::new(), projects: Vec::new(), providers: Vec::new() }
    }
}

/// Changes to the list, one seq.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListDelta {
    pub stream_epoch: u64,
    pub seq: u64,
    pub ops: Vec<ListOp>,
}

/// A session's header line.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessHeader {
    pub title: String,
    pub provider: String,
    pub model: String,
    pub mode: String,
    pub plan: bool,
    pub cwd_name: String,
    pub branch: Option<String>,
    pub busy: bool,
    /// What the phone may change on this session now; none when it is only
    /// kept (it must wake first).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub controls: Option<Box<Controls>>,
}

/// One choice the phone can pick: an id it sends back, a label it shows.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Choice {
    pub id: String,
    pub label: String,
}

/// A live session's settings and what each may change to. A list left
/// empty is a setting the session's provider does not let the phone
/// change. `modes` never holds Full access.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Controls {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub models: Vec<Choice>,
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub efforts: Vec<String>,
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<Choice>,
    pub mode: Option<String>,
    /// Plan mode on or off; none when the provider has no plan mode.
    pub plan: Option<bool>,
}

/// The wire id of the mode that runs everything unasked ("Full access").
/// The phone may never pick it.
pub const FULL_ACCESS: &str = "allowAll";

/// How much a mode lets run unasked, by its wire id: Full access most,
/// read-only least; `None` for an id this build does not know.
pub fn mode_reach(id: &str) -> Option<u8> {
    match id {
        "allowAll" => Some(3),
        "onRequest" => Some(2),
        "promptUnmatched" => Some(1),
        "denyUnmatched" => Some(0),
        _ => None,
    }
}

/// The most characters a session name may have.
pub const NAME_CAP: usize = 120;

/// Who spoke a turn.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    User,
    #[default]
    #[serde(other)]
    Assistant,
}

/// One whole turn, projected: upserted by id.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireTurn {
    pub id: String,
    pub role: Role,
    /// When the turn started, ms since the epoch, when known.
    pub at: Option<u64>,
    pub finished: bool,
    pub failed: bool,
    /// Some tool output was cut to fit the frame ("Full output on the Mac").
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub truncated: bool,
    pub blocks: Vec<WireBlock>,
}

/// A tool call's state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolState {
    Pending,
    Success,
    Error,
    Cancelled,
    /// Running, or a state this build does not know.
    #[default]
    #[serde(other)]
    Running,
}

/// One tool call, as the phone draws it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireTool {
    pub verb: String,
    pub title: String,
    pub status: ToolState,
    /// The last ≤ 4 KB of its output.
    pub output_tail: String,
}

/// What became of an approval card.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CardState {
    #[default]
    Pending,
    Allowed,
    Denied,
    /// Cancelled, or a state this build does not know: never actionable.
    #[serde(other)]
    Cancelled,
}

/// A todo item.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireTodo {
    pub label: String,
    /// `pending`, `running` or `done`.
    pub state: String,
}

/// A file a turn changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireFileChange {
    pub path: String,
    /// `modified`, `added` or `deleted`.
    pub kind: String,
    pub plus: u32,
    pub minus: u32,
}

/// One block of a turn. An unknown kind (or a known kind this build cannot
/// read) decodes as [`WireBlock::Generic`], titled from its `title` field.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", remote = "Self")]
pub enum WireBlock {
    /// Markdown.
    Text { text: String },
    /// The first 400 characters of the model's thinking.
    Thinking { text: String },
    Tool(WireTool),
    ToolGroup { summary: String, tools: Vec<WireTool> },
    Approval { id: String, headline: String, detail: String, state: CardState },
    Question { id: String, prompt: String, choices: Vec<String>, multi: bool, answered: bool },
    Plan { id: String, items: Vec<String>, state: String },
    Todo { items: Vec<WireTodo> },
    Error { title: String, detail: String },
    Marker { text: String },
    FileChanges { files: Vec<WireFileChange> },
    Goal { objective: String, status: String },
    /// Anything else: drawn as a titled card.
    Generic {
        #[serde(default)]
        title: String,
    },
}

impl Serialize for WireBlock {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        WireBlock::serialize(self, serializer)
    }
}

impl<'de> Deserialize<'de> for WireBlock {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(WireBlock::deserialize(&value).unwrap_or_else(|_: serde_json::Error| WireBlock::Generic {
            title: value.get("title").and_then(|t| t.as_str()).unwrap_or_default().to_owned(),
        }))
    }
}

/// What a pending ask is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AskKind {
    #[default]
    Approval,
    Question,
    Plan,
    /// A kind this build does not know: shown, never answered.
    #[serde(other)]
    Other,
}

/// The one vocabulary of approval answers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Answer {
    Once,
    ThisSession,
    AlwaysHere,
    Deny,
    /// An answer this build does not know: never offered as a button.
    #[default]
    #[serde(other)]
    Other,
}

impl From<provider::ApprovalAnswer> for Answer {
    fn from(answer: provider::ApprovalAnswer) -> Self {
        match answer {
            provider::ApprovalAnswer::Once => Answer::Once,
            provider::ApprovalAnswer::ThisSession => Answer::ThisSession,
            provider::ApprovalAnswer::AlwaysHere => Answer::AlwaysHere,
            provider::ApprovalAnswer::Deny => Answer::Deny,
        }
    }
}

/// One answer an approval offers, and the adapter's choice id for it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskOption {
    pub answer: Answer,
    pub choice: String,
}

/// A question's choice.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AskChoice {
    pub label: String,
}

/// Something a session waits on the person for.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ask {
    pub id: String,
    pub kind: AskKind,
    pub headline: String,
    /// The command, diff summary or question text, ≤ 2 KB.
    pub detail: String,
    /// For approvals: the answers offered, in card order.
    pub options: Vec<AskOption>,
    /// For questions: the choices.
    pub choices: Vec<AskChoice>,
    pub multi: bool,
}

/// A whole session, paged by `part`/`parts`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessSnapshot {
    pub sid: String,
    pub stream_epoch: u64,
    pub sseq: u64,
    pub header: SessHeader,
    pub turns: Vec<WireTurn>,
    pub part: u32,
    pub parts: u32,
    pub asks: Vec<Ask>,
    /// The session-wide index of the first turn sent: 0 means nothing
    /// older is left to ask for ([`Older`]).
    #[serde(skip_serializing_if = "is_zero_u32")]
    pub first: u32,
}

/// One change to a session.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum SessOp {
    TurnUpsert {
        turn: WireTurn,
        /// Its place in the whole session. A phone holding only the newest
        /// turns ignores one below the first it holds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        index: Option<u32>,
    },
    TurnRemoved { id: String },
    Header(SessHeader),
    Asks { asks: Vec<Ask> },
    #[serde(other)]
    Unknown,
}

/// Changes to a session, one sseq.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessDelta {
    pub sid: String,
    pub stream_epoch: u64,
    pub sseq: u64,
    pub ops: Vec<SessOp>,
}

/// A changed file, in a diff listing.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffEntry {
    pub path: String,
    pub kind: String,
    pub plus: u32,
    pub minus: u32,
}

/// The files a turn (or the session) changed.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffFiles {
    pub req: String,
    pub files: Vec<DiffEntry>,
}

/// A diff line: `+`, `-` or ` `.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffLine {
    pub k: String,
    pub text: String,
}

/// A hunk of one file's diff.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffHunk {
    pub header: String,
    pub lines: Vec<DiffLine>,
}

/// The most diff lines one `diff_file` carries.
pub const DIFF_LINE_CAP: usize = 2000;

/// One file's hunks, capped at [`DIFF_LINE_CAP`] lines.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiffFile {
    pub req: String,
    pub path: String,
    pub hunks: Vec<DiffHunk>,
}

/// A command was applied.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Ack {
    pub cmd_id: String,
    pub ok: bool,
    pub result: Option<serde_json::Value>,
}

/// Why a command or a hello was refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    Version,
    UnknownSession,
    AskSettled,
    StaleCommand,
    Duplicate,
    Unsupported,
    FolderGone,
    MacBusy,
    #[default]
    #[serde(other)]
    BadRequest,
}

/// A refusal.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WireError {
    pub cmd_id: Option<String>,
    pub code: ErrorCode,
    pub message: String,
}

/// What the phone holds of a session stream: its epoch and last sseq.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessHave {
    pub epoch: u64,
    pub sseq: u64,
}

impl From<SessHave> for Have {
    fn from(have: SessHave) -> Self {
        Have { epoch: have.epoch, seq: have.sseq }
    }
}

impl From<Have> for SessHave {
    fn from(have: Have) -> Self {
        SessHave { epoch: have.epoch, sseq: have.seq }
    }
}

/// Start (or resume) a session's stream.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Subscribe {
    pub sid: String,
    pub have: Option<SessHave>,
    /// Only the newest this many turns (at most [`PAGE_TURNS`]); none
    /// means all of them, as the first protocol sent.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tail: Option<u32>,
}

/// The most turns a session page holds: a tail on subscribe, or an
/// [`Older`] page.
pub const PAGE_TURNS: u32 = 30;

/// Ask for the turns just before `before` (a session-wide index), at most
/// [`PAGE_TURNS`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Older {
    pub req: String,
    pub sid: String,
    pub before: u32,
    pub limit: u32,
}

/// Older turns of a session, in order, ending just before the asked index
/// and fitting one frame; `first` is the index of the first one.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessOlder {
    pub req: String,
    pub sid: String,
    pub first: u32,
    pub turns: Vec<WireTurn>,
}

/// The most rows one browse page holds.
pub const BROWSE_LIMIT: u32 = 50;
/// The most characters of a browse query the Mac reads.
pub const QUERY_CAP: usize = 200;

/// Where a browse page ended: its last row's activity and id.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Cursor {
    pub updated: u64,
    pub id: String,
}

/// Ask for a page of sessions beyond the live list: newest first, by
/// project, the live ones or (`archived`) only the archived ones, or the
/// best matches of a query in that scope.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Browse {
    pub req: String,
    pub project_id: Option<String>,
    pub archived: bool,
    pub query: Option<String>,
    pub after: Option<Cursor>,
    /// At most [`BROWSE_LIMIT`]; the Mac clamps it.
    pub limit: u32,
}

/// One page of browsed rows, fitting one frame. `next` is where the
/// following page starts; none when this was the last (or a query's).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BrowsePage {
    pub req: String,
    pub rows: Vec<Row>,
    pub next: Option<Cursor>,
    pub total: Option<u32>,
}

/// Stop a session's stream.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Unsubscribe {
    pub sid: String,
}

/// The phone's push subscription, sent sealed so the relay never sees the keys.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushSub {
    pub endpoint: String,
    pub p256dh: String,
    pub auth: String,
}

/// The phone forgets this Mac.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Bye {}

/// How a plan card is answered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PlanAction {
    Accept,
    Reject,
    /// An action this build does not know: refused `bad_request`.
    #[serde(other)]
    Unknown,
}

/// What a command asks the Mac to do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Op {
    Send { sid: String, text: String },
    Decide { sid: String, ask_id: String, choice: String },
    Answer { sid: String, ask_id: String, selected: Vec<usize> },
    Plan { sid: String, ask_id: String, action: PlanAction },
    Stop { sid: String },
    NewSession {
        project_id: String,
        provider: String,
        #[serde(default)]
        model: Option<String>,
        prompt: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effort: Option<String>,
        /// Never Full access, never wider than the project's default.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<String>,
    },
    SetModel { sid: String, model: String },
    SetEffort { sid: String, effort: String },
    SetMode { sid: String, mode: String },
    SetPlan { sid: String, on: bool },
    /// An empty name clears it, back to the derived title.
    Rename { sid: String, name: String },
    Archive { sid: String },
    Unarchive { sid: String },
    Move { sid: String, project_id: String },
    DiffFiles {
        sid: String,
        #[serde(default)]
        turn_id: Option<String>,
    },
    DiffFile {
        sid: String,
        #[serde(default)]
        turn_id: Option<String>,
        path: String,
    },
    /// An op this build does not know: answered `unsupported`.
    #[serde(other)]
    Unsupported,
}

impl Op {
    /// The session a command acts on, when it acts on one.
    pub fn sid(&self) -> Option<&str> {
        match self {
            Op::Send { sid, .. }
            | Op::Decide { sid, .. }
            | Op::Answer { sid, .. }
            | Op::Plan { sid, .. }
            | Op::Stop { sid }
            | Op::DiffFiles { sid, .. }
            | Op::DiffFile { sid, .. }
            | Op::SetModel { sid, .. }
            | Op::SetEffort { sid, .. }
            | Op::SetMode { sid, .. }
            | Op::SetPlan { sid, .. }
            | Op::Rename { sid, .. }
            | Op::Archive { sid }
            | Op::Unarchive { sid }
            | Op::Move { sid, .. } => Some(sid),
            Op::NewSession { .. } | Op::Unsupported => None,
        }
    }

    /// The capability an op needs from the session's provider, when it needs one.
    pub fn capability(&self) -> Option<&'static str> {
        match self {
            Op::Plan { .. } => Some("plan"),
            Op::Stop { .. } => Some("stop"),
            _ => None,
        }
    }
}

/// A command from the phone.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cmd {
    pub cmd_id: String,
    /// When the phone issued it, ms on the Mac's clock (offset by the hello's `now`).
    pub issued_at: u64,
    #[serde(flatten)]
    pub op: Op,
}

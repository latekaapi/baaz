//! Projects: the workspaces this window has adopted (design `docs/12-projects.md` §4).
//!
//! A project is an adopted root with an identity of its own: a UUID, a stable
//! colour, a name that can be changed without touching the folder, and the
//! last-used model, effort and approval mode new sessions start with. The file
//! is `~/Library/Application Support/baaz/projects.json`, camelCase,
//! written atomically through [`crate::store`], and every read is
//! best-effort: a missing or unparseable file is an empty store, which loses
//! an adoption and never a session.
//!
//! A session resolves to a project in one order only: the `project` id the
//! baaz wrote on the session's own row when that id still names a
//! project; else the project whose canonical root equals the row's
//! `workspace_root`; else nothing. Never by prefix, never by the current
//! project — a worktree session's folder differs from its project's root, and
//! a prefix match would adopt it into the wrong project.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// The schema version new files are written with.
const VERSION: u32 = 1;

fn default_version() -> u32 {
    VERSION
}

/// The per-project defaults a new session starts with (decision D35): the
/// last-used model, effort and approval mode, and whether it starts in a
/// worktree (docs/82 6.1). `--approval-mode` still wins over the stored
/// mode for the session it starts.
///
/// All three are keyed by provider wire id (`"muse"`, `"claude-code"`,
/// `"codex"`): a pick on one lane never becomes another lane's start model,
/// and Full access picked on one CLI never follows the person to the next
/// (docs/82 5.5). Files written before the keying still read: a lone
/// `modelId`/`effort` migrates onto the `muse` entry (a `modelId` that is
/// obviously another lane's is dropped instead — see
/// [`looks_foreign_to_muse`]); a lone `approvalMode` migrates onto every
/// registered provider that declares that mode, so nobody loses it; and
/// serializing always writes the keyed shape.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectDefaults {
    /// The model id per provider, as `session/start` spells it.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub models: std::collections::BTreeMap<String, String>,
    /// The reasoning effort per provider, as MSP spells it (`"high"`,
    /// `"xhigh"` …; see [`effort_string`] and [`parse_effort`]).
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub efforts: std::collections::BTreeMap<String, String>,
    /// The approval mode per provider, as [`mode_name`] spells it.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub modes: std::collections::BTreeMap<String, String>,
    /// Whether a new session here starts in its own worktree (docs/82
    /// 6.1). The project's own setting, never a last pick.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub worktree: bool,
}

/// An approval mode from its stored name (`allowAll`, `onRequest`,
/// `promptUnmatched`, `denyUnmatched`, any case). `None` for anything
/// else: a word this build does not know never fails the file it is in.
pub fn parse_mode(name: &str) -> Option<aui_protocol::PermissionMode> {
    use aui_protocol::PermissionMode;
    [PermissionMode::AllowAll, PermissionMode::OnRequest, PermissionMode::PromptUnmatched, PermissionMode::DenyUnmatched]
        .into_iter()
        .find(|mode| mode_name(*mode).eq_ignore_ascii_case(name.trim()))
}

/// The stored name of an approval mode: what [`parse_mode`] reads back.
pub fn mode_name(mode: aui_protocol::PermissionMode) -> &'static str {
    use aui_protocol::PermissionMode;
    match mode {
        PermissionMode::AllowAll => "allowAll",
        PermissionMode::OnRequest => "onRequest",
        PermissionMode::PromptUnmatched => "promptUnmatched",
        PermissionMode::DenyUnmatched => "denyUnmatched",
    }
}

/// What a session's row keeps of how it stands: its mode, and plan mode over
/// it. Read back by [`parse_standing`].
pub fn standing_name(mode: aui_protocol::PermissionMode, plan: bool) -> String {
    format!("{}{}", if plan { PLAN_OVER } else { "" }, mode_name(mode))
}

/// The mode a kept standing names, and whether plan mode stood over it.
pub fn parse_standing(name: &str) -> Option<(aui_protocol::PermissionMode, bool)> {
    let name = name.trim();
    let over = name.strip_prefix(PLAN_OVER);
    Some((parse_mode(over.unwrap_or(name))?, over.is_some()))
}

/// The standing to keep of a session in `mode`: the one someone `chose`, with
/// plan over it. One with no mode of its own (its model has no Auto) keeps
/// none, but Plan over it stands over the mode kept `before`, else over the
/// one it is in, and goes when it is turned off (F-250). `None`: as it was.
pub fn standing_to_keep(
    chose: Option<aui_protocol::PermissionMode>,
    before: Option<(aui_protocol::PermissionMode, bool)>,
    mode: aui_protocol::PermissionMode,
    plan: bool,
) -> Option<String> {
    let kept = || before.filter(|(_, over)| *over || plan).map(|(mode, _)| mode).or_else(|| plan.then_some(mode));
    chose.or_else(kept).map(|mode| standing_name(mode, plan))
}

const PLAN_OVER: &str = "plan+";

/// The pre-keying shape of [`ProjectDefaults`]: what old `projects.json`
/// files carry. Never written, only read for migration.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawProjectDefaults {
    #[serde(default)]
    models: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    efforts: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    model_id: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    modes: std::collections::BTreeMap<String, String>,
    #[serde(default)]
    approval_mode: Option<String>,
    #[serde(default)]
    worktree: bool,
}

impl<'de> Deserialize<'de> for ProjectDefaults {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        let raw = RawProjectDefaults::deserialize(deserializer)?;
        let mut models = raw.models;
        let mut efforts = raw.efforts;
        if let Some(legacy) = raw.model_id.map(|id| id.trim().to_owned()).filter(|id| !id.is_empty()) {
            if !models.contains_key(crate::providers::ProviderId::shared_child().as_str())
                && !looks_foreign_to_muse(&legacy)
            {
                models.insert(crate::providers::ProviderId::shared_child().as_str().to_owned(), legacy);
            }
        }
        if let Some(legacy) = raw.effort.map(|id| id.trim().to_owned()).filter(|id| !id.is_empty()) {
            if !efforts.contains_key(crate::providers::ProviderId::shared_child().as_str()) {
                efforts.insert(crate::providers::ProviderId::shared_child().as_str().to_owned(), legacy);
            }
        }
        // One mode for every provider (before 5.5): it becomes each
        // registered provider's own entry where that provider declares the
        // mode, unless the file already keys one for it.
        let mut modes: std::collections::BTreeMap<String, String> =
            raw.modes.into_iter().filter(|(_, name)| parse_mode(name).is_some()).collect();
        if let Some(legacy) = raw.approval_mode.as_deref().and_then(parse_mode) {
            for id in crate::providers::ProviderId::all() {
                if id.descriptor().mode(legacy).is_some() {
                    modes.entry(id.defaults_key().to_owned()).or_insert_with(|| mode_name(legacy).to_owned());
                }
            }
        }
        Ok(Self { models, efforts, modes, worktree: raw.worktree })
    }
}

/// Whether `id` is obviously another lane's model, never a muse one: the
/// Codex `gpt-*` family and the `claude-*` aliases. Anything else migrates
/// onto the `muse` entry, and the muse start path drops whatever its own
/// cached catalog does not list (see [`muse_start_model`]).
fn looks_foreign_to_muse(id: &str) -> bool {
    let lower = id.to_lowercase();
    lower.starts_with("gpt-") || lower.starts_with("codex") || lower.starts_with("claude-")
}

impl ProjectDefaults {
    /// This provider's stored model, if any. Empty spellings read as no
    /// default, so no `--model` flag is ever implied by one.
    pub fn model_for(&self, provider: &str) -> Option<String> {
        let key = crate::providers::ProviderId::resolve(provider).ok()?.defaults_key();
        self.models.get(key).filter(|id| !id.is_empty()).cloned()
    }

    /// This provider's stored effort, if any.
    pub fn effort_for(&self, provider: &str) -> Option<String> {
        let key = crate::providers::ProviderId::resolve(provider).ok()?.defaults_key();
        self.efforts.get(key).filter(|id| !id.is_empty()).cloned()
    }

    /// This provider's stored approval mode, if any — only a mode the
    /// provider declares, so a stale word never starts a session in a mode
    /// its adapter does not run.
    pub fn mode_for(&self, provider: &str) -> Option<aui_protocol::PermissionMode> {
        let id = crate::providers::ProviderId::resolve(provider).ok()?;
        let mode = self.modes.get(id.defaults_key()).and_then(|name| parse_mode(name))?;
        id.descriptor().mode(mode).map(|_| mode)
    }

    /// Record an approval-mode pick under the view's provider.
    pub fn note_mode(&mut self, provider: &str, mode: aui_protocol::PermissionMode) {
        let Ok(id) = crate::providers::ProviderId::resolve(provider) else { return };
        self.modes.insert(id.defaults_key().to_owned(), mode_name(mode).to_owned());
    }

    /// Record a model pick under the view's provider.
    pub fn note_model(&mut self, provider: &str, model_id: &str) {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return;
        }
        // An unknown provider stores nothing: never another lane's default.
        let Ok(id) = crate::providers::ProviderId::resolve(provider) else { return };
        let key = id.defaults_key();
        self.models.insert(key.to_owned(), model_id.to_owned());
    }

    /// Record an effort pick under the view's provider. `None` (`Default`)
    /// clears the entry rather than storing a blank.
    pub fn note_effort(&mut self, provider: &str, effort: Option<String>) {
        let Ok(id) = crate::providers::ProviderId::resolve(provider) else { return };
        let key = id.defaults_key();
        match effort.map(|id| id.trim().to_owned()).filter(|id| !id.is_empty()) {
            Some(effort) => {
                self.efforts.insert(key.to_owned(), effort);
            }
            None => {
                self.efforts.remove(key);
            }
        }
    }
}

/// One adopted workspace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Project {
    /// A UUIDv4: the identity renames and moves never touch.
    pub id: String,
    /// The canonical root, unique among projects.
    pub root: PathBuf,
    /// The folder name at adoption; renameable without touching the folder.
    #[serde(default)]
    pub name: String,
    /// The label-ramp slot, 1–8.
    #[serde(default = "default_colour")]
    pub colour: u8,
    /// Pinned projects sort before unpinned ones.
    #[serde(default)]
    pub pinned: bool,
    /// RFC3339 UTC, when the project was adopted.
    #[serde(default)]
    pub added_at: String,
    /// RFC3339 UTC, when a session of this project last opened.
    #[serde(default)]
    pub last_opened_at: String,
    /// What a new session in this project starts with.
    #[serde(default)]
    pub defaults: ProjectDefaults,
}

fn default_colour() -> u8 {
    1
}

/// Now as whole seconds since the epoch: when an existence answer was taken.
fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|t| t.as_secs()).unwrap_or(0)
}

/// The whole store: the schema version, the current project, and the
/// adoptions.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Projects {
    /// The schema version; files that predate it still read.
    #[serde(default = "default_version")]
    pub version: u32,
    /// The current project: the open session's project, else the last used.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// The adoptions, in adoption order.
    #[serde(default)]
    pub projects: Vec<Project>,
    /// The person's last model, effort and approval-mode picks per
    /// provider, wherever they were made: what every new session starts
    /// with (owner 2026-10-21, replacing D35's per-project memory — "Last
    /// pick, everywhere"). A project's own [`Project::defaults`] are only
    /// read for a model or effort never picked since (see
    /// [`Projects::picks`]); its approval mode per provider wins over the
    /// last pick, so Full access picked in a scratch folder does not follow
    /// the person into a project that chose otherwise (docs/82 5.5).
    #[serde(default, skip_serializing_if = "is_default_picks")]
    pub last_picks: ProjectDefaults,
    /// Root-exists answers per project id: `(exists, checked_at_secs)`.
    /// Memory only — never serialized, so a missing root stays adopted in
    /// `projects.json` and comes back when the path does. Compared by the
    /// derive like any field; both sides start empty and every read fills
    /// its own.
    #[serde(skip)]
    existence: std::cell::RefCell<std::collections::HashMap<String, (bool, u64)>>,
}

impl Default for Projects {
    fn default() -> Self {
        Self { version: VERSION, current: None, projects: Vec::new(), last_picks: ProjectDefaults::default(), existence: Default::default() }
    }
}

fn is_default_picks(picks: &ProjectDefaults) -> bool {
    *picks == ProjectDefaults::default()
}

/// The adoptions' one writer ([`crate::store::JsonStore`]), with the
/// version hook.
static STORE: crate::store::JsonStore<Projects> =
    crate::store::JsonStore::new("projects.json").with_migration(migrate);

/// The version hook: a file older than [`VERSION`] is brought forward here
/// before it is read. Files without the field (version 0) share version
/// 1's layout, so today this only stamps the version; the next schema
/// change adds its step here rather than in a scattered default.
fn migrate(mut value: serde_json::Value) -> serde_json::Value {
    if let Some(fields) = value.as_object_mut() {
        let stored = fields.get("version").and_then(serde_json::Value::as_u64).unwrap_or(0);
        if stored < u64::from(VERSION) {
            fields.insert("version".into(), VERSION.into());
        }
    }
    value
}

/// Read the store. Blocking; call it off the UI thread.
pub fn read() -> Projects {
    STORE.read()
}

/// Write the store, atomically.
///
/// A failed write is reported ([`crate::store::write_authored`]); the file
/// on disk stays the previous one.
pub fn write(projects: &Projects) {
    let _ = STORE.write_now(projects);
}

/// Now, as the store spells it: RFC3339 UTC to the second.
///
/// Through [`crate::clock`], not `Utc::now()` directly: since `sorted` began
/// counting `added_at` (D3), the adoption stamp decides the sidebar's order,
/// and a capture that adopts several folders in one run would otherwise order
/// them by which second each landed in — different between two runs seconds
/// apart. Frozen under `BAAZ_DETERMINISTIC=1`, every adoption in a run
/// shares one stamp, so they tie and fall back to the name.
fn now_utc() -> String {
    crate::clock::now_local().with_timezone(&chrono::Utc).format("%Y-%m-%dT%H:%M:%SZ").to_string()
}

/// `root` with symlinks resolved, or verbatim when it does not resolve —
/// which is exactly "canonicalized when the path exists, verbatim otherwise".
/// `/tmp/x` and `/private/tmp/x` are one root on macOS because the first
/// canonicalizes to the second.
pub fn canonical_path(root: &Path) -> PathBuf {
    root.canonicalize().unwrap_or_else(|_| root.to_path_buf())
}

/// How long a root that did not resolve (a deleted worktree, a folder not
/// made yet) is taken at its raw spelling before the disk is asked again.
const UNRESOLVED_TTL: std::time::Duration = std::time::Duration::from_secs(300);

/// What every [`CanonicalCache`] reads through: each root's canonical
/// spelling, kept for the run once it resolved. Every rejoin — on each
/// pin, rename, title and list reply, on the UI thread — re-read all ~2,070
/// distinct roots of a real store: 18–143 ms a rejoin, 6 ms with this
/// (perf P1, 2026-10-18). A root that exists keeps its answer (a folder
/// does not move under its own path); one that did not resolve is asked
/// again after [`UNRESOLVED_TTL`], so a folder made later still resolves.
fn resolved(root: &str) -> String {
    type Memo = std::collections::HashMap<String, (String, Option<std::time::Instant>)>;
    static MEMO: std::sync::Mutex<Option<Memo>> = std::sync::Mutex::new(None);
    if let Ok(mut memo) = MEMO.lock() {
        let memo = memo.get_or_insert_with(Memo::new);
        match memo.get(root) {
            Some((canon, None)) => return canon.clone(),
            Some((canon, Some(at))) if at.elapsed() < UNRESOLVED_TTL => return canon.clone(),
            _ => {}
        }
        let (canon, missing) = match Path::new(root).canonicalize() {
            Ok(path) => (path.to_string_lossy().into_owned(), None),
            Err(_) => (root.to_owned(), Some(std::time::Instant::now())),
        };
        memo.insert(root.to_owned(), (canon.clone(), missing));
        return canon;
    }
    canonical_str(root)
}

/// [`canonical_str`] through the run's memo (see `resolved`): the spelling
/// every UI-thread pass over many rows should use. One `realpath` per
/// distinct root per run (per [`UNRESOLVED_TTL`] for a root that did not
/// resolve), instead of one per row per call: the side-session test and
/// the provider rows used to ask the disk ~3 times per row on every
/// rejoin (2026-10-31, 51 ms of `getattrlist` on the UI thread in one
/// Settings walk over the owner's 2,692 rows).
pub fn canonical_cached(root: &str) -> String {
    resolved(root)
}

/// [`canonical_path`] for a string root, which is what the wire hands over.
pub fn canonical_str(root: &str) -> String {
    canonical_path(Path::new(root)).to_string_lossy().into_owned()
}

/// The folder a session runs in when it belongs to no project:
/// `~/baaz-sessions`.
///
/// Muse needs a workspace root for every session, so "no project" still has
/// to mean somewhere real. One folder, made once at boot, is what lets a
/// first launch start a session before anything has been adopted — and what
/// keeps that promise without a folder picker standing between the person
/// and their first question.
///
/// Lowercase and hyphenated, with no space: Muse runs shell commands in it,
/// and a space in a workspace root is a quoting papercut in every one of
/// them. It does not share the application's own name, so "Muse runs in
/// baaz-sessions" names a folder rather than reading like the app.
///
/// A run with its own `BAAZ_STATE_DIR` — a test, a capture, a journey —
/// keeps its default workspace inside that directory instead, so a
/// disposable run never creates or writes in the real one.
pub fn default_workspace() -> PathBuf {
    if crate::store::state_dir_override().is_some() {
        return crate::store::support_dir().join("workspace");
    }
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("."));
    home.join("baaz-sessions")
}

/// Make [`default_workspace`] exist, and answer where it is.
///
/// Best-effort, like every other boot-time write: a folder that cannot be
/// created costs the unfiled lane, not the launch, so the caller gets `None`
/// and the rest of the window comes up as usual.
pub fn ensure_default_workspace() -> Option<PathBuf> {
    let root = default_workspace();
    match std::fs::create_dir_all(&root) {
        Ok(()) => Some(canonical_path(&root)),
        Err(error) => {
            crate::baaz_log!("default workspace: cannot create {}: {error}", root.display());
            None
        }
    }
}

/// Whether a directory is a plausible workspace to work in, as opposed to
/// somewhere a launch merely happened to start (decision D39).
///
/// `/` and `$HOME` are the two that matter. Neither is a project: both hold
/// the whole machine rather than one piece of work, and a launch that lands
/// on either learned nothing about what the person wants open. A bundled
/// `.app` opened from Finder always starts at `/`, so this is the common
/// case and not an edge one.
pub fn is_workspace_root(root: &Path) -> bool {
    if root == Path::new("/") {
        return false;
    }
    match std::env::var_os("HOME") {
        Some(home) => root != Path::new(&home),
        None => true,
    }
}

/// One batch's canonicalization answers: each distinct root is read from
/// the disk once, no matter how many rows name it.
///
/// [`crate::sidebar::SessionEntry::join`] canonicalizes its row's root and compares it
/// against every adopted root, so a cold list of N rows in P projects pays
/// N×(1+P) `canonicalize` syscalls on the UI thread. The rows of one
/// refresh share a handful of distinct roots, so the refresh hoists one of
/// these over its whole row loop instead: same answers (the function is
/// pure per input string within the pass), one read per distinct root.
#[derive(Default)]
pub struct CanonicalCache {
    /// Raw root → its canonical spelling, in insertion order.
    map: std::collections::HashMap<String, String>,
}

impl CanonicalCache {
    /// The canonical spelling of `root`, reading the disk on first sight.
    pub fn get(&mut self, root: &str) -> String {
        if let Some(hit) = self.map.get(root) {
            return hit.clone();
        }
        let canon = resolved(root);
        self.map.insert(root.to_owned(), canon.clone());
        canon
    }

    /// How many distinct roots have been read so far.
    // Public since the core crate split (docs/82 4.11); a count, never a
    // collection, so no `is_empty` beside it.
    #[allow(clippy::len_without_is_empty)]
    pub fn len(&self) -> usize {
        self.map.len()
    }
}

impl Projects {
    /// What a new session starts with: the last picks (see
    /// [`Projects::last_picks`]), the model and effort falling back to
    /// `project`'s stored default only when never picked since; the
    /// approval mode is `project`'s own for that provider first (see
    /// [`Projects::note_mode`]).
    pub fn picks(&self, project: Option<&Project>) -> ProjectDefaults {
        let mut picks = self.last_picks.clone();
        if let Some(project) = project {
            for (lane, model) in &project.defaults.models {
                picks.models.entry(lane.clone()).or_insert_with(|| model.clone());
            }
            for (lane, effort) in &project.defaults.efforts {
                picks.efforts.entry(lane.clone()).or_insert_with(|| effort.clone());
            }
            // The mode is the project's own first (docs/82 5.5: per project
            // per provider), then the last pick on that provider.
            for (lane, mode) in &project.defaults.modes {
                picks.modes.insert(lane.clone(), mode.clone());
            }
        }
        picks
    }

    /// Record an approval-mode pick on `provider` made in a session running
    /// in `workspace`: the project holding that folder keeps it for that
    /// provider, and it is the last pick on that provider everywhere else.
    /// A pick never reaches another provider's entry (docs/82 5.5). Also the
    /// mode a person's new session sent its first message in (docs/90 11.9).
    pub fn note_mode(&mut self, workspace: Option<&str>, provider: &str, mode: aui_protocol::PermissionMode) {
        self.last_picks.note_mode(provider, mode);
        let Some(id) = self.resolve(workspace, None).map(|project| project.id.clone()) else { return };
        if let Some(project) = self.projects.iter_mut().find(|project| project.id == id) {
            project.defaults.note_mode(provider, mode);
        }
    }

    /// Adopt `root`, or hand back the project that already holds it.
    ///
    /// A newcomer is named for the folder's last component, takes the
    /// least-used colour slot (ties go to the lowest), and is stamped now.
    pub fn add(&mut self, root: &Path) -> &Project {
        let canonical = canonical_path(root);
        if let Some(ix) = self.projects.iter().position(|p| canonical_path(&p.root) == canonical) {
            return &self.projects[ix];
        }
        let name = canonical
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| canonical.to_string_lossy().into_owned());
        let mut counts = [0usize; 8];
        for project in &self.projects {
            if (1..=8).contains(&project.colour) {
                counts[project.colour as usize - 1] += 1;
            }
        }
        let colour = counts.iter().enumerate().min_by_key(|(_, count)| **count).map(|(ix, _)| ix as u8 + 1).unwrap_or(1);
        let now = now_utc();
        self.projects.push(Project {
            id: uuid::Uuid::new_v4().to_string(),
            root: canonical,
            name,
            colour,
            pinned: false,
            added_at: now.clone(),
            last_opened_at: now,
            defaults: ProjectDefaults::default(),
        });
        self.projects.last().expect("just pushed")
    }

    /// The project whose folder was `from` lives in `to` now (a session's
    /// Locate…, docs/90 F-370): same id, colour and picks; the name follows
    /// the folder unless it was given one. `None`, and nothing moves, while
    /// `from` is still there, when no project had it, or when another
    /// project already has `to`.
    pub fn move_root(&mut self, from: &Path, to: &Path) -> Option<String> {
        if from.is_dir() || self.find_by_root(to).is_some() {
            return None;
        }
        let named = |root: &Path| root.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        let project = self.projects.iter_mut().find(|project| project.root == from)?;
        let root = canonical_path(to);
        if project.name == named(&project.root) {
            project.name = named(&root);
        }
        project.root = root;
        self.existence.get_mut().insert(project.id.clone(), (true, now_secs()));
        Some(project.id.clone())
    }

    /// The project with this id, if it is still adopted.
    pub fn find(&self, id: &str) -> Option<&Project> {
        self.projects.iter().find(|p| p.id == id)
    }

    /// The project holding this root, comparing canonical roots so symlinked
    /// spellings of one folder are one project.
    pub fn find_by_root(&self, root: &Path) -> Option<&Project> {
        let canonical = canonical_path(root);
        self.projects.iter().find(|p| canonical_path(&p.root) == canonical)
    }

    /// [`Self::find_by_root`] for a root already in canonical spelling,
    /// reading project roots through `cache` (one canonicalize per distinct
    /// root per pass, rather than per row per project).
    pub fn find_by_canonical_root(&self, canonical: &str, cache: &mut CanonicalCache) -> Option<&Project> {
        self.projects.iter().find(|p| cache.get(p.root.to_string_lossy().as_ref()) == canonical)
    }

    /// Forget the adoption. Sessions keep their rows — they resolve to
    /// Unfiled now — and a `current` pointing at it is cleared.
    /// Returns whether anything was forgotten.
    pub fn remove(&mut self, id: &str) -> bool {
        let before = self.projects.len();
        self.projects.retain(|p| p.id != id);
        if self.current.as_deref() == Some(id) {
            self.current = None;
        }
        // A re-adopted id must not inherit the old answer.
        self.existence.get_mut().remove(id);
        self.projects.len() != before
    }

    /// A session of this project opened: it is the most recently opened now.
    pub fn touch(&mut self, id: &str) {
        if let Some(project) = self.projects.iter_mut().find(|p| p.id == id) {
            project.last_opened_at = now_utc();
        }
    }

    /// Which project a session belongs to: its stored project id when that
    /// adoption still exists, else the adoption whose canonical root equals
    /// the row's `workspace_root`, else nothing. Never a prefix match: a
    /// worktree session's folder differs from its project's root, and a
    /// prefix would file it under the wrong project.
    pub fn resolve(&self, workspace_root: Option<&str>, meta_project: Option<&str>) -> Option<&Project> {
        if let Some(id) = meta_project {
            if let Some(project) = self.find(id) {
                return Some(project);
            }
        }
        let root = workspace_root.filter(|s| !s.is_empty())?;
        let canonical = resolved(root);
        self.projects.iter().find(|p| resolved(p.root.to_string_lossy().as_ref()) == canonical)
    }

    /// The sidebar order: pinned projects
    /// first, then by name case-insensitively, ties by `added_at` then id.
    /// Never recency: a project never moves because a session in it was
    /// created, opened, or got a turn. No drag reorder.
    ///
    /// `last_opened_at` and `added_at` stay on the record for
    /// [`Projects::most_recent_available`] (the boot fallback) and for a
    /// future `projectOrder` — but they decide nothing about this order.
    pub fn sorted(&self) -> Vec<&Project> {
        let mut out: Vec<&Project> = self.projects.iter().collect();
        out.sort_by(|a, b| {
            b.pinned
                .cmp(&a.pinned)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
                .then_with(|| a.added_at.cmp(&b.added_at))
                .then_with(|| a.id.cmp(&b.id))
        });
        out
    }

    /// Whether the adoption's root is on disk: a deleted worktree, an
    /// unmounted volume and a detached worktree all read false, and the
    /// adoption itself is untouched — it comes back when the path does.
    ///
    /// Never touches the disk: this is called on the UI thread (render,
    /// clicks), and a stat of a root under ~/Desktop, ~/Documents,
    /// ~/Downloads or an external volume can block there on a macOS privacy
    /// prompt or a sleeping disk — seen live 2026-10-10 as a one-second
    /// freeze on a sidebar click. The answer is whatever the list refresh
    /// last measured off the UI thread ([`Projects::refresh_availability`]);
    /// a project it has not measured yet reads as available. Purely a read:
    /// it never writes `projects.json`.
    pub fn is_available(&self, id: &str) -> bool {
        if self.find(id).is_none() {
            return false;
        }
        self.existence.borrow().get(id).is_none_or(|&(exists, _)| exists)
    }

    /// Stat every adoption's root: the root-exists answers
    /// [`Projects::refresh_availability`] records. Touches the disk, so call
    /// it OFF the UI thread only (the list refresh worker does).
    pub fn measure_availability(&self) -> std::collections::HashMap<String, bool> {
        self.projects.iter().map(|project| (project.id.clone(), project.root.is_dir())).collect()
    }

    /// Record root-exists answers computed off the UI thread (the list
    /// refresh stats every root beside the branch reads), resetting their
    /// TTL. Answers for forgotten adoptions are dropped, so the cache never
    /// outgrows the store. Memory only, like every other existence answer:
    /// it never writes `projects.json`.
    pub fn refresh_availability(&mut self, answers: &std::collections::HashMap<String, bool>) {
        let now = now_secs();
        let cache = self.existence.get_mut();
        for (id, exists) in answers {
            cache.insert(id.clone(), (*exists, now));
        }
        cache.retain(|id, _| self.projects.iter().any(|project| &project.id == id));
    }

    /// The adoption when its root is on disk; a missing root is not shown
    /// anywhere, but stays adopted.
    pub fn find_available(&self, id: &str) -> Option<&Project> {
        self.find(id).filter(|project| self.is_available(&project.id))
    }

    /// [`Projects::sorted`], minus the adoptions whose root is gone: what
    /// the sidebar, the Projects palette, the project menu and the rail
    /// list. Sessions of a skipped project resolve nowhere (see
    /// [`Projects::resolve_available`]) and fall back to Unfiled
    /// like any unadopted workspace.
    pub fn sorted_available(&self) -> Vec<&Project> {
        self.sorted().into_iter().filter(|project| self.is_available(&project.id)).collect()
    }

    /// The most recently opened adoption whose root is on disk: the boot
    /// and removal fallbacks skip a missing current rather than showing it.
    pub fn most_recent_available(&self) -> Option<&Project> {
        self.projects
            .iter()
            .filter(|project| self.is_available(&project.id))
            .max_by_key(|project| project.last_opened_at.clone())
    }

    /// The current adoption when its root is on disk, else the most
    /// recently opened one that is: a missing root is never current, but
    /// stays adopted, so it resumes being current when the path does — if
    /// nothing in between claimed it.
    pub fn effective_current(&self) -> Option<&Project> {
        self.current.as_deref().and_then(|id| self.find_available(id)).or_else(|| self.most_recent_available())
    }

    /// [`Projects::resolve`], but a missing root resolves nowhere: the row
    /// falls back to Unfiled while the adoption — and the
    /// session's stored project id — stay put, so the session regroups
    /// under its project when the path comes back.
    pub fn resolve_available(
        &self,
        workspace_root: Option<&str>,
        meta_project: Option<&str>,
    ) -> Option<&Project> {
        if let Some(id) = meta_project {
            if let Some(project) = self.find_available(id) {
                return Some(project);
            }
        }
        let root = workspace_root.filter(|s| !s.is_empty())?;
        let canonical = resolved(root);
        self.projects
            .iter()
            .filter(|project| self.is_available(&project.id))
            .find(|project| resolved(project.root.to_string_lossy().as_ref()) == canonical)
    }

    /// [`Self::resolve_available`], reading every root through `cache` so a
    /// batch of rows pays one `canonicalize` per distinct root instead of
    /// one per row per project. Answers are identical: the cache is a pure
    /// memo of [`canonical_str`] within the pass.
    pub fn resolve_available_cached(
        &self,
        workspace_root: Option<&str>,
        meta_project: Option<&str>,
        cache: &mut CanonicalCache,
    ) -> Option<&Project> {
        if let Some(id) = meta_project {
            if let Some(project) = self.find_available(id) {
                return Some(project);
            }
        }
        let root = workspace_root.filter(|s| !s.is_empty())?;
        let canonical = cache.get(root);
        self.projects
            .iter()
            .filter(|project| self.is_available(&project.id))
            .find(|project| {
                let stored = project.root.to_string_lossy();
                cache.get(stored.as_ref()) == canonical
            })
    }
}

/// The branch `root` is on: `git symbolic-ref --short HEAD`, so a detached
/// head is `None` rather than a guess.
///
/// Blocking; call it on the background executor. `None` on any failure, and
/// it never logs: a folder that is not a checkout is ordinary, not a warning.
pub fn branch_of(root: &Path) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(root)
        .args(["symbolic-ref", "--short", "-q", "HEAD"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let branch = String::from_utf8(output.stdout).ok()?;
    let branch = branch.trim();
    if branch.is_empty() {
        return None;
    }
    Some(branch.to_owned())
}

/// A view's reasoning effort as the store spells it: MSP's own camelCase
/// (`"high"`, `"xhigh"`), so the stored string parses back without a table.
pub fn effort_string(effort: Option<aui_protocol::ReasoningEffort>) -> Option<String> {
    effort
        .and_then(|effort| serde_json::to_value(effort).ok())
        .and_then(|value| value.as_str().map(str::to_owned))
}

/// [`effort_string`] in reverse: an unknown spelling is no effort rather than
/// an error the person has to see.
pub fn parse_effort(text: &str) -> Option<aui_protocol::ReasoningEffort> {
    serde_json::from_value::<aui_protocol::ReasoningEffort>(serde_json::Value::String(text.to_owned())).ok()
}

/// The dropped-model ids already logged: the drop repeats every start
/// until the person picks a listed model, and each distinct id logs once.
static DROPPED_MUSE_MODELS_LOGGED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

/// Record `id` as logged for the drop line. `true` when this is the first
/// sighting — the only one that logs. A poisoned lock never logs.
fn note_dropped_muse_model(id: &str) -> bool {
    DROPPED_MUSE_MODELS_LOGGED
        .get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
        .lock()
        .map(|mut logged| logged.insert(id.to_owned()))
        .unwrap_or(false)
}

/// The model a muse `session/start` may carry: the stored muse default,
/// unless a non-empty cached muse `model/list` names no such row — then
/// `None`, so muse starts on its own default instead of failing the turn.
/// An empty catalog means nothing is known yet, never a reason to drop.
pub fn muse_start_model(model: Option<String>, catalog_ids: &[String]) -> Option<String> {
    let model = model.filter(|id| !id.is_empty())?;
    if catalog_ids.is_empty() || catalog_ids.iter().any(|id| id == &model) {
        return Some(model);
    }
    if note_dropped_muse_model(&model) {
        crate::baaz_log!(
            "muse start: stored model {model} is not in the cached model/list; starting on the server default"
        );
    }
    None
}

#[cfg(test)]
mod tests {
    #[test]
    fn plan_is_kept_for_a_session_with_no_mode_of_its_own() {
        use aui_protocol::PermissionMode::{OnRequest, PromptUnmatched as Ask};
        let keep = |chose, before: Option<&str>, plan| super::standing_to_keep(chose, before.and_then(super::parse_standing), Ask, plan);
        assert_eq!(keep(None, None, false), None);
        let in_plan = keep(None, None, true);
        assert_eq!(in_plan.as_deref().and_then(super::parse_standing), Some((Ask, true)));
        assert_eq!(keep(None, in_plan.as_deref(), false).as_deref().and_then(super::parse_standing), Some((Ask, false)), "and turned off again");
        let auto = super::standing_name(OnRequest, false);
        assert_eq!(keep(None, Some(&auto), true).as_deref().and_then(super::parse_standing), Some((OnRequest, true)));
        assert_eq!(keep(Some(Ask), Some(&auto), false).as_deref().and_then(super::parse_standing), Some((Ask, false)));
    }

    #[test]
    fn resolved_roots_are_canonical_and_missing_ones_stay_raw() {
        let dir = std::env::temp_dir().join(format!("baaz-resolved-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let raw = dir.to_string_lossy().into_owned();
        let canonical = dir.canonicalize().expect("canonical").to_string_lossy().into_owned();
        assert_eq!(super::resolved(&raw), canonical);
        assert_eq!(super::resolved(&raw), canonical, "the memo answers the same");
        let missing = format!("{raw}-absent");
        assert_eq!(super::resolved(&missing), missing, "a missing root keeps its raw spelling");
        let mut cache = CanonicalCache::default();
        assert_eq!(cache.get(&raw), canonical);
        let _ = std::fs::remove_dir_all(&dir);
    }

    use super::*;

    /// The stored mode reads as the seam's mode per provider; a word this
    /// build does not know reads as no mode and never fails the rest of the
    /// defaults.
    #[test]
    fn a_stored_approval_mode_reads_and_an_unknown_one_is_dropped() {
        let known: ProjectDefaults =
            serde_json::from_value(serde_json::json!({"modes": {"codex": "promptUnmatched"}, "models": {"muse": "m"}}))
                .expect("defaults read");
        assert_eq!(known.mode_for("codex"), Some(aui_protocol::PermissionMode::PromptUnmatched));
        assert_eq!(known.mode_for("claude-code"), None, "one provider's mode is not another's");
        let unknown: ProjectDefaults =
            serde_json::from_value(serde_json::json!({"modes": {"codex": "futureMode"}, "approvalMode": "futureMode", "models": {"muse": "m"}}))
                .expect("an unknown mode never fails the file");
        assert!(unknown.modes.is_empty(), "{:?}", unknown.modes);
        assert_eq!(unknown.models.get("muse").map(String::as_str), Some("m"));
        let written = serde_json::to_value(&known).expect("defaults write");
        assert_eq!(written["modes"]["codex"], "promptUnmatched", "written keyed by provider");
        assert!(written.get("approvalMode").is_none(), "the one-for-all key is never written again");
        assert_eq!(parse_mode("DENYUNMATCHED"), Some(aui_protocol::PermissionMode::DenyUnmatched));
        for (mode, plan) in [(aui_protocol::PermissionMode::OnRequest, false), (aui_protocol::PermissionMode::PromptUnmatched, true)] {
            assert_eq!(parse_standing(&standing_name(mode, plan)), Some((mode, plan)));
        }
    }

    /// The one mode a pre-5.5 file kept for every provider becomes each
    /// declaring provider's own (nothing lost), a keyed entry already there
    /// wins, and a pick on one provider never moves another's.
    #[test]
    fn the_legacy_mode_migrates_to_every_provider_that_declares_it() {
        use aui_protocol::PermissionMode;
        let migrated: ProjectDefaults = serde_json::from_value(
            serde_json::json!({"approvalMode": "allowAll", "modes": {"codex": "denyUnmatched"}}),
        )
        .expect("defaults read");
        for id in crate::providers::ProviderId::all() {
            let expected = if id.as_str() == "codex" {
                Some(PermissionMode::DenyUnmatched)
            } else if id.descriptor().mode(PermissionMode::AllowAll).is_some() {
                Some(PermissionMode::AllowAll)
            } else {
                None
            };
            assert_eq!(migrated.mode_for(id.as_str()), expected, "{}", id.as_str());
        }
        let mut picks = migrated.clone();
        picks.note_mode("claude-code", PermissionMode::PromptUnmatched);
        assert_eq!(picks.mode_for("claude-code"), Some(PermissionMode::PromptUnmatched));
        assert_eq!(picks.mode_for("muse"), migrated.mode_for("muse"), "a pick on one provider moves no other");
        assert_eq!(picks.mode_for("codex"), Some(PermissionMode::DenyUnmatched));
    }

    /// Modes are per project per provider: the session's project keeps its
    /// pick, a project with none reads the last pick on that provider, and
    /// the project's own pick wins over a later pick made elsewhere.
    #[test]
    fn modes_are_kept_per_project_per_provider() {
        use aui_protocol::PermissionMode;
        let dir = std::env::temp_dir().join(format!("baaz-modes-{}", uuid::Uuid::new_v4()));
        let (one, two) = (dir.join("one"), dir.join("two"));
        std::fs::create_dir_all(&one).expect("one");
        std::fs::create_dir_all(&two).expect("two");
        let mut projects = Projects::default();
        projects.add(&one);
        projects.add(&two);
        let one_s = one.to_string_lossy().into_owned();
        let two_s = two.to_string_lossy().into_owned();
        projects.note_mode(Some(&one_s), "codex", PermissionMode::AllowAll);
        projects.note_mode(Some(&two_s), "codex", PermissionMode::DenyUnmatched);
        let picks_one = projects.picks(projects.resolve(Some(&one_s), None));
        let picks_two = projects.picks(projects.resolve(Some(&two_s), None));
        assert_eq!(picks_one.mode_for("codex"), Some(PermissionMode::AllowAll), "project one keeps its own");
        assert_eq!(picks_two.mode_for("codex"), Some(PermissionMode::DenyUnmatched));
        assert_eq!(picks_one.mode_for("claude-code"), None, "Full access on Codex never follows to Claude Code");
        let unfiled = projects.picks(None);
        assert_eq!(unfiled.mode_for("codex"), Some(PermissionMode::DenyUnmatched), "elsewhere: the last pick on that provider");
        let _ = std::fs::remove_dir_all(&dir);
    }
    use std::ffi::OsString;

    /// Point `BAAZ_STATE_DIR` at `dir` for the test's duration, restoring
    /// whatever was there before. The store-wide lock serializes every test
    /// that touches the variable, since two tests pointing it at two dirs at
    /// once would read each other's state.
    fn with_state_dir(dir: &Path) -> (std::sync::MutexGuard<'static, ()>, Option<OsString>) {
        let guard = crate::store::test_env_lock();
        let old = std::env::var_os("BAAZ_STATE_DIR");
        std::env::set_var("BAAZ_STATE_DIR", dir);
        (guard, old)
    }

    /// Undo [`with_state_dir`]: put the old value back before releasing the
    /// lock, so no test leaks its dir into another.
    fn restore_state_dir(guard: std::sync::MutexGuard<'static, ()>, old: Option<OsString>) {
        match old {
            Some(value) => std::env::set_var("BAAZ_STATE_DIR", value),
            None => std::env::remove_var("BAAZ_STATE_DIR"),
        }
        drop(guard);
    }

    fn state_dir(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("baaz-projects-{name}-{}", std::process::id()))
    }

    fn project_with(root: &str, colour: u8, pinned: bool) -> Project {
        Project {
            id: format!("id-{root}"),
            root: PathBuf::from(root),
            name: root.into(),
            colour,
            pinned,
            added_at: "2026-09-13T10:00:00Z".into(),
            last_opened_at: "2026-09-13T10:00:00Z".into(),
            defaults: ProjectDefaults::default(),
        }
    }

    #[test]
    fn a_store_round_trips_through_camel_case() {
        let dir = state_dir("round-trip");
        let (guard, old) = with_state_dir(&dir);
        let mut projects = Projects::default();
        let root = dir.join("ws");
        std::fs::create_dir_all(&root).expect("temp workspace");
        let id = projects.add(&root).id.clone();
        projects.current = Some(id.clone());
        projects.find(&id).expect("added");
        write(&projects);
        // The file names its fields the design's camelCase.
        let text = std::fs::read_to_string(STORE.path()).expect("projects.json");
        assert!(text.contains("\"addedAt\""), "addedAt must be camelCase: {text}");
        assert!(text.contains("\"lastOpenedAt\""), "lastOpenedAt must be camelCase: {text}");
        assert!(!text.contains("modelId"), "an empty default writes no modelId: {text}");
        let back = read();
        assert_eq!(back, projects);
        assert_eq!(back.version, 1);
        let _ = std::fs::remove_dir_all(&dir);
        restore_state_dir(guard, old);
    }

    #[test]
    fn adding_the_same_root_twice_is_one_project() {
        let mut projects = Projects::default();
        let dir = state_dir("add-twice");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let first = projects.add(&dir).clone();
        let second = projects.add(&dir).clone();
        assert_eq!(projects.projects.len(), 1);
        assert_eq!(first.id, second.id);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_symlinked_spelling_is_the_same_project() {
        let base = state_dir("symlink");
        let real = base.join("real");
        std::fs::create_dir_all(&real).expect("temp dir");
        #[cfg(unix)]
        {
            let link = base.join("link");
            std::os::unix::fs::symlink(&real, &link).expect("symlink");
            let mut projects = Projects::default();
            let first = projects.add(&real).id.clone();
            let second = projects.add(&link).id.clone();
            assert_eq!(first, second);
            assert_eq!(projects.projects.len(), 1);
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    #[cfg(target_os = "macos")]
    fn tmp_and_private_tmp_are_the_same_project() {
        let dir = PathBuf::from(format!("/tmp/baaz-projects-tmp-{}", std::process::id()));
        std::fs::create_dir_all(&dir).expect("temp dir");
        let mut projects = Projects::default();
        let first = projects.add(&dir).id.clone();
        let aliased = PathBuf::from(format!("/private/tmp/baaz-projects-tmp-{}", std::process::id()));
        let second = projects.add(&aliased).id.clone();
        assert_eq!(first, second);
        assert_eq!(projects.projects.len(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_newcomer_takes_the_least_used_colour() {
        let mut projects = Projects::default();
        assert_eq!(projects.add(Path::new("/x/a")).colour, 1);
        assert_eq!(projects.add(Path::new("/x/b")).colour, 2);
        // Colours 1, 1, 2 in use: the next least-used slot is 3.
        projects.projects[0].colour = 1;
        projects.projects[1].colour = 1;
        projects.projects.push(project_with("/x/c", 2, false));
        assert_eq!(projects.add(Path::new("/x/d")).colour, 3);
    }

    #[test]
    fn resolve_prefers_the_stored_id_then_the_root_and_never_a_prefix() {
        let mut projects = Projects::default();
        projects.projects.push(project_with("/work/a", 1, false));
        projects.projects[0].id = "aaa".into();
        projects.projects.push(project_with("/work/b", 2, false));
        projects.projects[1].id = "bbb".into();
        // The stored id beats the root.
        assert_eq!(projects.resolve(Some("/work/a"), Some("bbb")).map(|p| p.id.as_str()), Some("bbb"));
        // A removed id falls through to the root.
        assert_eq!(projects.resolve(Some("/work/a"), Some("gone")).map(|p| p.id.as_str()), Some("aaa"));
        // A subfolder is not the project.
        assert_eq!(projects.resolve(Some("/work/a/child"), None), None);
        // A sibling prefix is not the project either.
        assert_eq!(projects.resolve(Some("/work/abc"), None), None);
        assert_eq!(projects.resolve(None, None), None);
        assert_eq!(projects.resolve(Some(""), None), None);
    }

    #[test]
    fn removing_forgets_and_clears_a_dangling_current() {
        let mut projects = Projects::default();
        projects.projects.push(project_with("/work/a", 1, false));
        projects.projects[0].id = "aaa".into();
        projects.current = Some("aaa".into());
        assert!(projects.remove("aaa"));
        assert!(!projects.remove("aaa"));
        assert!(projects.current.is_none());
    }

    #[test]
    fn touching_bumps_last_opened_and_most_recent_follows() {
        let base = state_dir("most-recent");
        for child in ["a", "b"] {
            std::fs::create_dir_all(base.join(child)).expect("temp dir");
        }
        let mut projects = Projects::default();
        let mut a = project_with(base.join("a").to_str().expect("utf8"), 1, false);
        a.id = "aaa".into();
        a.last_opened_at = "2020-01-01T00:00:00Z".into();
        projects.projects.push(a);
        let mut b = project_with(base.join("b").to_str().expect("utf8"), 2, false);
        b.id = "bbb".into();
        b.last_opened_at = "2021-01-01T00:00:00Z".into();
        projects.projects.push(b);
        assert_eq!(projects.most_recent_available().map(|p| p.id.as_str()), Some("bbb"));
        projects.touch("aaa");
        assert_eq!(projects.most_recent_available().map(|p| p.id.as_str()), Some("aaa"));
        let _ = std::fs::remove_dir_all(&base);
    }

    /// Pinned first whatever the stamps say, then name order: the one
    /// pinned-first property the recency order had that the name order keeps.
    #[test]
    fn a_pinned_project_leads_whatever_its_activity() {
        let mut projects = Projects::default();
        let mut zebra = project_with("/work/zebra", 1, true);
        zebra.id = "zebra".into();
        zebra.name = "zebra".into();
        // Ancient stamps on the pinned project: under recency it would sink.
        zebra.added_at = "2020-01-01T00:00:00Z".into();
        zebra.last_opened_at = "2020-01-01T00:00:00Z".into();
        projects.projects.push(zebra);
        let mut alpha = project_with("/work/alpha", 2, false);
        alpha.id = "alpha".into();
        alpha.name = "alpha".into();
        projects.projects.push(alpha);
        let order: Vec<&str> = projects.sorted().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, vec!["zebra", "alpha"]);
    }

    #[test]
    fn sorting_is_pinned_first_then_name_case_insensitive() {
        let mut projects = Projects::default();
        for (root, name, pinned) in
            [("/work/beta", "beta", false), ("/work/Alpha", "Alpha", false), ("/work/pinned", "pinned", true)]
        {
            let mut project = project_with(root, 1, pinned);
            project.id = name.into();
            project.name = name.into();
            projects.projects.push(project);
        }
        let order: Vec<&str> = projects.sorted().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, vec!["pinned", "Alpha", "beta"]);
    }

    /// O1: touching, opening and newer sessions never reorder the groups.
    /// A touch rewrites `last_opened_at`, but the name order never reads it.
    #[test]
    fn order_is_by_name_never_by_activity() {
        fn order(projects: &Projects) -> Vec<String> {
            projects.sorted().iter().map(|p| p.id.clone()).collect()
        }
        let mut projects = Projects::default();
        for (id, name) in [("mmm", "mmm"), ("aaa", "aaa")] {
            let mut project = project_with(&format!("/work/{id}"), 1, false);
            project.id = id.into();
            project.name = name.into();
            project.added_at = "2026-09-13T10:00:00Z".into();
            project.last_opened_at = "2026-09-13T10:00:00Z".into();
            projects.projects.push(project);
        }
        assert_eq!(order(&projects), vec!["aaa", "mmm"]);
        // Touching (what opening a session used to do) moves no group.
        projects.touch("mmm");
        assert_eq!(order(&projects), vec!["aaa", "mmm"]);
        // Neither does a newer adoption stamp on the later-named project.
        projects.projects.iter_mut().find(|p| p.id == "mmm").expect("mmm").added_at =
            "2026-09-14T10:00:00Z".into();
        assert_eq!(order(&projects), vec!["aaa", "mmm"]);
    }

    /// O1: a freshly adopted project lands at its name, not on top. The
    /// header crumb names it and scroll-into-view finds it instead.
    #[test]
    fn a_freshly_adopted_project_sorts_by_name() {
        let mut projects = Projects::default();
        let mut used = project_with("/work/used", 1, false);
        used.id = "used".into();
        used.name = "used".into();
        projects.projects.push(used);
        let mut fresh = project_with("/work/fresh", 2, false);
        fresh.id = "fresh".into();
        fresh.name = "fresh".into();
        // Adopted now; never opened, so no session activity at all.
        fresh.added_at = "2026-09-13T16:00:00Z".into();
        fresh.last_opened_at = String::new();
        projects.projects.push(fresh);

        let order: Vec<&str> = projects.sorted().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, vec!["fresh", "used"]);
    }

    /// Name ties (case-insensitively) fall back to `added_at`, then id — so
    /// even unparseable stamps order deterministically and never by activity.
    #[test]
    fn name_ties_break_by_added_at_then_id() {
        let mut projects = Projects::default();
        for (id, added_at) in [("second", "2026-09-13T11:00:00Z"), ("first", "2026-09-13T10:00:00Z")] {
            let mut project = project_with(&format!("/work/{id}"), 1, false);
            project.id = id.into();
            project.name = "Same".into();
            project.added_at = added_at.into();
            projects.projects.push(project);
        }
        let order: Vec<&str> = projects.sorted().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(order, vec!["first", "second"]);
    }

    #[test]
    fn a_corrupt_file_reads_as_empty() {
        let dir = state_dir("corrupt");
        let (guard, old) = with_state_dir(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        std::fs::write(STORE.path(), b"not json").expect("corrupt file");
        let projects = read();
        assert!(projects.projects.is_empty());
        assert!(projects.current.is_none());
        let _ = std::fs::remove_dir_all(&dir);
        restore_state_dir(guard, old);
    }

    #[test]
    fn a_missing_file_reads_as_an_empty_versioned_store() {
        let dir = state_dir("missing");
        let (guard, old) = with_state_dir(&dir);
        let projects = read();
        assert_eq!(projects, Projects::default());
        assert_eq!(projects.version, 1);
        restore_state_dir(guard, old);
    }

    #[test]
    fn a_branch_is_none_outside_a_checkout() {
        let dir = state_dir("no-git");
        std::fs::create_dir_all(&dir).expect("temp dir");
        assert_eq!(branch_of(&dir), None);
        assert_eq!(branch_of(Path::new("/nonexistent-baaz-root")), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn effort_spells_round_trip_through_json() {
        use aui_protocol::ReasoningEffort;
        assert_eq!(effort_string(Some(ReasoningEffort::High)).as_deref(), Some("high"));
        assert_eq!(effort_string(Some(ReasoningEffort::Xhigh)).as_deref(), Some("xhigh"));
        assert_eq!(effort_string(None), None);
        assert_eq!(parse_effort("high"), Some(ReasoningEffort::High));
        assert_eq!(parse_effort("xhigh"), Some(ReasoningEffort::Xhigh));
        assert_eq!(parse_effort("nonsense"), None);
    }

    #[test]
    fn a_codex_model_pick_never_becomes_the_muse_start_model() {
        let mut projects = Projects::default();
        let dir = state_dir("per-provider-defaults");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let id = projects.add(&dir).id.clone();
        let project = projects.projects.iter_mut().find(|p| p.id == id).expect("added");
        // A Codex pick lands under the Codex key, exactly as
        // `note_project_default` records it from the picking view.
        project.defaults.note_model("codex", "gpt-6-astra");
        project.defaults.note_effort("codex", Some("xhigh".into()));
        // Each provider reads its own default: Codex's pick never leaks lanes.
        let picks = |projects: &Projects| projects.picks(projects.find(&id));
        assert_eq!(picks(&projects).model_for("muse"), None, "a Codex pick must not start a muse session");
        assert_eq!(picks(&projects).model_for("codex").as_deref(), Some("gpt-6-astra"));
        // And a muse pick later does not disturb the Codex entry.
        projects
            .projects
            .iter_mut()
            .find(|p| p.id == id)
            .expect("added")
            .defaults
            .note_model("muse", "muse-spark-1.3");
        assert_eq!(picks(&projects).model_for("codex").as_deref(), Some("gpt-6-astra"));
        assert_eq!(picks(&projects).model_for("muse").as_deref(), Some("muse-spark-1.3"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_stored_model_the_muse_catalog_does_not_list_is_dropped() {
        let listed = vec!["muse-spark-1.3".to_owned(), "muse-everyday".to_owned()];
        // A stored default the catalog names rides along.
        assert_eq!(
            muse_start_model(Some("muse-spark-1.3".to_owned()), &listed).as_deref(),
            Some("muse-spark-1.3")
        );
        // A stored id the catalog omits (a foreign pick kept through
        // migration) is dropped, so muse starts on its own default.
        assert_eq!(muse_start_model(Some("gpt-6-astra".to_owned()), &listed), None);
        // Nothing stored stays nothing.
        assert_eq!(muse_start_model(None, &listed), None);
        // An empty cache means nothing is known yet, never a reason to drop.
        assert_eq!(
            muse_start_model(Some("gpt-6-astra".to_owned()), &[]).as_deref(),
            Some("gpt-6-astra")
        );
    }

    #[test]
    fn an_old_model_id_loads_as_the_muse_default_and_round_trips() {
        // A pre-keying store: one project with a lone `modelId` + `effort`.
        let text = serde_json::json!({
            "version": 1,
            "current": null,
            "projects": [{
                "id": "aaa",
                "root": "/work/a",
                "name": "a",
                "colour": 1,
                "pinned": false,
                "addedAt": "2026-09-13T10:00:00Z",
                "lastOpenedAt": "2026-09-13T10:00:00Z",
                "defaults": {
                    "modelId": "muse-spark-1.3",
                    "effort": "high",
                },
            }],
        });
        let projects: Projects = serde_json::from_value(text).expect("old projects.json loads");
        let defaults = &projects.projects.iter().find(|p| p.id == "aaa").expect("aaa").defaults;
        assert_eq!(defaults.model_for("muse").as_deref(), Some("muse-spark-1.3"));
        assert_eq!(defaults.model_for("codex"), None, "the old id never leaks to another lane");
        assert_eq!(defaults.effort_for("muse").as_deref(), Some("high"));
        // Round-trips in the keyed shape: no `modelId` is written back.
        let back = serde_json::to_value(&projects).expect("serializes");
        let written = back["projects"][0]["defaults"].clone();
        assert_eq!(written["models"]["muse"], serde_json::Value::from("muse-spark-1.3"));
        assert!(written.get("modelId").is_none(), "the legacy spelling is never rewritten");
        let again: Projects = serde_json::from_value(back).expect("rewritten store loads");
        assert_eq!(again, projects);
        // A foreign `modelId` is not kept for muse at all.
        let text = serde_json::json!({
            "version": 1,
            "projects": [{
                "id": "bbb",
                "root": "/work/b",
                "name": "b",
                "defaults": { "modelId": "gpt-6-astra" },
            }],
        });
        let projects: Projects = serde_json::from_value(text).expect("foreign modelId loads");
        let defaults = &projects.projects.iter().find(|p| p.id == "bbb").expect("bbb").defaults;
        assert_eq!(defaults.model_for("muse"), None);
        assert_eq!(defaults.model_for("codex"), None);
    }

    /// Two adoptions on disk, one whose root is gone: the store keeps both,
    /// every listing shows one. The base name is per test: parallel tests
    /// must never share a temp dir one of them removes at the end.
    fn availability_store(name: &str) -> (PathBuf, Projects) {
        let base = state_dir(name);
        let here = base.join("here");
        std::fs::create_dir_all(&here).expect("temp dir");
        let mut projects = Projects::default();
        let mut present = project_with(here.to_str().expect("utf8"), 1, false);
        present.id = "present".into();
        present.name = "present".into();
        projects.projects.push(present);
        // Never created: the deleted worktree.
        let mut gone = project_with(base.join("gone").to_str().expect("utf8"), 2, false);
        gone.id = "gone".into();
        gone.name = "gone".into();
        gone.last_opened_at = "2026-09-14T10:00:00Z".into();
        projects.projects.push(gone);
        (base, projects)
    }

    #[test]
    fn a_missing_root_is_skipped_but_stays_adopted() {
        let (base, mut projects) = availability_store("availability-skipped");
        // The list refresh measures the roots off the UI thread.
        let answers = projects.measure_availability();
        projects.refresh_availability(&answers);
        // The store still holds both: hiding is a listing rule, and a folder
        // on an unmounted volume comes back when the path does.
        assert_eq!(projects.projects.len(), 2);
        assert!(projects.find("gone").is_some());
        // Every listing shows one.
        assert!(!projects.is_available("gone"));
        assert!(projects.is_available("present"));
        assert!(projects.find_available("gone").is_none());
        let listed: Vec<&str> = projects.sorted_available().iter().map(|p| p.id.as_str()).collect();
        assert_eq!(listed, vec!["present"]);
        // The pure order is untouched: `sorted` still names both.
        assert_eq!(projects.sorted().len(), 2);
        // Sessions of the missing root resolve nowhere — Unfiled.
        assert!(projects.resolve_available(Some("gone-root"), Some("gone")).is_none());
        assert!(projects.resolve_available(Some(projects.projects[1].root.to_str().expect("utf8")), None).is_none());
        // A present root resolves exactly as before.
        let root = projects.projects[0].root.to_str().expect("utf8").to_owned();
        assert_eq!(
            projects.resolve_available(Some(&root), None).map(|p| p.id.as_str()),
            projects.resolve(Some(&root), None).map(|p| p.id.as_str()),
        );
        assert_eq!(projects.resolve_available(Some(&root), None).map(|p| p.id.as_str()), Some("present"));
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn filtering_writes_nothing_back_to_the_store() {
        let dir = state_dir("availability-quiet");
        let (guard, old) = with_state_dir(&dir);
        let (base, projects) = availability_store("availability-quiet-store");
        write(&projects);
        let before = std::fs::read(STORE.path()).expect("projects.json");
        // Every read in the listing path, twice over for the cache.
        let _ = projects.sorted_available();
        let _ = projects.sorted_available();
        let _ = projects.resolve_available(None, Some("gone"));
        let _ = projects.most_recent_available();
        let _ = projects.effective_current();
        assert_eq!(std::fs::read(STORE.path()).expect("projects.json"), before);
        let _ = std::fs::remove_dir_all(&dir);
        let _ = std::fs::remove_dir_all(&base);
        restore_state_dir(guard, old);
    }

    #[test]
    fn a_missing_current_falls_back_to_the_most_recent_present_root() {
        let (base, mut projects) = availability_store("availability-current");
        let answers = projects.measure_availability();
        projects.refresh_availability(&answers);
        projects.current = Some("gone".into());
        assert_eq!(projects.effective_current().map(|p| p.id.as_str()), Some("present"));
        // Nothing on disk: no current at all, but the adoptions survive.
        std::fs::remove_dir_all(base.join("here")).expect("remove root");
        // A fresh store reads the removed root missing once the refresh has
        // measured it (no stale positive carried from the earlier store).
        let mut cold = Projects { projects: projects.projects.clone(), ..Projects::default() };
        let answers = cold.measure_availability();
        cold.refresh_availability(&answers);
        assert!(cold.effective_current().is_none());
        assert_eq!(cold.projects.len(), 2);
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn a_refresh_resets_a_stale_answer_and_prunes_the_forgotten() {
        let base = state_dir("availability-refresh");
        let root = base.join("ws");
        let mut projects = Projects::default();
        let mut project = project_with(root.to_str().expect("utf8"), 1, false);
        project.id = "ws".into();
        projects.projects.push(project);
        // Never measured: reads available — the UI thread never stats.
        assert!(projects.is_available("ws"));
        // Measured missing; the answer holds until the next refresh, even
        // after the folder appears.
        let answers = projects.measure_availability();
        projects.refresh_availability(&answers);
        assert!(!projects.is_available("ws"));
        std::fs::create_dir_all(&root).expect("temp dir");
        assert!(!projects.is_available("ws"), "no stat on the UI thread");
        // The next list refresh rechecks off-thread and records the answers.
        let mut answers = std::collections::HashMap::new();
        answers.insert("ws".to_owned(), true);
        answers.insert("forgotten".to_owned(), true);
        projects.refresh_availability(&answers);
        assert!(projects.is_available("ws"));
        // Forgetting drops the adoption and its answer: a re-added id starts cold.
        assert!(projects.remove("ws"));
        let mut project = project_with(root.to_str().expect("utf8"), 1, false);
        project.id = "ws".into();
        projects.projects.push(project);
        std::fs::remove_dir_all(&root).expect("remove root");
        // Cold again: unmeasured, so it reads available until the refresh
        // measures it — and then the old positive does not linger.
        assert!(projects.is_available("ws"));
        let answers = projects.measure_availability();
        projects.refresh_availability(&answers);
        assert!(!projects.is_available("ws"), "no stale positive survives forgetting");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// The unfiled lane's folder. A disposable run must never create or
    /// write the real `~/Baaz`, so a state dir of its own redirects it.
    #[test]
    fn the_default_workspace_follows_a_disposable_state_dir() {
        let dir = state_dir("default-workspace");
        std::fs::create_dir_all(&dir).expect("temp dir");
        let (guard, old) = with_state_dir(&dir);
        let root = default_workspace();
        assert_eq!(root, dir.join("workspace"), "a run with its own state dir keeps its workspace there");
        assert!(!root.exists(), "nothing exists before it is asked for");
        let made = ensure_default_workspace().expect("the folder is creatable");
        assert!(made.is_dir(), "asking for it makes it");
        // Idempotent: a second boot finds it rather than failing on it.
        assert!(ensure_default_workspace().is_some());
        // And it is a workspace, so the `@` picker will actually walk it.
        assert!(is_workspace_root(&made));
        restore_state_dir(guard, old);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// D39's rule, which decides both what boot adopts and whether the `@`
    /// and `/` menus are primed at all. A bundle opened from Finder starts at
    /// `/`, so getting this wrong walks the whole disk on first launch.
    #[test]
    fn neither_the_filesystem_root_nor_home_is_a_workspace() {
        assert!(!is_workspace_root(Path::new("/")), "/ holds the machine, not one piece of work");
        if let Some(home) = std::env::var_os("HOME") {
            assert!(!is_workspace_root(Path::new(&home)), "$HOME is where a launch lands, not a project");
            // A directory inside $HOME is ordinary: only $HOME itself is out.
            assert!(is_workspace_root(&Path::new(&home).join("Projects").join("thing")));
        }
        assert!(is_workspace_root(Path::new("/tmp/some-checkout")));
    }
}

//! Owns the search field and the latest off-thread results for the palette.

use std::cell::RefCell;

use aui::composer::composer_state_rows;
use gpui::{AppContext as _, Context, Entity, EventEmitter, SharedString, Subscription, Task, Window};
use gpui_kit::base::input::{InputEvent, TextareaState};

use crate::layout::LayoutGlobal as _;
use crate::search::{FileHit, SessionHit};
use crate::wire::WireCall;

/// What decides the search card's status line: whether the query is blank,
/// how many sessions and files came back, and the
/// scope it was queried in — a narrowed palette names its project.
type SearchStatusKey = (bool, usize, usize, bool, String, bool);

pub(crate) enum SearchEvent {
    QueryChanged,
    ResultsChanged,
}

pub(crate) struct SearchPalette {
    pub(crate) field: Entity<TextareaState>,
    sessions: Vec<SessionHit>,
    files: Vec<FileHit>,
    epoch: u64,
    /// The epoch whose results have landed: behind `epoch` while a search
    /// runs, so an empty list says "Searching…", not "No matches".
    answered: u64,
    status: RefCell<Option<(SearchStatusKey, SharedString)>>,
    tasks: Vec<Task<()>>,
    _input: Subscription,
}

impl EventEmitter<SearchEvent> for SearchPalette {}

impl WireCall for SearchPalette {
    fn wire_tasks(&mut self) -> &mut Vec<Task<()>> {
        &mut self.tasks
    }
}

impl SearchPalette {
    pub(crate) fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = cx.new(|cx| composer_state_rows("Search sessions and created files", 1, 1, window, cx));
        let input = cx.subscribe(&field, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.emit(SearchEvent::QueryChanged);
            }
        });
        Self {
            field,
            sessions: Vec::new(),
            files: Vec::new(),
            epoch: 0,
            answered: 0,
            status: RefCell::new(None),
            tasks: Vec::new(),
            _input: input,
        }
    }

    pub(crate) fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.field.update(cx, |state, cx| state.set_value(String::new(), window, cx));
        self.sessions.clear();
        self.files.clear();
    }

    #[cfg(all(test, feature = "probe"))]
    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn refresh_search(&mut self, scope: Option<String>, cx: &mut Context<Self>) {
        self.epoch += 1;
        let epoch = self.epoch;
        let query = self.field.read(cx).value().to_string();
        let work = move || match crate::search::with_reader(|connection| {
            let sessions: Vec<crate::search::SessionHit> =
                crate::search::query_sessions(connection, &query, crate::search::LIMIT)
                    .into_iter()
                    .filter(|hit| crate::search::matches_scope(hit.workspace.as_deref(), scope.as_deref()))
                    .collect();
            let files: Vec<crate::search::FileHit> =
                crate::search::query_files(connection, &query, crate::search::LIMIT)
                    .into_iter()
                    .filter(|hit| crate::search::matches_scope(hit.workspace.as_deref(), scope.as_deref()))
                    .collect();
            (sessions, files)
        }) {
            Ok((sessions, files)) => {
                crate::log::boot_mark(&format!(
                    "search q={query:?} scope={scope:?} sessions={} files={}",
                    sessions.len(),
                    files.len()
                ));
                (sessions, files)
            }
            Err(error) => {
                crate::log::boot_mark(&format!("search db open failed: {error}"));
                (Vec::new(), Vec::new())
            }
        };
        self.wire_call(cx, work, move |this, (sessions, files), cx| {
            if this.epoch != epoch {
                return;
            }
            this.sessions = sessions;
            this.files = files;
            this.answered = epoch;
            cx.emit(SearchEvent::ResultsChanged);
        });
    }

    /// The words a search pick of `session_id` lands on in its transcript
    /// (docs/90 8.5): the query, or the part of it the hit's snippet holds.
    pub(crate) fn hit_words(&self, session_id: &str, cx: &gpui::App) -> String {
        let typed = self.field.read(cx).value().to_string();
        let snippet = self.sessions.iter().find(|hit| hit.session_id == session_id).map(|hit| hit.snippet.as_str()).unwrap_or_default();
        baaz_core::session_tools::find_words(std::slice::from_ref(&typed), snippet)
    }

    /// The search palette's rows: session hits, then file hits, in the order
    /// the palette draws them so the keyboard and the click agree.
    ///
    /// Each id carries its section (`s:<session>` or `f:<session>:<path>`).
    /// An empty query is recent sessions from the sidebar order plus recently
    /// recorded files.
    pub(crate) fn rows(
        &self,
        recent: impl FnOnce() -> std::rc::Rc<Vec<crate::sidebar::SessionEntry>>,
        by_id: &std::collections::HashMap<&str, &crate::sidebar::SessionEntry>,
        cx: &gpui::App,
    ) -> Vec<(SharedString, SharedString, SharedString)> {
        let mut rows = Vec::new();
        if self.field.read(cx).value().trim().is_empty() {
            for entry in recent().iter().take(crate::app::PALETTE_ROWS) {
                rows.push((
                    format!("s:{}", entry.id).into(),
                    entry.label.clone().into(),
                    SharedString::from("recent"),
                ));
            }
        } else {
            for hit in &self.sessions {
                let detail =
                    if hit.snippet.is_empty() { SharedString::from("match") } else { hit.snippet.clone().into() };
                rows.push((format!("s:{}", hit.session_id).into(), hit.label.clone().into(), detail));
            }
        }
        for hit in &self.files {
            let label = by_id
                .get(hit.session_id.as_str())
                .map(|entry| entry.label.clone())
                .unwrap_or_else(|| "created file".to_owned());
            rows.push((format!("f:{}:{}", hit.session_id, hit.path).into(), hit.path.clone().into(), label.into()));
        }
        rows
    }

    /// The search card's status line: what the query found, or what an
    /// empty query offers.
    /// Three facts decide it — whether the query is blank and how many
    /// sessions and files came back — so it is built when one of them changes
    /// and not on every frame the palette is open.
    /// What the empty list says under a query: "Searching…" until this
    /// query's results land, then "No matches"; nothing with no query.
    pub(crate) fn empty_words(&self, cx: &gpui::App) -> Option<SharedString> {
        if self.field.read(cx).value().trim().is_empty() {
            None
        } else if self.answered != self.epoch {
            Some("Searching\u{2026}".into())
        } else {
            Some("No matches".into())
        }
    }

    pub(crate) fn status(&self, project: String, cx: &gpui::App) -> SharedString {
        let blank = self.field.read(cx).value().trim().is_empty();
        let scoped = !crate::layout::Layout::get(cx).search_all_projects;
        let searching = self.answered != self.epoch;
        let key = (blank, self.sessions.len(), self.files.len(), scoped, project.clone(), searching);
        let mut cache = self.status.borrow_mut();
        if let Some((cached, status)) = cache.as_ref() {
            if *cached == key {
                return status.clone();
            }
        }
        let (_, sessions, files, _, _, _) = key;
        let status: SharedString = if blank {
            // A palette narrowed to the current project says whose.
            if scoped && !project.is_empty() {
                format!("Search {project}…").into()
            } else {
                "Search sessions and created files".into()
            }
        } else if sessions + files == 0 && searching {
            "Searching\u{2026}".into()
        } else if sessions + files == 0 {
            "No matches".into()
        } else {
            let mut parts = Vec::new();
            if sessions > 0 {
                parts.push(format!("{sessions} session{}", if sessions == 1 { "" } else { "s" }));
            }
            if files > 0 {
                parts.push(format!("{files} file{}", if files == 1 { "" } else { "s" }));
            }
            parts.join(" \u{00b7} ").into()
        };
        *cache = Some((key, status.clone()));
        status
    }
}

//! The service's answers to the session and memory tools (docs/85
//! 12.3; docs/90 6.11): `session_search`, `session_read`, `memory_save`, `memory_edit`, `memory_read`, `code_find`.
//!
//! Each runs on a worker thread (baaz.db and the transcript store, which
//! holds the search tables, are never read on the UI thread) and answers its reply channel
//! itself. The calling session is the bridge's, never the agent's word
//! (rule 20): its id and project root come from the service's registry.

use std::path::Path;

use serde_json::{json, Value};

/// The tools this module answers.
pub const MEMORY_TOOL_NAMES: [&str; 6] = ["session_search", "session_read", "memory_save", "memory_edit", "code_find", "memory_read"];

/// Answer one call. `root` is the calling session's project root and
/// `session` its id; `limit`, when set, the one project its past-session
/// reads may reach ([`read_limit`]); `live`, for a `session_read`, the
/// turns of the read session's live runtime when one is open
/// ([`read_target`] names it).
pub fn handle(tool: &str, params: &Value, root: &str, session: &str, limit: Option<&Path>, live: Option<Vec<aui_protocol::Turn>>) -> Result<Value, String> {
    match tool {
        "session_search" => search(params, root, session, limit),
        "session_read" => read(params, session, limit, live),
        "memory_save" => save(params, root),
        "memory_edit" => edit(params, root),
        "memory_read" => read_note(params, root),
        "code_find" => code_find(params, root),
        other => Err(format!("unknown tool: {other}")),
    }
}

/// docs/90 2.1, D36: the project a Read-only worker's (a reviewer's or a
/// helper's) `session_search` and `session_read` are limited to — its
/// lead's. Cross-project reads are a lead's tool for finding earlier work,
/// not a worker's. `None` for any other session. Reads baaz.db: call it
/// off the UI thread.
pub fn read_limit(session: &str, root: &str) -> Option<std::path::PathBuf> {
    let worker = session.to_owned();
    let task = baaz_core::db::read(baaz_core::db::path(), move |opened| baaz_core::db::tasks::for_worker(&opened.conn, &worker).ok().flatten()).flatten()?;
    let lead = task.lead_session.clone();
    let lead_workspace = baaz_core::db::read(baaz_core::db::path(), move |opened| baaz_core::session_tools::facts_from_db(&opened.conn, &lead))
        .flatten()
        .and_then(|facts| facts.workspace);
    limit_for(task.role, lead_workspace.as_deref(), root)
}

/// [`read_limit`]'s rule: a worker that does not write reads its lead's
/// project (its own folder's when the lead's is unknown).
fn limit_for(role: baaz_core::tasks::Role, lead_workspace: Option<&str>, root: &str) -> Option<std::path::PathBuf> {
    (!role.writes()).then(|| baaz_core::providers::main_repo_root(Path::new(lead_workspace.unwrap_or(root))))
}

fn search(params: &Value, root: &str, caller: &str, limit: Option<&Path>) -> Result<Value, String> {
    let queries: Vec<String> = params
        .get("queries")
        .and_then(Value::as_array)
        .map(|list| list.iter().filter_map(Value::as_str).map(str::to_owned).collect())
        .unwrap_or_default();
    // A limited worker searches its lead's project, whatever scope it asks.
    let all = limit.is_none() && params.get("scope").and_then(Value::as_str) == Some("all");
    let project = limit.map(Path::to_path_buf).unwrap_or_else(|| baaz_core::providers::main_repo_root(Path::new(root)));
    let in_project = move |folder: &str| baaz_core::providers::main_repo_root(Path::new(folder)) == project;
    // Each phrasing's words, then the sessions named so (F-386), then the
    // digests that mention them (12.4).
    let state = crate::store::support_dir();
    let run = |query: &str| {
        let mut hits = crate::search::with_reader(|conn| crate::search::query_sessions(conn, query, 20)).unwrap_or_default();
        let digests = baaz_core::transcripts::with_store(&state, |conn| baaz_core::digest::matching(conn, query, 10))
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        let asked = query.to_owned();
        let titled = baaz_core::db::read(baaz_core::db::path(), move |opened| baaz_core::session_tools::titled(&opened.conn, &asked, 5).ok()).flatten();
        for hit in titled.into_iter().flatten().chain(digests) {
            if !hits.iter().any(|known| known.session_id == hit.session_id) {
                hits.push(hit);
            }
        }
        hits
    };
    let facts = |id: &str| {
        let lookup = id.to_owned();
        let mut facts =
            baaz_core::db::read(baaz_core::db::path(), move |opened| baaz_core::session_tools::facts_from_db(&opened.conn, &lookup)).flatten()?;
        let digest = baaz_core::transcripts::with_store(&state, |conn| baaz_core::digest::load(conn, &facts.provider, id))
            .ok()
            .and_then(Result::ok)
            .flatten();
        if let Some((text, _)) = digest {
            facts.digest = text;
        }
        Some(facts)
    };
    let found = baaz_core::session_tools::search(&queries, caller, (!all).then_some(&in_project as &dyn Fn(&str) -> bool), &run, &facts)?;
    // Each result carries a read-only preview the transcript row opens in
    // the right pane, written here, off the UI thread.
    let results: Vec<Value> = found
        .iter()
        .map(|result| {
            let mut value = serde_json::to_value(result).unwrap_or(Value::Null);
            if let Some(preview) = write_preview(&state, result) {
                value["preview"] = Value::String(preview.to_string_lossy().into_owned());
            }
            // docs/90 8.5: the words the row's Open lands on in the session.
            value["find"] = Value::String(baaz_core::session_tools::find_words(&queries, &result.snippet));
            value
        })
        .collect();
    Ok(json!({"results": results, "scope": if all { "all" } else { "project" }}))
}

/// `<state>/session-previews/<id>.md` for a found session, from the
/// transcript store; `None` when the store has not kept it.
fn write_preview(state: &Path, found: &baaz_core::session_tools::Found) -> Option<std::path::PathBuf> {
    let turns = baaz_core::transcripts::with_store(state, |conn| baaz_core::transcripts::read(conn, &found.provider, &found.session))
        .ok()?
        .ok()??;
    let safe: String = found.session.chars().filter(|c| c.is_ascii_alphanumeric() || *c == '-').collect();
    let dir = state.join("session-previews");
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("{safe}.md"));
    std::fs::write(&path, baaz_core::session_tools::preview_markdown(found, &turns)).ok()?;
    Some(path)
}

/// The session a `session_read` names: its `session` argument, as agents
/// spell the key (seen live: `sessionId`), else the caller's own.
pub fn read_target(params: &Value, current: &str) -> String {
    ["session", "sessionId", "session_id", "id"]
        .iter()
        .find_map(|key| params.get(*key).and_then(Value::as_str).filter(|s| !s.is_empty()))
        .unwrap_or(current)
        .to_owned()
}

fn read(params: &Value, current: &str, limit: Option<&Path>, live: Option<Vec<aui_protocol::Turn>>) -> Result<Value, String> {
    let facts = |id: &str| {
        let lookup = id.to_owned();
        baaz_core::db::read(baaz_core::db::path(), move |opened| baaz_core::session_tools::facts_from_db(&opened.conn, &lookup)).flatten()
    };
    // A session Baaz never opened (or one the provider has moved past) is
    // read from the provider's own file (docs/87 18.7), text only.
    let stored = |provider: &str, session: &str| {
        let file = baaz_core::transcripts::stored_file(provider, session);
        baaz_core::transcripts::with_store(&crate::store::support_dir(), |conn| baaz_core::transcripts::read_or_fold(conn, provider, session, file.as_deref()))
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())
    };
    read_with(params, current, limit, &facts, live, &stored)
}

/// What [`read_with`] reads a session's kept turns with: `(provider,
/// session)` to the store's turns, `None` when it keeps none.
type StoredTurns<'a> = &'a dyn Fn(&str, &str) -> Result<Option<Vec<aui_protocol::Turn>>, String>;

/// `session_read` with its session lookup (`facts`) and store read
/// (`stored`) passed in. `live` is the read session's open runtime's turns:
/// they win when they hold more than the store (docs/90 2.4, F-079) — a
/// Muse worker's store row is written only at a settled turn Baaz saw, so a
/// lead reading a reviewer that has not settled (or whose earlier turns
/// were never recorded) read nothing while its view showed the answer.
fn read_with(
    params: &Value,
    current: &str,
    limit: Option<&Path>,
    facts: &dyn Fn(&str) -> Option<baaz_core::session_tools::Facts>,
    live: Option<Vec<aui_protocol::Turn>>,
    stored: StoredTurns<'_>,
) -> Result<Value, String> {
    let session = read_target(params, current);
    let query = params.get("query").and_then(Value::as_str).map(str::to_owned);
    let facts = facts(&session).ok_or_else(|| format!("no session {session} in Baaz"))?;
    if facts.excluded {
        return Err("that is a side session; it has nothing to read".into());
    }
    within_limit(limit, &session, current, facts.workspace.as_deref())?;
    let kept = stored(&facts.provider, &session)?;
    let live = live.filter(|turns| turns.len() > kept.as_ref().map_or(0, Vec::len));
    let turns = live
        .or(kept)
        .ok_or_else(|| "Baaz cannot read that session's turns (it keeps none, and the provider left no file Baaz can read)".to_owned())?;
    Ok(json!({"session": session, "title": facts.title, "provider": facts.provider, "turns": baaz_core::session_tools::read(&turns, query.as_deref())}))
}

/// Refuse a limited worker's read of a session outside its lead's project
/// ([`read_limit`]); its own session is always its to read.
fn within_limit(limit: Option<&Path>, session: &str, current: &str, workspace: Option<&str>) -> Result<(), String> {
    let Some(limit) = limit else { return Ok(()) };
    if session == current || workspace.is_some_and(|folder| baaz_core::providers::main_repo_root(Path::new(folder)) == limit) {
        return Ok(());
    }
    Err("a reviewer or helper reads only its lead's project's sessions; that session is in another project".into())
}

/// docs/85 12.6: one watched index per project (by main repo), made on the
/// first `code_find` and kept for the run.
fn code_find(params: &Value, root: &str) -> Result<Value, String> {
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};
    static WATCHED: Mutex<Option<HashMap<std::path::PathBuf, Arc<baaz_core::code_index::Watched>>>> = Mutex::new(None);
    let query = text(params, "query").ok_or("give a query")?;
    let kind = text(params, "kind");
    let project = baaz_core::providers::main_repo_root(Path::new(root));
    let watched = WATCHED
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .get_or_insert_with(HashMap::new)
        .entry(project.clone())
        .or_insert_with(|| Arc::new(baaz_core::code_index::Watched::new(&crate::store::support_dir(), &project)))
        .clone();
    let hits = watched.find(query, kind)?;
    Ok(json!({"results": hits, "more": hits.len() == baaz_core::code_index::MAX_HITS}))
}

fn text<'a>(params: &'a Value, key: &str) -> Option<&'a str> {
    params.get(key).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty())
}

fn save(params: &Value, root: &str) -> Result<Value, String> {
    use baaz_core::memory::{self, Note, Scope};
    let scope = Scope::parse(text(params, "scope"))?;
    let note = Note {
        title: text(params, "title").ok_or("a note needs a title")?.to_owned(),
        description: text(params, "description").unwrap_or_default().to_owned(),
        kind: text(params, "type").unwrap_or("project").to_owned(),
        body: text(params, "body").ok_or("a note needs a body")?.to_owned(),
    };
    let dir = memory::dir_for(scope, Path::new(root));
    let path = memory::save(&dir, &note)?;
    Ok(json!({"saved": note.title, "scope": scope.words(), "path": path.to_string_lossy()}))
}

/// docs/90 6.11 (F-142): `memory_read` — one note's whole text by its
/// title, or with none the notes' titles and descriptions, so no agent is
/// pointed at the folder under the person's home (D15 keeps it there).
fn read_note(params: &Value, root: &str) -> Result<Value, String> {
    use baaz_core::memory::{self, Scope};
    let scope = Scope::parse(text(params, "scope"))?;
    let dir = memory::dir_for(scope, Path::new(root));
    let Some(title) = text(params, "title") else {
        let notes: Vec<Value> = memory::list(&dir).into_iter().map(|(title, _, description)| json!({"title": title, "description": description})).collect();
        return Ok(json!({"notes": notes, "scope": scope.words()}));
    };
    let (title, _, text) = memory::read_note(&dir, title)?;
    Ok(json!({"title": title, "scope": scope.words(), "text": text}))
}

fn edit(params: &Value, root: &str) -> Result<Value, String> {
    use baaz_core::memory::{self, Change, Scope};
    let scope = Scope::parse(text(params, "scope"))?;
    let title = text(params, "title").ok_or("name the note by its title")?;
    let change = Change {
        body: text(params, "body").map(str::to_owned),
        description: text(params, "description").map(str::to_owned),
        delete: params.get("delete").and_then(Value::as_bool).unwrap_or(false),
    };
    let dir = memory::dir_for(scope, Path::new(root));
    let name = memory::edit(&dir, title, &change)?;
    let path = dir.join(format!("{}.md", memory::slug(&name)));
    Ok(json!({if change.delete { "removed" } else { "changed" }: name, "scope": scope.words(), "path": path.to_string_lossy()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A save, an edit and a forget through the service's handler, into the
    /// redirected memory folder of a throwaway repo (never the owner's).
    #[test]
    fn save_edit_and_forget_land_in_the_projects_shared_folder() {
        let repo = std::env::temp_dir().join(format!("baaz-memory-tools-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&repo);
        std::fs::create_dir_all(repo.join(".git")).unwrap();
        let root = repo.to_string_lossy().into_owned();
        let saved = handle("memory_save", &json!({"title": "Release day", "description": "When releases go out", "type": "project", "body": "Releases go out on Thursdays."}), &root, "s", None, None).unwrap();
        assert_eq!(saved["saved"], "Release day");
        assert_eq!(saved["scope"], "project memory");
        let path = std::path::PathBuf::from(saved["path"].as_str().unwrap());
        assert!(path.is_file());
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        assert!(!path.starts_with(home.join(".claude")), "a test never writes the owner's memory: {}", path.display());
        handle("memory_edit", &json!({"title": "Release day", "body": "Releases go out on Fridays."}), &root, "s", None, None).unwrap();
        assert!(std::fs::read_to_string(&path).unwrap().contains("Fridays"));
        // docs/90 6.11: memory_read gives the note's text by its title, and
        // with no title the notes there are.
        let read = handle("memory_read", &json!({"title": "release day"}), &root, "s", None, None).unwrap();
        assert_eq!(read["title"], "Release day");
        assert!(read["text"].as_str().unwrap().contains("Releases go out on Fridays."), "{read}");
        let listed = handle("memory_read", &json!({}), &root, "s", None, None).unwrap();
        assert_eq!(listed["notes"][0]["title"], "Release day");
        assert!(handle("memory_read", &json!({"title": "Deploy day"}), &root, "s", None, None).is_err());
        let removed = handle("memory_edit", &json!({"title": "Release day", "delete": true}), &root, "s", None, None).unwrap();
        assert_eq!(removed["removed"], "Release day");
        assert!(!path.exists());
        assert!(handle("memory_save", &json!({"title": "x", "type": "gossip", "body": "y"}), &root, "s", None, None).is_err());
        assert!(handle("session_search", &json!({"queries": []}), &root, "s", None, None).is_err(), "phrasings are required");
        // code_find over the same throwaway repo (12.6).
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), "pub fn release_day() -> u8 { 4 }\n").unwrap();
        let found = handle("code_find", &json!({"query": "release_day", "kind": "symbol"}), &root, "s", None, None).unwrap();
        assert_eq!(found["results"][0]["path"], "src/lib.rs");
        assert!(found["results"][0]["kind"].as_str().unwrap().starts_with("definition"), "{found}");
        assert!(handle("code_find", &json!({"query": "x", "kind": "regex"}), &root, "s", None, None).is_err());
        let _ = std::fs::remove_dir_all(&repo);
    }

    /// docs/90 2.1, D36: a reviewer or helper reads only its lead's
    /// project's sessions — another project's is refused before anything
    /// is read, its own session and its lead's project's stay readable, and
    /// a writer or a lead is not limited.
    #[test]
    fn a_read_only_workers_session_read_stays_in_its_leads_project() {
        use baaz_core::tasks::Role;
        let base = std::env::temp_dir().join(format!("baaz-read-limit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let (lead_repo, other_repo) = (base.join("lead"), base.join("other"));
        for repo in [&lead_repo, &other_repo] {
            std::fs::create_dir_all(repo.join(".git")).unwrap();
        }
        let (lead, other) = (lead_repo.to_string_lossy().into_owned(), other_repo.to_string_lossy().into_owned());
        let limit = limit_for(Role::Reviewer, Some(&lead), "/elsewhere").expect("a reviewer is limited");
        assert_eq!(limit, baaz_core::providers::main_repo_root(&lead_repo));
        assert_eq!(limit_for(Role::Helper, None, &lead), Some(limit.clone()), "a helper too; its own folder when the lead's is unknown");
        assert_eq!(limit_for(Role::Writer, Some(&lead), &lead), None, "a writer is not limited");
        let facts = |id: &str| {
            Some(baaz_core::session_tools::Facts {
                provider: "codex".into(),
                title: id.into(),
                workspace: Some(if id == "theirs" { other.clone() } else { lead.clone() }),
                updated_ms: None,
                digest: String::new(),
                excluded: false,
            })
        };
        let nothing = |_: &str, _: &str| Ok(None);
        let refused = read_with(&json!({"session": "theirs"}), "me", Some(&limit), &facts, None, &nothing).unwrap_err();
        assert!(refused.contains("lead's project"), "{refused}");
        assert_eq!(within_limit(None, "theirs", "lead", Some(&other)), Ok(()), "a lead is not limited");
        assert_eq!(within_limit(Some(&limit), "ours", "me", Some(&lead)), Ok(()));
        assert_eq!(within_limit(Some(&limit), "me", "me", Some(&other)), Ok(()), "its own session");
        assert!(within_limit(Some(&limit), "theirs", "me", None).is_err(), "an unknown folder is not the lead's");
        let _ = std::fs::remove_dir_all(&base);
    }

    /// docs/90 2.4 (F-079): a lead's `session_read` of a Muse worker whose
    /// store holds only the settled turn (or nothing yet) reads the worker's
    /// live runtime, which also holds the turn still running; the store wins
    /// when the live view holds no more.
    #[test]
    fn session_read_of_a_live_worker_reads_its_unsettled_turn_too() {
        use aui_protocol::{Block, Turn};
        let user = |id: &str, text: &str| Turn::User { id: id.into(), text: text.into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
        let reply = |id: &str, text: &str| Turn::Assistant { id: id.into(), blocks: vec![Block::text(text)], meta: Default::default(), timestamp: None };
        let settled = vec![user("u-1", "Review the plan"), reply("a-1", "First pass: the plan is sound.")];
        let mut live = settled.clone();
        live.extend([user("u-2", "Now the tests"), reply("a-2", "Still reading: the tests cover the happy path only.")]);
        let facts = |id: &str| {
            Some(baaz_core::session_tools::Facts {
                provider: "muse".into(),
                title: id.into(),
                workspace: None,
                updated_ms: None,
                digest: String::new(),
                excluded: false,
            })
        };
        let kept = settled.clone();
        let stored = move |_: &str, _: &str| Ok(Some(kept.clone()));
        let read = read_with(&json!({"session": "worker"}), "lead", None, &facts, Some(live.clone()), &stored).expect("read");
        let text = read["turns"].as_str().unwrap();
        assert!(text.contains("the plan is sound") && text.contains("happy path only"), "both turns: {text}");
        let none = |_: &str, _: &str| Ok(None);
        let read = read_with(&json!({"session": "worker"}), "lead", None, &facts, Some(live), &none).expect("the store keeps none yet");
        assert!(read["turns"].as_str().unwrap().contains("happy path only"));
        assert!(read_with(&json!({"session": "worker"}), "lead", None, &facts, None, &none).is_err(), "nothing anywhere");
        let read = read_with(&json!({"session": "worker"}), "lead", None, &facts, Some(Vec::new()), &stored).expect("the store wins");
        assert!(read["turns"].as_str().unwrap().contains("the plan is sound"));
    }
}

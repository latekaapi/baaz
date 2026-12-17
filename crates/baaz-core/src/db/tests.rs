//! Session storage and lifecycle tests using temporary state.

use std::path::{Path, PathBuf};

use rusqlite::{params, Connection};

use super::sessions::{self as rows, FrontState};
use crate::provider_sessions::ProviderSessionStore;
use crate::sessions::{Overrides, SessionMeta};

/// A fresh temp dir for one test.
fn temp(tag: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("baaz-db-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("temp dir");
    dir
}

fn write(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).expect("parent");
    }
    std::fs::write(path, text).expect("fixture");
}

fn count(conn: &Connection, table: &str) -> i64 {
    conn.query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| row.get(0)).expect("count")
}

fn uuid_of(conn: &Connection, provider: &str, id: &str) -> Option<String> {
    rows::exact_row(conn, provider, id).expect("query")
}

/// D-10: one id under two providers is two rows with two uuids; the
/// window's id stands for its record's provider.
#[test]
fn one_id_under_two_providers_is_two_rows() {
    let conn = super::open_memory();
    let claude = rows::ensure_session(&conn, "claude-code", "shared", "baaz").unwrap();
    let codex = rows::ensure_session(&conn, "codex", "shared", "baaz").unwrap();
    assert_ne!(claude, codex);
    assert_eq!(rows::ensure_session(&conn, "codex", "shared", "baaz").unwrap(), codex, "found again, not made twice");
    // An unattributed row is adopted by the first provider that names it.
    let bare = rows::ensure_session(&conn, "", "draft", "listed").unwrap();
    assert_eq!(rows::ensure_session(&conn, "codex", "draft", "baaz").unwrap(), bare, "same uuid, re-keyed");
    assert!(uuid_of(&conn, "", "draft").is_none());
}

/// The window's snapshots: only changed rows are written; a draft's facts
/// written before its record land on the row the record then claims; a row
/// whose facts and record both left goes, unless something hangs off it.
#[test]
fn the_windows_snapshots_write_one_row_per_session() {
    let mut conn = super::open_memory();
    let mut front = FrontState::default();
    let mut facts = Overrides::new();
    facts.insert("d-1".into(), SessionMeta { project: Some("p".into()), draft: Some("{}".into()), mode: Some("onRequest".into()), effort: Some("high".into()), ..SessionMeta::default() });
    rows::save_meta(&mut conn, &mut front, facts.clone()).unwrap();
    assert!(uuid_of(&conn, "", "d-1").is_some(), "facts before a record: unattributed");
    let mut records = ProviderSessionStore::new();
    let mut store = ProviderSessionStore::new();
    crate::provider_sessions::upsert_open(&mut store, &mut facts, "codex", "d-1", Some("/w".into()), None, Some("Title".into()));
    records.extend(store);
    rows::save_records(&mut conn, &mut front, records.clone()).unwrap();
    rows::save_meta(&mut conn, &mut front, facts.clone()).unwrap();
    assert_eq!(count(&conn, "session"), 1, "one row, re-keyed");
    assert!(uuid_of(&conn, "codex", "d-1").is_some());
    let (loaded_facts, loaded_records) = rows::load_front(&conn, &mut FrontState::default()).unwrap();
    assert_eq!(loaded_facts, facts);
    assert_eq!(loaded_records, records);
    // A row with a sent turn stays when the window lets go of it.
    let uuid = uuid_of(&conn, "codex", "d-1").unwrap();
    conn.execute(
        "INSERT INTO attachment(session_id, turn_id, ordinal, position, sent_text, kind, body) VALUES (?1, 'u-1', 0, 0, 't', 'file', '{}')",
        params![uuid],
    )
    .unwrap();
    rows::save_meta(&mut conn, &mut front, Overrides::new()).unwrap();
    rows::save_records(&mut conn, &mut front, ProviderSessionStore::new()).unwrap();
    assert_eq!(count(&conn, "session"), 1, "kept: a sent turn hangs off it");
    let (facts, records) = rows::load_front(&conn, &mut FrontState::default()).unwrap();
    assert!(facts.is_empty() && records.is_empty(), "but it leaves the list");
    // Forgetting takes the row and what hangs off it, and names the row it
    // took: the uuid its checkpoint refs are under.
    assert_eq!(rows::forget(&mut conn, &mut front, "codex", "d-1").unwrap(), vec![uuid]);
    assert_eq!(count(&conn, "session"), 0);
    assert_eq!(count(&conn, "attachment"), 0, "cascaded");
}

/// D-7: a turn whose provider never says what it cost stores `NULL` with
/// `unknown`, never a `0.0` that reads as free; Claude Code's own `0.0` is
/// reported.
#[test]
fn an_unknown_cost_is_null_not_zero() {
    let conn = super::open_memory();
    let meta = aui_protocol::TurnMeta { model: "m".into(), ..aui_protocol::TurnMeta::default() };
    let codex = crate::usage::row_from_finished("s-c", "v", "t-1", 1, &meta).with_provider("codex");
    let claude = crate::usage::row_from_finished("s-a", "v", "t-1", 1, &meta).with_provider("claude-code");
    assert!(super::turns::record_ledger_row(&conn, &codex).unwrap());
    assert!(super::turns::record_ledger_row(&conn, &claude).unwrap());
    assert_eq!(super::turns::cost(&conn, "s-c", "t-1"), Some((None, "unknown".to_owned())));
    assert_eq!(super::turns::cost(&conn, "s-a", "t-1"), Some((Some(0.0), "reported".to_owned())));
}

/// Baaz did not quit cleanly and baaz.db is damaged — the
/// next open restores the rolling backup on its own and says so once.
#[test]
fn a_damaged_database_after_an_unclean_exit_opens_from_its_backup() {
    let dir = temp("unclean");
    let path = super::path_in(&dir);
    super::as_writer(|| {
        let conn = super::open_at(&path).expect("first open");
        conn.execute_batch("INSERT INTO meta(key, value) VALUES ('probe', 'kept')").unwrap();
        // The rolling backup holds this state; the run then dies (no clean
        // exit: the open marker stays).
        drop(conn);
        let _ = std::fs::remove_file(super::integrity::rolling_backup(&path));
        let conn = super::open_at(&path).expect("second open takes a backup");
        drop(conn);
    });
    assert!(super::integrity::last_exit_unclean(&path));
    let mut bytes = std::fs::read(&path).unwrap();
    for byte in bytes.iter_mut().skip(100) {
        *byte = 0x5A;
    }
    std::fs::write(&path, bytes).unwrap();
    for side in ["db-wal", "db-shm"] {
        let _ = std::fs::remove_file(path.with_extension(side));
    }
    super::as_writer(|| {
        let conn = super::open_at(&path).expect("opens from the backup");
        assert_eq!(super::schema::meta(&conn, "probe").unwrap().as_deref(), Some("kept"));
    });
    assert!(
        crate::store::take_problems().iter().any(|p| matches!(p, crate::store::StoreProblem::DatabaseRestored { .. })),
        "one toast says so"
    );
}

/// The kept list and index read back in server order.
#[test]
fn the_list_and_index_live_in_the_session_table() {
    let dir = temp("listing");
    let listing = crate::list_cache::ListCache {
        version: crate::list_cache::VERSION,
        source: "/muse/session-index.db".into(),
        full_at_ms: 1_700,
        sessions: vec![
            crate::list_cache::ListedRow { session_id: "m-2".into(), title: Some("Second".into()), updated_at: "2026-11-02T00:00:00Z".into(), ..Default::default() },
            crate::list_cache::ListedRow { session_id: "m-1".into(), title: Some("First".into()), turn_count: 3, updated_at: "2026-11-01T00:00:00Z".into(), ..Default::default() },
        ],
    };
    let mut index = std::collections::HashMap::new();
    index.insert("m-1".to_owned(), crate::index::IndexEntry { title: "First".into(), created_by: Some("baaz".into()), ..Default::default() });
    let path = super::path_in(&dir);
    super::as_writer(|| {
        let mut conn = super::open_at(&path).expect("opens");
        for row in &listing.sessions {
            let uuid = rows::ensure_session(&conn, "muse", &row.session_id, rows::ORIGIN_BAAZ).unwrap();
            conn.execute("UPDATE session SET has_record = 1 WHERE id = ?1", [uuid]).unwrap();
        }
        super::listing::save_listing(&mut conn, &listing).unwrap();
        super::listing::save_index(&mut conn, &index).unwrap();
        assert_eq!(super::listing::load_listing(&conn).unwrap(), Some(listing.clone()), "the list reads back in order");
        assert_eq!(super::listing::load_index(&conn).unwrap(), index, "the index facts read back");
        assert_eq!(super::listing::load_both(&conn).unwrap(), (Some(listing.clone()), index.clone()), "one query, both");
        assert!(uuid_of(&conn, "muse", "m-2").is_some(), "an adopted Muse session has a row");
        assert_eq!(count(&conn, "session"), 2);
        assert_eq!(super::listing::load_index(&conn).unwrap()["m-1"].created_by.as_deref(), Some("baaz"));
        // A newer list without m-2: it loses its listing, keeps its row.
        let mut newer = listing.clone();
        newer.sessions.remove(0);
        super::listing::save_listing(&mut conn, &newer).unwrap();
        assert_eq!(super::listing::load_listing(&conn).unwrap().map(|l| l.sessions.len()), Some(1));
        assert!(uuid_of(&conn, "muse", "m-2").is_some());
    });
}

/// The usage page filters the ledger through its provider and time index.
#[test]
fn the_ledger_has_time_indexes() {
    let conn = super::open_memory();
    for name in ["turn_finished", "turn_provider_finished"] {
        conn.query_row("SELECT 1 FROM sqlite_master WHERE type = 'index' AND name = ?1", [name], |_| Ok(())).unwrap();
    }
    let plan: String = conn.query_row("EXPLAIN QUERY PLAN SELECT * FROM turn WHERE provider = 'codex' AND finished_at > 2", [], |row| row.get(3)).unwrap();
    assert!(plan.contains("turn_provider_finished"), "{plan}");
}

/// A new schema can queue a task and persist a session goal.
#[test]
fn a_fresh_schema_stores_tasks_and_goals() {
    let mut conn = super::open_memory();
    let goal = crate::goals::Goal::new("s-v6", "codex", "tests pass", None, true, crate::goals::limits_for(provider::BillingMode::Subscription), 1);
    super::goals::save(&conn, &goal).expect("the goal table takes a goal");
    let task = crate::tasks::sample("t-1", crate::tasks::Status::Queued);
    super::tasks::save_with(&mut conn, &task, Some(&crate::tasks::Effect::Start { generation: 0 })).expect("the new tables take a task");
    assert_eq!(super::tasks::load(&conn, "t-1").unwrap(), Some(task));
}

/// a compaction's ledger row is marked `role = 'compaction'`:
/// its cost is on the ledger, and the per-turn reader (`find_ledger`, which
/// asks for assistant turns) leaves it out.
#[test]
fn a_compaction_row_is_marked_and_kept_out_of_turn_lookups() {
    let conn = super::open_memory();
    let meta = aui_protocol::TurnMeta { model: "m".into(), cost_usd: 0.07, ..aui_protocol::TurnMeta::default() };
    let row = crate::usage::row_from_finished("s-k", "v", "compaction-1", 1, &meta).with_provider("claude-code").as_compaction();
    assert!(super::turns::record_ledger_row(&conn, &row).unwrap());
    let role: String = conn
        .query_row("SELECT role FROM turn WHERE turn_id = 'compaction-1'", [], |r| r.get(0))
        .unwrap();
    assert_eq!(role, super::turns::ROLE_COMPACTION);
    assert_eq!(super::turns::cost(&conn, "s-k", "compaction-1"), Some((Some(0.07), "reported".to_owned())));
    assert!(super::turns::find_ledger(&conn, "s-k", "compaction-1").is_none());
}

/// D-3: a bubble text is keyed by its turn: two turns with the same echoed
/// text keep their own.
#[test]
fn display_texts_are_keyed_by_turn() {
    let conn = super::open_memory();
    super::turns::note_display(&conn, "codex", "s", "u-1", "same pack", "First").unwrap();
    super::turns::note_display(&conn, "codex", "s", "u-2", "same pack", "Second").unwrap();
    let displays = super::turns::displays(&conn, "codex", "s").unwrap();
    assert_eq!(displays.by_turn["u-1"], "First");
    assert_eq!(displays.by_turn["u-2"], "Second");
    assert!(displays.branch_inputs.is_empty(), "a keyed row never answers by text");
}

/// A branch shows its source's bubbles, and only by their text: the
/// same turns have other ids there. A second copy changes nothing.
#[test]
fn a_branch_keeps_its_sources_bubble_texts() {
    let conn = super::open_memory();
    super::turns::note_display(&conn, "muse", "s", "u-1", "hi\n\n<baaz-notice>\nx\n</baaz-notice>", "hi").unwrap();
    for _ in 0..2 {
        super::turns::copy_displays(&conn, "muse", "s", "b").unwrap();
    }
    super::turns::copy_displays(&conn, "muse", "b", "b-2").unwrap();
    for branch in ["b", "b-2"] {
        let displays = super::turns::displays(&conn, "muse", branch).unwrap();
        assert_eq!(displays.branch_inputs.len(), 1, "{branch}");
        assert_eq!(displays.branch_inputs["hi\n\n<baaz-notice>\nx\n</baaz-notice>"], "hi");
        assert!(displays.by_turn.is_empty());
    }
    super::turns::copy_displays(&conn, "muse", "nobody", "c").unwrap();
}

/// A branch shows what its source's messages were sent with, paired
/// by their words, once however often it is opened.
#[test]
fn a_branch_takes_what_its_source_was_sent_with() {
    let mut conn = super::open_memory();
    let attachment = serde_json::from_value(serde_json::json!({"name": "calc.py", "kind": "file", "size_bytes": 3, "meta": null, "state": {"kind": "ready"}, "path": null, "quote_of": null})).unwrap();
    let item = crate::sent::SentItem { text: "swap them".into(), attachments: vec![attachment], turn_id: "u-1".into(), ..Default::default() };
    super::attachments::append(&mut conn, "codex", "s", &item).unwrap();
    for _ in 0..2 {
        super::attachments::copy_to_branch(&mut conn, "codex", "s", "b").unwrap();
    }
    super::attachments::copy_to_branch(&mut conn, "codex", "b", "b-2").unwrap();
    let turns = vec![std::rc::Rc::new(aui_protocol::Turn::User { id: "other-id".into(), text: "swap them".into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None })];
    for branch in ["b", "b-2"] {
        let items = super::attachments::load(&conn, "codex", branch).unwrap();
        assert_eq!(items.len(), 1, "{branch}");
        assert_eq!(crate::sent::pair(&turns, &items)["other-id"].attachments[0].name, "calc.py");
    }
    super::attachments::copy_to_branch(&mut conn, "codex", "nobody", "c").unwrap();
}

/// D-8: forgetting a session removes its sent files and its hand-off
/// snapshot and offers the transcript in Baaz's own home — only that, and
/// never an imported session's (it lives in the person's home). The
/// decision only: nothing here touches the Trash.
#[test]
fn forgetting_offers_only_the_transcript_in_baazs_home() {
    let dir = temp("forget");
    write(&dir, "sent/c-1/a1.png", "png");
    write(&dir, "sent/c-2/b.png", "png");
    write(&dir, "handoff/c-1.json", "{}");
    write(&dir, "desktop-runs/c-1/shot-001.jpg", "jpg");
    write(&dir, "desktop-runs/c-2/shot-001.jpg", "jpg");
    write(&dir, "claude-home/projects/-work-shop/c-1.jsonl", "{}\n");
    write(&dir, "claude-home/projects/-work-shop/c-1/subagent.jsonl", "{}\n");
    write(&dir, "claude-home/projects/-work-shop/c-2.jsonl", "{}\n");
    write(&dir, "codex-home/sessions/2026/11/02/rollout-2026-11-02T09-00-00-x-1.jsonl", "{}\n");
    let plan = crate::sessions::forget_plan(&dir, "claude-code", "c-1", false);
    assert_eq!(plan.removed, vec![dir.join("sent/c-1"), dir.join("handoff/c-1.json"), dir.join("desktop-runs/c-1")]);
    assert_eq!(
        plan.transcript,
        vec![dir.join("claude-home/projects/-work-shop/c-1"), dir.join("claude-home/projects/-work-shop/c-1.jsonl")],
        "the transcript and its companion folder, nothing of c-2"
    );
    let codex = crate::sessions::forget_plan(&dir, "codex", "x-1", false);
    assert_eq!(codex.transcript, vec![dir.join("codex-home/sessions/2026/11/02/rollout-2026-11-02T09-00-00-x-1.jsonl")]);
    assert!(crate::sessions::forget_plan(&dir, "claude-code", "c-1", true).transcript.is_empty(), "an import's stays");
    assert!(crate::sessions::forget_plan(&dir, "muse", "c-1", false).transcript.is_empty(), "Muse keeps its own");
    assert!(crate::sessions::forget_plan(&dir, "claude-code", "../c-1", false).transcript.is_empty(), "no escaping the home");
    // A link out of the home is never followed.
    std::fs::remove_dir_all(dir.join("codex-home/sessions")).unwrap();
    std::os::unix::fs::symlink(dir.join("claude-home"), dir.join("codex-home/sessions")).unwrap();
    assert!(crate::sessions::forget_plan(&dir, "codex", "c-1", false).transcript.is_empty());
    let _ = std::fs::remove_dir_all(&dir);
}

/// Settings › Data › Prompt history: Clear forgets every
/// workspace's prompts and nothing else.
#[test]
fn clearing_prompt_history_forgets_every_workspace_and_nothing_else() {
    let mut conn = super::open_memory();
    super::history::replace(&mut conn, "/work/a", &["one".to_owned(), "two".to_owned()]).expect("a");
    super::history::replace(&mut conn, "/work/b", &["three".to_owned()]).expect("b");
    let meta_before = count(&conn, "meta");
    assert_eq!(super::history::clear_all(&conn).expect("clear"), 3);
    assert!(super::history::read(&conn, "/work/a").unwrap().is_empty());
    assert!(super::history::read(&conn, "/work/b").unwrap().is_empty());
    assert_eq!(count(&conn, "meta"), meta_before, "only prompt history goes");
}

/// One Muse row of a version-10 file, as an older build mirrored it: its
/// list row and index facts, made by `client`, run in `root`.
fn muse_row(id: &str, client: Option<&str>, root: &str, prompt: &str, turns: u64) -> (crate::list_cache::ListedRow, crate::index::IndexEntry) {
    let listed = crate::list_cache::ListedRow {
        session_id: id.into(),
        title: Some(format!("Title of {id}")),
        first_user_prompt: Some(prompt.into()),
        workspace_root: Some(root.into()),
        created_at: "2026-11-01T10:00:00Z".into(),
        last_activity_at: Some("2026-11-02T10:00:00Z".into()),
        updated_at: "2026-11-02T10:00:00Z".into(),
        turn_count: turns,
        ..Default::default()
    };
    let index = crate::index::IndexEntry {
        title: format!("Title of {id}"),
        first_user_prompt: Some(prompt.into()),
        workspace_root: Some(root.into()),
        updated_at_us: Some(1_762_077_600_000_000),
        created_by: client.map(str::to_owned),
        ..Default::default()
    };
    (listed, index)
}

/// docs/90 9.1 ('s addendum: 4,651 rows, 36 MB on a fresh state):
/// keeping a 5,000-session Muse index and list makes no row for a session
/// Baaz does not hold; the one it holds keeps its facts.
#[test]
fn a_large_muse_index_mirrors_only_what_baaz_holds() {
    let mut conn = super::open_memory();
    let mut index = std::collections::HashMap::new();
    let mut sessions = Vec::new();
    for n in 0..5_000 {
        let (listed, entry) = muse_row(&format!("m-{n}"), Some("baaz"), "/Users/me/shop", "say hi", 1);
        index.insert(listed.session_id.clone(), entry);
        sessions.push(listed);
    }
    let mut front = FrontState::default();
    let mut records = ProviderSessionStore::new();
    records.insert(
        "m-7".into(),
        crate::provider_sessions::ProviderSessionRecord {
            provider: "muse".into(),
            session_id: "m-7".into(),
            workspace: None,
            created_ms: 1,
            updated_ms: 1,
            turns: 1,
            origin: None,
        },
    );
    rows::save_records(&mut conn, &mut front, records).unwrap();
    let listing = crate::list_cache::ListCache { version: crate::list_cache::VERSION, sessions, ..Default::default() };
    super::listing::save_listing(&mut conn, &listing).unwrap();
    super::listing::save_index(&mut conn, &index).unwrap();
    assert_eq!(count(&conn, "session"), 1, "one row: the session Baaz holds");
    let (kept, kept_index) = super::listing::load_both(&conn).unwrap();
    assert_eq!(kept.map(|l| l.sessions.len()), Some(1));
    assert_eq!(kept_index.keys().collect::<Vec<_>>(), ["m-7"]);
    let bytes: i64 = conn
        .query_row("SELECT page_count * page_size FROM pragma_page_count(), pragma_page_size()", [], |r| r.get(0))
        .unwrap();
    assert!(bytes < 512 * 1024, "the file stays small: {bytes} bytes");
}

#[test]
fn configured_agent_rows_were_missing_from_the_session_database() {
    let conn = super::open_memory();
    for (table, column) in [("acp_agent", "position"), ("session", "acp_agent_id")] {
        let count: i64 = conn.query_row(
            "SELECT count(*) FROM pragma_table_info(?1) WHERE name = ?2",
            [table, column],
            |row| row.get(0),
        ).unwrap();
        assert_eq!(count, 1, "{table}.{column} must survive a restart");
    }
}

#[test]
fn acp_identity_survives_both_save_orders() {
    let agent = uuid::Uuid::new_v4().to_string();
    let id = format!("acp-{agent}.d2lyZQ");
    for meta_first in [false, true] {
        let mut conn = super::open_memory();
        let mut front = FrontState::default();
        let mut facts = Overrides::new();
        let mut records = ProviderSessionStore::new();
        crate::provider_sessions::upsert_open(&mut records, &mut facts, "acp", &id, Some("/w".into()), None, None);
        facts.entry(id.clone()).or_default().pinned = true;
        let draft = if meta_first {
            rows::save_meta(&mut conn, &mut front, facts.clone()).unwrap();
            Some(uuid_of(&conn, "", &id).expect("unattributed draft"))
        } else {
            None
        };
        rows::save_records(&mut conn, &mut front, records.clone()).unwrap();
        rows::save_meta(&mut conn, &mut front, facts.clone()).unwrap();
        if draft.is_some() {
            assert_eq!(uuid_of(&conn, "acp", &id), draft);
        }
        assert_eq!(count(&conn, "session"), 1);
        assert_eq!(rows::load_front(&conn, &mut FrontState::default()).unwrap(), (facts, records));
        assert_eq!(rows::acp_agent_id(&conn, &id).unwrap().as_deref(), Some(agent.as_str()), "meta first: {meta_first}");
    }
}

#[test]
fn acp_identity_repair_only_restores_exact_missing_ids_once() {
    super::as_writer(|| {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(include_str!("baaz.sql")).unwrap();
        super::schema::before_usage_prices(&conn);
        conn.pragma_update(None, "user_version", 17).unwrap();
        let agent = uuid::Uuid::new_v4().to_string();
        let kept = uuid::Uuid::new_v4().to_string();
        let good = format!("acp-{agent}.d2lyZQ");
        let bound = format!("acp-{agent}.Ym91bmQ");
        let empty = format!("acp-{agent}.");
        for (provider, id) in [("acp", &good), ("acp", &bound), ("codex", &good), ("acp", &empty)] {
            rows::ensure_session(&conn, provider, id, "baaz").unwrap();
        }
        rows::ensure_session(&conn, "acp", "acp-by-name.d2lyZQ", "baaz").unwrap();
        conn.execute("UPDATE session SET acp_agent_id = CASE WHEN provider_session_id = ?1 THEN ?2 END", params![bound, kept]).unwrap();
        super::schema::migrate(&mut conn).unwrap();
        assert_eq!(rows::acp_agent_id(&conn, &good).unwrap(), Some(agent), "repair the missing agent");
        assert_eq!(rows::acp_agent_id(&conn, &bound).unwrap(), Some(kept));
        assert_eq!(count(&conn, "session WHERE acp_agent_id IS NOT NULL"), 2, "no guessed ids or other providers");
        let changes = conn.total_changes();
        super::schema::migrate(&mut conn).unwrap();
        assert_eq!(conn.total_changes(), changes, "no more writes on reopen");
        assert_eq!(count(&conn, "session"), 5);
    });
}

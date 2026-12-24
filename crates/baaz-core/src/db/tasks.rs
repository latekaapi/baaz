//! The `task` and `task_outbox` tables: orchestration's
//! durable record ([`crate::tasks`]).
//!
//! A task row keeps the columns the app looks rows up by (lead, worker,
//! creation and update times) and the whole record as JSON. Every change that
//! needs a side effect writes its [`crate::tasks::Effect`] in the same
//! transaction ([`save_with`]); the app marks it done when carried out
//! ([`mark_done`]), and the reopen reads what is still pending
//! ([`pending`]).
//!
//! Keyed by session id: `task.lead_session`, `task.worker_session` and past worker attempts.

use rusqlite::{params, Connection, OptionalExtension as _};

use crate::tasks::{Effect, OutboxItem, Task};

fn record_json(task: &Task) -> String {
    serde_json::to_string(task).expect("a task serialises")
}

/// Charge the worker's new assistant turn ([`crate::usage::UsageRow::new_tokens`]:
/// never the input it re-read from the provider's cache) in the ledger transaction. A
/// watched session is not a delegate, even when it watches the same worker.
pub(super) fn charge_turn(conn: &Connection, row: &crate::usage::UsageRow) -> rusqlite::Result<()> {
    let tokens = row.new_tokens();
    super::exec(conn,
        "UPDATE task SET record = json_set(record, '$.used_tokens',
             CAST(COALESCE(json_extract(record, '$.used_tokens'), 0) + ?3 AS INTEGER))
         WHERE worker_session = ?1 AND json_valid(record)
           AND json_extract(record, '$.provider') = ?2 AND json_extract(record, '$.watched') = 0",
        params![row.session_id, row.provider, tokens],
    )?;
    Ok(())
}

/// Write `task` (insert or replace) and, in the same transaction, queue
/// `effect` for it. Returns the outbox row's id when one was queued.
pub fn save_with(conn: &mut Connection, task: &Task, effect: Option<&Effect>) -> rusqlite::Result<Option<i64>> {
    super::check_writer("save task");
    let tx = conn.transaction()?;
    let queued = write(&tx, task, effect)?;
    tx.commit()?;
    Ok(queued)
}

/// Placement and opening can both finish after Stop or retry. Reserve the
/// write before reloading so no other transition can slip past this check.
pub fn update_queued(
    conn: &mut Connection, id: &str, generation: u32, apply: impl FnOnce(&mut Task) -> Option<Effect>,
) -> rusqlite::Result<Option<Task>> {
    super::check_writer("update queued task");
    let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
    let Some(mut current) = load(&tx, id)? else { return Ok(None) };
    if current.status != crate::tasks::Status::Queued || current.generation != generation {
        return Ok(None);
    }
    let effect = apply(&mut current);
    write(&tx, &current, effect.as_ref())?;
    // A replay is complete only when the opened worker is durable. Never
    // leave a running task with a pending start that would suppress resume.
    if current.status == crate::tasks::Status::Running && current.worker_session.is_some() {
        for item in pending(&tx)? {
            if item.task_id == id && item.effect == (Effect::Start { generation }) {
                mark_done(&tx, item.id)?;
            }
        }
    }
    tx.commit()?;
    Ok(Some(current))
}

fn write(tx: &rusqlite::Transaction<'_>, task: &Task, effect: Option<&Effect>) -> rusqlite::Result<Option<i64>> {
    // A caller can hold an older snapshot while the ledger advances.
    // The task's total is cumulative across attempts and never goes back,
    // and neither does what its lead has heard.
    tx.execute(
        "INSERT INTO task(id, lead_session, worker_session, record, created_at, updated_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)
         ON CONFLICT(id) DO UPDATE SET worker_session = ?3, updated_at = ?6,
             record = json_set(?4, '$.used_tokens', MAX(?7, COALESCE(json_extract(task.record, '$.used_tokens'), 0)),
                 '$.lead_told', NULLIF(MAX(COALESCE(?8, -1), COALESCE(json_extract(task.record, '$.lead_told'), -1)), -1))",
        params![task.id, task.lead_session, task.worker_session, record_json(task), task.created_at, task.updated_at, task.used_tokens, task.lead_told],
    )?;
    let queued = match effect {
        Some(effect) => {
            tx.execute(
                "INSERT INTO task_outbox(task_id, effect) VALUES (?1, ?2)",
                params![task.id, serde_json::to_string(effect).expect("an effect serialises")],
            )?;
            Some(tx.last_insert_rowid())
        }
        None => None,
    };
    Ok(queued)
}

/// Write `task` with no side effect.
pub fn save(conn: &mut Connection, task: &Task) -> rusqlite::Result<()> {
    save_with(conn, task, None).map(|_| ())
}

fn parse(record: String) -> Option<Task> {
    serde_json::from_str(&record).ok()
}

/// One task by id. A record this build cannot read is `None`.
pub fn load(conn: &Connection, id: &str) -> rusqlite::Result<Option<Task>> {
    super::check_writer("load task");
    let record: Option<String> = conn.prepare_cached("SELECT record FROM task WHERE id = ?1")?.query_row([id], |row| row.get(0)).optional()?;
    Ok(record.and_then(parse))
}

/// Every task, oldest first.
pub fn load_all(conn: &Connection) -> rusqlite::Result<Vec<Task>> {
    super::check_writer("load tasks");
    let mut rows = conn.prepare_cached("SELECT record FROM task ORDER BY created_at, id")?;
    let records = rows.query_map([], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records.into_iter().filter_map(parse).collect())
}

/// The lead of `tasks` has heard how each stands here ([`Task::unheard`]);
/// what one did since is still news, and so is the judgement of one Baaz
/// is still judging.
pub fn heard(conn: &Connection, tasks: &[Task]) -> rusqlite::Result<()> {
    super::check_writer("lead told");
    for task in tasks.iter().filter(|task| task.status.settled() && !task.judging()) {
        super::exec(conn,
            "UPDATE task SET record = json_set(record, '$.lead_told', MAX(?2, COALESCE(json_extract(record, '$.lead_told'), 0))) WHERE id = ?1",
            params![task.id, task.updated_at],
        )?;
    }
    Ok(())
}

/// The turn that told their lead of `tasks` failed: it has yet to hear them,
/// but for one it heard of again since.
pub fn unheard(conn: &Connection, tasks: &[Task]) -> rusqlite::Result<()> {
    super::check_writer("lead not told");
    for task in tasks {
        super::exec(conn,
            "UPDATE task SET record = json_set(record, '$.lead_told', 0) WHERE id = ?1 AND json_extract(record, '$.lead_told') = ?2",
            params![task.id, task.updated_at],
        )?;
    }
    Ok(())
}

/// A lead's tasks, oldest first.
pub fn for_lead(conn: &Connection, lead_session: &str) -> rusqlite::Result<Vec<Task>> {
    super::check_writer("load lead tasks");
    let mut rows = conn.prepare_cached("SELECT record FROM task WHERE lead_session = ?1 ORDER BY created_at, id")?;
    let records = rows.query_map([lead_session], |row| row.get::<_, String>(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(records.into_iter().filter_map(parse).collect())
}

/// The task whose worker is `worker_session`, if any.
pub fn for_worker(conn: &Connection, worker_session: &str) -> rusqlite::Result<Option<Task>> {
    super::check_writer("load worker task");
    let record: Option<String> = conn
        .prepare_cached("SELECT record FROM task WHERE worker_session = ?1 ORDER BY updated_at DESC LIMIT 1")?
        .query_row([worker_session], |row| row.get(0))
        .optional()?;
    Ok(record.and_then(parse))
}

/// Forget or rename an earlier worker in the same transaction as its
/// session. Rewrite just the array so unknown fields on the task survive.
pub(super) fn change_past_workers(conn: &Connection, provider: &str, old: &str, new: Option<&str>) -> rusqlite::Result<()> {
    use crate::tasks::PastWorker;
    let mut query = conn.prepare_cached(
        "SELECT id, json_extract(record, '$.past_workers') FROM task
         WHERE json_array_length(record, '$.past_workers') > 0"
    )?;
    let rows = query.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, json) in rows {
        let Ok(mut past) = serde_json::from_str::<Vec<PastWorker>>(&json) else { continue };
        let mut changed = false;
        past.retain_mut(|worker| {
            let session = match worker {
                PastWorker::Scoped { provider: key, .. } if !provider.is_empty() && key != provider => return true,
                PastWorker::Scoped { session, .. } | PastWorker::Legacy(session) => session,
            };
            if session != old {
                return true;
            }
            changed = true;
            let Some(new) = new else { return false };
            *session = new.to_owned();
            true
        });
        if changed {
            let updated = serde_json::to_string(&past).expect("worker attempts serialise");
            super::exec(conn, "UPDATE task SET record = json_set(record, '$.past_workers', json(?2)) WHERE id = ?1", params![id, updated])?;
        }
    }
    Ok(())
}

/// Outbox items not yet carried out, in the order they were queued. An
/// effect this build cannot read is skipped (and stays pending).
pub fn pending(conn: &Connection) -> rusqlite::Result<Vec<OutboxItem>> {
    super::check_writer("pending outbox");
    let mut rows = conn.prepare_cached("SELECT id, task_id, effect FROM task_outbox WHERE done_at IS NULL ORDER BY id")?;
    let items = rows
        .query_map([], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?, row.get::<_, String>(2)?)))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    Ok(items
        .into_iter()
        .filter_map(|(id, task_id, effect)| serde_json::from_str(&effect).ok().map(|effect| OutboxItem { id, task_id, effect }))
        .collect())
}

/// The outbox item `id` was carried out.
pub fn mark_done(conn: &Connection, id: i64) -> rusqlite::Result<()> {
    super::check_writer("outbox done");
    super::exec(conn, "UPDATE task_outbox SET done_at = ?2 WHERE id = ?1", params![id, crate::clock::now_ms() as i64])?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tasks::{reconcile, sample, Reconcile, Status};

    #[test]
    fn a_replayed_start_acknowledges_only_the_opened_attempt_atomically() {
        let mut conn = super::super::open_memory();
        let task = sample("t", Status::Queued);
        save_with(&mut conn, &task, Some(&Effect::Start { generation: 0 })).unwrap();
        let other = save_with(&mut conn, &task, Some(&Effect::Start { generation: 1 })).unwrap().unwrap();
        let opened = |conn: &mut Connection| update_queued(conn, "t", 0, |t| {
            t.worker_session = Some("worker".into());
            t.move_to(Status::Running, 2).unwrap();
            None
        });
        conn.execute_batch("CREATE TEMP TRIGGER refuse_ack BEFORE UPDATE OF done_at ON task_outbox
            BEGIN SELECT RAISE(ABORT, 'ack failed'); END;").unwrap();
        assert!(opened(&mut conn).is_err(), "opening and acknowledging must commit together");
        assert_eq!(load(&conn, "t").unwrap().unwrap().status, Status::Queued);
        assert_eq!(pending(&conn).unwrap().len(), 2);
        conn.execute_batch("DROP TRIGGER refuse_ack").unwrap();
        assert_eq!(opened(&mut conn).unwrap().unwrap().status, Status::Running);
        assert_eq!(pending(&conn).unwrap().iter().map(|i| i.id).collect::<Vec<_>>(), vec![other]);
    }

    #[test]
    fn queued_change_requires_the_same_attempt_and_keeps_newer_edits() {
        let mut conn = super::super::open_memory();
        let mut task = sample("t", Status::Failed);
        task.retry(2).unwrap();
        task.prompt = "amended".into();
        save(&mut conn, &task).unwrap();
        assert!(update_queued(&mut conn, "t", 0, |_| panic!("previous attempt")).unwrap().is_none());
        let current = update_queued(&mut conn, "t", 1, |task| {
            task.move_to(Status::Running, 3).unwrap();
            None
        }).unwrap().unwrap();
        assert_eq!(current.prompt, "amended");
        assert!(update_queued(&mut conn, "t", 1, |_| panic!("second open")).unwrap().is_none());
        assert!(update_queued(&mut conn, "gone", 1, |_| panic!("forgotten")).unwrap().is_none());
    }

    #[test]
    fn workers_spend_keeps_each_retry_provider_through_rekey_and_forget() {
        use super::super::sessions;
        let mut conn = super::super::open_memory();
        let mut task = sample("retry", Status::Failed);
        for provider in ["codex", "claude-code"] {
            task.status = Status::Failed;
            task.provider = provider.into();
            task.worker_session = Some("x".into());
            task.retry(2).unwrap();
        }
        save(&mut conn, &task).unwrap();
        let history = |conn: &Connection| serde_json::to_value(load(conn, "retry").unwrap().unwrap()).unwrap()["past_workers"].clone();
        assert_eq!(history(&conn)[0]["provider"], "codex");
        assert_eq!(history(&conn)[1]["provider"], "claude-code");
        sessions::rekey(&mut conn, "codex", "x", "y", &[]).unwrap();
        assert_eq!(history(&conn)[0]["session"], "y");
        assert_eq!(history(&conn)[1]["session"], "x");
        sessions::forget(&mut conn, &mut sessions::FrontState::default(), "codex", "y").unwrap();
        assert_eq!(history(&conn), serde_json::json!([{"provider": "claude-code", "session": "x"}]));
    }

    #[test]
    fn worker_budget_charges_new_turns_once_and_survives_stale_saves() {
        let mut conn = super::super::open_memory();
        let mut task = sample("task", Status::Running);
        task.worker_session = Some("worker".into());
        save(&mut conn, &task).unwrap();
        let mut watch = sample("watch", Status::Running);
        watch.worker_session = task.worker_session.clone();
        watch.watched = true;
        save(&mut conn, &watch).unwrap();
        let meta = aui_protocol::TurnMeta { tokens_in: 7, tokens_out: 3, ..Default::default() };
        let first = crate::usage::row_from_finished("worker", "v", "one", 1, &meta).with_provider("codex");
        let other = first.clone().with_provider("claude-code");
        let second = crate::usage::row_from_finished("worker", "v", "two", 2, &meta).with_provider("codex");
        assert!(crate::usage::record_turn(&conn, &first).unwrap());
        assert_eq!(load(&conn, "task").unwrap().unwrap().used_tokens, 10);
        assert_eq!(super::super::turns::record_ledger(&mut conn, &[first, other, second]).unwrap(), 2);
        assert_eq!(load(&conn, "task").unwrap().unwrap().used_tokens, 20);
        assert_eq!(load(&conn, "watch").unwrap().unwrap().used_tokens, 0);
        save(&mut conn, &task).unwrap();
        assert_eq!(load(&conn, "task").unwrap().unwrap().used_tokens, 20);
    }

    /// Plan 101 F7: a recorded turn of each provider charges what was new
    /// (Claude Code's 10 + 8165 written to the cache + 57 out; Codex's 14918
    /// less 10624 cached + 5 out), not the input it re-read, which was most
    /// of M3.5's 47.5M.
    #[test]
    fn cache_reads_are_not_charged_as_input() {
        use aui_protocol::{Delta, TurnMeta};
        let fixture = |name: &str| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../baaz/tests/fixtures/conformance").join(name);
            let text = std::fs::read_to_string(&path).unwrap_or_else(|why| panic!("{}: {why}", path.display()));
            text.lines().filter(|line| !line.starts_with('#') && !line.trim().is_empty()).map(str::to_owned).collect::<Vec<_>>()
        };
        let finished = |deltas: Vec<Delta>| -> TurnMeta {
            deltas.into_iter().rev().find_map(|delta| match delta { Delta::TurnFinished { meta, .. } if meta.tokens_in > 0 => Some(meta), _ => None }).expect("a finished turn")
        };
        let mut claude = Vec::new();
        let mut fold = provider_claude_code::fold::ClaudeFold::new();
        for line in fixture("claude-failed-turn.jsonl") {
            provider_claude_code::fold::step_line(&mut fold, &line, &mut |event| {
                if let provider::ProviderEvent::Deltas { deltas, .. } = event {
                    claude.extend(deltas);
                }
            });
        }
        let mut codex = Vec::new();
        let mut fold = provider_codex::fold::CodexFold::new();
        for line in fixture("codex-failed-turn.jsonl") {
            codex.extend(fold.apply(&provider_codex::frame::decode_envelope(&line).unwrap().1));
        }
        let mut conn = super::super::open_memory();
        for (provider, meta, new) in [("claude-code", finished(claude), 8_232), ("codex", finished(codex), 4_299)] {
            assert!(meta.tokens_in > new, "{provider} re-read input: {meta:?}");
            let mut task = sample(provider, Status::Running);
            task.worker_session = Some(provider.into());
            task.provider = provider.into();
            save(&mut conn, &task).unwrap();
            crate::usage::record_turn(&conn, &crate::usage::row_from_finished(provider, "v", "one", 1, &meta).with_provider(provider)).unwrap();
            assert_eq!(load(&conn, provider).unwrap().unwrap().used_tokens, new, "{provider}");
        }
    }

    /// Plan 101 F4: a write from an older snapshot does not make a task news
    /// to its lead again, and a later settling is.
    #[test]
    fn what_the_lead_heard_survives_a_stale_save() {
        let mut conn = super::super::open_memory();
        let mut task = sample("t", Status::Checking);
        task.move_to(Status::Failed, 5).unwrap();
        save(&mut conn, &task).unwrap();
        // Read while Baaz judges what it had: the judgement is still news.
        let judging = Task { worktree: Some("/tree".into()), verdict: Some(serde_json::json!({"needs_you": "spent"})), status: Status::NeedsYou, ..task.clone() };
        heard(&conn, &[judging]).unwrap();
        assert!(load(&conn, "t").unwrap().unwrap().unheard());
        heard(&conn, &[task.clone()]).unwrap();
        save(&mut conn, &task).unwrap();
        assert!(!load(&conn, "t").unwrap().unwrap().unheard());
        // The turn that told it failed.
        unheard(&conn, &[task.clone()]).unwrap();
        assert!(load(&conn, "t").unwrap().unwrap().unheard());
        heard(&conn, &[task.clone()]).unwrap();
        task.move_to(Status::Running, 6).unwrap();
        task.move_to(Status::NeedsYou, 7).unwrap();
        save(&mut conn, &task).unwrap();
        assert!(load(&conn, "t").unwrap().unwrap().unheard());
    }

    /// A task and its start are one write; the start stays pending until
    /// done; a reopen (a fresh connection to the same file) reads the task
    /// and the pending start back and the reconcile replays it.
    #[test]
    fn a_task_and_its_effect_land_together_and_survive_a_restart() {
        let dir = std::env::temp_dir().join(format!("baaz-tasks-db-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = super::super::path_in(&dir);
        super::super::as_writer(|| {
            let mut conn = super::super::open_at(&path).expect("opens");
            let mut task = sample("t-1", Status::Queued);
            task.move_to(Status::Running, 2).unwrap();
            task.worker_session = Some("w-1".into());
            let queued = save_with(&mut conn, &task, Some(&Effect::Start { generation: 0 })).unwrap();
            assert!(queued.is_some());
            let mut second = sample("t-2", Status::Waiting);
            second.after = vec!["t-1".into()];
            save(&mut conn, &second).unwrap();
            assert_eq!(for_lead(&conn, "lead").unwrap().len(), 2);
            assert_eq!(for_worker(&conn, "w-1").unwrap().map(|t| t.id), Some("t-1".into()));
        });
        super::super::close(path.clone());
        super::super::as_writer(|| {
            let conn = super::super::open_at(&path).expect("reopens");
            let tasks = load_all(&conn).unwrap();
            let pending = pending(&conn).unwrap();
            assert_eq!(pending.len(), 1);
            let out = reconcile(&tasks, &pending, &|_| false);
            assert_eq!(out, vec![Reconcile::Replay(pending[0].clone())], "the start replays; no second resume of the same task");
            mark_done(&conn, pending[0].id).unwrap();
            assert!(super::pending(&conn).unwrap().is_empty());
            let out = reconcile(&tasks, &[], &|_| false);
            assert_eq!(out, vec![Reconcile::Resume { task_id: "t-1".into() }], "the worker is gone: resume it");
        });
        super::super::close(path);
        let _ = std::fs::remove_dir_all(&dir);
    }
}

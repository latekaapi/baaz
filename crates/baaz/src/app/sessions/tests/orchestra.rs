//! Orchestration's lead tools over the scripted provider:
//! a delegate opens its worker in the background and sends it the task, the
//! status reads it back, a stop stops it, and every refusal carries its
//! typed code. Git runs in temp repos only; no real CLI is reached.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::{pane_call, recording_factory_numbered, reply};
use super::*;

fn error_text(out: &serde_json::Value) -> String {
    assert_eq!(out["ok"], false, "refused: {out}");
    out["error"]["error"].as_str().unwrap_or_default().to_owned()
}

/// A tier can change without a new login. Read the public catalog, the
/// admission reply and the stored task while its prerequisite is pending.
#[gpui::test]
fn worker_billing_and_both_ceilings_follow_the_reported_tier(cx: &mut gpui::TestAppContext) {
    use baaz_core::billing::{self, BillingMode};
    use baaz_core::provider_status::{Auth, ProviderStatus};
    use baaz_core::tasks::{Budget, Status};
    use serde_json::json;
    let state = hermetic_state("worker-billing");
    let root = folder(&state.2, true);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let first = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", json!({"task":"prepare", "provider":"codex"})));
    let prerequisite = first["result"]["task"].as_str().expect("scripted prerequisite");
    let id = ProviderId::Muse;
    vc.update(|_, cx| baaz.read(cx).provider_model.clone().update(cx, |model, _| {
        let mut status = ProviderStatus::checking(id);
        status.auth = Auth::SignedIn { email: None, method: None, plan: Some("plan".into()), source: None };
        assert_eq!(status.auth.billing_mode(), BillingMode::Subscription);
        model.statuses.retain(|s| s.provider != id);
        model.statuses.push(status);
    }));
    let mut observed = Vec::new();
    for tier in [None, Some(BillingMode::PerToken), None] {
        billing::report(id, tier);
        let catalog = reply(&pane_call(&baaz, vc, &lead, &root, "agents_available", json!({})));
        let agent = catalog["result"]["agents"].as_array().unwrap().iter().find(|a| a["provider"] == id.as_str()).expect("worker provider");
        let answer = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", json!({
            "task":"read", "provider":id.as_str(), "after":[prerequisite], "budget":{"tokens":9_000_000, "minutes":999}
        })));
        assert_eq!(answer["ok"], true, "{answer}");
        let task = status_of(answer["result"]["task"].as_str().unwrap());
        assert_eq!(task.status, Status::Waiting);
        let budget = &answer["result"]["budget"];
        assert_eq!(budget["tokens"], task.budget.tokens);
        assert_eq!(budget["minutes"], task.budget.minutes);
        observed.push((agent["billing"].as_str().unwrap().to_owned(), task.budget));
    }
    billing::reset();
    cleanup(&root, state);
    let plan = Budget { tokens: 5_000_000, minutes: 360 };
    let metered = Budget { tokens: 500_000, minutes: 60 };
    assert_eq!(observed, [
        ("subscription".into(), plan), ("pertoken".into(), metered), ("subscription".into(), plan),
    ], "the catalog and accepted budget must follow a tier change");
}

#[gpui::test]
fn a_delegate_starts_its_worker_in_the_background_and_the_limits_refuse_by_code(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "agents_available", serde_json::json!({})));
    assert!(out["result"]["agents"].as_array().unwrap().iter().any(|a| a["provider"] == "codex"), "{out}");
    assert_eq!(out["result"]["limits"]["writers"], 4);

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({
        "task": "Write hello.txt saying hi", "provider": "codex", "role": "writer", "criteria": ["the tests pass", "the greeting reads well to you"]
    })));
    assert_eq!(out["ok"], true, "{out}");
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    // The person still looks at the lead; the worker is parked live.
    let (active, workers) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (h.active.clone().unwrap().read(cx).rt(cx).session_id.clone(), h.registry.orchestra.workers.clone())
    });
    assert_eq!(active, lead, "a delegate never moves the person");
    let (worker, of) = workers.iter().next().map(|(w, t)| (w.clone(), t.clone())).expect("a worker was started");
    assert_eq!(of, task);
    assert_ne!(worker, lead, "the worker is a session of its own");
    let prompt = sent.lock().unwrap().iter().map(|s| s.0.clone()).find(|t| baaz_core::origin::words(t).starts_with("Write hello.txt")).expect("the worker got its task");
    assert!(prompt.contains("1. the tests pass") && prompt.contains("call the `report` tool"), "{prompt}");
    // The brief is the lead's words, framed as such.
    assert!(prompt.starts_with("From your lead (the session that gave you this task") && prompt.contains(&format!("session {lead})")), "{prompt}");

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_status", serde_json::json!({})));
    let row = &out["result"]["tasks"][0];
    // No output yet reads starting, never stalled.
    assert_eq!((row["status"].as_str(), row["session"].as_str()), (Some("starting"), Some(worker.as_str())), "{out}");
    assert!(row["now"].as_str().unwrap_or_default().contains("task_wait"), "{out}");

    // Typed refusals.
    let code = |out: serde_json::Value| error_text(&out);
    assert!(code(reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "bogus"})))).starts_with("[bad_argument]"));
    assert!(code(reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "after": ["task-nope"]})))).starts_with("[not_found]"));
    assert!(code(reply(&pane_call(&baaz, vc, "someone-else", &root, "task_stop", serde_json::json!({"task": task})))).starts_with("[not_yours]"));
    for n in 0..3 {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": format!("writer {n}"), "provider": "codex"})));
        assert_eq!(out["ok"], true, "writer {n}: {out}");
        vc.run_until_parked();
    }
    assert!(code(reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "a fifth", "provider": "codex"})))).starts_with("[too_many_writers]"));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "read it", "provider": "codex", "role": "reviewer"})));
    assert_eq!(out["ok"], true, "a reviewer is not a writer: {out}");
    vc.run_until_parked();

    // A worker delegating sits at depth 2; its worker cannot go deeper.
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "delegate", serde_json::json!({"task": "help", "provider": "codex", "role": "helper"})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let workers = vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.len());
    assert_eq!(workers, 6, "the first writer, three more, a reviewer and the worker's helper");
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "task_status", serde_json::json!({})));
    let helper = out["result"]["tasks"][0]["session"].as_str().unwrap().to_owned();
    let out = reply(&pane_call(&baaz, vc, &helper, &root, "delegate", serde_json::json!({"task": "deeper", "provider": "codex", "role": "helper"})));
    assert!(error_text(&out).starts_with("[too_deep]"), "{out}");

    // task_send reaches the worker as its lead's words.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": task, "text": "Also add a newline."})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let seen = sent.lock().unwrap().clone();
    assert!(seen.iter().any(|s| s.0.starts_with("From your lead") && s.0.ends_with("Also add a newline.")), "{out} {seen:#?}");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_send", serde_json::json!({"session": "s-nowhere", "text": "hi"})));
    assert!(error_text(&out).starts_with("[not_found]"));
    // session_watch wraps an open session in a task of the caller's.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_watch", serde_json::json!({"sessions": [helper]})));
    assert_eq!(out["result"]["watching"].as_array().unwrap().len(), 1, "{out}");
    // task_wait answers within its seconds.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_wait", serde_json::json!({"task": task, "seconds": 1})));
    assert_eq!(out["result"]["status"], "running");

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_stop", serde_json::json!({"task": task})));
    assert_eq!(out["result"]["status"], "stopped", "{out}");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_status", serde_json::json!({"task": task})));
    assert_eq!(out["result"]["tasks"][0]["status"], "stopped");
    cleanup(&root, state);
}

#[gpui::test]
fn a_failed_worktree_never_starts_a_writer_in_the_lead_folder(cx: &mut gpui::TestAppContext) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let state = hermetic_state("writer-placement");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let opens = std::sync::Arc::new(AtomicUsize::new(0));
    let count = opens.clone();
    let counted = crate::providers::Registry::test(move |id| {
        count.fetch_add(1, Ordering::SeqCst);
        factory.open(id)
    });
    let (baaz, vc, lead) = session_with(cx, &root, counted);
    opens.store(0, Ordering::SeqCst);
    sent.lock().unwrap().clear();
    let dirty = b"keep my uncommitted work\n";
    std::fs::write(root.join("a.txt"), dirty).unwrap();
    // Fail the reservation inside create(), after reading the real lead snapshot.
    crate::db::call(crate::db::path(), |db| db.conn.execute_batch(
        "CREATE TEMP TRIGGER refuse_writer BEFORE INSERT ON worktree
         BEGIN SELECT RAISE(ABORT, 'injected reservation failure'); END;"
    ).unwrap()).unwrap();

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({
        "task": "Rewrite a.txt", "provider": "codex", "role": "writer"
    })));
    vc.run_until_parked();
    let task = status_of(out["result"]["task"].as_str().unwrap());
    assert_eq!(opens.load(Ordering::SeqCst), 0, "no provider may open when isolation fails");
    assert!(sent.lock().unwrap().is_empty());
    assert_eq!(std::fs::read(root.join("a.txt")).unwrap(), dirty);
    assert_eq!(super::checkpoints::git(&root, &["status", "--porcelain"]), "M a.txt");
    assert_eq!(task.status, baaz_core::tasks::Status::NeedsYou);
    assert!(task.worker_session.is_none());
    let verdict = task.verdict.unwrap();
    assert!(verdict["needs_you"].as_str().unwrap().contains("injected reservation failure"));
    assert_eq!(out["result"]["status"], "needs_you");
    assert_eq!(out["result"]["note"], verdict["needs_you"]);
    cleanup(&root, state);
}

/// a writer works in a worktree of its own (a branch off the
/// project, under Baaz's state dir), and a reviewer that follows it reads
/// that worktree in Read-only, whatever the lead's mode.
#[gpui::test]
fn a_writer_gets_its_own_worktree_and_its_reviewer_reads_it_read_only(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-roles");
    let root = folder(&state.2, true);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "write it", "provider": "codex"})));
    let writer_task = out["result"]["task"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    let workspace_of = |vc: &mut gpui::VisualTestContext, task: &str| -> (String, aui_protocol::PermissionMode) {
        vc.update(|_, cx| {
            let h = baaz.read(cx);
            let worker = h.registry.orchestra.workers.iter().find(|(_, t)| t.as_str() == task).map(|(w, _)| w.clone()).expect("a worker");
            let rt = h.registry.find_runtime(h.active.as_ref(), &worker, cx).expect("live");
            let rt = rt.read(cx);
            (rt.workspace_path().to_owned(), rt.mode())
        })
    };
    let (folder_w, _) = workspace_of(vc, &writer_task);
    assert_ne!(folder_w, root.to_string_lossy(), "a writer never works in the project root");
    assert!(crate::app::Harness::in_worktree(&folder_w), "{folder_w} is one of Baaz's worktrees");
    let branch = super::checkpoints::git(std::path::Path::new(&folder_w), &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert!(branch.contains("task-"), "its own branch: {branch}");
    // Mark the writer passed so its reviewer may follow it.
    let id = writer_task.clone();
    crate::db::call(crate::db::path(), move |db| {
        let mut t = crate::db::tasks::load(&db.conn, &id).unwrap().unwrap();
        t.status = baaz_core::tasks::Status::Passed;
        crate::db::tasks::save(&mut db.conn, &t).unwrap();
    });
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "review it", "provider": "codex", "role": "reviewer", "after": [writer_task]})));
    let reviewer_task = out["result"]["task"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    let (folder_r, mode_r) = workspace_of(vc, &reviewer_task);
    assert_eq!(folder_r, folder_w, "the reviewer reads the writer's worktree");
    assert_eq!(mode_r, aui_protocol::PermissionMode::DenyUnmatched, "and only reads");
    // A provider with no Read-only mode cannot review.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "review", "provider": "acp", "role": "reviewer"})));
    assert!(error_text(&out).starts_with("[provider_unavailable]"), "{out}");
    // A reviewer writes no file, so a scope for it is refused (live).
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "review into review.json", "provider": "codex", "role": "reviewer", "scope": ["review.json"]})));
    assert!(error_text(&out).starts_with("[bad_argument]") && error_text(&out).contains("its report"), "{out}");
    cleanup(&root, state);
}

pub(super) fn worker_of(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, task: &str) -> String {
    vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.iter().find(|(_, t)| t.as_str() == task).map(|(w, _)| w.clone()).expect("a worker"))
}

pub(super) fn status_of(task: &str) -> baaz_core::tasks::Task {
    let id = task.to_owned();
    crate::db::call(crate::db::path(), move |db| crate::db::tasks::load(&db.conn, &id).unwrap().unwrap()).unwrap()
}

/// Wait for the background verdict and its follow-ups to land.
pub(super) fn settle(vc: &mut gpui::VisualTestContext) {
    for _ in 0..40 {
        vc.run_until_parked();
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    vc.run_until_parked();
}

pub(super) fn commit_in(folder: &str, file: &str, text: &str) {
    let dir = std::path::Path::new(folder);
    std::fs::write(dir.join(file), text).unwrap();
    super::checkpoints::git(dir, &["add", "-A"]);
    super::checkpoints::git(dir, &["-c", "user.name=w", "-c", "user.email=w@example.invalid", "commit", "-qm", file]);
}

/// A false "done" from the scripted provider is caught
/// and gets one fix-up; a report cannot amend the criteria; a three-step
/// pipeline (write → review → import) runs its next steps without the lead
/// and wakes the lead once for each that settles, per criterion; an
/// escalation pauses its task and the person's answer resumes it.
#[gpui::test]
fn the_verdict_catches_a_false_done_and_each_step_wakes_the_lead_once(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-verdict");
    let root = folder(&state.2, true);
    // The project's own check: always passes once there is a commit.
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    super::checkpoints::git(&root, &["add", "-A"]);
    super::checkpoints::git(&root, &["commit", "-qm", "check"]);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let wakes = |sent: &super::undo::Sent| sent.lock().unwrap().iter().filter(|s| s.0.starts_with("From Baaz (not the user): your delegated tasks settled")).count();

    let delegate = |vc: &mut gpui::VisualTestContext, body: serde_json::Value| -> String {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", body));
        assert_eq!(out["ok"], true, "{out}");
        out["result"]["task"].as_str().unwrap().to_owned()
    };
    let write = delegate(vc, serde_json::json!({"task": "Write 15 questions", "provider": "claude-code", "criteria": ["15 questions written", "the tests pass"]}));
    let review = delegate(vc, serde_json::json!({"task": "Review them", "provider": "codex", "role": "reviewer", "after": [write], "criteria": ["each question reviewed as correct"]}));
    let import = delegate(vc, serde_json::json!({"task": "Import the approved ones", "provider": "codex", "after": [review], "criteria": ["the import check passes"]}));
    settle(vc);
    assert_eq!(status_of(&review).status, baaz_core::tasks::Status::Waiting);
    let writer = worker_of(&baaz, vc, &write);

    // A report that amends the criteria is refused.
    let out = reply(&pane_call(&baaz, vc, &writer, &root, "report", serde_json::json!({"result": "done", "criteria": [{"criterion": "it mostly works", "met": true}]})));
    assert!(error_text(&out).starts_with("[criteria_frozen]"), "{out}");
    // A false done (nothing committed): caught, one fix-up turn.
    let out = reply(&pane_call(&baaz, vc, &writer, &root, "report", serde_json::json!({"result": "done"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    let t = status_of(&write);
    assert_eq!((t.status, t.fixups), (baaz_core::tasks::Status::Running, 1), "{:?}", t.verdict);
    assert!(sent.lock().unwrap().iter().any(|s| s.0.starts_with("From Baaz (not the user): Baaz checked your work and it is not done yet") && s.0.contains("there is no commit")));
    assert_eq!(wakes(&sent), 0, "the lead is not woken by a fix-up");
    // Committed: it passes, and the review starts by itself.
    commit_in(t.worktree.as_deref().expect("a worktree"), "questions.md", "1. What?\n");
    let out = reply(&pane_call(&baaz, vc, &writer, &root, "report", serde_json::json!({"result": "15 questions in questions.md", "criteria": [{"criterion": "1", "met": true, "evidence": "questions.md"}]})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    let t = status_of(&write);
    assert_eq!(t.status, baaz_core::tasks::Status::Passed, "{:?}", t.verdict);
    assert_eq!(t.verdict.as_ref().unwrap()["criteria"][0]["state"], "not proven", "a count is not something the check proves");
    assert_eq!(t.verdict.as_ref().unwrap()["criteria"][1]["state"], "met");
    let r = status_of(&review);
    assert_eq!(r.status, baaz_core::tasks::Status::Running, "released without the lead");
    assert!(r.inputs.iter().any(|i| i.contains("15 questions in questions.md")), "{:?}", r.inputs);
    assert_eq!(wakes(&sent), 1, "a settled task is told while the review runs");
    let wake = sent.lock().unwrap().iter().find(|s| s.0.starts_with("From Baaz (not the user): your delegated tasks settled")).unwrap().0.clone();
    assert!(wake.contains("Write 15 questions") && wake.contains("15 questions written — not proven") && wake.contains("the tests pass — met"), "{wake}");
    assert!(wake.contains("Still going: ") && wake.contains("Review them ("), "it names what still runs, in any order: {wake}");

    // A question for the person pauses the review; the answer resumes it.
    let reviewer = worker_of(&baaz, vc, &review);
    let out = reply(&pane_call(&baaz, vc, &reviewer, &root, "escalate", serde_json::json!({"question": "Keep question 7?", "options": ["Keep", "Drop"], "to": "person"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&review).status, baaz_core::tasks::Status::NeedsYou);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    let card = vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).expect("the lead's transcript shows the question");
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.answer_escalation(&card, aui_protocol::Answer { selected: vec![1], other: None }, cx)));
    settle(vc);
    assert_eq!(status_of(&review).status, baaz_core::tasks::Status::Running);
    assert!(sent.lock().unwrap().iter().any(|s| s.0 == "From Baaz (not the user): The person answered your question: Drop"));
    let worker_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &reviewer, cx).unwrap());
    assert!(vc.update(|_, cx| worker_rt.read(cx).asks.escalation_of_any()).is_none(), "the worker's card settled too");

    // The review reports; the import runs and passes; a wake each, once the
    // lead's turn on the one before has ended.
    super::goals::finish_turn(&lead_rt, vc, 1, "Noted.");
    let out = reply(&pane_call(&baaz, vc, &reviewer, &root, "report", serde_json::json!({"result": "14 approved", "outcome": "accept", "criteria": [{"criterion": "1", "met": true}]})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&review).status, baaz_core::tasks::Status::Passed);
    super::goals::finish_turn(&lead_rt, vc, 2, "Noted.");
    let importer = worker_of(&baaz, vc, &import);
    let i = status_of(&import);
    commit_in(i.worktree.as_deref().expect("its own worktree"), "import.log", "14 imported\n");
    // Its row still spins (a released worker sends
    // no turn end) until the release itself stops it.
    vc.update(|_, cx| {
        baaz.update(cx, |harness, cx| {
            harness.session_list.update(cx, |list, _| list.sessions.iter_mut().filter(|row| row.id == importer).for_each(|row| row.running = true))
        })
    });
    let out = reply(&pane_call(&baaz, vc, &importer, &root, "report", serde_json::json!({"result": "14 imported"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&import).status, baaz_core::tasks::Status::Passed);
    assert_eq!(wakes(&sent), 3, "the lead wakes once for each that settled");
    let wake = sent.lock().unwrap().iter().rev().find(|s| s.0.starts_with("From Baaz (not the user): your delegated tasks settled")).unwrap().0.clone();
    assert!(wake.contains("Import the approved ones") && !wake.contains("Write 15 questions") && !wake.contains("Still going"), "only what is new: {wake}");
    // The wakes carried every result, so the ended
    // workers let go of their CLIs — none is live in the window any more.
    // Their scripted turns never end: each is held its minute.
    for _ in 0..62 {
        vc.executor().advance_clock(std::time::Duration::from_secs(1));
        vc.run_until_parked();
    }
    settle(vc);
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        for worker in [&writer, &reviewer, &importer] {
            assert!(harness.registry.find_runtime(harness.active.as_ref(), worker, cx).is_none(), "{worker} was released");
            assert!(!harness.registry.orchestra.workers.contains_key(worker.as_str()), "{worker} is no longer a live worker");
        }
        assert!(harness.registry.find_runtime(harness.active.as_ref(), &lead, cx).is_some(), "the lead stays");
        let spinning = harness.session_list.read(cx).sessions.iter().any(|row| row.id == importer && row.running);
        assert!(!spinning, "a released worker's row stops spinning");
    });
    // A stale worker of a retried task is refused by generation.
    let id = write.clone();
    crate::db::call(crate::db::path(), move |db| {
        let mut t = crate::db::tasks::load(&db.conn, &id).unwrap().unwrap();
        t.status = baaz_core::tasks::Status::Failed;
        t.retry(9).unwrap();
        crate::db::tasks::save(&mut db.conn, &t).unwrap();
    });
    let out = reply(&pane_call(&baaz, vc, &writer, &root, "report", serde_json::json!({"result": "late"})));
    assert!(error_text(&out).starts_with("[stale_generation]"), "{out}");
    cleanup(&root, state);
}

/// The lead steers its own worker as its lead —
/// never as a stranger session — while another session's message still
/// reads as an agent's; `amend` replaces the task's criteria in its row,
/// and Baaz's next check judges the revised ones.
#[gpui::test]
fn a_lead_steers_and_amends_its_own_worker(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-amend");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    super::checkpoints::git(&root, &["add", "-A"]);
    super::checkpoints::git(&root, &["commit", "-qm", "check"]);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let delegate = |vc: &mut gpui::VisualTestContext, body: serde_json::Value| -> String {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", body));
        assert_eq!(out["ok"], true, "{out}");
        out["result"]["task"].as_str().unwrap().to_owned()
    };
    let build = delegate(vc, serde_json::json!({"task": "Build habit packs", "provider": "codex", "criteria": ["the tests pass"]}));
    let other = delegate(vc, serde_json::json!({"task": "Read the README", "provider": "codex", "role": "helper"}));
    settle(vc);
    let builder = worker_of(&baaz, vc, &build);
    let helper = worker_of(&baaz, vc, &other);
    let brief = sent.lock().unwrap().iter().map(|s| s.0.clone()).find(|t| baaz_core::origin::words(t).starts_with("Build habit packs")).expect("the brief");
    assert!(brief.contains("your lead may revise them") && !brief.contains("you cannot change them"), "{brief}");

    // The lead's steer reads as its lead's; a peer's as another session's.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": build, "text": "Keep the pack format as JSON."})));
    assert_eq!(out["ok"], true, "{out}");
    // (A Read-only helper cannot call it; one the person gave Auto can.)
    super::agent_limits::set_mode(&baaz, vc, &helper, aui_protocol::PermissionMode::OnRequest);
    let out = reply(&pane_call(&baaz, vc, &helper, &root, "session_send", serde_json::json!({"session": builder, "text": "I read the README."})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    let seen: Vec<String> = sent.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    let steer = seen.iter().find(|t| t.ends_with("Keep the pack format as JSON.")).expect("the steer went");
    assert!(steer.starts_with("From your lead (the session that gave you this task") && !steer.contains("not the user"), "{steer}");
    let peer = seen.iter().find(|t| t.ends_with("I read the README.")).expect("the peer's message went");
    assert!(peer.starts_with("From session \"") && peer.contains("an agent, not the user") && !peer.contains("your lead"), "{peer}");

    // An amendment changes the row and tells the worker the revised list.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": build, "text": "Also make sure packs can be imported from a URL.", "amend": {"criteria": ["the tests pass", "packs can be imported from a URL"]}})));
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["result"]["criteria"][1], "packs can be imported from a URL", "{out}");
    vc.run_until_parked();
    let row = status_of(&build);
    assert_eq!(row.criteria.iter().map(|c| c.text.as_str()).collect::<Vec<_>>(), ["the tests pass", "packs can be imported from a URL"]);
    let told = sent.lock().unwrap().iter().map(|s| s.0.clone()).find(|t| t.contains("Also make sure packs can be imported")).unwrap();
    assert!(told.starts_with("From your lead") && told.contains("Revised acceptance criteria") && told.contains("2. packs can be imported from a URL"), "{told}");
    // A bad amendment is refused by code; another lead's task too.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": build, "text": "x", "amend": {}})));
    assert!(error_text(&out).starts_with("[bad_argument]"), "{out}");
    let out = reply(&pane_call(&baaz, vc, &helper, &root, "task_send", serde_json::json!({"task": build, "text": "x", "amend": {"criteria": ["y"]}})));
    assert!(error_text(&out).starts_with("[not_yours]"), "{out}");

    // The worker reports against the revised criterion; the check uses it.
    commit_in(row.worktree.as_deref().expect("a worktree"), "packs.rs", "// url import\n");
    let out = reply(&pane_call(&baaz, vc, &builder, &root, "report", serde_json::json!({"result": "done", "criteria": [{"criterion": "packs can be imported from a URL", "met": true, "evidence": "packs.rs"}]})));
    assert_eq!(out["ok"], true, "a claim against the revised criterion is accepted: {out}");
    settle(vc);
    let t = status_of(&build);
    assert_eq!(t.status, baaz_core::tasks::Status::Passed, "{:?}", t.verdict);
    let lines = t.verdict.as_ref().unwrap()["criteria"].as_array().unwrap().clone();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[1]["criterion"], "packs can be imported from a URL");
    // An ended task takes no amendment.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": build, "text": "x", "amend": {"criteria": ["y"]}})));
    assert!(error_text(&out).starts_with("[wrong_state]"), "{out}");
    cleanup(&root, state);
}

/// Delegate and session_new take the effort the
/// person asked for and set it before the worker's first send; a reviewer's
/// scope is the files it looks at, moved into its brief, and only a file it
/// would have to write is refused.
#[gpui::test]
fn delegation_takes_the_asked_effort_and_a_reviewers_files(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-effort");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join("src")).unwrap();
    std::fs::write(root.join("src/packs.ts"), "export {}\n").unwrap();
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "agents_available", serde_json::json!({})));
    assert!(out["result"]["agents"].as_array().unwrap().iter().all(|a| !a["efforts"].is_null()), "every agent says its efforts: {out}");

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Review the pack code", "provider": "codex", "role": "reviewer", "effort": "xhigh", "scope": ["src/packs.ts", "src/"]})));
    assert_eq!(out["ok"], true, "a reviewer's files to look at are taken: {out}");
    assert_eq!(out["result"]["effort"], "xhigh");
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let row = status_of(&task);
    assert_eq!(row.effort.as_deref(), Some("xhigh"));
    assert!(row.scope.is_empty() && row.inputs.iter().any(|i| i == "Look at: src/packs.ts, src/"), "{:?} {:?}", row.scope, row.inputs);
    let seen: Vec<String> = sent.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    let brief = seen.iter().position(|t| baaz_core::origin::words(t).starts_with("Review the pack code")).expect("the brief went");
    assert!(seen[..brief].iter().any(|t| t == "effort:xhigh"), "the effort rides the first send: {seen:#?}");
    assert!(seen[brief].contains("Look at: src/packs.ts, src/"), "{}", seen[brief]);

    // A file a reviewer would have to write is refused; an unknown effort too.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "review into review.json", "provider": "codex", "role": "reviewer", "scope": ["review.json"]})));
    assert!(error_text(&out).starts_with("[bad_argument]") && error_text(&out).contains("review.json"), "{out}");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "effort": "turbo"})));
    assert!(error_text(&out).starts_with("[bad_argument]") && error_text(&out).contains("unknown effort"), "{out}");
    // A writer's scope is still the paths its change may touch.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Write it", "provider": "codex", "scope": ["src/new.ts"]})));
    assert_eq!(out["ok"], true, "{out}");
    let writer = status_of(out["result"]["task"].as_str().unwrap());
    assert_eq!(writer.scope, ["src/new.ts"]);
    assert!(writer.effort.is_none(), "no effort asked, the provider's default");
    settle(vc);

    // session_new takes one too.
    sent.lock().unwrap().clear();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Summarise the README", "effort": "high"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    let seen: Vec<String> = sent.lock().unwrap().iter().map(|s| s.0.clone()).collect();
    assert!(seen.iter().any(|t| t == "effort:high") && seen.iter().any(|t| baaz_core::origin::words(t).starts_with("Summarise the README")), "{seen:#?}");
    cleanup(&root, state);
}

/// The person's Stop in a
/// worker stops its task the way task_stop does — Stopped, its escalation
/// card withdrawn from the lead and the worker, its parked approval gone
/// (the worker's row and its lead's Workers row no longer read Needs you),
/// the lead woken as for any task that settles — and the lead's Workers row
/// reads Stopped. Stop on a session that is no worker does nothing.
/// `task_stop` clears a worker's parked approval the same way.
#[gpui::test]
fn the_persons_stop_in_a_worker_stops_its_task_and_settles_the_lead(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-person-stop");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build habit packs", "provider": "codex", "criteria": ["the tests pass"]})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &task);
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "escalate", serde_json::json!({"question": "Keep JSON?", "options": ["Yes", "No"], "to": "person"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    let runtime_of = |vc: &mut gpui::VisualTestContext, id: &str| vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), id, cx).unwrap());
    let lead_rt = runtime_of(vc, &lead);
    assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).is_some(), "the lead shows the question");
    let worker_rt = runtime_of(vc, &worker);
    park_approval(vc, &worker_rt, "ap-stop");
    settle(vc);
    assert!(vc.update(|_, cx| worker_rt.read(cx).row_pending().0).is_some(), "setup: the worker waits on an approval");

    // A session that is no worker: nothing happens.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.worker_stopped_by_person(&lead, cx)));
    settle(vc);
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::NeedsYou);
    // The person stops the worker.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.on_session_event(worker_rt.clone(), &crate::session::SessionEvent::PersonStopped { session_id: worker.clone() }, cx)));
    settle(vc);
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Stopped, "the person's Stop is task_stop's");
    assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).is_none(), "the stopped worker's card is withdrawn from the lead");
    assert_eq!(vc.update(|_, cx| worker_rt.read(cx).row_pending().0), None, "the stopped worker's approval is gone");
    let row = vc.update(|_, cx| lead_rt.read(cx).delegation.workers.first().cloned()).expect("the Workers block");
    assert_eq!(row.state, aui::transcript::WorkerState::Stopped, "{row:?}");
    let wakes = sent.lock().unwrap().iter().filter(|s| s.0.starts_with("From Baaz (not the user): your delegated tasks settled")).count();
    assert_eq!(wakes, 1, "the lead is settled once its only task stopped");

    // task_stop: a running worker waiting on an approval reads Needs you on
    // its lead's row; stopped, the approval goes and the row reads Stopped.
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Write the docs", "provider": "codex", "criteria": ["the docs build"]})));
    let second = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let other = worker_of(&baaz, vc, &second);
    let other_rt = runtime_of(vc, &other);
    park_approval(vc, &other_rt, "ap-task-stop");
    settle(vc);
    let row_of = |vc: &mut gpui::VisualTestContext, id: &str| vc.update(|_, cx| lead_rt.read(cx).delegation.workers.iter().find(|row| row.id.as_ref() == id).cloned()).expect("its row");
    assert_eq!(row_of(vc, &other).state, aui::transcript::WorkerState::NeedsYou, "setup: the lead's row reads Needs you");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_stop", serde_json::json!({"task": second})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(vc.update(|_, cx| other_rt.read(cx).row_pending().0), None, "task_stop takes the worker's approval");
    assert_eq!(row_of(vc, &other).state, aui::transcript::WorkerState::Stopped);
    cleanup(&root, state);
}

/// Park a provider approval on `runtime`, as its lane does when one lands.
fn park_approval(vc: &mut gpui::VisualTestContext, runtime: &gpui::Entity<crate::session::SessionRuntime>, id: &str) {
    vc.update(|_, cx| {
        runtime.update(cx, |rt, cx| {
            let approval = crate::providers::ExternalApproval {
                id: id.into(),
                session_id: rt.session_id.clone(),
                provider: crate::providers::ProviderId::Codex,
                options: provider::ApprovalOption::of_choices(&provider_codex::fold::codex_choices(false)),
                headline: "Run cargo test?".into(),
                reason: "Run cargo test?".into(),
                stage_token: None,
                decision_sent: None,
            };
            rt.inject_external_approval(approval, cx);
        })
    });
}

#[gpui::test]
fn a_replayed_start_stays_pending_until_the_worker_opens(cx: &mut gpui::TestAppContext) {
    use baaz_core::tasks::{Effect, Status};
    let state = hermetic_state("replay-pending");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    // The app exits before the open can land on the window. Repeat
    // that interruption during the first replay.
    let main = vc.update(|_, cx| baaz.update(cx, |h, _| h.window_sync.handle.take()));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({
        "task": "Read the spec", "role": "reviewer", "provider": "codex"
    })));
    let id = out["result"]["task"].as_str().unwrap();
    let pending = || {
        let items = crate::db::call(crate::db::path(), |db| crate::db::tasks::pending(&db.conn).unwrap()).unwrap();
        items.into_iter().filter(|i| i.task_id == id && matches!(i.effect, Effect::Start { generation: 0 })).collect::<Vec<_>>()
    };
    let original = pending();
    assert_eq!(original.len(), 1);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.reconcile_tasks_on_open(cx)));
    settle(vc);
    assert_eq!(status_of(id).status, Status::Queued);
    assert_eq!(pending(), original, "scheduling a worker is not a completed start");
    assert!(sent.lock().unwrap().is_empty());

    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.window_sync.handle = main;
        h.reconcile_tasks_on_open(cx);
    }));
    settle(vc);
    let task = status_of(id);
    assert_eq!(task.status, Status::Running);
    assert_eq!(task.worker_session.unwrap(), worker_of(&baaz, vc, id));
    assert!(pending().is_empty());
    assert_eq!(sent.lock().unwrap().iter().filter(|s| s.0.starts_with("From your lead")).count(), 1);
    cleanup(&root, state);
}

/// a restart mid-task resumes. The worker's session is gone
/// from the window (as after a quit); the reconcile on open resumes it from
/// the provider's own record in the background and tells it to continue;
/// a pending start replays; the person's view never moves.
#[gpui::test]
fn a_restart_mid_task_resumes_its_worker(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-restart");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "long job", "provider": "codex"})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    let worker = worker_of(&baaz, vc, &task);
    // The app "quits": the worker's live session goes; the task row stays running.
    vc.update(|_, cx| baaz.update(cx, |h, _| {
        h.registry.forget_where(|id| id == worker);
        h.registry.orchestra.workers.clear();
    }));
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Running);
    // It was in its last minutes when Baaz quit.
    let late = baaz_core::tasks::Task { grace: Some(1), ..status_of(&task) };
    crate::db::call(crate::db::path(), move |db| crate::db::tasks::save(&mut db.conn, &late).unwrap()).unwrap();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.reconcile_tasks_on_open(cx)));
    settle(vc);
    let seen = sent.lock().unwrap().clone();
    assert!(seen.iter().any(|s| s.0 == format!("resumed:{worker}")), "resumed from the provider's record: {seen:#?}");
    assert!(seen.iter().any(|s| s.0 == crate::orchestra::CONTINUE_TEXT), "told to continue, not the task again");
    assert_eq!(status_of(&task).grace, None, "and has its last minutes again");
    assert_eq!(worker_of(&baaz, vc, &task), worker, "the same session, live again");
    let active = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).rt(cx).session_id.clone());
    assert_eq!(active, lead);
    cleanup(&root, state);
}

/// Land the scripted open in a channel to hold the completion callback
/// while the lead uses the real stop tool. No timers or provider processes.
#[gpui::test]
fn a_stopped_task_ignores_a_late_worker_open(cx: &mut gpui::TestAppContext) {
    use baaz_core::tasks::Status;
    let state = hermetic_state("held-worker-open");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    // Suppress the automatic open on the main window, then drive that
    // same open below so we can decide when to deliver its result.
    let main = vc.update(|_, cx| baaz.update(cx, |h, _| h.window_sync.handle.take()));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({
        "task": "Review the plan", "role": "reviewer", "provider": "codex"
    })));
    let id = out["result"]["task"].as_str().unwrap();
    let queued = status_of(id);
    assert_eq!(queued.status, Status::Queued);
    let (tx, rx) = std::sync::mpsc::channel();
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.window_sync.handle = main;
        h.open_worker(ProviderId::Codex, None, aui_protocol::PermissionMode::DenyUnmatched,
            None, root.to_string_lossy().into_owned(), move |_, opened, _| tx.send(opened).unwrap(), window, cx);
    }));
    vc.run_until_parked();
    let worker = rx.try_recv().unwrap().unwrap();
    let stopped = reply(&pane_call(&baaz, vc, &lead, &root, "task_stop", serde_json::json!({"task": id})));
    assert_eq!(stopped["result"]["status"], "stopped");
    assert_eq!(status_of(id).status, Status::Stopped);
    sent.lock().unwrap().clear();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.worker_opened(queued.clone(), Ok(worker.clone()), cx)));
    vc.run_until_parked();
    assert!(sent.lock().unwrap().is_empty(), "a late open sent the brief after Stop");
    assert_eq!(status_of(id).status, Status::Stopped);
    assert!(status_of(id).worker_session.is_none());
    assert!(!vc.update(|_, cx| baaz.read(cx).registry.orchestra.workers.contains_key(&worker)));
    assert!(vc.update(|_, cx| baaz.read(cx).registry.parked(&worker).is_none()), "the unused lane is released");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.worker_opened(queued, Err("late failure".into()), cx)));
    vc.run_until_parked();
    assert_eq!(status_of(id).status, Status::Stopped);
    cleanup(&root, state);
}

#[gpui::test]
fn workers_spend_uses_only_the_turn_on_the_workers_provider(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("workers-spend");
    let root = folder(&state.2, true);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({
        "task": "Review the plan", "role": "reviewer", "provider": "codex"
    })));
    let mut task = status_of(out["result"]["task"].as_str().unwrap());
    task.worker_session = Some("x".into());
    crate::db::call(crate::db::path(), move |db| {
        crate::db::tasks::save(&mut db.conn, &task).unwrap();
        for (provider, tokens) in [("codex", 23), ("claude-code", 91)] {
            let meta = aui_protocol::TurnMeta { tokens_in: tokens, tokens_out: 2, ..Default::default() };
            let row = crate::usage::row_from_finished("x", "v", "one", 1, &meta).with_provider(provider).with_billing(provider::BillingMode::Subscription);
            assert!(crate::usage::record_turn(&db.conn, &row).unwrap());
        }
    }).unwrap();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.refresh_workers(&lead, cx)));
    settle(vc);
    let cost = vc.update(|_, cx| baaz.read(cx).active.as_ref().unwrap().read(cx).rt(cx).delegation.workers_cost.clone());
    assert_eq!(cost.as_deref(), Some("25 tokens · included"), "only the one turn on the worker's provider");
    cleanup(&root, state);
}

#[gpui::test]
fn worker_budget_stops_after_one_finished_turn_before_any_prod(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("worker-budget");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({
        "task": "Review the plan", "role": "reviewer", "provider": "codex", "budget": {"tokens": 1}
    })));
    let id = out["result"]["task"].as_str().unwrap();
    let worker = worker_of(&baaz, vc, id);
    let runtime = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx).unwrap());
    assert_eq!(status_of(id).status, baaz_core::tasks::Status::Running);
    super::goals::finish_turn(&runtime, vc, 1, "I read the plan.");
    settle(vc);
    let row = crate::usage::find_recorded(&worker, "goal-turn-1").expect("the finished turn reached the ledger");
    assert_eq!(row.tokens_in + row.tokens_out, 1200);
    let at = crate::orchestra::now();
    tick_at(&baaz, vc, at);
    assert_eq!(status_of(id).status, baaz_core::tasks::Status::Running, "it may finish up first");
    tick_at(&baaz, vc, at + baaz_core::tasks::GRACE_MS);
    let task = status_of(id);
    assert_eq!(task.status, baaz_core::tasks::Status::NeedsYou, "a worker over its ceiling cannot stay running");
    assert_eq!(task.used_tokens, 1200);
    assert_eq!(task.verdict.unwrap()["needs_you"], "spent 1200 of 1 tokens");
    assert!(!sent.lock().unwrap().iter().any(|(text, _)| text == baaz_core::tasks::UNREPORTED_TEXT));
    cleanup(&root, state);
}

#[gpui::test]
fn worker_budget_interrupts_an_in_flight_turn_at_the_time_limit(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("worker-budget-time");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({
        "task": "[hold 1200000] slow job", "provider": "codex", "budget": {"minutes": 1}
    })));
    let id = out["result"]["task"].as_str().unwrap();
    let at = status_of(id).started_at.unwrap() + 60_000;
    tick_at(&baaz, vc, at);
    let interrupts = || sent.lock().unwrap().iter().filter(|(text, _)| text.starts_with("interrupt:")).count();
    assert_eq!((status_of(id).status, interrupts()), (baaz_core::tasks::Status::Running, 0), "it may finish up first");
    tick_at(&baaz, vc, at + baaz_core::tasks::GRACE_MS);
    assert_eq!(status_of(id).status, baaz_core::tasks::Status::NeedsYou);
    assert_eq!(sent.lock().unwrap().iter().filter(|(text, _)| text.starts_with("interrupt:")).count(), 1);
    cleanup(&root, state);
}

/// Plan 101 F7: the lead and the worker hear once that half of a budget is
/// used, and once that four fifths is.
#[gpui::test]
fn the_lead_is_warned_at_80_percent(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("worker-budget-warned");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "[hold 1200000] slow job", "title": "Slow job", "provider": "codex", "budget": {"minutes": 100}})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    let started = status_of(&id).started_at.unwrap();
    let told = |session: &str, words: &str| to.lock().unwrap().iter().filter(|s| s.0 == session && s.1.contains(words)).count();
    let m = 60_000;
    // Its turn is heard from, so the quiet rules stay out of it.
    let at = |vc: &mut gpui::VisualTestContext, minutes: i64| {
        let runtime = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx).unwrap());
        vc.update(|_, cx| runtime.update(cx, |rt, _| rt.last_event_ms = started + minutes * m));
        tick_at(&baaz, vc, started + minutes * m);
    };
    at(vc, 49);
    assert_eq!((told(&lead, "of its budget"), told(&worker, "of this task's budget")), (0, 0));
    at(vc, 50);
    at(vc, 60);
    assert_eq!((told(&lead, "\"Slow job\""), told(&lead, "has used 50% of its budget"), told(&worker, "you have used 50%")), (1, 1, 1));
    at(vc, 80);
    at(vc, 90);
    assert_eq!((told(&lead, "has used 80% of its budget"), told(&worker, "you have used 80%")), (1, 1));
    assert!(to.lock().unwrap().iter().any(|s| s.0 == lead && s.1.contains("80 of 100 minutes") && s.1.contains("amend.budget")));
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::Running);
    cleanup(&root, state);
}

/// Plan 101 F7: at its limit a worker is told once to finish up; one that
/// commits and reports then is checked as any other, and not stopped.
#[gpui::test]
fn a_worker_at_its_limit_gets_one_grace_turn(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = agreed_check(cx, "orchestra-grace");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "budget": {"tokens": 1}})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    let runtime = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx).unwrap());
    super::goals::finish_turn(&runtime, vc, 1, "most of it");
    settle(vc);
    let at = crate::orchestra::now();
    tick_at(&baaz, vc, at);
    let grace = || sent.lock().unwrap().iter().filter(|s| s.0.contains("this task's budget is spent (spent 1200 of 1 tokens)")).count();
    assert_eq!((grace(), status_of(&id).status), (1, baaz_core::tasks::Status::Running));
    commit_in(status_of(&id).worktree.as_deref().unwrap(), "x.md", "x\n");
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "x.md; the rest is left"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::Passed, "{:?}", status_of(&id).verdict);
    tick_at(&baaz, vc, at + baaz_core::tasks::GRACE_MS);
    assert_eq!((grace(), status_of(&id).status), (1, baaz_core::tasks::Status::Passed));
    cleanup(&root, state);
}

/// Plan 101 F7: a task stopped at its budget goes on once the lead gives it
/// more (and not for less than it used), and once the person does.
#[gpui::test]
fn amend_budget_resumes_a_stopped_task(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = agreed_check(cx, "orchestra-more-budget");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "budget": {"tokens": 1}})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    overspend(&baaz, vc, &id, "half");
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::NeedsYou);
    let offered = |vc: &mut gpui::VisualTestContext| baaz.read_with(vc, |this, _| this.registry.orchestra.worker_offers.get(&worker).is_some_and(|offer| offer.more));
    assert!(offered(vc), "the person can give it more too");
    let send = |vc: &mut gpui::VisualTestContext, tokens: u64| reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": id, "text": "Go on.", "amend": {"budget": {"tokens": tokens}}})));
    let short = send(vc, 5);
    assert!(error_text(&short).starts_with("[over_budget]"), "{short}");
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::NeedsYou);
    // Baaz restarts meanwhile: nobody has the worker open.
    forget_worker(&baaz, vc, &worker);
    let out = send(vc, 100_000);
    assert_eq!((out["ok"].as_bool(), out["result"]["status"].as_str(), out["result"]["budget"]["tokens"].as_u64()), (Some(true), Some("running"), Some(100_000)), "{out}");
    settle(vc);
    let task = status_of(&id);
    assert_eq!((task.status, task.verdict.is_none()), (baaz_core::tasks::Status::Running, true));
    assert!(sent.lock().unwrap().iter().any(|s| s.0.contains("Go on.") && s.0.contains("Your budget is now 100k tokens")));
    assert!(!offered(vc));
    assert!(baaz.read_with(vc, |this, _| this.registry.orchestra.workers.contains_key(&worker)), "and it is watched");
    // The ceiling is on what the lead names: the person's own amount stays
    // when only the minutes change, and more than the ceiling is not cut.
    let more = baaz_core::tasks::Budget { tokens: 90_000_000, minutes: 100 };
    crate::db::call(crate::db::path(), {
        let task = baaz_core::tasks::Task { budget: more, ..status_of(&id) };
        move |db| crate::db::tasks::save(&mut db.conn, &task).unwrap()
    })
    .unwrap();
    for budget in [serde_json::json!({"minutes": 200}), serde_json::json!({"tokens": 95_000_000})] {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": id, "text": format!("More: {budget}"), "amend": {"budget": budget}})));
        assert_eq!((out["result"]["budget"]["tokens"].as_u64(), out["result"]["budget"]["minutes"].as_u64()), (Some(90_000_000), Some(200)), "{out}");
    }
    // It can report now: the row runs again.
    commit_in(task.worktree.as_deref().unwrap(), "x.md", "x\n");
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "x.md"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::Passed);
    cleanup(&root, state);
}

/// Plan 101 F7: Give it more, in the ⋯ menu of the stopped worker's session.
#[gpui::test]
fn the_person_gives_a_stopped_worker_more(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = agreed_check(cx, "orchestra-person-more");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "budget": {"tokens": 1}})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    overspend(&baaz, vc, &id, "half");
    // After a restart it is opened by hand, and is nobody's to watch.
    forget_worker(&baaz, vc, &worker);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.resume(worker.clone(), window, cx)));
    settle(vc);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.give_worker_more(cx)));
    settle(vc);
    let task = status_of(&id);
    assert_eq!((task.status, task.grace), (baaz_core::tasks::Status::Running, None), "{:?}", task.verdict);
    assert_eq!(task.budget.tokens, task.used_tokens + baaz_core::tasks::Budget::default().tokens);
    assert!(sent.lock().unwrap().iter().any(|s| s.0.contains("the person gave this task more")));
    assert!(baaz.read_with(vc, |this, _| this.registry.orchestra.workers.contains_key(&worker)), "its budget is watched again");
    tick_at(&baaz, vc, crate::orchestra::now());
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::Running, "and it is not stopped again at once");
    cleanup(&root, state);
}

/// Plan 101 F7: a plain message to a worker Baaz stopped at its budget (the
/// M3.5 phase C reviewer was cut off twice within a minute of one) has its
/// few minutes to act on it.
#[gpui::test]
fn a_message_to_a_stopped_worker_gives_it_time(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = agreed_check(cx, "orchestra-message-stopped");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "budget": {"tokens": 1}})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    overspend(&baaz, vc, &id, "half");
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::NeedsYou);
    forget_worker(&baaz, vc, &worker);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": id, "text": "Write down what you found."})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert!(sent.lock().unwrap().iter().any(|s| s.0.ends_with("Write down what you found.")));
    let at = crate::orchestra::now();
    let finishing = |vc: &mut gpui::VisualTestContext, minutes: i64| {
        tick_at(&baaz, vc, at + minutes * 60_000);
        status_of(&id).status
    };
    assert_eq!(finishing(vc, 1), baaz_core::tasks::Status::Running, "told to finish up");
    assert_eq!(finishing(vc, 2), baaz_core::tasks::Status::Running, "it has five minutes");
    cleanup(&root, state);
}

///  through the window on a frozen clock: a quiet worker
/// mid-turn is nudged at 10 minutes and interrupted and nudged again 5
/// later; once its turn has ended with no report, prods it
/// instead of waiting for "needs you".
#[gpui::test]
fn a_quiet_worker_is_nudged_interrupted_then_needs_you(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-stall");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    // Mid-turn and quiet: the scripted turn holds (prods a
    // worker whose turn ended instead).
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "[hold 1200000] slow job", "provider": "codex"})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    let worker = worker_of(&baaz, vc, &task);
    let last = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx).unwrap().read(cx).last_event_ms);
    assert!(vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx).unwrap().read(cx).turn.busy()), "its turn runs");
    let nudges = |sent: &super::undo::Sent| sent.lock().unwrap().iter().filter(|s| s.0 == crate::orchestra::NUDGE_TEXT).count();
    let m = 60_000;
    let tick = |vc: &mut gpui::VisualTestContext, at: i64| {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.stall_tick(at, cx)));
        settle(vc);
    };
    tick(vc, last + 9 * m);
    assert_eq!(nudges(&sent), 0);
    tick(vc, last + 10 * m);
    assert_eq!(nudges(&sent), 1, "nudged at 10 quiet minutes");
    assert_eq!(status_of(&task).stall.map(|s| s.0), Some(1));
    tick(vc, last + 15 * m);
    assert_eq!(nudges(&sent), 2, "interrupted and nudged again 5 later");
    // The interrupt ended the held turn and the resent nudge's turn ended
    // too: from here the worker is idle with no report, so 2.7's
    // rule takes over (one prod, then its reply is its report) instead of
    // the quiet rules' Needs you, which is for a turn still in flight
    // (`core::stall_step`'s own test covers that rung).
    tick(vc, last + 20 * m);
    assert_eq!(nudges(&sent), 2, "no third nudge");
    assert_eq!(sent.lock().unwrap().iter().filter(|s| s.0 == baaz_core::tasks::UNREPORTED_TEXT).count(), 1, "prodded for stopping without a report");
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Running);
    cleanup(&root, state);
}

///  through the window: a worker whose turn ended
/// with no `report` is prodded at the next tick (not after ten quiet
/// minutes); when it answers and stops again, a reviewer's last reply is
/// its report and passes the same check, and a writer with no commit
/// stops "without reporting" — never Reported — a writer with a commit
/// has its check run; the lead is woken either way, and nobody is prodded
/// twice.
#[gpui::test]
fn a_worker_that_stops_without_reporting_is_prodded_once_then_settled(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-unreported");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    super::checkpoints::git(&root, &["add", "-A"]);
    super::checkpoints::git(&root, &["commit", "-qm", "check"]);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let prods = |sent: &super::undo::Sent| sent.lock().unwrap().iter().filter(|s| s.0 == baaz_core::tasks::UNREPORTED_TEXT).count();
    let wakes = |sent: &super::undo::Sent| sent.lock().unwrap().iter().filter(|s| s.0.starts_with("From Baaz (not the user): your delegated tasks settled")).cloned().collect::<Vec<_>>();
    // Each tick first folds what every worker's scripted provider said
    // (its reply ends its turn), as the lane task would.
    let tick = |vc: &mut gpui::VisualTestContext| {
        vc.update(|_, cx| {
            let harness = baaz.read(cx);
            let workers: Vec<String> = harness.registry.orchestra.workers.keys().cloned().collect();
            let runtimes: Vec<_> = workers.iter().filter_map(|w| harness.registry.find_runtime(harness.active.as_ref(), w, cx)).collect();
            for rt in runtimes {
                rt.update(cx, |rt, cx| rt.test_drain_provider(cx));
            }
        });
        settle(vc);
        std::thread::sleep(std::time::Duration::from_millis(5));
        let at = crate::orchestra::now();
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.stall_tick(at, cx)));
        settle(vc);
    };
    let delegate = |vc: &mut gpui::VisualTestContext, body: serde_json::Value| -> String {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", body));
        assert_eq!(out["ok"], true, "{out}");
        out["result"]["task"].as_str().unwrap().to_owned()
    };

    // A reviewer answers in prose and never calls report.
    let review = delegate(vc, serde_json::json!({"task": "Review the plan", "provider": "codex", "role": "reviewer", "criteria": ["the plan is sound"]}));
    settle(vc);
    assert_eq!(status_of(&review).status, baaz_core::tasks::Status::Running);
    tick(vc);
    assert_eq!(prods(&sent), 1, "prodded at the first tick after its turn ended");
    assert!(status_of(&review).prodded.is_some());
    assert!(wakes(&sent).is_empty());
    tick(vc);
    let r = status_of(&review);
    assert_eq!(r.status, baaz_core::tasks::Status::Passed, "its reply went through the check: {:?}", r.verdict);
    let report = r.report.expect("its reply is its report");
    assert_eq!(report["taken_from_reply"], true);
    assert!(report["result"].as_str().unwrap().starts_with("echo: From Baaz (not the user): your turn ended without calling report"), "{report}");
    let woken = wakes(&sent);
    assert_eq!(woken.len(), 1, "the lead is woken");
    assert!(woken[0].0.contains("its last reply was taken as its report"), "{}", woken[0].0);
    // The lead's turn on it ends: the next wake need not wait.
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    super::goals::finish_turn(&lead_rt, vc, 1, "Noted.");
    tick(vc);
    assert_eq!(prods(&sent), 1, "never prodded again");

    // A writer that made no commit: stopped without reporting, at once to the lead.
    let write = delegate(vc, serde_json::json!({"task": "Write the notes", "provider": "codex", "criteria": ["notes written"]}));
    settle(vc);
    tick(vc);
    assert_eq!(prods(&sent), 2);
    tick(vc);
    let w = status_of(&write);
    assert_eq!(w.status, baaz_core::tasks::Status::Stopped, "{:?}", w.verdict);
    assert!(w.report.is_none(), "never read as Reported");
    assert!(crate::orchestra::stopped_without_reporting(&w));
    assert_eq!(wakes(&sent).len(), 2, "the lead is woken for it");
    let (rows, _) = crate::orchestra::workers_view(&[w], 0, &std::collections::HashMap::new(), &std::collections::HashMap::new());
    assert_eq!((rows[0].state, rows[0].note.as_ref()), (aui::transcript::WorkerState::Stopped, "without reporting"));

    // A writer that committed: its reply is its report and its check runs.
    let build = delegate(vc, serde_json::json!({"task": "Build the page", "provider": "codex", "criteria": ["the tests pass"]}));
    settle(vc);
    commit_in(status_of(&build).worktree.as_deref().expect("a worktree"), "page.html", "<p>hi</p>\n");
    tick(vc);
    tick(vc);
    let b = status_of(&build);
    assert_eq!(b.status, baaz_core::tasks::Status::Passed, "{:?}", b.verdict);
    assert_eq!(b.verdict.as_ref().unwrap()["check"], "`true` exits 0", "the check ran: {:?}", b.verdict);
    assert_eq!(prods(&sent), 3);

    // A reviewer whose turns failed never ran: the person is asked,
    // with the reason, where an empty reply read "Passed".
    let failed = delegate(vc, serde_json::json!({"task": "Review it again", "provider": "codex", "role": "reviewer", "criteria": ["it is sound"]}));
    settle(vc);
    let ended = crate::orchestra::Ended { reply: None, failed: Some("model `x` does not exist\nmore".into()) };
    let f = crate::orchestra::settle_unreported(status_of(&failed), ended, crate::orchestra::now());
    assert_eq!(f.status, baaz_core::tasks::Status::NeedsYou);
    assert_eq!(f.verdict.unwrap()["needs_you"], "the worker's turns failed: model `x` does not exist");
    let silent = crate::orchestra::settle_unreported(status_of(&failed), crate::orchestra::Ended::default(), crate::orchestra::now());
    assert!(crate::orchestra::stopped_without_reporting(&silent), "a reviewer that said nothing did not review");
    cleanup(&root, state);
}

/// As after a restart: `worker` is open nowhere, and nobody watches it.
pub(super) fn forget_worker(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, worker: &str) {
    vc.update(|_, cx| baaz.update(cx, |h, _| {
        h.registry.forget_where(|id| id == worker);
        h.registry.orchestra.workers.clear();
    }));
}

/// One stall tick at `at`, and what it started.
fn tick_at(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, at: i64) {
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.stall_tick(at, cx)));
    settle(vc);
}

/// Run `task`'s worker past a budget of one token, and past its time to
/// finish up.
fn overspend(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, task: &str, said: &str) {
    let worker = worker_of(baaz, vc, task);
    let runtime = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx).unwrap());
    super::goals::finish_turn(&runtime, vc, 1, said);
    settle(vc);
    let at = crate::orchestra::now();
    tick_at(baaz, vc, at);
    assert_eq!(status_of(task).status, baaz_core::tasks::Status::Running, "it may finish up first");
    // It says the same again, and does not report.
    super::goals::finish_turn(&runtime, vc, 2, said);
    settle(vc);
    tick_at(baaz, vc, at + baaz_core::tasks::GRACE_MS);
}

/// Plan 101 F8: a budget stop judges the commits it finds, puts no card up
/// for a check nobody agreed to, and is judged after a restart when Baaz
/// closed in between.
#[gpui::test]
fn a_budget_stop_judges_the_commits_it_finds(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = agreed_check(cx, "orchestra-budget-judged");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "budget": {"tokens": 1}, "criteria": ["the tests pass"]})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    commit_in(status_of(&id).worktree.as_deref().unwrap(), "x.md", "x\n");
    // The project's check is another one now, and nobody has said yes to it.
    crate::project_run::Declared::Check.agree(&root, "another").unwrap();
    overspend(&baaz, vc, &id, "half done");
    let verdict = status_of(&id).verdict.unwrap();
    assert_eq!(verdict["needs_you"], "spent 2400 of 1 tokens");
    assert_eq!((&verdict["judged"]["commits"], &verdict["judged"]["passed"]), (&serde_json::json!(1), &serde_json::json!(false)), "{verdict}");
    assert!(verdict["judged"]["cause"].as_str().unwrap_or_default().contains("not agreed"), "{verdict}");
    assert!(super::agent_limits::cards(&baaz, vc, &lead).is_empty(), "no card for work nobody reported");
    let wake = sent.lock().unwrap().iter().rev().find(|s| s.0.contains("your delegated tasks settled")).map(|s| s.0.clone()).expect("woken");
    assert!(wake.contains("stopped before it reported: spent 2400 of 1 tokens") && wake.contains("committed before that: 1"), "{wake}");
    let left = |id: &str| {
        let id = id.to_owned();
        crate::db::call(crate::db::path(), move |db| crate::db::tasks::pending(&db.conn).unwrap().into_iter().filter(|i| i.task_id == id && i.effect == baaz_core::tasks::Effect::Check).count()).unwrap()
    };
    assert_eq!(left(&id), 0, "its judgement is not owed any more");
    // Baaz closed between the stop and the judgement: the row has only the reason.
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    let mut row = status_of(&id);
    row.verdict = Some(serde_json::json!({"needs_you": "spent 1200 of 1 tokens"}));
    let saved = row.clone();
    crate::db::call(crate::db::path(), move |db| crate::db::tasks::save_with(&mut db.conn, &saved, Some(&baaz_core::tasks::Effect::Check)).unwrap()).unwrap();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.check_task(row, cx)));
    settle(vc);
    assert_eq!(status_of(&id).verdict.unwrap()["judged"]["passed"], true);
    assert_eq!(left(&id), 0);
    // A report checked after a restart stays owed until its verdict is saved:
    // here the check waits on the person.
    crate::project_run::Declared::Check.agree(&root, "another").unwrap();
    let mut row = status_of(&id);
    (row.status, row.verdict, row.report) = (baaz_core::tasks::Status::Reported, None, Some(serde_json::json!({"result": "x"})));
    crate::db::call(crate::db::path(), move |db| crate::db::tasks::save_with(&mut db.conn, &row, Some(&baaz_core::tasks::Effect::Check)).unwrap()).unwrap();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.reconcile_tasks_on_open(cx)));
    settle(vc);
    assert_eq!((super::agent_limits::cards(&baaz, vc, &lead).len(), left(&id)), (1, 1), "asked, and not judged yet");
    cleanup(&root, state);
}

/// Plan 101 F8: what a stopped writer left uncommitted is saved to a ref;
/// its folder and its branch stay exactly as it left them, and a writer
/// that left nothing names no ref.
#[gpui::test]
fn a_time_stop_preserves_uncommitted_files_in_a_ref(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-time-preserve");
    let mut verdicts = Vec::new();
    for dirty in [true, false] {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "[hold 1200000] x", "provider": "codex", "budget": {"minutes": 1}})));
        let id = out["result"]["task"].as_str().unwrap().to_owned();
        settle(vc);
        let folder = std::path::PathBuf::from(status_of(&id).worktree.unwrap());
        if dirty {
            std::fs::write(folder.join("new file.css"), "b {}\n").unwrap();
        }
        let before = super::checkpoints::git(&folder, &["status", "--porcelain"]);
        let at = status_of(&id).started_at.unwrap() + 60_000;
        tick_at(&baaz, vc, at);
        assert_eq!(status_of(&id).status, baaz_core::tasks::Status::Running, "it may finish up first");
        tick_at(&baaz, vc, at + baaz_core::tasks::GRACE_MS);
        assert_eq!(super::checkpoints::git(&folder, &["status", "--porcelain"]), before, "the folder is as it was");
        verdicts.push(status_of(&id).verdict.unwrap());
    }
    assert_eq!(verdicts[0]["preserved"]["files"], serde_json::json!(["new file.css"]), "{}", verdicts[0]);
    assert!(verdicts[1]["preserved"].is_null() && verdicts[1]["judged"]["commits"] == 0, "{}", verdicts[1]);
    cleanup(&root, state);
}

/// Plan 101 F8: a reviewer stopped by its budget is answered for by its
/// last reply, and one that said nothing has no report made up for it.
#[gpui::test]
fn a_stopped_reviewers_last_words_are_its_report(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-last-words");
    let mut reports = Vec::new();
    for said in ["Hold: the sheet is empty.", " "] {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Review", "role": "reviewer", "provider": "codex", "budget": {"tokens": 1}})));
        let id = out["result"]["task"].as_str().unwrap().to_owned();
        settle(vc);
        overspend(&baaz, vc, &id, said);
        let task = status_of(&id);
        assert_eq!(task.status, baaz_core::tasks::Status::NeedsYou);
        reports.push(task.report);
    }
    assert_eq!(reports[0], Some(serde_json::json!({"result": "Hold: the sheet is empty.", "criteria": [], "taken_from_reply": true})));
    assert_eq!(reports[1], None);
    // Neither is judged again after a restart; nor is a writer sent back to
    // work since Baaz stopped it, whose check was still owed.
    let checks = || crate::db::call(crate::db::path(), |db| crate::db::tasks::pending(&db.conn).unwrap().into_iter().filter(|i| i.effect == baaz_core::tasks::Effect::Check).count()).unwrap();
    assert_eq!(checks(), 0);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "[hold 1200000] x", "provider": "codex"})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let row = status_of(&id);
    assert_eq!(row.status, baaz_core::tasks::Status::Running);
    crate::db::call(crate::db::path(), move |db| crate::db::tasks::save_with(&mut db.conn, &row, Some(&baaz_core::tasks::Effect::Check)).unwrap()).unwrap();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.reconcile_tasks_on_open(cx)));
    settle(vc);
    assert_eq!((status_of(&id).status, status_of(&id).verdict, checks()), (baaz_core::tasks::Status::Running, None, 0), "its work is not judged half done");
    cleanup(&root, state);
}

/// Plan 101 F8: only the lead (or the person, from the worker's ⋯ menu)
/// marks work as merged, and only once it is; then it leaves the menu and
/// what waited on it starts.
#[gpui::test]
fn merged_outside_baaz_closes_only_merged_work(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-merged-outside");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "provider": "codex", "budget": {"tokens": 1}})));
    let id = out["result"]["task"].as_str().unwrap().to_owned();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "look", "role": "reviewer", "provider": "codex", "after": [id]})));
    let next = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    let offered = |vc: &mut gpui::VisualTestContext| baaz.read_with(vc, |this, _| this.registry.orchestra.worker_offers.get(&worker).is_some_and(|offer| offer.merged));
    assert!(!offered(vc), "not while it runs");
    let folder = status_of(&id).worktree.unwrap();
    commit_in(&folder, "x.md", "x\n");
    overspend(&baaz, vc, &id, "done");
    assert!(offered(vc));
    let foreign = reply(&pane_call(&baaz, vc, &worker, &root, "task_merged", serde_json::json!({"task": id})));
    assert!(error_text(&foreign).starts_with("[not_yours]"), "{foreign}");
    let early = reply(&pane_call(&baaz, vc, &lead, &root, "task_merged", serde_json::json!({"task": id})));
    assert!(error_text(&early).contains("x.md"), "{early}");
    assert_eq!(status_of(&next).status, baaz_core::tasks::Status::Waiting);
    let branch = super::checkpoints::git(std::path::Path::new(&folder), &["rev-parse", "--abbrev-ref", "HEAD"]);
    super::checkpoints::git(&root, &["merge", "-q", "--squash", &branch]);
    super::checkpoints::git(&root, &["commit", "-qm", "by hand"]);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_merged", serde_json::json!({"task": id})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::Landed);
    assert!(!std::path::Path::new(&folder).exists(), "its worktree is put away");
    assert_eq!(super::checkpoints::git(&root, &["branch", "--list", &branch]).trim(), branch, "its branch stays");
    assert!(!offered(vc));
    let chained = status_of(&next);
    assert_eq!(chained.status, baaz_core::tasks::Status::Running);
    assert!(chained.inputs.iter().any(|i| i.contains("in this project's branch now")), "{:?}", chained.inputs);
    cleanup(&root, state);
}

///  through the tool: two passed writers land into the lead's
/// folder one at a time (worktrees saved to refs first, branches deleted
/// after), a third that conflicts stops with its file named, and a task
/// that has not passed is refused.
#[gpui::test]
fn task_land_merges_passed_work_and_stops_at_a_conflict(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-land");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    super::checkpoints::git(&root, &["add", "-A"]);
    super::checkpoints::git(&root, &["commit", "-qm", "check"]);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let mut tasks = Vec::new();
    for (n, (file, text)) in [("b.txt", "b\n"), ("c.txt", "c\n"), ("a.txt", "theirs\n")].into_iter().enumerate() {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": format!("writer {n}"), "provider": "codex"})));
        let task = out["result"]["task"].as_str().unwrap().to_owned();
        settle(vc);
        let worker = worker_of(&baaz, vc, &task);
        commit_in(status_of(&task).worktree.as_deref().unwrap(), file, text);
        assert_eq!(reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})))["ok"], true);
        settle(vc);
        assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Passed);
        tasks.push(task);
    }
    // The lead's own branch moves on a.txt, so the third conflicts.
    std::fs::write(root.join("a.txt"), "mine\n").unwrap();
    super::checkpoints::git(&root, &["commit", "-qam", "mine"]);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": tasks})));
    let steps = out["result"]["steps"].as_array().unwrap().clone();
    assert_eq!(steps.len(), 3, "{out}");
    assert!(steps[0]["landed"].is_string() && steps[1]["landed"].is_string(), "{out}");
    assert_eq!(steps[2]["conflict"], serde_json::json!(["a.txt"]), "{out}");
    assert!(root.join("b.txt").exists() && root.join("c.txt").exists());
    assert_eq!(std::fs::read_to_string(root.join("a.txt")).unwrap(), "mine\n", "nothing was resolved");
    assert_eq!(status_of(&tasks[0]).status, baaz_core::tasks::Status::Landed);
    assert_eq!(status_of(&tasks[2]).status, baaz_core::tasks::Status::Passed);
    // A landed worktree with nothing uncommitted
    // leaves no preserved ref behind.
    assert!(steps[0]["saved_as"].is_null(), "a clean worktree is not saved to a ref: {out}");
    assert_eq!(super::checkpoints::git(&root, &["for-each-ref", "refs/baaz/preserved/"]), "", "no preserved ref is left");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [tasks[0]]})));
    assert!(error_text(&out).starts_with("[wrong_state]"), "{out}");
    cleanup(&root, state);
}

///  through the tool: a passed writer that changed a
/// file the person is editing stops with that file and the two choices to
/// put to the person; `skip_paths` naming another file is refused; naming
/// exactly that file lands the rest, leaves the person's file as it was and
/// lists what stayed on the branch.
#[gpui::test]
fn task_land_stops_on_the_persons_files_and_can_land_without_them(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-land-skip");
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    std::fs::write(root.join("style.css"), "base\n").unwrap();
    super::checkpoints::git(&root, &["add", "-A"]);
    super::checkpoints::git(&root, &["commit", "-qm", "check"]);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "notes", "provider": "codex"})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &task);
    let folder = status_of(&task).worktree.clone().unwrap();
    std::fs::write(std::path::Path::new(&folder).join("style.css"), "base\nnotes\n").unwrap();
    commit_in(&folder, "notes.txt", "notes\n");
    assert_eq!(reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})))["ok"], true);
    settle(vc);
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Passed, "{:?}", status_of(&task).verdict);
    // The person is editing style.css meanwhile.
    std::fs::write(root.join("style.css"), "base\nmy perf work\n").unwrap();
    let head = super::checkpoints::git(&root, &["rev-parse", "HEAD"]);

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    let step = &out["result"]["steps"][0];
    assert_eq!(step["overlapping"], serde_json::json!(["style.css"]), "{out}");
    assert!(step["next"].as_str().unwrap().contains("never copy, apply or merge"), "{out}");
    let choices = step["choices"].as_array().unwrap();
    assert_eq!(choices.len(), 2, "{out}");
    assert_eq!(choices[1]["then"]["skip_paths"], serde_json::json!(["style.css"]), "{out}");
    assert_eq!(super::checkpoints::git(&root, &["rev-parse", "HEAD"]), head, "nothing moved");

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task], "skip_paths": ["notes.txt"]})));
    assert!(out["result"]["steps"][0]["refused"].as_str().is_some_and(|why| why.contains("notes.txt")), "{out}");
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Passed);

    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task], "skip_paths": ["style.css"]})));
    let step = &out["result"]["steps"][0];
    assert_eq!(step["left_on_branch"], serde_json::json!(["style.css"]), "{out}");
    assert_eq!(std::fs::read_to_string(root.join("style.css")).unwrap(), "base\nmy perf work\n", "the person's file untouched");
    assert!(root.join("notes.txt").exists(), "the rest landed");
    assert_eq!(super::checkpoints::git(&root, &["show", "--name-only", "--format=", "HEAD"]), "notes.txt");
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Landed);
    cleanup(&root, state);
}

/// Gate 14's second example on the scripted provider: three sessions the
/// person started in their own worktrees, then "land them and push". The
/// lead watches them (session_watch), Baaz checks each, task_land merges
/// all three one at a time, and the lead's push (its own terminal, here
/// git) reaches a local bare remote.
#[gpui::test]
fn three_sessions_then_land_and_push(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-watch-land");
    let root = folder(&state.2, true);
    let bare = root.with_file_name(format!("{}-remote.git", root.file_name().unwrap().to_string_lossy()));
    let _ = std::fs::remove_dir_all(&bare);
    super::checkpoints::git(&root, &["init", "-q", "--bare", "-b", "main", &bare.to_string_lossy()]);
    super::checkpoints::git(&root, &["remote", "add", "origin", &bare.to_string_lossy()]);
    super::checkpoints::git(&root, &["push", "-q", "origin", "main"]);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    // Three sessions, each in a worktree of its own, each with a commit.
    let mut sessions = Vec::new();
    for n in 0..3 {
        let worktree = baaz_core::worktrees::create(&baaz_core::worktrees::CreateSpec {
            state_dir: &crate::store::support_dir(),
            project_root: &root,
            project_id: None,
            branch_prefix: "baaz/",
            name: Some(&format!("watch-{n}")), base: None,
        })
        .expect("a worktree");
        let folder = worktree.path.to_string_lossy().into_owned();
        commit_in(&folder, &format!("part-{n}.txt"), "done\n");
        let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
        let slot = opened.clone();
        vc.update(|window, cx| {
            baaz.update(cx, |h, cx| {
                h.open_worker(ProviderId::Codex, None, aui_protocol::PermissionMode::OnRequest, None, folder.clone(), move |_, id, _| *slot.borrow_mut() = Some(id), window, cx)
            })
        });
        vc.run_until_parked();
        sessions.push(opened.borrow_mut().take().expect("opened").expect("a session"));
    }
    // Full access: the check is not asked about (12.9).
    super::agent_limits::set_mode(&baaz, vc, &lead, aui_protocol::PermissionMode::AllowAll);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_watch", serde_json::json!({"sessions": sessions, "check": "true"})));
    let tasks: Vec<String> = out["result"]["watching"].as_array().unwrap().iter().map(|t| t["task"].as_str().unwrap().to_owned()).collect();
    assert_eq!(tasks.len(), 3, "{out}");
    settle(vc);
    for task in &tasks {
        assert_eq!(status_of(task).status, baaz_core::tasks::Status::Passed, "{:?}", status_of(task).verdict);
    }
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": tasks})));
    let steps = out["result"]["steps"].as_array().unwrap();
    assert!(steps.iter().all(|s| s["landed"].is_string()), "{out}");
    for n in 0..3 {
        assert!(root.join(format!("part-{n}.txt")).exists());
    }
    // The lead pushes from its own terminal (git here).
    super::checkpoints::git(&root, &["push", "-q", "origin", "main"]);
    let pushed = super::checkpoints::git(&bare, &["log", "--format=%s", "main"]);
    assert_eq!(pushed.lines().filter(|l| l.starts_with("Land baaz/watch-")).count(), 3, "{pushed}");
    let _ = std::fs::remove_dir_all(&bare);
    cleanup(&root, state);
}

/// Owner 2026-11-28 (twice): `session_new` opens a session that runs the
/// agent's prompt at once, nested under the session that opened it — no
/// task, nothing checks it — and the person stays put. With `draft` the
/// prompt instead waits in the composer, unsent.
#[gpui::test]
fn session_new_runs_the_prompt_nested_under_its_opener_or_drafts_it(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("session-new");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);

    let code = |out: serde_json::Value| error_text(&out);
    assert!(code(reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "  "})))).starts_with("[bad_argument]"));
    assert!(code(reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "x", "provider": "bogus"})))).starts_with("[bad_argument]"));

    let prompt = "Summarize this project in five bullets.";
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": prompt, "title": "Project summary"})));
    assert_eq!(out["ok"], true, "{out}");
    let new = out["result"]["session"].as_str().unwrap().to_owned();
    assert_ne!(new, lead, "a session of its own");
    vc.run_until_parked();
    let (active, is_worker, name, nested_under) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (
            h.active.clone().unwrap().read(cx).rt(cx).session_id.clone(),
            h.registry.orchestra.workers.contains_key(&new),
            h.session_list.read(cx).overrides.get(&new).and_then(|m| m.name.clone()),
            h.session_list.read(cx).worker_leads.get(&new).cloned(),
        )
    });
    assert_eq!(active, lead, "the person stays where they are");
    assert!(!is_worker, "no task: nothing checks it");
    assert_eq!(name.as_deref(), Some("Project summary"), "the title names its row");
    assert_eq!(nested_under.as_deref(), Some(lead.as_str()), "it nests under the session that opened it");
    let brief = sent.lock().unwrap().iter().map(|s| s.0.clone()).find(|s| s.contains("five bullets")).expect("the prompt was sent");
    // An agent wrote it, so it is that session's message, not the person's.
    let (origin, words) = baaz_core::origin::parse(&brief).expect("framed as the opener's");
    assert!(matches!(&origin, baaz_core::origin::Origin::Session { session: Some(from), .. } if *from == lead), "{origin:?}");
    assert_eq!(words, prompt);

    // A draft waits in the composer, unsent.
    let drafted = "Open google.com in the browser and tell me the page title.";
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": drafted, "draft": true})));
    assert_eq!(out["ok"], true, "{out}");
    let draft_id = out["result"]["session"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    assert!(!sent.lock().unwrap().iter().any(|s| s.0.contains("google.com")), "a draft is not sent: {:?}", sent.lock().unwrap());
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.resume(draft_id.clone(), window, cx)));
    vc.run_until_parked();
    let draft = vc.update(|_, cx| {
        let h = baaz.read(cx);
        let view = h.active.clone().unwrap();
        assert_eq!(view.read(cx).rt(cx).session_id, draft_id);
        view.read(cx).draft_text(cx)
    });
    assert_eq!(draft.trim(), drafted, "the prompt waits in the composer");
    assert!(!sent.lock().unwrap().iter().any(|s| s.0.contains("google.com")), "still unsent");
    cleanup(&root, state);
}

/// Owner 2026-11-28: an agent shelled out to `codex --help` for a minute
/// to find a model id. `agents_available` lists each provider's models
/// from what Baaz already read: Claude Code's aliases, and an open
/// session's catalog (here the lead's own Codex one, whose off-list
/// session model is not offered).
#[gpui::test]
fn agents_available_lists_models_an_agent_can_name(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("agents-models");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let provider = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).rt(cx).provider_kind());
    assert_eq!(provider, crate::providers::ProviderId::Codex, "the lead is a Codex session");
    vc.update(|_, cx| {
        let rt = baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone();
        rt.update(cx, |rt, cx| rt.step_fixture_models_unlisted(cx)).expect("fixture catalog");
    });
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "agents_available", serde_json::json!({})));
    let agents = out["result"]["agents"].as_array().unwrap().clone();
    let claude = agents.iter().find(|a| a["provider"] == "claude-code").expect("claude-code listed");
    assert!(claude["models"].as_array().is_some_and(|m| !m.is_empty()), "{claude}");
    let own = agents.iter().find(|a| a["provider"] == provider.as_str()).expect("the lead's provider listed");
    let ids: Vec<&str> = own["models"].as_array().map(|m| m.iter().filter_map(|r| r["id"].as_str()).collect()).unwrap_or_default();
    assert_eq!(ids, ["gpt-6.1-sol", "gpt-6.1-astra"], "the open session's catalog, without its off-list model: {own}");
    cleanup(&root, state);
}

/// Owner 2026-11-28: "open the terminal in the right pane" — the agent's
/// `pane_show view=terminal` opened the dock under the chat, because it
/// showed the terminal where it sat. It now seats it in the right pane.
#[gpui::test]
fn pane_show_terminal_puts_the_terminal_in_the_right_pane(cx: &mut gpui::TestAppContext) {
    use crate::layout::{LayoutGlobal as _, TerminalPlace};
    let state = hermetic_state("pane-show-terminal");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    vc.update(|_, cx| crate::layout::Layout::stage(cx, |l| {
        l.terminal_place = TerminalPlace::Bottom;
        l.terminal_open = false;
        l.right_open = false;
    }));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "pane_show", serde_json::json!({"view": "terminal"})));
    assert_eq!(out["ok"], true, "{out}");
    let (place, in_pane, dock) = vc.update(|_, cx| {
        let l = crate::layout::Layout::get(cx);
        (l.terminal_place, l.terminal_in_pane(), l.dock_open())
    });
    assert_eq!(place, TerminalPlace::Pane, "the terminal moved to the pane");
    assert!(in_pane, "the right pane shows it");
    assert!(!dock, "the dock under the chat stays closed");
    cleanup(&root, state);
}

///  a worker reports while its turn still runs. It is let go
/// when that turn has ended, not cut off, so its chat keeps its closing words
/// and no "Stopped".
#[gpui::test]
fn a_worker_that_reported_finishes_its_turn(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-report-mid-turn");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Price it for agencies", "provider": "codex", "criteria": ["a price"]})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &task);
    let rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx)).expect("the worker runs");
    assert!(vc.update(|_, cx| rt.read(cx).turn.busy()), "setup: its turn runs");
    let mut ended = status_of(&task);
    ended.status = baaz_core::tasks::Status::Passed;
    let saved = ended.clone();
    crate::orchestra::with_db(move |conn| crate::db::tasks::save(conn, &saved).unwrap());
    let live = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).registry.parked(&worker).is_some());
    for _ in 0..2 {
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.release_ended_workers(std::slice::from_ref(&ended), cx)));
        vc.executor().advance_clock(std::time::Duration::from_secs(3));
        settle(vc);
        assert!(live(vc), "its turn still runs");
    }
    super::goals::finish_turn(&rt, vc, 1, "Reported.");
    vc.executor().advance_clock(std::time::Duration::from_secs(3));
    settle(vc);
    assert!(!live(vc), "let go once the turn ended");
    cleanup(&root, state);
}

/// The Mac is kept awake while a worker is in a turn, not for as long
/// as a finished one is kept.
#[gpui::test]
fn a_waiting_worker_does_not_keep_the_mac_awake(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-keep-awake");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Price it for agencies", "provider": "codex", "criteria": ["a price"]})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &task);
    let rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx)).expect("the worker runs");
    let under_way = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.update(cx, |h, cx| h.work_under_way(cx)));
    assert!(under_way(vc), "its turn runs");
    super::goals::finish_turn(&rt, vc, 1, "Done.");
    settle(vc);
    vc.update(|_, cx| assert!(baaz.read(cx).registry.orchestra.workers.contains_key(&worker), "setup: it is kept"));
    assert!(!under_way(vc), "nothing is running");
    cleanup(&root, state);
}

/// The Workers block's ↗ on a finished worker — its
/// runtime released — reopens it from its record and opens it beside the
/// lead, instead of logging "not live" and doing nothing; the lead stays
/// the open session.
#[gpui::test]
fn open_beside_opens_a_finished_worker_too(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-beside-finished");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Build habit packs", "provider": "codex", "criteria": ["the tests pass"]})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &task);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_stop", serde_json::json!({"task": task})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Stopped);
    // Released, as the lead's wake releases an ended worker (5.5, 1.8).
    let ended = status_of(&task);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.release_ended_workers(std::slice::from_ref(&ended), cx)));
    settle(vc);
    let live = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).registry.parked(&worker).is_some());
    assert!(!live(vc), "setup: the finished worker's runtime was released");
    let row = vc.update(|_, cx| baaz.read(cx).active.as_ref().unwrap().read(cx).rt(cx).delegation.workers.first().cloned()).expect("the Workers block");
    assert_eq!(row.id.as_ref(), worker, "the row names the worker");

    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_worker_beside(&worker, cx)));
    settle(vc);
    // Two
    // composers on screen, and only the one that opened a menu has it.
    vc.update(|_, cx| {
        let h = baaz.read(cx);
        let (lead_view, worker_view) = (h.active.clone().expect("the lead"), h.right_pane.read(cx).worker.clone().expect("beside").0);
        for kind in [crate::overlays::MenuKind::Model, crate::overlays::MenuKind::Effort, crate::overlays::MenuKind::Mode] {
            worker_view.update(cx, |v, cx| v.toggle_picker(kind, cx));
            assert_eq!(worker_view.read(cx).own_menu(cx).map(|m| m.kind), Some(kind));
            assert!(lead_view.read(cx).own_menu(cx).is_none(), "the lead's composer does not draw it");
            lead_view.update(cx, |v, cx| v.toggle_picker(kind, cx));
            assert!(worker_view.read(cx).own_menu(cx).is_none(), "its own chip opens its own menu");
            assert_eq!(lead_view.read(cx).own_menu(cx).map(|m| m.kind), Some(kind));
            lead_view.update(cx, |v, cx| v.toggle_picker(kind, cx));
            assert!(lead_view.read(cx).own_menu(cx).is_none());
        }
    });
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        let beside = harness.right_pane.read(cx).worker.as_ref().map(|(view, title)| (view.read(cx).rt(cx).session_id.clone(), title.clone()));
        assert_eq!(beside, Some((worker.clone(), "Build habit packs".to_owned())), "the finished worker opens beside the lead");
        assert_eq!(harness.active.as_ref().unwrap().read(cx).rt(cx).session_id, lead, "the person stays on the lead");
    });
    assert!(live(vc), "its view is live again while it shows");
    // The worker covers the screen it opened on. That screen's toggle
    // is not lit, and shows the screen instead of closing the pane.
    vc.update(|_, cx| {
        let kind = crate::layout::right_kind(crate::layout::Layout::get(cx));
        baaz.update(cx, |h, cx| h.pane_toggle_click(kind, cx));
    });
    settle(vc);
    vc.update(|_, cx| {
        assert!(crate::layout::Layout::get(cx).right_open, "the pane stays open");
        assert!(baaz.read(cx).right_pane.read(cx).worker.is_none(), "on the screen itself");
    });
    cleanup(&root, state);
}

/// `session_list` names sessions as the sidebar does —
/// a rename made by the person shows on the very next call — with the
/// provider, the state and whether each is open; the caller is marked.
#[gpui::test]
fn session_list_names_sessions_as_the_sidebar_does_and_a_rename_shows_next_call(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("session-list");
    let root = folder(&state.2, true);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Deploy the tally app", "title": "tally-f1", "provider": "codex"})));
    let other = out["result"]["session"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    let row_of = |vc: &mut gpui::VisualTestContext, id: &str| -> serde_json::Value {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_list", serde_json::json!({"scope": "all"})));
        assert_eq!(out["ok"], true, "{out}");
        out["result"]["sessions"].as_array().unwrap().iter().find(|row| row["session"] == id).cloned().unwrap_or_else(|| panic!("{id} listed: {out}"))
    };
    let row = row_of(vc, &other);
    assert_eq!((row["title"].as_str(), row["provider"].as_str(), row["open"].as_bool()), (Some("tally-f1"), Some("codex"), Some(true)), "{row}");
    assert!(row["state"].is_string() && row["running"].is_boolean(), "{row}");
    assert_eq!(row_of(vc, &lead)["you"], true, "the caller is marked");

    // The person renames it in the sidebar: the next call reads the new name.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_override(&other, |meta| meta.name = Some("deploy".into()), cx)));
    vc.run_until_parked();
    assert_eq!(row_of(vc, &other)["title"], "deploy", "a rename shows on the next call");

    // Archived sessions are not offered.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_override(&other, |meta| meta.archived = true, cx)));
    vc.run_until_parked();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_list", serde_json::json!({"scope": "all"})));
    assert!(!out["result"]["sessions"].as_array().unwrap().iter().any(|row| row["session"] == other), "archived is left out: {out}");
    cleanup(&root, state);
}

/// A message from another session marks the receiving
/// row ("Message from <session> · first line") until the person reads it or
/// the session leaves the list; an identical repeat while the first still
/// waits is refused, and a settled turn lets it through again.
#[gpui::test]
fn a_message_between_sessions_marks_the_receivers_row_and_repeats_are_throttled(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("session-message");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Deploy the tally app", "title": "deploy"})));
    let deploy = out["result"]["session"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_override(&lead, |meta| meta.name = Some("tally-f1".into()), cx)));
    vc.run_until_parked();
    let mark_of = |vc: &mut gpui::VisualTestContext, id: &str| vc.update(|_, cx| baaz.read(cx).session_list.read(cx).message_marks.get(id).cloned());

    let send = |vc: &mut gpui::VisualTestContext, text: &str| reply(&pane_call(&baaz, vc, &lead, &root, "session_send", serde_json::json!({"session": deploy, "text": text})));
    let out = send(vc, "Committed afdd16e; go ahead and deploy.\nIt is local only.");
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    assert_eq!(mark_of(vc, &deploy).as_deref(), Some("Message from tally-f1 · Committed afdd16e; go ahead and deploy."), "the receiving row is marked");
    assert!(sent.lock().unwrap().iter().any(|s| s.0.starts_with("From session \"tally-f1\"")), "delivered framed as another session's");
    // The row draws it as its context line, ahead of the byline.
    let line = vc.update(|_, cx| {
        let h = baaz.read(cx);
        let list = h.session_list.read(cx);
        let mut row = list.sessions.iter().find(|r| r.id == deploy).cloned().expect("a row");
        row.message = list.message_marks.get(&deploy).cloned();
        let now = baaz_core::clock::now_local();
        let card = crate::sidebar::SessionRow::detail_data(&row, now).ask.map(|s| s.to_string());
        (crate::sidebar::SessionRow::summary(&row, now).attention.map(|s| s.to_string()), card)
    });
    assert_eq!(line.0.as_deref(), Some("Message from tally-f1 · Committed afdd16e; go ahead and deploy."), "the row's line");
    assert_eq!(line.1, line.0, "and its hover card");

    // The same words again, while the first waits: refused, not sent.
    let before = sent.lock().unwrap().len();
    let out = send(vc, "Committed afdd16e; go ahead and deploy.\nIt is local only.");
    assert!(error_text(&out).starts_with("[wrong_state]"), "{out}");
    assert_eq!(sent.lock().unwrap().len(), before, "nothing sent");
    // Its turn settles: the same words may come again.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_turn_settled(&deploy, cx)));
    assert_eq!(send(vc, "Committed afdd16e; go ahead and deploy.\nIt is local only.")["ok"], true);

    // The person reads it: the mark goes.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.mark_read(&deploy, cx)));
    assert_eq!(mark_of(vc, &deploy), None, "read");
    // Archived: mark and waiting messages go with it.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_turn_settled(&deploy, cx)));
    assert_eq!(send(vc, "One more thing.")["ok"], true);
    vc.run_until_parked();
    assert!(mark_of(vc, &deploy).is_some());
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.archive_session(deploy.clone(), Some(window), cx)));
    vc.run_until_parked();
    let (mark, waiting) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (h.session_list.read(cx).message_marks.get(&deploy).cloned(), h.registry.orchestra.inbox.waiting(&deploy))
    });
    assert_eq!((mark, waiting), (None, 0), "archive clears the mark and the queue");
    cleanup(&root, state);
}

/// "tell me when X finishes" on any provider —
/// session_watch with notify sends the watcher one notice from Baaz when the
/// watched session's turn settles (and wakes it), nothing to the watched
/// session, whose row says who asked; a closed session tells its watchers
/// too, and a watcher that leaves the list is dropped.
#[gpui::test]
fn session_watch_with_notify_tells_the_watcher_once_when_the_session_finishes(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("session-watch-notify");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Write the README", "title": "readme", "provider": "codex"})));
    let watched = out["result"]["session"].as_str().unwrap().to_owned();
    vc.run_until_parked();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.set_override(&lead, |meta| meta.name = Some("tally-f1".into()), cx)));
    vc.run_until_parked();

    let watch = |vc: &mut gpui::VisualTestContext, who: &str, sessions: serde_json::Value| reply(&pane_call(&baaz, vc, who, &root, "session_watch", serde_json::json!({"sessions": sessions, "notify": true})));
    assert!(error_text(&watch(vc, &lead, serde_json::json!([lead.clone()]))).starts_with("[bad_argument]"), "not itself");
    assert!(error_text(&watch(vc, &lead, serde_json::json!(["s-nowhere"]))).starts_with("[not_found]"));
    let before = sent.lock().unwrap().len();
    let out = watch(vc, &lead, serde_json::json!([watched.clone()]));
    assert_eq!(out["ok"], true, "{out}");
    assert_eq!(out["result"]["watching"][0]["title"], "readme", "{out}");
    vc.run_until_parked();
    assert_eq!(sent.lock().unwrap().len(), before, "nothing is sent to the watched session");
    let (mark, is_task) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        (h.session_list.read(cx).message_marks.get(&watched).cloned(), h.registry.orchestra.workers.contains_key(&watched))
    });
    assert_eq!(mark.as_deref(), Some("tally-f1 asked to be told when this finishes"), "the watched row says who asked");
    assert!(!is_task, "a notice watch makes no task");

    let notices = || sent.lock().unwrap().iter().filter(|s| s.0.starts_with("From Baaz (not the user): readme ")).map(|s| s.0.clone()).collect::<Vec<_>>();
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_turn_settled(&watched, cx)));
    vc.run_until_parked();
    let told = notices();
    assert_eq!(told.len(), 1, "one notice: {told:?}");
    assert!(told[0].contains("readme finished · ") && told[0].contains(&format!("session {watched}")), "{}", told[0]);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.session_turn_settled(&watched, cx)));
    vc.run_until_parked();
    assert_eq!(notices().len(), 1, "once, not on every turn");

    // Closed: the watcher is told so.
    assert_eq!(watch(vc, &lead, serde_json::json!([watched.clone()]))["ok"], true);
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.archive_session(watched.clone(), Some(window), cx)));
    vc.run_until_parked();
    assert!(notices().iter().any(|n| n.contains("readme was closed")), "{:?}", notices());
    let left = vc.update(|_, cx| baaz.read(cx).registry.orchestra.watches.watchers(&watched, crate::orchestra::now()));
    assert!(left.is_empty(), "archive clears the watch");
    cleanup(&root, state);
}

/// A delegate whose brief is a file the lead wrote
/// sends the worker the file's words — quotes and backslashes intact — and
/// task_send takes one too; one outside the folder or /tmp is refused.
#[gpui::test]
fn a_delegate_takes_its_brief_from_a_file(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("brief-file");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let brief = "Add a \"Duplicate\" button to Settings.\nKeep C:\\paths and \\n as written.";
    std::fs::write(root.join("brief.md"), brief).unwrap();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"brief_file": "brief.md", "provider": "codex", "role": "helper", "title": "Duplicate"})));
    assert_eq!(out["ok"], true, "{out}");
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    assert!(sent.lock().unwrap().iter().any(|s| s.0.contains(brief)), "the worker got the file's words: {:?}", sent.lock().unwrap());
    std::fs::write(root.join("steer.md"), "Also \"keep\" the order.").unwrap();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": task, "brief_file": "steer.md"})));
    assert_eq!(out["ok"], true, "{out}");
    vc.run_until_parked();
    assert!(sent.lock().unwrap().iter().any(|s| s.0.starts_with("From your lead") && s.0.ends_with("Also \"keep\" the order.")));
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"brief_file": "/etc/hosts", "provider": "codex"})));
    assert!(error_text(&out).starts_with("[bad_argument]"), "{out}");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"provider": "codex"})));
    assert!(error_text(&out).starts_with("[bad_argument]"), "neither task nor brief_file: {out}");
    cleanup(&root, state);
}

/// A long delegated-work summary stays inside the
/// transcript column — the block over the composer stops at its share of the
/// window and scrolls, instead of growing up over the session header.
#[gpui::test]
fn a_long_delegated_summary_never_reaches_the_session_header(cx: &mut gpui::TestAppContext) {
    use aui::transcript::{CriteriaTask, CriterionLine, CriterionState, WorkerRow, WorkerState};
    let state = hermetic_state("orchestra-tall-summary");
    let root = folder(&state.2, true);
    let (baaz, vc, _lead) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    let line = |n: usize| CriterionLine { text: format!("Criterion {n}").into(), state: CriterionState::Met, by: "the check".into() };
    vc.update(|_, cx| {
        let runtime = baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone();
        runtime.update(cx, |rt, cx| {
            let row = WorkerRow { id: "w".into(), title: "Audit Tally".into(), provider: "Codex".into(), state: WorkerState::Passed, note: "".into(), elapsed: "4m".into(), tasks: Vec::new() };
            rt.set_workers(vec![row], vec![CriteriaTask { title: "Audit Tally".into(), provider: "Codex".into(), lines: (0..60).map(line).collect(), screens: None }], cx);
        })
    });
    vc.run_until_parked();
    let foot = vc.debug_bounds("workers-foot").expect("the block draws");
    let band = vc.debug_bounds("composer-band").expect("the band draws");
    assert!(f32::from(foot.size.height) <= 800.0 * 0.4 + 1.0, "{foot:?}");
    assert!(f32::from(foot.size.height) > 200.0, "it uses its share: {foot:?}");
    assert!(band.top() <= foot.top() && f32::from(band.top()) > 100.0, "the header is clear of it: {band:?}");
    assert!(band.bottom() >= foot.bottom(), "the composer stands under it: {band:?} {foot:?}");
    // The next message folds it to the block's one line.
    vc.update(|_, cx| {
        let runtime = baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone();
        runtime.update(cx, |rt, cx| rt.submit_or_steer("what next?".to_owned(), cx));
    });
    vc.run_until_parked();
    let folded = vc.debug_bounds("workers-foot").expect("its line stays");
    assert!(f32::from(folded.size.height) < 60.0, "{folded:?}");
    cleanup(&root, state);
}

/// Owner 20 Dec 2026: the delegated work's summary folds to its header line
/// on a click there, keeps its count of criteria met, and opens again.
#[gpui::test]
fn the_delegated_summary_folds_and_opens_from_its_header(cx: &mut gpui::TestAppContext) {
    use aui::transcript::{CriteriaTask, CriterionLine, CriterionState, WorkerRow, WorkerState};
    let state = hermetic_state("orchestra-fold-summary");
    let root = folder(&state.2, true);
    let (baaz, vc, _lead) = session_with(cx, &root, scripted_factory());
    vc.simulate_resize(gpui::size(gpui::px(1200.0), gpui::px(800.0)));
    // The fold's motion runs on the wall clock: reduced motion lands it at once.
    vc.update(|_, cx| cx.set_reduce_motion(true));
    let line = |n: usize| CriterionLine { text: format!("Criterion {n}").into(), state: CriterionState::Met, by: "the check".into() };
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    vc.update(|_, cx| {
        runtime.update(cx, |rt, cx| {
            let row = WorkerRow { id: "w".into(), title: "Audit Tally".into(), provider: "Codex".into(), state: WorkerState::Passed, note: "".into(), elapsed: "4m".into(), tasks: Vec::new() };
            rt.set_workers(vec![row], vec![CriteriaTask { title: "Audit Tally".into(), provider: "Codex".into(), lines: (0..4).map(line).collect(), screens: None }], cx);
        })
    });
    vc.run_until_parked();
    let open = vc.debug_bounds("workers-foot").expect("the block draws");
    assert!(vc.debug_bounds("criteria-line").is_some(), "open, the criteria show");
    let header = vc.debug_bounds("criteria-headline").expect("the headline draws").center();
    vc.simulate_click(header, gpui::Modifiers::none());
    vc.run_until_parked();
    assert!(vc.update(|_, cx| runtime.read(cx).delegation.summary_folded), "the click folds it");
    assert!(vc.debug_bounds("criteria-line").is_none(), "folded, the criteria are gone");
    assert!(vc.debug_bounds("criteria-headline").is_some(), "the headline stays on its line");
    let folded = vc.debug_bounds("workers-foot").expect("the block draws");
    assert!(folded.size.height < open.size.height, "{folded:?} {open:?}");
    let header = vc.debug_bounds("criteria-headline").expect("the headline draws").center();
    vc.simulate_click(header, gpui::Modifiers::none());
    vc.run_until_parked();
    assert!(!vc.update(|_, cx| runtime.read(cx).delegation.summary_folded), "a second click opens it");
    cleanup(&root, state);
}

/// Work whose check could not pass here waits on the person, and
/// comes in on their yes to Baaz's card — also in Full access — never on the
/// agent's word.
#[gpui::test]
fn work_that_did_not_pass_lands_when_the_person_says_so(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-land-unproven");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    super::agent_limits::set_mode(&baaz, vc, &lead, aui_protocol::PermissionMode::AllowAll);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "notes", "title": "Write the notes", "provider": "codex", "check": "echo no such tool; false"})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &task);
    commit_in(status_of(&task).worktree.as_deref().unwrap(), "notes.txt", "notes\n");
    for _ in 0..2 {
        reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})));
        settle(vc);
    }
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::NeedsYou, "{:?}", status_of(&task).verdict);

    // Plan 101 F3: the call answers at once that it waits on the person,
    // and the lead hears how the land went once they answer.
    let land = |vc: &mut gpui::VisualTestContext, choice: &str| -> String {
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
        assert!(out["result"]["waiting_for_you"].as_str().unwrap_or_default().contains("Write the notes"), "{out}");
        settle(vc);
        end_turn(&baaz, vc, &lead);
        let asked = super::agent_limits::cards(&baaz, vc, &lead);
        assert!(asked.len() == 1, "it waits on the card, past the turn that asked: {asked:?}");
        let before = sent.lock().unwrap().len();
        super::agent_limits::answer(&baaz, vc, &lead, choice);
        settle(vc);
        let told: Vec<String> = sent.lock().unwrap()[before..].iter().map(|s| s.0.clone()).filter(|t| t.contains("The land that waited for the person")).collect();
        assert_eq!(told.len(), 1, "the lead is told once: {told:#?}");
        told[0].clone()
    };
    let out = land(vc, "deny");
    assert!(out.contains("nothing was landed"), "{out}");
    assert!(!root.join("notes.txt").exists());
    // The project's own check fails too: the yes covers it.
    std::fs::write(root.join("package.json"), r#"{"scripts":{"test":"exit 1"}}"#).unwrap();
    assert!(matches!(baaz_core::checks::detect(&root), baaz_core::checks::Check::Command(_)), "{:?}", baaz_core::checks::detect(&root));
    let out = land(vc, "once");
    assert!(out.contains("\"landed\"") && out.contains("\"note\""), "{out}");
    assert!(root.join("notes.txt").exists());
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Landed);
    // The lead's Workers block says so too.
    settle(vc);
    let states = baaz.read_with(vc, |this, cx| this.registry.find_runtime(this.active.as_ref(), &lead, cx).unwrap().read(cx).delegation.workers.iter().map(|w| w.state).collect::<Vec<_>>());
    assert_eq!(states, [aui::transcript::WorkerState::Landed]);
    cleanup(&root, state);
}

/// The state, the project's root, the window, the lead and what was sent.
type Agreed<'a> = ((std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, std::path::PathBuf), std::path::PathBuf, gpui::Entity<Harness>, &'a mut gpui::VisualTestContext, String, super::undo::Sent);

/// A project whose check (`true`) is agreed, so work passes it;
/// [`change_check`] then makes a land ask the person first.
fn agreed_check<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> Agreed<'a> {
    let state = hermetic_state(name);
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    super::checkpoints::git(&root, &["add", "-A"]);
    super::checkpoints::git(&root, &["commit", "-qm", "a check"]);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    (state, root, baaz, vc, lead, sent)
}

/// The project's check changes after it was agreed: the next land asks.
fn change_check(root: &std::path::Path) {
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true && true\"\n").unwrap();
    super::checkpoints::git(root, &["commit", "-qam", "a new check"]);
}

fn passed_task(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, lead: &str, root: &std::path::Path, file: &str) -> String {
    let out = reply(&pane_call(baaz, vc, lead, root, "delegate", serde_json::json!({"task": format!("Write {file}"), "title": format!("Write {file}"), "provider": "codex"})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    commit_in(status_of(&task).worktree.as_deref().unwrap(), file, "work\n");
    let worker = worker_of(baaz, vc, &task);
    let out = reply(&pane_call(baaz, vc, &worker, root, "report", serde_json::json!({"result": "done"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Passed, "{:?}", status_of(&task).verdict);
    task
}

/// Plan 101 F1: a second `task_land` of a task whose land is under way
/// starts nothing, and says so.
#[gpui::test]
fn a_second_task_land_for_a_landing_task_says_so(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-land-twice");
    let task = passed_task(&baaz, vc, &lead, &root, "a.md");
    change_check(&root);
    let first = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    assert!(first["result"]["waiting_for_you"].is_string(), "{first}");
    let second = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    assert!(second["result"]["already_landing"].as_str().unwrap_or_default().contains("waiting for the person"), "{second}");
    settle(vc);
    assert_eq!(super::agent_limits::cards(&baaz, vc, &lead).len(), 1, "one card");
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Landed);
    assert_eq!(super::checkpoints::git(&root, &["log", "--format=%s", "--", "a.md"]).lines().count(), 1, "landed once");
    assert_eq!(super::checkpoints::git(&root, &["status", "--porcelain"]), "");
    // Once it has landed, the land is no longer under way.
    let again = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    assert!(again["result"]["already_landing"].is_null(), "{again}");
    cleanup(&root, state);
}

/// Plan 101 F3: while the project's check waits on the person, `task_land`
/// answers at once with what they must do, and `task_status` shows it.
#[gpui::test]
fn task_land_answers_waiting_for_you_while_the_check_card_is_open(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-land-waits");
    let task = passed_task(&baaz, vc, &lead, &root, "a.md");
    change_check(&root);
    let waiting = pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]}));
    let until = std::time::Instant::now() + std::time::Duration::from_secs(3);
    let out = loop {
        vc.run_until_parked();
        if let Ok(text) = waiting.try_recv() {
            break serde_json::from_str::<serde_json::Value>(&text).unwrap();
        }
        assert!(std::time::Instant::now() < until, "task_land answers within seconds");
        std::thread::sleep(std::time::Duration::from_millis(25));
    };
    assert!(out["result"]["waiting_for_you"].as_str().unwrap_or_default().contains("`true && true`"), "names the check: {out}");
    let status = reply(&pane_call(&baaz, vc, &lead, &root, "task_status", serde_json::json!({"task": task})));
    assert!(status["result"]["tasks"][0]["landing"].as_str().unwrap_or_default().contains("waiting for the person"), "{status}");
    assert!(!root.join("a.md").exists(), "nothing landed yet");
    cleanup(&root, state);
}

/// Plan 101 F3: two lands that both need the project's check agreed show
/// one card, and one answer lets both through.
#[gpui::test]
fn two_lands_needing_one_check_show_one_card(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-land-one-card");
    let a = passed_task(&baaz, vc, &lead, &root, "a.md");
    let b = passed_task(&baaz, vc, &lead, &root, "b.md");
    change_check(&root);
    reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [a]})));
    reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [b]})));
    settle(vc);
    assert_eq!(super::agent_limits::cards(&baaz, vc, &lead).len(), 1, "one card for one check");
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    assert!(super::agent_limits::cards(&baaz, vc, &lead).is_empty(), "no second card");
    assert_eq!(status_of(&a).status, baaz_core::tasks::Status::Landed);
    assert_eq!(status_of(&b).status, baaz_core::tasks::Status::Landed);
    assert!(root.join("a.md").exists() && root.join("b.md").exists());
    assert_eq!(super::checkpoints::git(&root, &["status", "--porcelain"]), "");
    cleanup(&root, state);
}

/// Plan 101 F3 (independent check, 24 Dec): the person says no to work that
/// did not pass while the project's changed check is also waiting. The land
/// ends there; the check's card still stands, and once answered it clears,
/// so the next land and the next check are asked and go on.
#[gpui::test]
fn a_declined_land_leaves_the_check_card_to_be_answered(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-land-declined");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "notes", "title": "Write the notes", "provider": "codex", "scope": ["docs/"]})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    // Out of its scope, so it does not pass.
    commit_in(status_of(&task).worktree.as_deref().unwrap(), "notes.txt", "notes\n");
    let worker = worker_of(&baaz, vc, &task);
    for _ in 0..2 {
        reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})));
        settle(vc);
    }
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::NeedsYou, "{:?}", status_of(&task).verdict);
    change_check(&root);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    assert!(out["result"]["waiting_for_you"].is_string(), "{out}");
    settle(vc);
    // Two cards: the not-passed work, and the changed check. No to the work.
    let cards = super::agent_limits::cards(&baaz, vc, &lead);
    assert_eq!(cards.len(), 2, "{cards:?}");
    let work = cards.iter().find(|c| c.1.starts_with("Bring in “Write the notes”")).unwrap_or_else(|| panic!("the work's card: {cards:?}")).0.clone();
    let rt = baaz.read_with(vc, |this, cx| this.registry.find_runtime(this.active.as_ref(), &lead, cx).unwrap());
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.decide(work, "deny".into(), None, cx)));
    settle(vc);
    assert!(!root.join("notes.txt").exists());
    // The check's card still stands; a yes to it is heard and clears it.
    let left = super::agent_limits::cards(&baaz, vc, &lead);
    assert!(left.len() == 1 && left[0].1.starts_with("Run this project's check"), "the check's card stands: {left:?}");
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    let asks = baaz.read_with(vc, |this, _| this.registry.orchestra.check_asks.len());
    assert_eq!(asks, 0, "no ask is left waiting on a card");
    // The land is no longer under way, and a new one is asked about again.
    let again = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    assert!(again["result"]["already_landing"].is_null() && again["result"]["waiting_for_you"].is_string(), "{again}");
    cleanup(&root, state);
}

/// Plan 101 F3: when the person agrees, Baaz lands and tells the lead how
/// it went, without the lead calling again.
#[gpui::test]
fn the_lead_is_woken_when_the_person_agrees(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = agreed_check(cx, "orchestra-land-told");
    let task = passed_task(&baaz, vc, &lead, &root, "a.md");
    change_check(&root);
    reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    settle(vc);
    // The lead ends its turn, as it is told to: the card still stands.
    end_turn(&baaz, vc, &lead);
    assert_eq!(super::agent_limits::cards(&baaz, vc, &lead).len(), 1, "the card outlives the turn that asked");
    let before = sent.lock().unwrap().len();
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    let told: Vec<String> = sent.lock().unwrap()[before..].iter().map(|s| s.0.clone()).filter(|t| t.contains("The land that waited for the person")).collect();
    assert_eq!(told.len(), 1, "{told:#?}");
    assert!(told[0].contains(&task) && told[0].contains("\"landed\""), "{}", told[0]);
    assert!(root.join("a.md").exists());
    cleanup(&root, state);
}

/// `lead` ends the turn it is in.
pub(super) fn end_turn(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, lead: &str) {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(9_000);
    let rt = baaz.read_with(vc, |this, cx| this.registry.find_runtime(this.active.as_ref(), lead, cx).unwrap());
    super::goals::finish_turn(&rt, vc, NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed), "Waiting for you.");
    settle(vc);
}

/// A task that came back out of its scope, so the person decides on it.
fn unproven_task(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, lead: &str, root: &std::path::Path) -> String {
    let out = reply(&pane_call(baaz, vc, lead, root, "delegate", serde_json::json!({"task": "notes", "title": "Write the notes", "provider": "codex", "scope": ["docs/"]})));
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    commit_in(status_of(&task).worktree.as_deref().unwrap(), "notes.txt", "notes\n");
    let worker = worker_of(baaz, vc, &task);
    for _ in 0..2 {
        reply(&pane_call(baaz, vc, &worker, root, "report", serde_json::json!({"result": "done"})));
        settle(vc);
    }
    assert_eq!(status_of(&task).status, baaz_core::tasks::Status::NeedsYou, "{:?}", status_of(&task).verdict);
    task
}

/// Plan 101 F3 (second check, 24 Dec): a yes to unproven work covers it as
/// it stood. One stopped, or changed, while the check's card was still up
/// does not land.
#[gpui::test]
fn a_yes_lands_only_the_work_it_was_said_to(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = agreed_check(cx, "orchestra-land-stale-yes");
    let press = |vc: &mut gpui::VisualTestContext, starts: &str| {
        let cards = super::agent_limits::cards(&baaz, vc, &lead);
        let card = cards.iter().find(|c| c.1.starts_with(starts)).unwrap_or_else(|| panic!("{starts}: {cards:?}")).0.clone();
        let rt = baaz.read_with(vc, |this, cx| this.registry.find_runtime(this.active.as_ref(), &lead, cx).unwrap());
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.decide(card, "once".into(), None, cx)));
        settle(vc);
    };
    let told = |sent: &super::undo::Sent| sent.lock().unwrap().iter().map(|s| s.0.clone()).filter(|t| t.contains("The land that waited for the person")).collect::<Vec<_>>();
    for (n, stop) in [(1, true), (2, false)] {
        let task = unproven_task(&baaz, vc, &lead, &root);
        std::fs::write(root.join(".baaz/project.toml"), format!("check = \"true || {n}\"\n")).unwrap();
        super::checkpoints::git(&root, &["commit", "-qam", "a new check"]);
        reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
        settle(vc);
        press(vc, "Bring in “Write the notes”");
        if stop {
            crate::db::call(crate::db::path(), {
                let task = task.clone();
                move |db| {
                    let mut row = crate::db::tasks::load(&db.conn, &task).unwrap().unwrap();
                    row.status = baaz_core::tasks::Status::Stopped;
                    crate::db::tasks::save_with(&mut db.conn, &row, None).unwrap();
                }
            });
        } else {
            commit_in(status_of(&task).worktree.as_deref().unwrap(), "more.txt", "later\n");
        }
        press(vc, "Run this project's check");
        let told = told(&sent);
        assert_eq!(told.len(), n, "{told:#?}");
        assert!(told[n - 1].contains(if stop { "is stopped" } else { "it changed after the person said yes" }), "{}", told[n - 1]);
        assert!(!root.join("notes.txt").exists() && status_of(&task).status != baaz_core::tasks::Status::Landed);
    }
    cleanup(&root, state);
}

/// Plan 101 F3 (second check, 24 Dec): two delegates that need one setup
/// agreed put up one card, which outlives the lead's turn; one yes starts
/// both workers. `task_status` stops saying `waiting_for_you` with it.
#[gpui::test]
fn two_delegates_needing_one_setup_show_one_card(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-setup-one-card");
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\nsetup = \"touch set-up\"\n").unwrap();
    super::checkpoints::git(&root, &["commit", "-qam", "setup"]);
    let tasks: Vec<String> = ["a", "b"]
        .iter()
        .map(|name| {
            let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": name, "provider": "codex"})));
            assert!(out["result"]["waiting_for_you"].as_str().unwrap_or_default().contains("setup"), "{out}");
            out["result"]["task"].as_str().unwrap().to_owned()
        })
        .collect();
    settle(vc);
    end_turn(&baaz, vc, &lead);
    assert_eq!(super::agent_limits::cards(&baaz, vc, &lead).len(), 1, "one card for one setup, past the turn");
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    assert!(super::agent_limits::cards(&baaz, vc, &lead).is_empty());
    for task in &tasks {
        let row = status_of(task);
        assert_eq!(row.status, baaz_core::tasks::Status::Running, "{row:?}");
        assert!(std::path::Path::new(row.worktree.as_deref().unwrap()).join("set-up").exists(), "its setup ran");
        assert_eq!(row.setup_problem, None);
        let status = reply(&pane_call(&baaz, vc, &lead, &root, "task_status", serde_json::json!({"task": task})));
        assert!(status["result"]["tasks"][0]["waiting_for_you"].is_null(), "{status}");
    }
    cleanup(&root, state);
}

/// Plan 101 F3 (third check, 24 Dec): a delegate the person answers later
/// opens its worker in the mode the lead has then, never the wider one it
/// had when it asked; and a watched session that went idle meanwhile is
/// checked.
#[gpui::test]
fn a_late_yes_goes_by_how_things_stand_then(cx: &mut gpui::TestAppContext) {
    use aui_protocol::PermissionMode::{DenyUnmatched, OnRequest};
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-late-yes");
    super::agent_limits::set_mode(&baaz, vc, &lead, OnRequest);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "x", "title": "Late", "provider": "codex", "check": "make check"})));
    assert!(out["result"]["waiting_for_you"].is_string(), "{out}");
    super::agent_limits::set_mode(&baaz, vc, &lead, DenyUnmatched);
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    let task = crate::db::call(crate::db::path(), |db| crate::db::tasks::load_all(&db.conn).unwrap()).unwrap().into_iter().find(|t| t.title == "Late").expect("made");
    let mode_of = |vc: &mut gpui::VisualTestContext, task: &str| {
        let worker = worker_of(&baaz, vc, task);
        baaz.read_with(vc, |this, cx| this.registry.find_runtime(this.active.as_ref(), &worker, cx).unwrap().read(cx).mode())
    };
    assert_eq!(mode_of(vc, &task.id), DenyUnmatched, "no wider than its lead is now");
    // The same for one held by the project's setup card.
    super::agent_limits::set_mode(&baaz, vc, &lead, OnRequest);
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\nsetup = \"touch set-up\"\n").unwrap();
    super::checkpoints::git(&root, &["commit", "-qam", "setup"]);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "y", "title": "Held", "provider": "codex"})));
    assert!(out["result"]["waiting_for_you"].as_str().unwrap_or_default().contains("setup"), "{out}");
    super::agent_limits::set_mode(&baaz, vc, &lead, DenyUnmatched);
    settle(vc);
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    assert_eq!(mode_of(vc, out["result"]["task"].as_str().unwrap()), DenyUnmatched, "nor after the setup card");
    // The watched session works while the card is up, and is done by the yes.
    super::agent_limits::set_mode(&baaz, vc, &lead, OnRequest);
    let peer = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Look", "title": "peer"})))["result"]["session"].as_str().expect("a session").to_owned();
    settle(vc);
    let working = |vc: &mut gpui::VisualTestContext| baaz.read_with(vc, |this, cx| this.registry.find_runtime(this.active.as_ref(), &peer, cx).unwrap().read(cx).working());
    assert!(working(vc), "the peer is on its prompt");
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "session_watch", serde_json::json!({"sessions": [peer], "check": "make check"})));
    assert!(out["result"]["waiting_for_you"].is_string(), "{out}");
    end_turn(&baaz, vc, &peer);
    assert!(!working(vc));
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    settle(vc);
    let watched = crate::db::call(crate::db::path(), |db| crate::db::tasks::load_all(&db.conn).unwrap()).unwrap().into_iter().find(|t| t.watched).expect("watched");
    assert!(watched.verdict.is_some(), "checked at once, not left running: {:?}", watched.status);
    cleanup(&root, state);
}

/// Plan 101 F1 (second check, 24 Dec): a session that names another's task
/// is refused, and never holds up the land of the lead it belongs to.
#[gpui::test]
fn another_sessions_land_never_holds_up_the_real_lead(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = agreed_check(cx, "orchestra-land-foreign");
    let task = passed_task(&baaz, vc, &lead, &root, "a.md");
    // Another session names the task while its own check card is up.
    change_check(&root);
    let other = reply(&pane_call(&baaz, vc, &lead, &root, "session_new", serde_json::json!({"prompt": "Look", "title": "peer"})))["result"]["session"].as_str().expect("a session").to_owned();
    settle(vc);
    let held = reply(&pane_call(&baaz, vc, &other, &root, "task_land", serde_json::json!({"tasks": [task]})));
    assert!(held["result"]["waiting_for_you"].is_string(), "{held}");
    crate::project_run::Declared::Check.agree(&root, "true && true").unwrap();
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_land", serde_json::json!({"tasks": [task]})));
    assert!(out["result"]["steps"][0]["landed"].is_string(), "{out}");
    cleanup(&root, state);
}

/// The model word a person says, as the id the provider takes.
#[test]
fn a_spoken_model_name_is_the_providers_id() {
    let listed: Vec<(String, String)> = [("muse-wonder-1.0", "Muse Wonder 1.0"), ("muse-spark-1.3", "Muse Spark 1.3"), ("muse-spark-1.2", "Muse Spark 1.2")].map(|(id, name)| (id.into(), name.into())).to_vec();
    let check = |word: &str| crate::orchestra::check_model("Muse", word, &listed);
    assert_eq!(check("wonder").unwrap(), "muse-wonder-1.0");
    assert_eq!(check("Muse Wonder").unwrap(), "muse-wonder-1.0");
    assert_eq!(check("muse-spark-1.2").unwrap(), "muse-spark-1.2");
    assert_eq!(check("spark").unwrap(), "muse-spark-1.3", "the first listed");
    let refused = check("sonnet").unwrap_err().message;
    assert!(refused.starts_with("Muse has no model `sonnet`; it has muse-wonder-1.0, "), "{refused}");
    assert_eq!(crate::orchestra::check_model("Muse", "wonder", &[]).unwrap(), "wonder", "nothing read yet");
}

/// Seen live 11 Dec (check build, audit state): after a relaunch a lead's
/// Workers block was gone, because only a task's change pushed it, never
/// the lead's opening. Opening a lead reads its tasks again.
#[gpui::test]
fn opening_a_lead_brings_its_workers_block_back(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-block-on-open");
    let root = folder(&state.2, true);
    let (factory, _sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Count the README lines", "provider": "codex", "criteria": ["a number"]})));
    assert!(out["result"]["task"].is_string(), "{out}");
    settle(vc);
    let rows = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).active.as_ref().unwrap().read(cx).rt(cx).delegation.workers.len());
    assert_eq!(rows(vc), 1, "setup: the block shows the worker");
    // What a relaunch leaves: the lead's runtime with no rows.
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap());
    vc.update(|_, cx| view.update(cx, |v, cx| v.runtime().update(cx, |rt, cx| rt.set_workers(Vec::new(), Vec::new(), cx))));
    assert_eq!(rows(vc), 0, "setup: the rows are gone");
    vc.update(|window, cx| baaz.update(cx, |h, cx| h.activate(view.clone(), false, window, cx)));
    settle(vc);
    assert_eq!(rows(vc), 1, "opening the lead reads its tasks again");
    cleanup(&root, state);
}

/// How often `lead` was told its tasks settled, by whom each went to.
fn wakes_of(to: &std::sync::Mutex<Vec<(String, String)>>, lead: &str) -> Vec<String> {
    to.lock().unwrap().iter().filter(|s| s.0 == lead && s.1.starts_with("From Baaz (not the user): your delegated tasks settled")).map(|s| s.1.clone()).collect()
}

/// Plan 101 F4: a review that settles is told at once, though a writer runs.
#[gpui::test]
fn a_review_settling_wakes_the_lead_while_a_writer_runs(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-wake-running");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let delegate = |vc: &mut gpui::VisualTestContext, body: serde_json::Value| reply(&pane_call(&baaz, vc, &lead, &root, "delegate", body))["result"]["task"].as_str().unwrap().to_owned();
    let writer = delegate(vc, serde_json::json!({"task": "[hold 1200000] Phase B", "title": "Phase B", "provider": "codex"}));
    let review = delegate(vc, serde_json::json!({"task": "Review Phase A", "title": "Review Phase A", "provider": "codex", "role": "reviewer"}));
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    reply(&pane_call(&baaz, vc, &reviewer, &root, "report", serde_json::json!({"result": "accept", "outcome": "accept"})));
    settle(vc);
    let woken = wakes_of(&to, &lead);
    assert_eq!(woken.len(), 1, "{woken:#?}");
    assert!(woken[0].contains("- Review Phase A (codex, reviewer)") && woken[0].contains("Still going: Phase B (running)"), "{}", woken[0]);
    assert_eq!(status_of(&writer).status, baaz_core::tasks::Status::Running);
    // Told once: what settles next is all the next one says.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.wake_lead(&lead, cx)));
    settle(vc);
    assert_eq!(wakes_of(&to, &lead).len(), 1, "nothing new, nothing said");
    cleanup(&root, state);
}

/// Plan 101 F4: what settles while the lead's turn runs waits for its end,
/// is told in one message, and not at all when `task_status` told it first.
#[gpui::test]
fn three_settles_mid_turn_give_one_wake(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-wake-mid-turn");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    let settle_three = |vc: &mut gpui::VisualTestContext, names: [&str; 3]| {
        let ids: Vec<String> = names.iter().map(|name| reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": name, "title": name, "provider": "codex", "role": "helper"})))["result"]["task"].as_str().unwrap().to_owned()).collect();
        settle(vc);
        vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.send_or_queue("plan the next phase".into(), cx)));
        vc.run_until_parked();
        assert!(vc.update(|_, cx| lead_rt.read(cx).turn.busy()), "mid-turn");
        for id in &ids {
            let worker = worker_of(&baaz, vc, id);
            reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "read"})));
            settle(vc);
        }
    };
    settle_three(vc, ["One", "Two", "Three"]);
    assert_eq!(wakes_of(&to, &lead).len(), 0, "nothing goes into its running turn");
    super::goals::finish_turn(&lead_rt, vc, 1, "Planned.");
    settle(vc);
    let woken = wakes_of(&to, &lead);
    assert_eq!(woken.len(), 1, "{woken:#?}");
    assert!(["One", "Two", "Three"].iter().all(|name| woken[0].contains(&format!("- {name} ("))), "{}", woken[0]);
    super::goals::finish_turn(&lead_rt, vc, 1, "Read them.");
    settle(vc);
    // It asks before its turn ends: it knows, so it is not told again.
    settle_three(vc, ["Four", "Five", "Six"]);
    reply(&pane_call(&baaz, vc, &lead, &root, "task_status", serde_json::json!({})));
    settle(vc);
    super::goals::finish_turn(&lead_rt, vc, 1, "All read.");
    settle(vc);
    assert_eq!(wakes_of(&to, &lead).len(), 1, "{:#?}", wakes_of(&to, &lead));
    cleanup(&root, state);
}

/// Plan 101 F4: a wake for a lead that is closed waits for it to open.
#[gpui::test]
fn a_wake_for_a_closed_lead_is_delivered_on_open(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-wake-closed");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let review = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Review", "title": "Review A", "provider": "codex", "role": "reviewer"})))["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    let view = vc.update(|_, cx| baaz.update(cx, |h, _| h.active.take())).expect("the lead's view");
    reply(&pane_call(&baaz, vc, &reviewer, &root, "report", serde_json::json!({"result": "accept", "outcome": "accept"})));
    settle(vc);
    assert_eq!(status_of(&review).status, baaz_core::tasks::Status::Passed);
    assert_eq!(wakes_of(&to, &lead).len(), 0, "nobody to tell");
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.registry.park(lead.clone(), view, cx);
        h.resume(lead.clone(), window, cx);
    }));
    settle(vc);
    let woken = wakes_of(&to, &lead);
    assert_eq!(woken.len(), 1, "{woken:#?}");
    assert!(woken[0].contains("Review A"), "{}", woken[0]);
    cleanup(&root, state);
}

/// Plan 101 F4: a wake the lead's session refused (here: another window
/// holds it) was not heard, and is told once it can be.
#[gpui::test]
fn a_refused_wake_is_told_again(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-wake-refused");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    let review = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Review", "title": "Review A", "provider": "codex", "role": "reviewer"})))["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.set_lease_lost("Open in another window", cx)));
    reply(&pane_call(&baaz, vc, &reviewer, &root, "report", serde_json::json!({"result": "accept", "outcome": "accept"})));
    settle(vc);
    assert_eq!((wakes_of(&to, &lead).len(), status_of(&review).unheard()), (0, true), "it did not leave, so it was not heard");
    // Nobody says a word there: it is tried again by itself.
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.note_resumed(cx)));
    tick_at(&baaz, vc, crate::orchestra::now());
    assert_eq!(wakes_of(&to, &lead).len(), 0, "its turn may still start");
    tick_at(&baaz, vc, crate::orchestra::now() + 61_000);
    assert_eq!((wakes_of(&to, &lead).len(), status_of(&review).unheard()), (1, false), "{:#?}", to.lock().unwrap());
    cleanup(&root, state);
}

/// Plan 101 F4: a wake whose turn failed (a usage limit) told the lead
/// nothing. It is sent again later, not at once and not only when the person
/// writes; the next turn that goes through has told it.
#[gpui::test]
fn a_wake_whose_turn_failed_is_told_again(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-wake-failed");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    let review = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Review", "title": "Review A", "provider": "codex", "role": "reviewer"})))["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    reply(&pane_call(&baaz, vc, &reviewer, &root, "report", serde_json::json!({"result": "accept", "outcome": "accept"})));
    settle(vc);
    assert_eq!((wakes_of(&to, &lead).len(), status_of(&review).unheard()), (1, false));
    super::goals::finish_turn(&lead_rt, vc, 1, "");
    let failed = provider::ProviderEvent::TurnSettled {
        session_id: lead.clone(),
        turn_id: "goal-turn-1".into(),
        outcome: provider::facts::TurnOutcome::Failed { message: Some("You've hit your usage limit".into()), signed_out: false },
    };
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.fold_provider_events(vec![failed], cx)));
    settle(vc);
    tick_at(&baaz, vc, crate::orchestra::now() + 61_000);
    assert_eq!((wakes_of(&to, &lead).len(), status_of(&review).unheard()), (1, true), "not heard, and not sent again at once");
    tick_at(&baaz, vc, crate::orchestra::now() + 16 * 60_000);
    assert_eq!((wakes_of(&to, &lead).len(), status_of(&review).unheard()), (2, false));
    super::goals::finish_turn(&lead_rt, vc, 2, "The review accepts it.");
    settle(vc);
    tick_at(&baaz, vc, crate::orchestra::now() + 40 * 60_000);
    assert_eq!(wakes_of(&to, &lead).len(), 2, "told once it went through");
    cleanup(&root, state);
}

/// Plan 101 F4: more settled while the wake's turn ran, and then that turn
/// failed: one wake later has both, never one at once that fails the same
/// way, over and over.
#[gpui::test]
fn a_failed_wake_waits_though_more_settled(cx: &mut gpui::TestAppContext) {
    use aui_protocol::{Block, Turn, TurnMeta};
    use provider::Delta;
    let state = hermetic_state("orchestra-wake-failed-due");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    let reviews = ["Review A", "Review B"].map(|title| {
        let id = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": title, "title": title, "provider": "codex", "role": "reviewer"})))["result"]["task"].as_str().unwrap().to_owned();
        settle(vc);
        id
    });
    for review in &reviews {
        let reviewer = worker_of(&baaz, vc, review);
        reply(&pane_call(&baaz, vc, &reviewer, &root, "report", serde_json::json!({"result": "accept", "outcome": "accept"})));
        settle(vc);
    }
    assert_eq!(wakes_of(&to, &lead).len(), 1, "the second waits for the turn");
    let id = "goal-turn-1".to_owned();
    let ended = provider::ProviderEvent::Deltas { session_id: Some(lead.clone()), deltas: vec![
        Delta::TurnStarted { turn: Turn::Assistant { id: id.clone(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
        Delta::BlockAdded { turn_id: id.clone(), block: Block::Text { text: String::new(), streaming: false } },
        Delta::TurnFinished { turn_id: id.clone(), meta: TurnMeta::default() },
    ] };
    let failed = provider::ProviderEvent::TurnSettled { session_id: lead.clone(), turn_id: id, outcome: provider::facts::TurnOutcome::Failed { message: Some("You've hit your usage limit".into()), signed_out: false } };
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.fold_provider_events(vec![ended, failed], cx)));
    settle(vc);
    assert_eq!(wakes_of(&to, &lead).len(), 1, "not at once");
    assert!(reviews.iter().all(|id| status_of(id).unheard()));
    tick_at(&baaz, vc, crate::orchestra::now() + 16 * 60_000);
    let wakes = wakes_of(&to, &lead);
    assert!(wakes.len() == 2 && wakes[1].contains("Review A") && wakes[1].contains("Review B"), "{wakes:#?}");
    cleanup(&root, state);
}

/// Plan 101 F4: the person's Stop holds a wake that was due when the turn
/// ended (A-051). Their next message lets it go, after its turn.
#[gpui::test]
fn a_stop_holds_a_due_wake(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-wake-stopped");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    let review = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "Review", "provider": "codex", "role": "reviewer"})))["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    let say = |vc: &mut gpui::VisualTestContext, words: &str| {
        vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.send_or_queue(words.into(), cx)));
        vc.run_until_parked();
    };
    say(vc, "plan the next phase");
    reply(&pane_call(&baaz, vc, &reviewer, &root, "report", serde_json::json!({"result": "accept", "outcome": "accept"})));
    settle(vc);
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.person_interrupt(cx)));
    super::goals::finish_turn(&lead_rt, vc, 1, "Half a plan.");
    settle(vc);
    tick_at(&baaz, vc, crate::orchestra::now());
    assert_eq!(wakes_of(&to, &lead).len(), 0, "nothing starts by itself after a Stop");
    say(vc, "go on");
    super::goals::finish_turn(&lead_rt, vc, 2, "Planned.");
    settle(vc);
    assert_eq!(wakes_of(&to, &lead).len(), 1, "{:#?}", to.lock().unwrap());
    cleanup(&root, state);
}

/// Plan 101 F6: a question outlives its worker's session: after a restart
/// the lead's answer opens it again, and a peer's message is no answer.
#[gpui::test]
fn a_lead_answers_a_worker_nobody_has_open(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-answer-closed");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let id = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "D and E", "provider": "codex", "role": "helper"})))["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    reply(&pane_call(&baaz, vc, &worker, &root, "escalate", serde_json::json!({"question": "In scope?"})));
    settle(vc);
    let worker_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &worker, cx).unwrap());
    for from_another in [baaz_core::origin::from_session("Other", "s-other", "How is it going?"), baaz_core::origin::from_baaz("a task you gave has settled")] {
        vc.update(|_, cx| worker_rt.update(cx, |rt, cx| rt.send_or_queue(from_another, cx)));
        settle(vc);
        assert!(status_of(&id).question.is_some(), "nobody answered it");
    }
    drop(worker_rt);
    forget_worker(&baaz, vc, &worker);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": id, "text": "Yes, it is."})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&id).status, baaz_core::tasks::Status::Running);
    assert!(to.lock().unwrap().iter().any(|s| s.0 == worker && s.1.ends_with("Yes, it is.")));
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})));
    assert_eq!(out["ok"], true, "{out}");
    cleanup(&root, state);
}

/// Plan 101 F6: a worker's question goes to its lead by default: a message
/// that wakes it, no card for the person, and no "Needs you" on its row.
#[gpui::test]
fn an_escalation_to_the_lead_is_a_message_and_a_wake(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-ask-lead");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let id = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": "D and E", "title": "D and E", "provider": "codex", "role": "helper"})))["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &id);
    let bad = reply(&pane_call(&baaz, vc, &worker, &root, "escalate", serde_json::json!({"question": "x", "to": "anyone"})));
    assert!(error_text(&bad).starts_with("[bad_argument]"), "{bad}");
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "escalate", serde_json::json!({"question": "Is schedule.php in scope?", "options": ["Yes", "No"]})));
    assert!(out["result"]["note"].as_str().unwrap().contains("your lead is asked"), "{out}");
    settle(vc);
    let asked: Vec<String> = to.lock().unwrap().iter().filter(|s| s.0 == lead && s.1.starts_with("From Baaz (not the user): a worker needs your answer")).map(|s| s.1.clone()).collect();
    assert_eq!(asked.len(), 1, "{:#?}", to.lock().unwrap());
    assert!(asked[0].contains("D and E (codex, helper) asks: Is schedule.php in scope?") && asked[0].contains("Yes / No") && asked[0].contains(&id) && !asked[0].contains("Summarise"), "{}", asked[0]);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).is_none(), "the person has no card");
    let row = vc.update(|_, cx| lead_rt.read(cx).delegation.workers.first().cloned()).expect("the Workers block");
    assert_eq!((row.state, row.note.as_ref()), (aui::transcript::WorkerState::Waiting, "for its lead's answer"));
    cleanup(&root, state);
}

/// Plan 101 F6: `task_send` answers the question a task waits on, the
/// lead's or the person's: it runs again, no card is left, and its report
/// is accepted.
#[gpui::test]
fn task_send_resolves_an_open_escalation_and_report_is_accepted(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-answer-by-lead");
    let root = folder(&state.2, true);
    let (factory, _sent, to) = super::undo::recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    for whom in ["lead", "person"] {
        let id = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", serde_json::json!({"task": whom, "provider": "codex", "role": "helper"})))["result"]["task"].as_str().unwrap().to_owned();
        settle(vc);
        let worker = worker_of(&baaz, vc, &id);
        reply(&pane_call(&baaz, vc, &worker, &root, "escalate", serde_json::json!({"question": "In scope?", "to": whom})));
        settle(vc);
        assert_eq!(status_of(&id).status, baaz_core::tasks::Status::NeedsYou);
        let out = reply(&pane_call(&baaz, vc, &lead, &root, "task_send", serde_json::json!({"task": id, "text": "Yes, it is."})));
        assert_eq!(out["ok"], true, "{out}");
        settle(vc);
        let task = status_of(&id);
        assert_eq!((task.status, task.question.is_none()), (baaz_core::tasks::Status::Running, true), "{whom}");
        assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_cards()).is_empty(), "{whom}: no card is left");
        assert!(to.lock().unwrap().iter().any(|s| s.0 == worker && s.1.contains("Yes, it is.")), "{whom}");
        let out = reply(&pane_call(&baaz, vc, &worker, &root, "report", serde_json::json!({"result": "done"})));
        assert_eq!(out["ok"], true, "{whom}: {out}");
        settle(vc);
    }
    cleanup(&root, state);
}

/// A lead in a git folder whose agreed check always passes.
fn agreed_project(state_dir: &std::path::Path) -> std::path::PathBuf {
    let root = folder(state_dir, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    std::fs::write(root.join("page.css"), "was\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    super::checkpoints::git(&root, &["add", "-A"]);
    super::checkpoints::git(&root, &["commit", "-qm", "check"]);
    root
}

/// Plan 101 V1: passed work whose criteria nobody passed lands only with the
/// lead's reason, which stays on the task; an accepting review needs none.
#[gpui::test]
fn task_land_names_criteria_nobody_judged(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-unjudged");
    let root = agreed_project(&state.2);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let call = |vc: &mut gpui::VisualTestContext, who: &str, tool: &str, params: serde_json::Value| {
        let out = reply(&pane_call(&baaz, vc, who, &root, tool, params));
        settle(vc);
        out
    };
    let write = |vc: &mut gpui::VisualTestContext, file: &str| {
        let out = call(vc, &lead, "delegate", serde_json::json!({"task": file, "title": file, "provider": "codex", "criteria": ["the tests pass", {"text": "one primary button per screen", "proof": "reviewer"}, {"text": "it reads calmly", "proof": "person"}]}));
        let task = out["result"]["task"].as_str().unwrap_or_else(|| panic!("{out}")).to_owned();
        commit_in(status_of(&task).worktree.as_deref().unwrap(), file, "x\n");
        let worker = worker_of(&baaz, vc, &task);
        assert_eq!(call(vc, &worker, "report", serde_json::json!({"result": "done"}))["ok"], true);
        assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Passed, "{:?}", status_of(&task).verdict);
        task
    };
    let first = write(vc, "one.css");
    let head = super::checkpoints::git(&root, &["rev-parse", "HEAD"]);
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [first]}));
    let said = error_text(&out);
    assert!(said.contains("one primary button per screen") && said.contains("accept_unreviewed"), "{out}");
    assert!(!said.contains("the tests pass") && !said.contains("calmly"), "the check passed one, and the person judges the other: {said}");
    assert_eq!(super::checkpoints::git(&root, &["rev-parse", "HEAD"]), head, "nothing moved");
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [first], "accept_unreviewed": "a colour token only"}));
    assert!(out["result"]["steps"][0]["landed"].is_string(), "{out}");
    let line = status_of(&first).verdict.unwrap()["criteria"][1].clone();
    assert!(line["state"] == "not proven" && line["by"].as_str().unwrap().contains("a colour token only"), "{line}");
    let lead_rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &lead, cx).unwrap());
    let shown = vc.update(|_, cx| lead_rt.read(cx).delegation.delegated.iter().flat_map(|t| t.lines.iter().map(|l| l.by.to_string())).collect::<Vec<_>>());
    assert!(shown.iter().any(|by| by.contains("a colour token only")), "the person reads it in the summary: {shown:?}");

    let second = write(vc, "two.css");
    let out = call(vc, &lead, "delegate", serde_json::json!({"task": "Review", "provider": "codex", "reviews": second}));
    let review = out["result"]["task"].as_str().unwrap_or_else(|| panic!("{out}")).to_owned();
    assert_eq!(status_of(&review).role, baaz_core::tasks::Role::Reviewer, "naming work to review makes a reviewer");
    let reviewer = worker_of(&baaz, vc, &review);
    let out = call(vc, &reviewer, "report", serde_json::json!({"result": "fine"}));
    assert!(error_text(&out).contains("outcome: accept, or hold"), "a review has a result: {out}");
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [second]}));
    assert!(error_text(&out).contains("(not over: it is running)"), "a review of it still goes on: {out}");
    assert_eq!(call(vc, &reviewer, "report", serde_json::json!({"result": "fine", "outcome": "accept", "criteria": [{"criterion": "1", "met": true}, {"criterion": "W2", "met": true}]}))["ok"], true);
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [second]}));
    assert!(out["result"]["steps"][0]["landed"].is_string(), "{out}");
    cleanup(&root, state);
}

/// Plan 101 F10: a reviewer opens in the writer's worktree, on its diff and
/// on what the commands its lead named say there, and reads the change a
/// file at a time, before and after.
#[gpui::test]
fn a_reviewer_with_reviews_opens_in_the_writers_worktree_with_the_diff(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-reviews");
    let root = agreed_project(&state.2);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let call = |vc: &mut gpui::VisualTestContext, who: &str, tool: &str, params: serde_json::Value| {
        let out = reply(&pane_call(&baaz, vc, who, &root, tool, params));
        settle(vc);
        out
    };
    let out = call(vc, &lead, "delegate", serde_json::json!({"task": "Calm the page", "title": "Calm the page", "provider": "codex"}));
    let write = out["result"]["task"].as_str().unwrap().to_owned();
    let folder = status_of(&write).worktree.unwrap();
    commit_in(&folder, "page.css", "is\n");
    // Its proofs run without a card to agree to.
    super::agent_limits::set_mode(&baaz, vc, &lead, aui_protocol::PermissionMode::AllowAll);
    let out = call(vc, &lead, "delegate", serde_json::json!({"task": "x", "provider": "codex", "reviews": write, "proofs": ["true"]}));
    assert!(error_text(&out).contains("name it in after too"), "proofs do not run under a working writer: {out}");
    let writer = worker_of(&baaz, vc, &write);
    assert_eq!(call(vc, &writer, "report", serde_json::json!({"result": "calm"}))["ok"], true);
    for proof in ["git push", "echo 'a; git push origin main; echo b'; git push"] {
        let out = call(vc, &lead, "delegate", serde_json::json!({"task": "x", "provider": "codex", "reviews": write, "proofs": ["echo 'a", proof, "echo b'"]}));
        assert!(error_text(&out).contains("is no proof"), "each is judged by itself: {out}");
    }
    for refused in [serde_json::json!({"task": "x", "provider": "codex", "role": "writer", "reviews": write}), serde_json::json!({"task": "x", "provider": "codex", "reviews": "task-none"}), serde_json::json!({"task": "x", "provider": "codex", "role": "reviewer", "proofs": ["true"]})] {
        assert_eq!(call(vc, &lead, "delegate", refused.clone())["ok"], false, "{refused}");
    }
    let out = call(vc, &lead, "delegate", serde_json::json!({"task": "Review it", "provider": "codex", "reviews": write, "proofs": ["cat page.css", "false"]}));
    let review = out["result"]["task"].as_str().unwrap_or_else(|| panic!("{out}")).to_owned();
    let reviewer = worker_of(&baaz, vc, &review);
    let rt = vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), &reviewer, cx).unwrap());
    let place = vc.update(|_, cx| rt.read(cx).workspace_path().to_owned());
    assert_eq!(std::fs::canonicalize(&place).unwrap(), std::fs::canonicalize(&folder).unwrap());
    let brief = sent.lock().unwrap().iter().map(|s| s.0.clone()).find(|s| s.contains("Review it")).expect("its brief");
    assert!(brief.contains("-was") && brief.contains("+is") && brief.contains("page.css"), "the diff: {brief}");
    let tip = super::checkpoints::git(std::path::Path::new(&folder), &["rev-parse", "--short", "HEAD"]);
    assert!(brief.contains(&format!("Baaz ran `cat page.css` in the worktree under review at {tip}: it exits 0")) && brief.contains(&format!("Baaz ran `false` in the worktree under review at {tip}: it fails")), "{brief}");

    let read = |vc: &mut gpui::VisualTestContext, who: &str, params: serde_json::Value| {
        let out = pane_call(&baaz, vc, who, &root, "changes_read", params);
        reply(&out)
    };
    let out = read(vc, &reviewer, serde_json::json!({"task": write}));
    assert_eq!(out["result"]["files"][0]["path"], "page.css", "{out}");
    let out = read(vc, &reviewer, serde_json::json!({"task": write, "file": "page.css"}));
    assert!(out["result"]["diff"].as_str().unwrap().contains("+is"), "{out}");
    let out = read(vc, &reviewer, serde_json::json!({"task": write, "file": "page.css", "version": "base"}));
    assert_eq!(out["result"]["text"], "was", "{out}");
    assert_eq!(read(vc, &writer, serde_json::json!({"task": review}))["ok"], false, "a review has no change of its own");
    // Landed: its worktree is gone, and its change can still be read.
    assert_eq!(call(vc, &reviewer, "report", serde_json::json!({"result": "fine", "outcome": "accept"}))["ok"], true);
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [write]}));
    assert!(out["result"]["steps"][0]["landed"].is_string() && !std::path::Path::new(&folder).exists(), "{out}");
    let out = read(vc, &reviewer, serde_json::json!({"task": write, "file": "page.css"}));
    assert!(out["result"]["diff"].as_str().is_some_and(|diff| diff.contains("+is")), "{out}");
    cleanup(&root, state);
}

/// Plan 101 V1: the review a lead asks for while the writer still works. Its
/// hold stands when the writer's work is judged after it, though it names
/// none of the writer's criteria and the check proves them all, until the
/// reviewer reads the newer work.
#[gpui::test]
fn a_hold_outlasts_the_writers_next_report(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-hold-stands");
    let root = agreed_project(&state.2);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let call = |vc: &mut gpui::VisualTestContext, who: &str, tool: &str, params: serde_json::Value| {
        let out = reply(&pane_call(&baaz, vc, who, &root, tool, params));
        settle(vc);
        out
    };
    let out = call(vc, &lead, "delegate", serde_json::json!({"task": "Calm it", "title": "Calm it", "provider": "codex", "criteria": ["the tests pass"]}));
    let write = out["result"]["task"].as_str().unwrap().to_owned();
    let folder = status_of(&write).worktree.unwrap();
    commit_in(&folder, "page.css", "is\n");
    let out = call(vc, &lead, "delegate", serde_json::json!({"task": "Review", "title": "Review", "provider": "codex", "reviews": write}));
    let review = out["result"]["task"].as_str().unwrap().to_owned();
    let (writer, reviewer) = (worker_of(&baaz, vc, &write), worker_of(&baaz, vc, &review));
    let held = serde_json::json!({"result": "no", "outcome": "hold", "findings": [{"severity": "P0", "criterion": "C3", "evidence": "commands at the bottom"}]});
    assert_eq!(call(vc, &reviewer, "report", held)["ok"], true);
    commit_in(&folder, "more.css", "x\n");
    assert_eq!(call(vc, &writer, "report", serde_json::json!({"result": "done"}))["ok"], true);
    assert_eq!(status_of(&write).status, baaz_core::tasks::Status::Passed, "its check passes");
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [write]}));
    assert!(error_text(&out).contains("the review \"Review\"") && error_text(&out).contains("commands at the bottom"), "{out}");

    assert_eq!(call(vc, &lead, "task_send", serde_json::json!({"task": review, "text": "Look again"}))["ok"], true);
    assert_eq!(status_of(&review).status, baaz_core::tasks::Status::Running);
    assert_eq!(status_of(&review).reading[0].tip.as_deref(), Some(super::checkpoints::git(std::path::Path::new(&folder), &["rev-parse", "HEAD"]).as_str()), "it reads the work as it is now");
    assert_eq!(call(vc, &lead, "task_land", serde_json::json!({"tasks": [write]}))["ok"], false, "the review is not over");
    assert_eq!(call(vc, &reviewer, "report", serde_json::json!({"result": "fine", "outcome": "accept"}))["ok"], true);
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [write]}));
    assert!(out["result"]["steps"][0]["landed"].is_string(), "{out}");
    cleanup(&root, state);
}

/// Plan 101 V1: work that goes on from work a review holds brings it in, so
/// a land names it. A reason given before the hold came does not cover it,
/// and one given after stands on both.
#[gpui::test]
fn a_land_names_a_hold_on_the_work_it_goes_on_from(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("orchestra-hold-before");
    let root = agreed_project(&state.2);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let call = |vc: &mut gpui::VisualTestContext, who: &str, tool: &str, params: serde_json::Value| {
        let out = reply(&pane_call(&baaz, vc, who, &root, tool, params));
        settle(vc);
        out
    };
    let write = |vc: &mut gpui::VisualTestContext, title: &str, base: Option<&str>| {
        let mut asked = serde_json::json!({"task": title, "title": title, "provider": "codex", "criteria": ["the tests pass"]});
        if let Some(base) = base {
            asked["base"] = base.into();
        }
        let out = call(vc, &lead, "delegate", asked);
        let task = out["result"]["task"].as_str().unwrap_or_else(|| panic!("{out}")).to_owned();
        commit_in(status_of(&task).worktree.as_deref().unwrap(), &format!("{title}.css"), "x\n");
        let worker = worker_of(&baaz, vc, &task);
        assert_eq!(call(vc, &worker, "report", serde_json::json!({"result": "done"}))["ok"], true);
        assert_eq!(status_of(&task).status, baaz_core::tasks::Status::Passed, "{:?}", status_of(&task).verdict);
        task
    };
    let first = write(vc, "first", None);
    let review = call(vc, &lead, "delegate", serde_json::json!({"task": "Review", "title": "Review", "provider": "codex", "reviews": first}))["result"]["task"].as_str().unwrap().to_owned();
    let next = write(vc, "next", Some(&first));
    let accepting = |lines: &[&str]| crate::orchestra::covers("a colour only", lines, "- first: the review \"Review\" (not met: the reviewer (Review): hold)");
    assert!(!accepting(&["- first: the review \"Review\" (not over: it is running)"]), "it had not said hold yet");
    let reviewer = worker_of(&baaz, vc, &review);
    assert_eq!(call(vc, &reviewer, "report", serde_json::json!({"result": "no", "outcome": "hold", "findings": [{"severity": "P0", "evidence": "commands at the bottom"}]}))["ok"], true);
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [next]}));
    assert!(error_text(&out).contains("first: the review \"Review\"") && error_text(&out).contains("commands at the bottom"), "{out}");
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [next], "accept_unreviewed": "a colour only"}));
    assert_eq!(out["ok"], true, "{out}");
    let first = status_of(&first);
    assert_eq!(first.status, baaz_core::tasks::Status::Landed, "it came in with it");
    assert!(first.verdict.unwrap().to_string().contains("its lead says: a colour only"));

    // A review of the later work opens first; then the earlier work is held
    // and sent back for a fix. Its reviewer was told of neither, so its
    // accept passes neither.
    let second = write(vc, "second", None);
    let after = write(vc, "after", Some(&second));
    let ask = |vc: &mut gpui::VisualTestContext, title: &str, of: &str| {
        let id = call(vc, &lead, "delegate", serde_json::json!({"task": title, "title": title, "provider": "codex", "reviews": of}))["result"]["task"].as_str().unwrap().to_owned();
        (worker_of(&baaz, vc, &id), id)
    };
    let ((of_after, _), (of_second, _)) = (ask(vc, "Look at after", &after), ask(vc, "Look at second", &second));
    let hold = serde_json::json!({"result": "no", "outcome": "hold", "findings": [{"severity": "P0", "evidence": "two primaries"}]});
    assert_eq!(call(vc, &of_second, "report", hold)["ok"], true);
    assert_eq!(call(vc, &lead, "task_send", serde_json::json!({"task": second, "text": "one primary only"}))["ok"], true);
    assert_eq!(status_of(&second).status, baaz_core::tasks::Status::Running);
    let accept = serde_json::json!({"result": "yes", "outcome": "accept", "criteria": [{"criterion": "1", "met": true, "evidence": "ran them"}]});
    assert_eq!(call(vc, &of_after, "report", accept)["ok"], true);
    let text = error_text(&call(vc, &lead, "task_land", serde_json::json!({"tasks": [after]})));
    assert!(text.contains("two primaries") && text.contains("second: its work (not over: it is running)"), "{text}");

    // One asked once the hold stands is told of it: its accept passes both.
    let third = write(vc, "third", None);
    let (of_third, _) = ask(vc, "Look at third", &third);
    let hold = serde_json::json!({"result": "no", "outcome": "hold", "findings": [{"severity": "P1", "evidence": "a calm grey"}]});
    assert_eq!(call(vc, &of_third, "report", hold)["ok"], true);
    let last = write(vc, "last", Some(&third));
    let (of_last, _) = ask(vc, "Look at last", &last);
    let accept = serde_json::json!({"result": "yes", "outcome": "accept", "criteria": [{"criterion": "1", "met": true, "evidence": "ran them"}]});
    assert_eq!(call(vc, &of_last, "report", accept)["ok"], true);
    let out = call(vc, &lead, "task_land", serde_json::json!({"tasks": [last]}));
    assert_eq!(out["ok"], true, "{out}");
    cleanup(&root, state);
}

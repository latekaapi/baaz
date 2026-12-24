//! Plan 101 §3: an offline replay of Acme M3.5 (23–24 Dec 2026). Each
//! scenario is one failure from that run, rebuilt on the scripted provider
//! in a temp git repository: a scripted lead, scripted workers, no CLI and
//! no network (rule 4). The test plays only what a person would decide and
//! counts it in a [`Tally`]; every wake the lead gets must come from Baaz,
//! never from the test.
//!
//! Written in Stage 0 with every scenario failing, each marked `#[ignore]`
//! with its stage so the gate stays green (`cargo test -p baaz m35_replay
//! -- --ignored` shows them failing); each stage of plan 101 removes the
//! mark from its own scenarios and turns them green (R1–R2, R9–R10: stage 3; R3–R5, R13: 2a;
//! R6–R8: 1; R11–R12: 5; R14–R16: 4a). The final assertion of §3 — across
//! R1–R16 the person acts only on R3's yes, and R9's one question goes to the
//! lead, not to them — is each scenario's closing `tally.assert(..)`. R10
//! exercises the person's own card controls, so its two answers are the
//! person's by design.

use super::checkpoints::{cleanup, folder, git, session_with};
use super::orchestra::{commit_in, settle, status_of, worker_of};
use super::undo::{pane_call, recording_factory_numbered, reply, Sent};
use super::*;
use baaz_core::tasks::Status;
use serde_json::{json, Value};

/// What the test did in the person's place, and the wakes Baaz sent.
#[derive(Default)]
struct Tally {
    /// Card answers, clicks and other decisions the test made as the person.
    person: usize,
}

impl Tally {
    fn person_acts(&mut self) {
        self.person += 1;
    }

    /// §3's final assertion for one scenario.
    fn assert(&self, person: usize, scenario: &str) {
        assert_eq!(self.person, person, "{scenario}: the person acted {} times; the run allows {person}", self.person);
    }
}

/// The text of every wake Baaz sent a lead (any form of it).
fn wakes(sent: &Sent) -> Vec<String> {
    sent.lock().unwrap().iter().map(|s| s.0.clone()).filter(|t| t.starts_with("From Baaz (not the user)") && (t.contains("settled") || t.contains("needs") || t.contains("asks"))).collect()
}

/// A repository whose project check is `true` and agreed, so a committed
/// change passes it. Returns the harness pieces and the recorder.
fn replay<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> (ReplayState, std::path::PathBuf, gpui::Entity<Harness>, &'a mut gpui::VisualTestContext, String, Sent) {
    let state = hermetic_state(name);
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "check"]);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    (state, root, baaz, vc, lead, sent)
}

type ReplayState = (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, std::path::PathBuf);

fn call(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str, root: &std::path::Path, tool: &str, params: Value) -> Value {
    reply(&pane_call(baaz, vc, session, root, tool, params))
}

/// The tool's answer if it comes within `secs`, else `None` (it waits).
fn answer_within(rx: &std::sync::mpsc::Receiver<String>, vc: &mut gpui::VisualTestContext, secs: u64) -> Option<Value> {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(secs);
    while std::time::Instant::now() < until {
        vc.run_until_parked();
        if let Ok(text) = rx.try_recv() {
            return serde_json::from_str(&text).ok();
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    None
}

fn delegate(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, lead: &str, root: &std::path::Path, body: Value) -> String {
    let out = call(baaz, vc, lead, root, "delegate", body);
    assert_eq!(out["ok"], true, "{out}");
    out["result"]["task"].as_str().unwrap().to_owned()
}

fn runtime(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str) -> gpui::Entity<crate::session::SessionRuntime> {
    vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), session, cx).expect("live"))
}

fn tick(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, at: i64) {
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.stall_tick(at, cx)));
    settle(vc);
}

fn write_random(dir: &std::path::Path, name: &str, len: usize, seed: u64) {
    let mut x = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let bytes: Vec<u8> = (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x >> 24) as u8
        })
        .collect();
    std::fs::write(dir.join(name), bytes).unwrap();
}

/// R1 · A review reports while a writer still runs: the lead is woken,
/// naming the review, with no prompt from the person (M3.5: nine prompts).
#[gpui::test]
#[ignore = "plan 101 stage 3: run with --ignored to see it fail"]
fn r01_a_review_reporting_while_a_writer_runs_wakes_the_lead(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = replay(cx, "m35-r01");
    let tally = Tally::default();
    let _writer = delegate(&baaz, vc, &lead, &root, json!({"task": "[hold 1200000] Phase B", "provider": "codex"}));
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase A", "title": "Review Phase A", "provider": "codex", "role": "reviewer"}));
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    let out = call(&baaz, vc, &reviewer, &root, "report", json!({"result": "accept: no P0"}));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    let woken = wakes(&sent);
    assert_eq!(woken.len(), 1, "one wake while the writer still runs: {woken:#?}");
    assert!(woken[0].contains("Review Phase A"), "{}", woken[0]);
    tally.assert(0, "R1");
    cleanup(&root, state);
}

/// R2 · Three tasks settle while the lead is mid-turn: one wake, naming all
/// three.
#[gpui::test]
#[ignore = "plan 101 stage 3: run with --ignored to see it fail"]
fn r02_three_settles_mid_turn_give_one_wake_naming_all(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = replay(cx, "m35-r02");
    let tally = Tally::default();
    let _writer = delegate(&baaz, vc, &lead, &root, json!({"task": "[hold 1200000] Phase C", "provider": "codex"}));
    let titles = ["Read the plan", "Read the tests", "Read the CSS"];
    let ids: Vec<String> = titles.iter().map(|t| delegate(&baaz, vc, &lead, &root, json!({"task": t, "title": t, "provider": "codex", "role": "helper"}))).collect();
    settle(vc);
    let lead_rt = runtime(&baaz, vc, &lead);
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.send_or_queue("[hold 1200000] planning the next phase".into(), cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| lead_rt.read(cx).turn.busy()), "the lead is mid-turn");
    for id in &ids {
        let worker = worker_of(&baaz, vc, id);
        let out = call(&baaz, vc, &worker, &root, "report", json!({"result": "read"}));
        assert_eq!(out["ok"], true, "{out}");
        settle(vc);
    }
    let woken = wakes(&sent);
    assert_eq!(woken.len(), 1, "one queued wake for three settles: {woken:#?}");
    assert!(titles.iter().all(|t| woken[0].contains(t)), "{}", woken[0]);
    tally.assert(0, "R2");
    cleanup(&root, state);
}

/// R3 · A writer stops at its budget with commits and a green check: the
/// verdict holds both, one yes lands it, and the chained review starts.
#[gpui::test]
#[ignore = "plan 101 stage 2a: run with --ignored to see it fail"]
fn r03_a_budget_stop_keeps_the_judged_work_and_one_yes_lands_it(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r03");
    let mut tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase A", "provider": "codex", "criteria": ["the tests pass"], "budget": {"tokens": 1}}));
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase A", "provider": "codex", "role": "reviewer", "after": [write]}));
    settle(vc);
    let writer = worker_of(&baaz, vc, &write);
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "phase-a.md", "done\n");
    let rt = runtime(&baaz, vc, &writer);
    super::goals::finish_turn(&rt, vc, 1, "Phase A is committed.");
    settle(vc);
    tick(&baaz, vc, crate::orchestra::now());
    let t = status_of(&write);
    assert_eq!(t.status, Status::NeedsYou, "{:?}", t.verdict);
    let verdict = t.verdict.clone().unwrap();
    assert_eq!(verdict["judged"]["commits"], 1, "the stop judged what is committed: {verdict}");
    assert_eq!(verdict["judged"]["passed"], true, "and ran the check: {verdict}");
    let waiting = pane_call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [write]}));
    settle(vc);
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    tally.person_acts();
    settle(vc);
    let out = reply(&waiting);
    assert!(out["result"]["steps"][0]["landed"].is_string(), "{out}");
    assert!(root.join("phase-a.md").exists());
    assert!(matches!(status_of(&review).status, Status::Queued | Status::Running), "the chained review starts: {:?}", status_of(&review).status);
    tally.assert(1, "R3");
    cleanup(&root, state);
}

/// R4 · A writer stops at its time limit with two uncommitted files: they
/// are in a preserved ref the verdict names.
#[gpui::test]
#[ignore = "plan 101 stage 2a: run with --ignored to see it fail"]
fn r04_a_time_stop_preserves_uncommitted_files_in_a_ref(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r04");
    let tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "[hold 1200000] Phase C", "provider": "codex", "budget": {"minutes": 1}}));
    settle(vc);
    let folder = status_of(&write).worktree.clone().expect("a worktree");
    commit_in(&folder, "c1.css", "a {}\n");
    std::fs::write(std::path::Path::new(&folder).join("c5.css"), "b {}\n").unwrap();
    std::fs::write(std::path::Path::new(&folder).join("shots.mjs"), "// three widths\n").unwrap();
    let at = status_of(&write).started_at.unwrap() + 60_000;
    tick(&baaz, vc, at);
    let t = status_of(&write);
    assert_eq!(t.status, Status::NeedsYou);
    let verdict = t.verdict.unwrap();
    let reference = verdict["preserved"]["ref"].as_str().unwrap_or_default().to_owned();
    assert!(reference.starts_with("refs/baaz/preserved/"), "the verdict names the ref: {verdict}");
    let files: Vec<&str> = verdict["preserved"]["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    assert!(files.contains(&"c5.css") && files.contains(&"shots.mjs"), "{verdict}");
    assert_eq!(git(&root, &["show", &format!("{reference}:c5.css")]), "b {}");
    tally.assert(0, "R4");
    cleanup(&root, state);
}

/// R5 · A reviewer stops at its budget: its last words are its report and
/// reach the lead in the wake (M3.5: 11.7M tokens of findings lost).
#[gpui::test]
#[ignore = "plan 101 stage 2a: run with --ignored to see it fail"]
fn r05_a_stopped_reviewers_last_words_are_its_report(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = replay(cx, "m35-r05");
    let tally = Tally::default();
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase C", "provider": "codex", "role": "reviewer", "budget": {"tokens": 1}}));
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    let rt = runtime(&baaz, vc, &reviewer);
    super::goals::finish_turn(&rt, vc, 1, "Hold: P0 the trip sheet draws a box inside a box.");
    settle(vc);
    tick(&baaz, vc, crate::orchestra::now());
    let t = status_of(&review);
    let report = t.report.clone().unwrap_or(Value::Null);
    assert!(report["result"].as_str().unwrap_or_default().contains("box inside a box"), "its last words are its report: {report}");
    assert!(wakes(&sent).iter().any(|w| w.contains("box inside a box")), "{:#?}", wakes(&sent));
    tally.assert(0, "R5");
    cleanup(&root, state);
}

/// R6 · A change of 300 binary files lands; a land refused for a conflict
/// keeps the worktree.
#[gpui::test]
#[ignore = "plan 101 stage 1: run with --ignored to see it fail"]
fn r06_three_hundred_binary_files_land_and_a_refused_land_keeps_the_worktree(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r06");
    let tally = Tally::default();
    let big = delegate(&baaz, vc, &lead, &root, json!({"task": "Baselines", "provider": "codex"}));
    settle(vc);
    let folder = status_of(&big).worktree.clone().unwrap();
    let dir = std::path::Path::new(&folder);
    std::fs::create_dir_all(dir.join("baseline")).unwrap();
    for n in 0..300 {
        write_random(dir, &format!("baseline/{n:03}.png"), 20_000, n);
    }
    commit_in(&folder, "baseline/README", "300 images\n");
    let worker = worker_of(&baaz, vc, &big);
    call(&baaz, vc, &worker, &root, "report", json!({"result": "300 baselines"}));
    settle(vc);
    assert_eq!(status_of(&big).status, Status::Passed, "{:?}", status_of(&big).verdict);
    let out = call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [big]}));
    assert!(out["result"]["steps"][0]["landed"].is_string(), "{out}");
    assert!(root.join("baseline/299.png").exists());

    let clash = delegate(&baaz, vc, &lead, &root, json!({"task": "Change a.txt", "provider": "codex"}));
    settle(vc);
    let folder = status_of(&clash).worktree.clone().unwrap();
    commit_in(&folder, "a.txt", "theirs\n");
    let worker = worker_of(&baaz, vc, &clash);
    call(&baaz, vc, &worker, &root, "report", json!({"result": "changed"}));
    settle(vc);
    std::fs::write(root.join("a.txt"), "ours\n").unwrap();
    git(&root, &["commit", "-qam", "ours"]);
    let out = call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [clash]}));
    assert!(out["result"]["steps"][0]["conflict"].is_array(), "{out}");
    assert!(std::path::Path::new(&folder).exists(), "a refused land keeps the worktree");
    tally.assert(0, "R6");
    cleanup(&root, state);
}

/// R7 · `task_land` twice while the first waits: the second says it is
/// already landing; the tree stays clean and the change is in `HEAD` once.
#[gpui::test]
#[ignore = "plan 101 stage 1: run with --ignored to see it fail"]
fn r07_a_second_land_while_the_first_waits_says_already_landing(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r07");
    let mut tally = Tally::default();
    let fix = delegate(&baaz, vc, &lead, &root, json!({"task": "The P1 fix", "provider": "codex"}));
    settle(vc);
    commit_in(status_of(&fix).worktree.as_deref().unwrap(), "check-guide.mjs", "fixed\n");
    let worker = worker_of(&baaz, vc, &fix);
    call(&baaz, vc, &worker, &root, "report", json!({"result": "fixed"}));
    settle(vc);
    assert_eq!(status_of(&fix).status, Status::Passed);
    // The project's check changed since it was agreed: the land asks.
    std::fs::write(root.join(".baaz/project.toml"), "check = \"test -f a.txt\"\n").unwrap();
    git(&root, &["commit", "-qam", "a new check"]);
    let first = pane_call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [fix]}));
    let second = pane_call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [fix]}));
    let answered = answer_within(&second, vc, 3).expect("the second land answers at once");
    assert!(answered.to_string().contains("already_landing"), "{answered}");
    assert_eq!(super::agent_limits::cards(&baaz, vc, &lead).len(), 1, "one card for one check");
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    tally.person_acts();
    settle(vc);
    let _ = answer_within(&first, vc, 10);
    assert_eq!(git(&root, &["status", "--porcelain"]), "", "the lead folder is clean after the land");
    assert_eq!(git(&root, &["log", "--format=%s", "--", "check-guide.mjs"]).lines().count(), 1, "the change is in HEAD once");
    // The check card is the person agreeing to the project's new check,
    // which M3.5 also asked; the land itself needed nothing more.
    tally.assert(1, "R7");
    cleanup(&root, state);
}

/// R8 · The first `delegate` needs the project's setup agreed: it answers
/// `waiting_for_you` within seconds, and `task_status` says the same.
#[gpui::test]
#[ignore = "plan 101 stage 1: run with --ignored to see it fail"]
fn r08_the_first_delegate_says_it_waits_for_the_person(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r08");
    let tally = Tally::default();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\nsetup = \"true\"\n").unwrap();
    git(&root, &["commit", "-qam", "setup"]);
    let rx = pane_call(&baaz, vc, &lead, &root, "delegate", json!({"task": "Phase A", "provider": "codex"}));
    let out = answer_within(&rx, vc, 3).expect("delegate answers within seconds");
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    settle(vc);
    let status = call(&baaz, vc, &lead, &root, "task_status", json!({"task": task}));
    let row = &status["result"]["tasks"][0];
    assert!(row.to_string().contains("waiting_for_you"), "task_status names the person's step: {row}");
    assert!(row["waiting_for_you"].as_str().unwrap_or_default().contains("setup"), "{row}");
    tally.assert(0, "R8");
    cleanup(&root, state);
}

/// R9 · A worker escalates and the lead answers with `task_send`: the task
/// runs again, the cards settle, and `report` is accepted. The question goes
/// to the lead (the default), so the person is not asked.
#[gpui::test]
#[ignore = "plan 101 stage 3: run with --ignored to see it fail"]
fn r09_the_lead_answers_an_escalation_with_task_send(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = replay(cx, "m35-r09");
    let tally = Tally::default();
    let de = delegate(&baaz, vc, &lead, &root, json!({"task": "Phases D and E", "title": "Phases D and E", "provider": "codex", "role": "helper"}));
    settle(vc);
    let worker = worker_of(&baaz, vc, &de);
    let out = call(&baaz, vc, &worker, &root, "escalate", json!({"question": "Is tests/Support/schedule.php in scope?", "options": ["Yes", "No"]}));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert!(wakes(&sent).iter().any(|w| w.contains("schedule.php")), "the lead hears the question: {:#?}", wakes(&sent));
    let out = call(&baaz, vc, &lead, &root, "task_send", json!({"task": de, "text": "Yes: the row wins over my list."}));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&de).status, Status::Running, "the answer resolves the escalation");
    let lead_rt = runtime(&baaz, vc, &lead);
    assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).is_none(), "no card is left open");
    let out = call(&baaz, vc, &worker, &root, "report", json!({"result": "D and E done"}));
    assert_eq!(out["ok"], true, "report is accepted: {out}");
    tally.assert(0, "R9");
    cleanup(&root, state);
}

/// R10 · On the person's own card: Continue with typed text and nothing
/// ticked reaches the worker; Skip on an escalation settles it and the
/// worker hears.
#[gpui::test]
#[ignore = "plan 101 stage 3: run with --ignored to see it fail"]
fn r10_continue_with_typed_text_and_skip_both_reach_the_worker(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = replay(cx, "m35-r10");
    let mut tally = Tally::default();
    let ask = |vc: &mut gpui::VisualTestContext, question: &str| -> (String, String) {
        let id = delegate(&baaz, vc, &lead, &root, json!({"task": question, "provider": "codex", "role": "helper"}));
        settle(vc);
        let worker = worker_of(&baaz, vc, &id);
        let out = call(&baaz, vc, &worker, &root, "escalate", json!({"question": question, "options": ["Keep", "Drop"], "to": "person"}));
        assert_eq!(out["ok"], true, "{out}");
        settle(vc);
        (id, worker)
    };
    let (first, _) = ask(vc, "Keep the Tamil drafts?");
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap());
    let lead_rt = runtime(&baaz, vc, &lead);
    let card = vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).expect("the person's card");
    vc.update(|window, cx| view.update(cx, |v, cx| {
        v.clarify.update(cx, |state, cx| state.set_value("Keep them gated at release", window, cx));
        v.answer_question(card.clone(), cx);
    }));
    tally.person_acts();
    settle(vc);
    assert!(sent.lock().unwrap().iter().any(|s| s.0.contains("Keep them gated at release")), "Continue sends the typed words");
    assert_eq!(status_of(&first).status, Status::Running);

    let (second, _) = ask(vc, "Keep question 34?");
    let card = vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).expect("the second card");
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.skip_question(card.clone(), cx)));
    tally.person_acts();
    settle(vc);
    assert_eq!(status_of(&second).status, Status::Running, "Skip settles the escalation");
    assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_of_any()).is_none());
    assert!(sent.lock().unwrap().iter().any(|s| s.0.contains("skipped")), "the worker hears it was skipped");
    tally.assert(2, "R10 (the person's own card)");
    cleanup(&root, state);
}

/// R11 · A scope-only failure, then `amend.scope`: re-judged passed with no
/// worker turn, and the criteria lines stay as the check left them.
#[gpui::test]
#[ignore = "plan 101 stage 5: run with --ignored to see it fail"]
fn r11_a_scope_only_failure_is_rejudged_on_amend_without_a_turn(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = replay(cx, "m35-r11");
    let tally = Tally::default();
    let a = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase A", "provider": "codex", "scope": ["docs/"], "criteria": ["the tests pass"]}));
    settle(vc);
    let folder = status_of(&a).worktree.clone().unwrap();
    std::fs::create_dir_all(std::path::Path::new(&folder).join("docs")).unwrap();
    commit_in(&folder, "docs/plan.md", "plan\n");
    commit_in(&folder, "config.php", "approved by the person\n");
    let worker = worker_of(&baaz, vc, &a);
    call(&baaz, vc, &worker, &root, "report", json!({"result": "done"}));
    settle(vc);
    let t = status_of(&a);
    let verdict = t.verdict.clone().unwrap();
    assert_eq!(verdict["out_of_scope"], json!(["config.php"]), "a scope-only failure is its own state: {verdict}");
    assert_eq!(verdict["criteria"][0]["state"], "met", "the check passed, so its line says so: {verdict}");
    let turns_before = sent.lock().unwrap().len();
    let out = call(&baaz, vc, &lead, &root, "task_send", json!({"task": a, "amend": {"scope": ["docs/", "config.php"]}}));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert_eq!(status_of(&a).status, Status::Passed, "{:?}", status_of(&a).verdict);
    let to_worker = sent.lock().unwrap()[turns_before..].iter().filter(|s| s.1 == folder).count();
    assert_eq!(to_worker, 0, "no worker turn");
    tally.assert(0, "R11");
    cleanup(&root, state);
}

/// R12 · A worker merges its `after` task's branch: that work is not its
/// own, and its scope passes.
#[gpui::test]
#[ignore = "plan 101 stage 5: run with --ignored to see it fail"]
fn r12_merging_an_after_branch_passes_scope(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r12");
    let tally = Tally::default();
    let b = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase B", "provider": "codex", "scope": ["b/"]}));
    settle(vc);
    let b_folder = status_of(&b).worktree.clone().unwrap();
    std::fs::create_dir_all(std::path::Path::new(&b_folder).join("b")).unwrap();
    commit_in(&b_folder, "b/one.css", "b\n");
    let w = worker_of(&baaz, vc, &b);
    call(&baaz, vc, &w, &root, "report", json!({"result": "B"}));
    settle(vc);
    assert_eq!(status_of(&b).status, Status::Passed);
    let c = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase C, on top of B", "provider": "codex", "scope": ["c/"], "after": [b]}));
    settle(vc);
    let c_folder = status_of(&c).worktree.clone().unwrap();
    let b_branch = git(std::path::Path::new(&b_folder), &["rev-parse", "--abbrev-ref", "HEAD"]);
    git(std::path::Path::new(&c_folder), &["-c", "user.name=w", "-c", "user.email=w@example.invalid", "merge", "-q", "--no-edit", &b_branch]);
    std::fs::create_dir_all(std::path::Path::new(&c_folder).join("c")).unwrap();
    commit_in(&c_folder, "c/two.css", "c\n");
    let w = worker_of(&baaz, vc, &c);
    call(&baaz, vc, &w, &root, "report", json!({"result": "C"}));
    settle(vc);
    assert_eq!(status_of(&c).status, Status::Passed, "{:?}", status_of(&c).verdict);
    tally.assert(0, "R12");
    cleanup(&root, state);
}

/// R13 · A task merged by hand: it closes when its work is in `HEAD`, and
/// refuses, naming the paths, when it is not.
#[gpui::test]
#[ignore = "plan 101 stage 2a: run with --ignored to see it fail"]
fn r13_a_task_merged_by_hand_closes_only_when_merged(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r13");
    let tally = Tally::default();
    let stuck = |vc: &mut gpui::VisualTestContext, file: &str| -> (String, String) {
        let id = delegate(&baaz, vc, &lead, &root, json!({"task": format!("Write {file}"), "provider": "codex", "budget": {"tokens": 1}}));
        settle(vc);
        let folder = status_of(&id).worktree.clone().unwrap();
        commit_in(&folder, file, "work\n");
        let w = worker_of(&baaz, vc, &id);
        let rt = runtime(&baaz, vc, &w);
        super::goals::finish_turn(&rt, vc, 1, "done");
        settle(vc);
        tick(&baaz, vc, crate::orchestra::now());
        assert_eq!(status_of(&id).status, Status::NeedsYou);
        (id, folder)
    };
    let (merged, folder) = stuck(vc, "b4.css");
    let branch = git(std::path::Path::new(&folder), &["rev-parse", "--abbrev-ref", "HEAD"]);
    // The lead squashes it in by hand, as M3.5's lead did.
    git(&root, &["merge", "-q", "--squash", &branch]);
    git(&root, &["commit", "-qm", "Phase B4 by hand"]);
    let out = call(&baaz, vc, &lead, &root, "task_merged", json!({"task": merged}));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    assert!(status_of(&merged).status.settled(), "closed: {:?}", status_of(&merged).status);
    let (not_merged, _) = stuck(vc, "c.css");
    let out = call(&baaz, vc, &lead, &root, "task_merged", json!({"task": not_merged}));
    assert!(out["ok"] == false && out.to_string().contains("c.css"), "refused, naming the path: {out}");
    tally.assert(0, "R13");
    cleanup(&root, state);
}

/// R14 · A review reports "hold, 2 P0": never worded passed, the reviewed
/// criteria read not met, and a land names them.
#[gpui::test]
#[ignore = "plan 101 stage 4a: run with --ignored to see it fail"]
fn r14_a_review_that_holds_is_never_worded_passed(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, sent) = replay(cx, "m35-r14");
    let tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase C", "title": "Phase C", "provider": "codex", "criteria": ["the tests pass", "the reviewer finds one primary button per screen"]}));
    settle(vc);
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "hero.css", "a {}\n");
    let w = worker_of(&baaz, vc, &write);
    call(&baaz, vc, &w, &root, "report", json!({"result": "C done"}));
    settle(vc);
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase C", "title": "Review Phase C", "provider": "codex", "role": "reviewer", "after": [write]}));
    settle(vc);
    let w = worker_of(&baaz, vc, &review);
    let out = call(&baaz, vc, &w, &root, "report", json!({
        "result": "Hold Phase C", "outcome": "hold",
        "findings": [
            {"severity": "P0", "criterion": "2", "where": "/temples/x hero", "evidence": "two filled primaries"},
            {"severity": "P0", "criterion": "2", "where": "/trip", "evidence": "commands at the bottom as links"}
        ]
    }));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    let status = call(&baaz, vc, &lead, &root, "task_status", json!({"task": review}));
    let row = status["result"]["tasks"][0].to_string();
    assert!(row.contains("hold") && row.contains("2 P0"), "{row}");
    assert!(wakes(&sent).iter().all(|w| !w.contains("Review Phase C (codex, reviewer): passed")), "{:#?}", wakes(&sent));
    assert_eq!(status_of(&write).verdict.unwrap()["criteria"][1]["state"], "not met");
    let out = call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [write]}));
    assert!(out["ok"] == false && out.to_string().contains("accept_unreviewed"), "{out}");
    tally.assert(0, "R14");
    cleanup(&root, state);
}

/// R15 · A screen criterion the writer claims met is not proven until a
/// reviewer cites a capture it was given.
#[gpui::test]
#[ignore = "plan 101 stage 4a: run with --ignored to see it fail"]
fn r15_a_screen_criterion_is_not_proven_by_the_writers_word(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r15");
    let tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Calm hero", "provider": "codex", "criteria": [{"text": "no box inside a box on the trip sheet", "proof": "screen"}]}));
    settle(vc);
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "trip.css", "a {}\n");
    let w = worker_of(&baaz, vc, &write);
    call(&baaz, vc, &w, &root, "report", json!({"result": "calm", "criteria": [{"criterion": "1", "met": true, "evidence": "I looked"}]}));
    settle(vc);
    let line = status_of(&write).verdict.unwrap()["criteria"][0].clone();
    assert_eq!(line["state"], "not proven", "{line}");
    assert!(line["by"].as_str().unwrap_or_default().contains("capture"), "{line}");
    tally.assert(0, "R15");
    cleanup(&root, state);
}

/// R16 · A reviewer delegated with `reviews:` and no `after` opens in the
/// writer's worktree, with the diff as an input.
#[gpui::test]
#[ignore = "plan 101 stage 4a: run with --ignored to see it fail"]
fn r16_a_reviewer_with_reviews_opens_on_the_writers_work(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _sent) = replay(cx, "m35-r16");
    let tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase A", "provider": "codex"}));
    settle(vc);
    let folder = status_of(&write).worktree.clone().unwrap();
    commit_in(&folder, "check-guide.mjs", "audit\n");
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase A", "provider": "codex", "role": "reviewer", "reviews": write}));
    settle(vc);
    let reviewer = worker_of(&baaz, vc, &review);
    let rt = runtime(&baaz, vc, &reviewer);
    let place = vc.update(|_, cx| rt.read(cx).workspace_path().to_owned());
    let real = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    assert_eq!(real(&place), real(&folder), "the reviewer reads the writer's worktree");
    let inputs = status_of(&review).inputs;
    assert!(inputs.iter().any(|i| i.contains("check-guide.mjs") && i.contains("+audit")), "the diff is an input: {inputs:?}");
    tally.assert(0, "R16");
    cleanup(&root, state);
}

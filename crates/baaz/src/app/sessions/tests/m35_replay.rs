//! Plan 101 §3: an offline replay of Acme M3.5 (23–24 Dec 2026). Each
//! scenario is one failure from that run, rebuilt on the scripted provider
//! in a temp git repository: a scripted lead, scripted workers, no CLI and
//! no network (rule 4). The test plays only what a person would decide.
//!
//! Written in Stage 0 with every scenario failing, each marked `#[ignore]`
//! with its stage so the gate stays green (`cargo test -p baaz m35_replay
//! -- --ignored` shows them failing); each stage of plan 101 removes the
//! mark from its own scenarios and turns them green (R1–R2, R9–R10: stage 3;
//! R3–R5, R13, R17: 2a; R6–R8: 1; R11–R12: 5; R14–R16: 4a).
//!
//! §3's final assertion — the person acts only on R3's yes, and Baaz, not
//! the test, sends every wake — is each scenario's closing
//! [`Tally::assert`]. It counts two things: the cards Baaz put in front of
//! the person (approvals and escalation cards in the lead, looked at after
//! every step), and what the test did as the person. R9's one question goes
//! up to the lead, never to the person (plan 101 F6: `escalate` defaults to
//! the lead), so it counts no card. R7's card is the person agreeing to a
//! changed project check, and R8's the person agreeing to the project's
//! setup: M3.5 asked both, and they are the run's to ask. R10 exercises the
//! person's own card controls, so its cards and answers are the person's by
//! design. Wakes are read from what was submitted to the lead's own session
//! (`recording_factory_to`), so a message to a worker never counts as one.

use super::checkpoints::{cleanup, folder, git, session_with};
use super::orchestra::{commit_in, settle, status_of, worker_of};
use super::undo::{pane_call, recording_factory_to, reply, Sent};
use super::*;
use baaz_core::tasks::Status;
use serde_json::{json, Value};

/// What was put in front of the person, and what the test did as them.
#[derive(Default)]
struct Tally {
    /// Card ids Baaz showed in the lead (approvals, escalation cards),
    /// each counted once.
    cards: std::collections::BTreeSet<String>,
    /// Answers and clicks the test made as the person. This half is the
    /// test's own count, so it records the scenario's design rather than
    /// testing Baaz; the cards half is what can fail.
    acts: usize,
}

impl Tally {
    /// Settle the background work, then note every card up in the lead.
    fn step(&mut self, baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, lead: &str) {
        settle(vc);
        self.look(baaz, vc, lead);
    }

    fn look(&mut self, baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, lead: &str) {
        for (id, _) in super::agent_limits::cards(baaz, vc, lead) {
            self.cards.insert(id);
        }
        let rt = runtime(baaz, vc, lead);
        for id in vc.update(|_, cx| rt.read(cx).asks.escalation_cards()) {
            self.cards.insert(id);
        }
    }

    fn person_acts(&mut self) {
        self.acts += 1;
    }

    /// §3's final assertion for one scenario.
    fn assert(&self, cards: usize, acts: usize, scenario: &str) {
        assert_eq!(self.cards.len(), cards, "{scenario}: Baaz asked the person {} times ({:?}); the run allows {cards}", self.cards.len(), self.cards);
        assert_eq!(self.acts, acts, "{scenario}: the person acted {} times; the run allows {acts}", self.acts);
    }
}

/// Everything submitted (or steered, as "(steered) …") to `session`.
fn sent_to(to: &Sent, session: &str) -> Vec<String> {
    to.lock().unwrap().iter().filter(|s| s.0 == session).map(|s| s.1.clone()).collect()
}

/// The wakes Baaz submitted to the lead's own session.
fn wakes(to: &Sent, lead: &str) -> Vec<String> {
    sent_to(to, lead).into_iter().filter(|t| t.starts_with("From Baaz (not the user)")).collect()
}

/// A repository whose project check is `true` and agreed, so a committed
/// change passes it. Returns the harness pieces and the per-session record.
fn replay<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> (ReplayState, std::path::PathBuf, gpui::Entity<Harness>, &'a mut gpui::VisualTestContext, String, Sent) {
    let state = hermetic_state(name);
    let root = folder(&state.2, true);
    std::fs::create_dir_all(root.join(".baaz")).unwrap();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\n").unwrap();
    crate::project_run::Declared::Check.agree(&root, "true").unwrap();
    git(&root, &["add", "-A"]);
    git(&root, &["commit", "-qm", "check"]);
    let (factory, _sent, to) = recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    (state, root, baaz, vc, lead, to)
}

type ReplayState = (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, std::path::PathBuf);

fn call(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str, root: &std::path::Path, tool: &str, params: Value) -> Value {
    reply(&pane_call(baaz, vc, session, root, tool, params))
}

/// A tool call that must be taken.
fn ok(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str, root: &std::path::Path, tool: &str, params: Value) -> Value {
    let out = call(baaz, vc, session, root, tool, params);
    assert_eq!(out["ok"], true, "{tool}: {out}");
    out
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
    ok(baaz, vc, lead, root, "delegate", body)["result"]["task"].as_str().unwrap().to_owned()
}

/// The task's worker reports `body`; the report must be taken.
fn report(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, task: &str, root: &std::path::Path, body: Value) {
    let worker = worker_of(baaz, vc, task);
    ok(baaz, vc, &worker, root, "report", body);
}

fn runtime(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str) -> gpui::Entity<crate::session::SessionRuntime> {
    vc.update(|_, cx| baaz.read(cx).registry.find_runtime(baaz.read(cx).active.as_ref(), session, cx).expect("live"))
}

fn tick(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, at: i64) {
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.stall_tick(at, cx)));
    settle(vc);
}

/// Baaz stops a worker whose budget was spent at `at`: it is told to finish
/// up (stage 2b), and its few minutes pass without a report.
fn stop_at_limit(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, at: i64) {
    tick(baaz, vc, at);
    tick(baaz, vc, at + baaz_core::tasks::GRACE_MS);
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
fn r01_a_review_reporting_while_a_writer_runs_wakes_the_lead(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r01");
    let mut tally = Tally::default();
    let _writer = delegate(&baaz, vc, &lead, &root, json!({"task": "[hold 1200000] Phase B", "title": "Phase B", "provider": "codex"}));
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase A", "title": "Review Phase A", "provider": "codex", "role": "reviewer"}));
    tally.step(&baaz, vc, &lead);
    report(&baaz, vc, &review, &root, json!({"result": "no P0", "outcome": "accept"}));
    tally.step(&baaz, vc, &lead);
    let woken = wakes(&to, &lead);
    assert_eq!(woken.len(), 1, "one wake while the writer still runs: {woken:#?}");
    assert!(woken[0].contains("Review Phase A"), "names the review: {}", woken[0]);
    tally.assert(0, 0, "R1");
    cleanup(&root, state);
}

/// R2 · Three tasks settle while the lead is mid-turn: nothing is pushed
/// into that turn, and when it ends one wake names all three.
#[gpui::test]
fn r02_three_settles_mid_turn_give_one_wake_naming_all(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r02");
    let mut tally = Tally::default();
    let _writer = delegate(&baaz, vc, &lead, &root, json!({"task": "[hold 1200000] Phase C", "provider": "codex"}));
    let titles = ["Read the plan", "Read the tests", "Read the CSS"];
    let ids: Vec<String> = titles.iter().map(|t| delegate(&baaz, vc, &lead, &root, json!({"task": t, "title": t, "provider": "codex", "role": "helper"}))).collect();
    tally.step(&baaz, vc, &lead);
    let lead_rt = runtime(&baaz, vc, &lead);
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.send_or_queue("planning the next phase".into(), cx)));
    vc.run_until_parked();
    assert!(vc.update(|_, cx| lead_rt.read(cx).turn.busy()), "the lead is mid-turn");
    assert!(sent_to(&to, &lead).iter().any(|t| t.contains("planning the next phase")), "the record sees the lead's own turn");
    let before = sent_to(&to, &lead).len();
    for id in &ids {
        report(&baaz, vc, id, &root, json!({"result": "read"}));
        tally.step(&baaz, vc, &lead);
    }
    assert!(vc.update(|_, cx| lead_rt.read(cx).turn.busy()), "the three settled while the lead's turn still ran");
    assert_eq!(sent_to(&to, &lead).len(), before, "nothing is submitted or steered into the lead's running turn: {:#?}", sent_to(&to, &lead));
    // The lead's turn ends (the scripted lane pumps no events of its own,
    // so the test folds the end as the provider would).
    super::goals::finish_turn(&lead_rt, vc, 1, "Planned.");
    tally.step(&baaz, vc, &lead);
    let woken = wakes(&to, &lead);
    assert_eq!(woken.len(), 1, "one wake for three settles, once the turn ended: {woken:#?}");
    assert!(titles.iter().all(|t| woken[0].contains(t)), "{}", woken[0]);
    tally.assert(0, 0, "R2");
    cleanup(&root, state);
}

/// R3 · A writer stops at its budget with commits and a green check: the
/// verdict holds both, one yes lands it, and the chained review starts.
#[gpui::test]
fn r03_a_budget_stop_keeps_the_judged_work_and_one_yes_lands_it(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r03");
    let mut tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase A", "title": "Phase A", "provider": "codex", "criteria": ["the tests pass"], "walk": [{"name": "Home", "path": "/"}], "budget": {"tokens": 1}}));
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase A", "provider": "codex", "role": "reviewer", "after": [write]}));
    tally.step(&baaz, vc, &lead);
    let writer = worker_of(&baaz, vc, &write);
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "phase-a.md", "done\n");
    let rt = runtime(&baaz, vc, &writer);
    super::goals::finish_turn(&rt, vc, 1, "Phase A is committed.");
    tally.step(&baaz, vc, &lead);
    stop_at_limit(&baaz, vc, crate::orchestra::now());
    tally.look(&baaz, vc, &lead);
    let t = status_of(&write);
    assert_eq!(t.status, Status::NeedsYou, "{:?}", t.verdict);
    let verdict = t.verdict.clone().unwrap();
    assert_eq!(verdict["judged"]["commits"], 1, "the stop judged what is committed: {verdict}");
    assert_eq!(verdict["judged"]["passed"], true, "and ran the check: {verdict}");
    assert!(verdict["judged"]["screens"]["problem"].as_str().is_some_and(|why| why.contains("screens_walk")), "and says its screens were not captured: {verdict}");
    let waiting = pane_call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [write]}));
    tally.step(&baaz, vc, &lead);
    let asked = super::agent_limits::cards(&baaz, vc, &lead);
    assert!(asked.len() == 1 && asked[0].1.contains("Phase A"), "one card, about Phase A: {asked:?}");
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    tally.person_acts();
    tally.step(&baaz, vc, &lead);
    let _ = answer_within(&waiting, vc, 10);
    assert!(root.join("phase-a.md").exists(), "landed");
    assert_eq!(status_of(&write).status, Status::Landed);
    let r = status_of(&review);
    assert!(r.status == Status::Running && r.worker_session.is_some(), "the chained review starts: {:?}", r.status);
    tally.assert(1, 1, "R3");
    cleanup(&root, state);
}

/// R4 · A writer stops at its time limit with two uncommitted files: they
/// are in a preserved ref the verdict names, and nothing is committed on the
/// worker's branch for them.
#[gpui::test]
fn r04_a_time_stop_preserves_uncommitted_files_in_a_ref(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r04");
    let mut tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "[hold 1200000] Phase C", "provider": "codex", "budget": {"minutes": 1}}));
    tally.step(&baaz, vc, &lead);
    let folder = status_of(&write).worktree.clone().expect("a worktree");
    commit_in(&folder, "c1.css", "a {}\n");
    std::fs::write(std::path::Path::new(&folder).join("c5.css"), "b {}\n").unwrap();
    std::fs::write(std::path::Path::new(&folder).join("shots.mjs"), "// three widths\n").unwrap();
    let at = status_of(&write).started_at.unwrap() + 60_000;
    stop_at_limit(&baaz, vc, at);
    tally.look(&baaz, vc, &lead);
    let t = status_of(&write);
    assert_eq!(t.status, Status::NeedsYou);
    let verdict = t.verdict.unwrap();
    let reference = verdict["preserved"]["ref"].as_str().unwrap_or_default().to_owned();
    assert!(reference.starts_with("refs/baaz/preserved/"), "the verdict names the ref: {verdict}");
    let files: Vec<&str> = verdict["preserved"]["files"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    assert!(files.contains(&"c5.css") && files.contains(&"shots.mjs"), "{verdict}");
    assert_eq!(git(&root, &["show", &format!("{reference}:c5.css")]), "b {}");
    let branch = git(std::path::Path::new(&folder), &["rev-parse", "--abbrev-ref", "HEAD"]);
    assert_eq!(git(&root, &["log", "--format=%s", "-1", &branch]), "c1.css", "nothing was committed on the worker's branch");
    tally.assert(0, 0, "R4");
    cleanup(&root, state);
}

/// R5 · A reviewer stops at its budget: its last words are its report and
/// reach the lead in the wake (M3.5: 11.7M tokens of findings lost).
#[gpui::test]
fn r05_a_stopped_reviewers_last_words_are_its_report(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r05");
    let mut tally = Tally::default();
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase C", "provider": "codex", "role": "reviewer", "budget": {"tokens": 1}}));
    tally.step(&baaz, vc, &lead);
    let reviewer = worker_of(&baaz, vc, &review);
    let rt = runtime(&baaz, vc, &reviewer);
    super::goals::finish_turn(&rt, vc, 1, "Hold: P0 the trip sheet draws a box inside a box.");
    tally.step(&baaz, vc, &lead);
    stop_at_limit(&baaz, vc, crate::orchestra::now());
    tally.look(&baaz, vc, &lead);
    let report = status_of(&review).report.unwrap_or(Value::Null);
    assert!(report["result"].as_str().unwrap_or_default().contains("box inside a box"), "its last words are its report: {report}");
    assert!(wakes(&to, &lead).iter().any(|w| w.contains("box inside a box")), "{:#?}", wakes(&to, &lead));
    tally.assert(0, 0, "R5");
    cleanup(&root, state);
}

/// R6 · A change of 300 binary files lands; a land refused for a conflict
/// keeps the worktree.
#[gpui::test]
fn r06_three_hundred_binary_files_land_and_a_refused_land_keeps_the_worktree(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r06");
    let mut tally = Tally::default();
    let big = delegate(&baaz, vc, &lead, &root, json!({"task": "Baselines", "provider": "codex"}));
    tally.step(&baaz, vc, &lead);
    let folder = status_of(&big).worktree.clone().unwrap();
    let dir = std::path::Path::new(&folder);
    std::fs::create_dir_all(dir.join("baseline")).unwrap();
    for n in 0..300 {
        write_random(dir, &format!("baseline/{n:03}.png"), 20_000, n);
    }
    commit_in(&folder, "baseline/README", "300 images\n");
    report(&baaz, vc, &big, &root, json!({"result": "300 baselines"}));
    tally.step(&baaz, vc, &lead);
    assert_eq!(status_of(&big).status, Status::Passed, "{:?}", status_of(&big).verdict);
    let out = ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [big]}));
    assert!(out["result"]["steps"][0]["landed"].is_string(), "{out}");
    assert!(root.join("baseline/299.png").exists());
    assert_eq!(git(&root, &["status", "--porcelain"]), "");

    let clash = delegate(&baaz, vc, &lead, &root, json!({"task": "Change a.txt", "provider": "codex"}));
    tally.step(&baaz, vc, &lead);
    let folder = status_of(&clash).worktree.clone().unwrap();
    commit_in(&folder, "a.txt", "theirs\n");
    report(&baaz, vc, &clash, &root, json!({"result": "changed"}));
    tally.step(&baaz, vc, &lead);
    std::fs::write(root.join("a.txt"), "ours\n").unwrap();
    git(&root, &["commit", "-qam", "ours"]);
    let out = call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [clash]}));
    assert!(out["result"]["steps"][0]["conflict"].is_array(), "{out}");
    assert!(std::path::Path::new(&folder).join("a.txt").exists(), "a refused land keeps the worktree");
    tally.assert(0, 0, "R6");
    cleanup(&root, state);
}

/// R7 · `task_land` twice while the first waits: the second says it is
/// already landing; one card; the tree stays clean and the change is in
/// `HEAD` once.
#[gpui::test]
fn r07_a_second_land_while_the_first_waits_says_already_landing(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r07");
    let mut tally = Tally::default();
    let fix = delegate(&baaz, vc, &lead, &root, json!({"task": "The P1 fix", "provider": "codex"}));
    tally.step(&baaz, vc, &lead);
    commit_in(status_of(&fix).worktree.as_deref().unwrap(), "check-guide.mjs", "fixed\n");
    report(&baaz, vc, &fix, &root, json!({"result": "fixed"}));
    tally.step(&baaz, vc, &lead);
    assert_eq!(status_of(&fix).status, Status::Passed);
    // The project's check changed since it was agreed: the land asks.
    std::fs::write(root.join(".baaz/project.toml"), "check = \"test -f a.txt\"\n").unwrap();
    git(&root, &["commit", "-qam", "a new check"]);
    let first = pane_call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [fix]}));
    let second = pane_call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [fix]}));
    let answered = answer_within(&second, vc, 3).expect("the second land answers at once");
    assert!(answered["result"]["already_landing"].is_string(), "{answered}");
    tally.look(&baaz, vc, &lead);
    // The lead ends its turn, as the answer asks: the card stays up.
    super::orchestra::end_turn(&baaz, vc, &lead);
    tally.look(&baaz, vc, &lead);
    assert_eq!(super::agent_limits::cards(&baaz, vc, &lead).len(), 1, "one card for one check, past the turn that asked");
    super::agent_limits::answer(&baaz, vc, &lead, "once");
    tally.person_acts();
    tally.step(&baaz, vc, &lead);
    let _ = answer_within(&first, vc, 10);
    assert_eq!(status_of(&fix).status, Status::Landed);
    assert_eq!(git(&root, &["status", "--porcelain"]), "", "the lead folder is clean after the land");
    assert_eq!(git(&root, &["log", "--format=%s", "--", "check-guide.mjs"]).lines().count(), 1, "the change is in HEAD once");
    assert_eq!(std::fs::read_to_string(root.join("check-guide.mjs")).unwrap(), "fixed\n");
    tally.assert(1, 1, "R7");
    cleanup(&root, state);
}

/// R8 · The first `delegate` needs the project's setup agreed: it answers
/// `waiting_for_you` within seconds, and `task_status` says the same.
#[gpui::test]
fn r08_the_first_delegate_says_it_waits_for_the_person(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r08");
    let mut tally = Tally::default();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\nsetup = \"true\"\n").unwrap();
    git(&root, &["commit", "-qam", "setup"]);
    let rx = pane_call(&baaz, vc, &lead, &root, "delegate", json!({"task": "Phase A", "provider": "codex"}));
    let out = answer_within(&rx, vc, 3).expect("delegate answers within seconds");
    assert!(out["result"]["waiting_for_you"].as_str().unwrap_or_default().contains("setup"), "delegate names the person's step: {out}");
    let task = out["result"]["task"].as_str().unwrap().to_owned();
    tally.step(&baaz, vc, &lead);
    let status = ok(&baaz, vc, &lead, &root, "task_status", json!({"task": task}));
    let row = &status["result"]["tasks"][0];
    assert_eq!(row["status"], "waiting_for_you", "{row}");
    assert!(row["waiting_for_you"].as_str().unwrap_or_default().contains("setup"), "{row}");
    // The setup card is up for the person to answer later, past the turn
    // that asked; nothing else asks.
    super::orchestra::end_turn(&baaz, vc, &lead);
    tally.look(&baaz, vc, &lead);
    assert_eq!(super::agent_limits::cards(&baaz, vc, &lead).len(), 1, "the card outlives the turn");
    tally.assert(1, 0, "R8");
    cleanup(&root, state);
}

/// R9 · A worker escalates and the lead answers with `task_send`: the task
/// runs again, nothing is left open, and `report` is accepted. The question
/// goes to the lead (the default), so the person is not asked.
#[gpui::test]
fn r09_the_lead_answers_an_escalation_with_task_send(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r09");
    let mut tally = Tally::default();
    let de = delegate(&baaz, vc, &lead, &root, json!({"task": "Phases D and E", "title": "Phases D and E", "provider": "codex", "role": "helper"}));
    tally.step(&baaz, vc, &lead);
    let worker = worker_of(&baaz, vc, &de);
    ok(&baaz, vc, &worker, &root, "escalate", json!({"question": "Is tests/Support/schedule.php in scope?", "options": ["Yes", "No"]}));
    tally.step(&baaz, vc, &lead);
    assert_ne!(status_of(&de).status, Status::Running, "the task waits on its question");
    assert!(wakes(&to, &lead).iter().any(|w| w.contains("schedule.php")), "the lead hears the question: {:#?}", wakes(&to, &lead));
    ok(&baaz, vc, &lead, &root, "task_send", json!({"task": de, "text": "Yes: the row wins over my list."}));
    tally.step(&baaz, vc, &lead);
    assert_eq!(status_of(&de).status, Status::Running, "the answer resolves the escalation");
    assert!(sent_to(&to, &worker).iter().any(|t| t.contains("the row wins")), "the worker hears the answer");
    let lead_rt = runtime(&baaz, vc, &lead);
    assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_cards()).is_empty(), "no escalation is left open in the lead");
    report(&baaz, vc, &de, &root, json!({"result": "D and E done"}));
    tally.assert(0, 0, "R9");
    cleanup(&root, state);
}

/// R10 · On the person's own card: Continue with typed text and nothing
/// ticked reaches the worker; Skip on an escalation settles it and the
/// worker hears.
#[gpui::test]
fn r10_continue_with_typed_text_and_skip_both_reach_the_worker(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r10");
    let mut tally = Tally::default();
    let lead_rt = runtime(&baaz, vc, &lead);
    let ask = |vc: &mut gpui::VisualTestContext, tally: &mut Tally, question: &str| -> (String, String, String) {
        let id = delegate(&baaz, vc, &lead, &root, json!({"task": question, "provider": "codex", "role": "helper"}));
        tally.step(&baaz, vc, &lead);
        let worker = worker_of(&baaz, vc, &id);
        ok(&baaz, vc, &worker, &root, "escalate", json!({"question": question, "options": ["Keep", "Drop"], "to": "person"}));
        tally.step(&baaz, vc, &lead);
        let card = vc.update(|_, cx| lead_rt.read(cx).asks.escalation_cards()).into_iter().next().expect("the person's card");
        (id, worker, card)
    };
    let (first, worker, card) = ask(vc, &mut tally, "Keep the Tamil drafts?");
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap());
    vc.update(|window, cx| view.update(cx, |v, cx| {
        v.clarify.update(cx, |state, cx| state.set_value("Keep them gated at release", window, cx));
        v.answer_question(card.clone(), window, cx);
    }));
    tally.person_acts();
    tally.step(&baaz, vc, &lead);
    assert!(sent_to(&to, &worker).iter().any(|t| t.contains("Keep them gated at release")), "Continue sends the typed words to the worker");
    assert_eq!(status_of(&first).status, Status::Running);

    let (second, worker, card) = ask(vc, &mut tally, "Keep question 34?");
    vc.update(|_, cx| lead_rt.update(cx, |rt, cx| rt.skip_question(card.clone(), cx)));
    tally.person_acts();
    tally.step(&baaz, vc, &lead);
    assert_eq!(status_of(&second).status, Status::Running, "Skip settles the escalation");
    assert!(vc.update(|_, cx| lead_rt.read(cx).asks.escalation_cards()).is_empty());
    assert!(sent_to(&to, &worker).iter().any(|t| t.contains("skipped")), "the worker hears it was skipped");
    tally.assert(2, 2, "R10 (the person's own card)");
    cleanup(&root, state);
}

/// R11 · A scope-only failure, then `amend.scope`: re-judged passed with no
/// worker turn, and the criteria lines stay as the check left them.
#[gpui::test]
fn r11_a_scope_only_failure_is_rejudged_on_amend_without_a_turn(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r11");
    let mut tally = Tally::default();
    let a = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase A", "provider": "codex", "scope": ["docs/"], "criteria": ["the tests pass"]}));
    tally.step(&baaz, vc, &lead);
    let worker = worker_of(&baaz, vc, &a);
    let folder = status_of(&a).worktree.clone().unwrap();
    std::fs::create_dir_all(std::path::Path::new(&folder).join("docs")).unwrap();
    commit_in(&folder, "docs/plan.md", "plan\n");
    commit_in(&folder, "config.php", "approved by the person\n");
    report(&baaz, vc, &a, &root, json!({"result": "done"}));
    tally.step(&baaz, vc, &lead);
    let verdict = status_of(&a).verdict.unwrap();
    assert_eq!(verdict["out_of_scope"], json!(["config.php"]), "a scope-only failure is its own state: {verdict}");
    assert_eq!(verdict["criteria"][0]["state"], "met", "the check passed, so its line says so: {verdict}");
    let lines = verdict["criteria"].clone();
    let turns_before = sent_to(&to, &worker).len();
    assert_eq!(call(&baaz, vc, &lead, &root, "task_send", json!({"task": a, "amend": {"scope": null}}))["ok"], false, "no list is not any file");
    // As the lead sent it: the criteria again, and a word with it.
    let out = ok(&baaz, vc, &lead, &root, "task_send", json!({"task": a, "text": "Amended the Phase A scope", "amend": {"scope": ["docs/", "config.php"], "criteria": ["the tests pass"], "budget": {}}}));
    assert!(out.to_string().contains("was not sent your message"), "{out}");
    tally.step(&baaz, vc, &lead);
    let t = status_of(&a);
    assert_eq!(t.status, Status::Passed, "{:?}", t.verdict);
    assert_eq!(t.verdict.unwrap()["criteria"], lines, "the criteria lines are as the check left them");
    assert_eq!(sent_to(&to, &worker).len(), turns_before, "no worker turn");
    tally.assert(0, 0, "R11");
    cleanup(&root, state);
}

/// R12 · A worker merges its `after` task's branch: that work is not its
/// own, and its scope passes; its own stray file still fails it.
#[gpui::test]
fn r12_merging_an_after_branch_passes_scope(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r12");
    let mut tally = Tally::default();
    let b = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase B", "provider": "codex", "scope": ["b/"]}));
    tally.step(&baaz, vc, &lead);
    let b_folder = status_of(&b).worktree.clone().unwrap();
    std::fs::create_dir_all(std::path::Path::new(&b_folder).join("b")).unwrap();
    commit_in(&b_folder, "b/one.css", "b\n");
    report(&baaz, vc, &b, &root, json!({"result": "B"}));
    tally.step(&baaz, vc, &lead);
    assert_eq!(status_of(&b).status, Status::Passed);
    let b_branch = git(std::path::Path::new(&b_folder), &["rev-parse", "--abbrev-ref", "HEAD"]);
    let on_b = |vc: &mut gpui::VisualTestContext, tally: &mut Tally, stray: bool| -> (Status, Value) {
        let c = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase C, on top of B", "provider": "codex", "scope": ["c/"], "after": [b]}));
        tally.step(&baaz, vc, &lead);
        let c_folder = status_of(&c).worktree.clone().unwrap();
        git(std::path::Path::new(&c_folder), &["-c", "user.name=w", "-c", "user.email=w@example.invalid", "merge", "-q", "--no-edit", &b_branch]);
        std::fs::create_dir_all(std::path::Path::new(&c_folder).join("c")).unwrap();
        commit_in(&c_folder, "c/two.css", "c\n");
        if stray {
            commit_in(&c_folder, "d.txt", "not mine to change\n");
        }
        report(&baaz, vc, &c, &root, json!({"result": "C"}));
        tally.step(&baaz, vc, &lead);
        let t = status_of(&c);
        (t.status, t.verdict.unwrap_or(Value::Null))
    };
    let (status, verdict) = on_b(vc, &mut tally, false);
    assert_eq!(status, Status::Passed, "{verdict}");
    let (status, verdict) = on_b(vc, &mut tally, true);
    assert_ne!(status, Status::Passed, "its own stray file still fails it: {verdict}");
    let said = verdict.to_string();
    assert!(said.contains("d.txt") && !said.contains("b/one.css"), "only its own stray file fails it: {verdict}");

    // Told to merge it by a message, not by `after`; the merged work then
    // moved on, and a file of the merged work put back as it was is its own.
    let c = delegate(&baaz, vc, &lead, &root, json!({"task": "Final fix", "title": "Final fix", "provider": "codex", "scope": ["c/"]}));
    tally.step(&baaz, vc, &lead);
    let c_folder = status_of(&c).worktree.clone().unwrap();
    git(std::path::Path::new(&c_folder), &["-c", "user.name=w", "-c", "user.email=w@example.invalid", "merge", "-q", "--no-edit", &b_branch]);
    std::fs::create_dir_all(std::path::Path::new(&c_folder).join("c")).unwrap();
    commit_in(&c_folder, "c/three.css", "c\n");
    commit_in(&b_folder, "b/one.css", "b, later\n");
    report(&baaz, vc, &c, &root, json!({"result": "C"}));
    tally.step(&baaz, vc, &lead);
    let t = status_of(&c);
    assert_eq!(t.status, Status::Passed, "{:?}", t.verdict);
    assert_eq!(t.verdict.as_ref().unwrap().get("brings_in"), None, "B passed, and the stray sibling that merged it too is not in here");
    commit_in(&c_folder, "b/one.css", "mine\n");
    let own = crate::orchestra::own_changes(&t, t.base.as_deref().unwrap(), Some(std::path::Path::new(&root))).unwrap();
    assert_eq!(own, ["b/one.css", "c/three.css"], "edited after the merge");
    tally.assert(0, 0, "R12");
    cleanup(&root, state);
}

/// R13 · A task merged by hand: it closes when its work is in `HEAD` (a
/// squash, or a real merge), and refuses, naming the paths, when it is not.
#[gpui::test]
fn r13_a_task_merged_by_hand_closes_only_when_merged(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r13");
    let mut tally = Tally::default();
    let stuck = |vc: &mut gpui::VisualTestContext, tally: &mut Tally, file: &str| -> (String, String) {
        let id = delegate(&baaz, vc, &lead, &root, json!({"task": format!("Write {file}"), "provider": "codex", "budget": {"tokens": 1}}));
        tally.step(&baaz, vc, &lead);
        let folder = status_of(&id).worktree.clone().unwrap();
        commit_in(&folder, file, "work\n");
        let w = worker_of(&baaz, vc, &id);
        let rt = runtime(&baaz, vc, &w);
        super::goals::finish_turn(&rt, vc, 1, "done");
        tally.step(&baaz, vc, &lead);
        stop_at_limit(&baaz, vc, crate::orchestra::now());
        tally.look(&baaz, vc, &lead);
        assert_eq!(status_of(&id).status, Status::NeedsYou);
        let branch = git(std::path::Path::new(&folder), &["rev-parse", "--abbrev-ref", "HEAD"]);
        (id, branch)
    };
    // The lead squashes one in by hand, as M3.5's lead did…
    let (squashed, branch) = stuck(vc, &mut tally, "b4.css");
    git(&root, &["merge", "-q", "--squash", &branch]);
    git(&root, &["commit", "-qm", "Phase B4 by hand"]);
    ok(&baaz, vc, &lead, &root, "task_merged", json!({"task": squashed}));
    tally.step(&baaz, vc, &lead);
    assert!(status_of(&squashed).status.settled(), "closed: {:?}", status_of(&squashed).status);
    // …and merges another for real.
    let (merged, branch) = stuck(vc, &mut tally, "c.css");
    git(&root, &["merge", "-q", "--no-ff", "--no-edit", &branch]);
    ok(&baaz, vc, &lead, &root, "task_merged", json!({"task": merged}));
    tally.step(&baaz, vc, &lead);
    assert!(status_of(&merged).status.settled(), "closed: {:?}", status_of(&merged).status);
    let (not_merged, _) = stuck(vc, &mut tally, "e.css");
    let out = call(&baaz, vc, &lead, &root, "task_merged", json!({"task": not_merged}));
    assert!(out["ok"] == false && out.to_string().contains("e.css"), "refused, naming the path: {out}");
    assert_eq!(status_of(&not_merged).status, Status::NeedsYou);
    tally.assert(0, 0, "R13");
    cleanup(&root, state);
}

/// R17 · A writer stops part way: `delegate` with `base` goes on from its
/// branch (M3.5's was cut from the project, and the lead had to tell it to
/// merge). It is told where the uncommitted file is, is judged on what it
/// adds, and its land brings both in and closes the first task.
#[gpui::test]
fn r17_a_continuation_starts_on_the_stopped_workers_branch(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r17");
    let mut tally = Tally::default();
    let first = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase C", "title": "Phase C", "provider": "codex", "budget": {"tokens": 1}}));
    tally.step(&baaz, vc, &lead);
    let folder = status_of(&first).worktree.clone().unwrap();
    commit_in(&folder, "c1.css", "a {}\n");
    std::fs::write(std::path::Path::new(&folder).join("c5.css"), "b {}\n").unwrap();
    // While it runs there is nothing settled to go on from.
    let early = call(&baaz, vc, &lead, &root, "delegate", json!({"task": "Finish it", "provider": "codex", "base": first}));
    assert!(early["ok"] == false && early.to_string().contains("stop it first"), "{early}");
    let w = worker_of(&baaz, vc, &first);
    let rt = runtime(&baaz, vc, &w);
    super::goals::finish_turn(&rt, vc, 1, "Half of it.");
    tally.step(&baaz, vc, &lead);
    stop_at_limit(&baaz, vc, crate::orchestra::now());
    let second = delegate(&baaz, vc, &lead, &root, json!({"task": "Finish Phase C", "title": "Phase C, rest", "provider": "codex", "base": first, "scope": ["c5.css"]}));
    tally.step(&baaz, vc, &lead);
    let t = status_of(&second);
    let folder = t.worktree.clone().expect("a worktree");
    assert!(std::path::Path::new(&folder).join("c1.css").exists(), "the first writer's commit is there");
    let writer = worker_of(&baaz, vc, &second);
    let brief = sent_to(&to, &writer).join("\n");
    assert!(brief.contains("goes on from the work of \"Phase C\"") && brief.contains("refs/baaz/preserved/") && brief.contains("c5.css"), "{brief}");
    commit_in(&folder, "c5.css", "b {}\n");
    report(&baaz, vc, &second, &root, json!({"result": "c5.css"}));
    tally.step(&baaz, vc, &lead);
    let t = status_of(&second);
    assert_eq!(t.status, Status::Passed, "the first writer's file is not out of its scope: {:?}", t.verdict);
    assert_eq!(t.verdict.unwrap()["commits"], 1, "judged on what it adds");
    ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [second]}));
    tally.step(&baaz, vc, &lead);
    assert!(root.join("c1.css").exists() && root.join("c5.css").exists(), "both came in");
    assert_eq!((status_of(&second).status, status_of(&first).status), (Status::Landed, Status::Landed));
    tally.assert(0, 0, "R17");
    cleanup(&root, state);
}

/// R17, the ordinary case: every task edits the file the one before it
/// touched. The last land closes them all; or each lands in turn, whatever
/// order they are named in.
#[gpui::test]
fn r17b_a_chain_on_one_file_lands_whole_or_in_turn(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r17b");
    let mut tally = Tally::default();
    let writer = |vc: &mut gpui::VisualTestContext, tally: &mut Tally, file: &str, text: &str, base: Option<&str>| -> String {
        let id = delegate(&baaz, vc, &lead, &root, json!({"task": format!("{file}: {text}"), "provider": "codex", "base": base}));
        tally.step(&baaz, vc, &lead);
        commit_in(status_of(&id).worktree.as_deref().unwrap(), file, text);
        report(&baaz, vc, &id, &root, json!({"result": "done"}));
        tally.step(&baaz, vc, &lead);
        assert_eq!(status_of(&id).status, Status::Passed, "{:?}", status_of(&id).verdict);
        id
    };
    // The last one lands: the two before it came in with it.
    let a = writer(vc, &mut tally, "c1.css", "a {}\n", None);
    let b = writer(vc, &mut tally, "c1.css", "a {}\nb {}\n", Some(&a));
    let c = writer(vc, &mut tally, "c1.css", "z {}\nb {}\n", Some(&b));
    let out = ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [c]}));
    assert_eq!([&a, &b, &c].map(|id| status_of(id).status), [Status::Landed; 3], "{out}");
    assert_eq!(std::fs::read_to_string(root.join("c1.css")).unwrap(), "z {}\nb {}\n");
    // Both named, the later one first: each lands its own part.
    let a = writer(vc, &mut tally, "c2.css", "a {}\n", None);
    let b = writer(vc, &mut tally, "c2.css", "b {}\n", Some(&a));
    let out = ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [b, a]}));
    assert_eq!([&a, &b].map(|id| status_of(id).status), [Status::Landed; 2], "{out}");
    assert_eq!(std::fs::read_to_string(root.join("c2.css")).unwrap(), "b {}\n");
    // The first lands alone, and the second after it; then by hand.
    let a = writer(vc, &mut tally, "c3.css", "a {}\n", None);
    let b = writer(vc, &mut tally, "c3.css", "b {}\n", Some(&a));
    let c = writer(vc, &mut tally, "c3.css", "c {}\n", Some(&b));
    ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [a]}));
    assert_eq!(status_of(&b).status, Status::Passed);
    let branch = git(std::path::Path::new(status_of(&c).worktree.as_deref().unwrap()), &["rev-parse", "--abbrev-ref", "HEAD"]);
    std::fs::write(root.join("c3.css"), git(&root, &["show", &format!("{branch}:c3.css")]) + "\n").unwrap();
    git(&root, &["commit", "-qam", "Both by hand"]);
    ok(&baaz, vc, &lead, &root, "task_merged", json!({"task": c}));
    assert_eq!([&b, &c].map(|id| status_of(id).status), [Status::Landed; 2]);
    // Two that both go on from one: the first brings it in, not both.
    let a = writer(vc, &mut tally, "c4.css", "a {}\n", None);
    let b = writer(vc, &mut tally, "c4.css", "b {}\n", Some(&a));
    let d = writer(vc, &mut tally, "d4.css", "d {}\n", Some(&a));
    let out = ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [b, d]}));
    assert_eq!([&a, &b, &d].map(|id| status_of(id).status), [Status::Landed; 3], "{out}");
    // The later one is in by hand, so the first is too: only the third lands.
    let a = writer(vc, &mut tally, "c5.css", "a {}\n", None);
    let b = writer(vc, &mut tally, "c5.css", "b {}\n", Some(&a));
    let e = writer(vc, &mut tally, "e5.css", "e {}\n", None);
    std::fs::write(root.join("c5.css"), "b {}\n").unwrap();
    git(&root, &["add", "c5.css"]);
    git(&root, &["commit", "-qm", "B by hand"]);
    let out = ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [a, b, e]}));
    assert_eq!([&a, &b, &e].map(|id| status_of(id).status), [Status::Landed; 3], "{out}");
    // The first lands and is edited since; the second, by hand, still closes.
    let a = writer(vc, &mut tally, "c6.css", "a {}\n", None);
    let b = writer(vc, &mut tally, "d6.css", "b {}\n", Some(&a));
    ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [a]}));
    for (file, text) in [("c6.css", "z {}\n"), ("d6.css", "b {}\n")] {
        std::fs::write(root.join(file), text).unwrap();
        git(&root, &["add", file]);
    }
    git(&root, &["commit", "-qm", "An edit, and B by hand"]);
    ok(&baaz, vc, &lead, &root, "task_merged", json!({"task": b}));
    // One the lead stopped was never checked: the next one's verdict says so.
    let a = delegate(&baaz, vc, &lead, &root, json!({"task": "Halted", "title": "Halted", "provider": "codex"}));
    tally.step(&baaz, vc, &lead);
    commit_in(status_of(&a).worktree.as_deref().unwrap(), "c7.css", "a {}\n");
    ok(&baaz, vc, &lead, &root, "task_stop", json!({"task": a}));
    tally.step(&baaz, vc, &lead);
    let b = writer(vc, &mut tally, "d7.css", "b {}\n", Some(&a));
    assert_eq!(status_of(&b).verdict.unwrap()["brings_in"], json!(["“Halted”, which was stopped before Baaz checked it"]));
    cleanup(&root, state);
}

/// R17, held: the second writer waits (`after`) on the first, whose work the
/// person takes on a yes. It starts from this folder, where that work is
/// now. A worker's branch named as `base` is that worker's task.
#[gpui::test]
fn r17c_a_continuation_that_waited_starts_once_the_first_lands(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r17c");
    let mut tally = Tally::default();
    let first = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase C", "title": "Phase C", "provider": "codex", "scope": ["c5.css"]}));
    tally.step(&baaz, vc, &lead);
    let folder = status_of(&first).worktree.clone().unwrap();
    let branch = git(std::path::Path::new(&folder), &["rev-parse", "--abbrev-ref", "HEAD"]);
    let second = delegate(&baaz, vc, &lead, &root, json!({"task": "Finish Phase C", "title": "Phase C, rest", "provider": "codex", "base": branch, "after": [first]}));
    tally.step(&baaz, vc, &lead);
    assert_eq!((status_of(&second).status, status_of(&second).continues), (Status::Waiting, Some(first.clone())));
    commit_in(&folder, "c1.css", "a {}\n");
    report(&baaz, vc, &first, &root, json!({"result": "c1.css"}));
    tally.step(&baaz, vc, &lead);
    assert_eq!(status_of(&first).status, Status::NeedsYou, "out of its scope");
    // The lead's turn on that ends. Meanwhile one that goes on from it says
    // what comes with it.
    super::goals::finish_turn(&runtime(&baaz, vc, &lead), vc, 1, "Noted.");
    let side = delegate(&baaz, vc, &lead, &root, json!({"task": "Tidy", "title": "Tidy", "provider": "codex", "base": first}));
    tally.step(&baaz, vc, &lead);
    commit_in(status_of(&side).worktree.as_deref().unwrap(), "c6.css", "b {}\n");
    report(&baaz, vc, &side, &root, json!({"result": "c6.css"}));
    tally.step(&baaz, vc, &lead);
    let verdict = status_of(&side).verdict.unwrap();
    assert!(verdict["passed"] == true && verdict["brings_in"][0].as_str().is_some_and(|b| b.contains("Phase C") && b.contains("c1.css")), "{verdict}");
    // Taken by hand, as the person's yes takes it: the one that waited starts.
    git(&root, &["merge", "-q", "--squash", &branch]);
    git(&root, &["commit", "-qm", "Phase C by hand"]);
    ok(&baaz, vc, &lead, &root, "task_merged", json!({"task": first}));
    git(&root, &["branch", "-D", &branch]);
    tally.step(&baaz, vc, &lead);
    let t = status_of(&second);
    assert_eq!((t.status, t.continues.clone()), (Status::Running, None), "{:?}", t.verdict);
    let folder = t.worktree.clone().unwrap();
    assert!(std::path::Path::new(&folder).join("c1.css").exists(), "the first writer's work is there");
    let writer = worker_of(&baaz, vc, &second);
    assert!(sent_to(&to, &writer).join("\n").contains("The work of \"Phase C\", which you go on from, is in your branch already"));
    commit_in(&folder, "c5.css", "b {}\n");
    report(&baaz, vc, &second, &root, json!({"result": "c5.css"}));
    tally.step(&baaz, vc, &lead);
    assert!(wakes(&to, &lead).iter().any(|wake| wake.contains("landing it also brings in “Phase C”")), "{:#?}", wakes(&to, &lead));
    cleanup(&root, state);
}

/// R14 · A review reports "hold, 2 P0": never worded passed, the reviewed
/// criteria read not met, and a land names them.
#[gpui::test]
fn r14_a_review_that_holds_is_never_worded_passed(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r14");
    let mut tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase C", "title": "Phase C", "provider": "codex", "criteria": ["the tests pass", "the reviewer finds one primary button per screen"]}));
    tally.step(&baaz, vc, &lead);
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "hero.css", "a {}\n");
    report(&baaz, vc, &write, &root, json!({"result": "C done"}));
    tally.step(&baaz, vc, &lead);
    // The lead's turn on that ends, so the next is told at once.
    super::goals::finish_turn(&runtime(&baaz, vc, &lead), vc, 1, "Noted.");
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase C", "title": "Review Phase C", "provider": "codex", "role": "reviewer", "after": [write]}));
    tally.step(&baaz, vc, &lead);
    report(&baaz, vc, &review, &root, json!({
        "result": "Hold Phase C", "outcome": "hold",
        "findings": [
            {"severity": "P0", "criterion": "2", "where": "/temples/x hero", "evidence": "two filled primaries"},
            {"severity": "P0", "criterion": "2", "where": "/trip", "evidence": "commands at the bottom as links"}
        ]
    }));
    tally.step(&baaz, vc, &lead);
    let status = ok(&baaz, vc, &lead, &root, "task_status", json!({"task": review}));
    let row = status["result"]["tasks"][0].to_string();
    assert!(row.contains("hold") && row.contains("2 P0") && !row.contains("passed"), "{row}");
    let about: Vec<String> = wakes(&to, &lead).iter().flat_map(|w| w.lines().filter(|l| l.contains("Review Phase C")).map(str::to_owned).collect::<Vec<_>>()).collect();
    assert!(!about.is_empty() && about.iter().all(|l| !l.contains("passed")) && about.iter().any(|l| l.to_lowercase().contains("hold")), "{about:#?}");
    assert_eq!(status_of(&write).verdict.unwrap()["criteria"][1]["state"], "not met");
    let out = call(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [write]}));
    let text = out.to_string();
    assert!(out["ok"] == false && text.contains("accept_unreviewed") && text.contains("one primary button per screen"), "{out}");
    tally.assert(0, 0, "R14");
    cleanup(&root, state);
}

/// R15 · A screen criterion the writer claims met is not proven by its
/// word, nor by a reviewer citing a capture it was never given. The half
/// where it opened one is [`r15_a_capture_the_reviewer_opened_proves_the_screen`].
#[gpui::test]
fn r15_a_screen_criterion_is_not_proven_by_the_writers_word(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r15");
    let mut tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Calm trip sheet", "provider": "codex", "criteria": [{"text": "no box inside a box on the trip sheet", "proof": "screen"}]}));
    tally.step(&baaz, vc, &lead);
    let taken: Vec<String> = status_of(&write).criteria.iter().map(|c| c.text.clone()).collect();
    assert_eq!(taken, ["no box inside a box on the trip sheet"], "the screen criterion was taken");
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "trip.css", "a {}\n");
    report(&baaz, vc, &write, &root, json!({"result": "calm", "criteria": [{"criterion": "no box inside a box on the trip sheet", "met": true, "evidence": "I looked"}]}));
    tally.step(&baaz, vc, &lead);
    let line = status_of(&write).verdict.expect("a verdict")["criteria"][0].clone();
    assert_eq!(line["state"], "not proven", "{line}");
    assert!(line["by"].as_str().unwrap_or_default().contains("capture"), "{line}");
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review the trip sheet", "provider": "codex", "role": "reviewer", "reviews": write}));
    tally.step(&baaz, vc, &lead);
    report(&baaz, vc, &review, &root, json!({"result": "calm", "outcome": "accept", "criteria": [{"criterion": "no box inside a box on the trip sheet", "met": true, "evidence": "screens/after/trip-1280.png"}]}));
    tally.step(&baaz, vc, &lead);
    let line = status_of(&write).verdict.expect("a verdict")["criteria"][0].clone();
    assert_eq!(line["state"], "not proven", "a capture the reviewer was never given proves nothing: {line}");
    tally.assert(0, 0, "R15");
    cleanup(&root, state);
}

/// Let walks run until `done` says so: the tools' pump, which a test turns
/// by hand, and the clock the captures wait on.
fn walk_until(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, what: &str, mut done: impl FnMut() -> bool) {
    let until = std::time::Instant::now() + std::time::Duration::from_secs(40);
    while !done() {
        assert!(std::time::Instant::now() < until, "{what} never came");
        vc.run_until_parked();
        vc.update(|_, cx| baaz.update(cx, |h, cx| h.drain_agent_tools(cx)));
        vc.executor().advance_clock(std::time::Duration::from_millis(100));
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    vc.run_until_parked();
}

fn tip(folder: &std::path::Path) -> Option<String> {
    baaz_core::git_ops::run_git_large(folder, &["rev-parse", "HEAD"], std::time::Duration::from_secs(20)).ok().map(|tip| tip.trim().to_owned())
}

const TRIP: &str = "no box inside a box on the trip sheet";

/// A writer of the trip sheet, whose walk is one screen at two widths, has
/// committed and reported, and Baaz has captured both sides.
fn trip_sheet(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, lead: &str, root: &std::path::Path) -> String {
    use baaz_core::walks::{load, Side};
    crate::walks::seam::serve(&crate::store::support_dir());
    crate::walks::seam::serve(root);
    let write = delegate(baaz, vc, lead, root, json!({"task": "Calm trip sheet", "title": "Calm trip sheet", "provider": "codex", "criteria": [{"text": TRIP, "proof": "screen"}], "walk": [{"name": "Trip sheet", "path": "/trip"}]}));
    walk_until(baaz, vc, "the before", || load(&crate::store::support_dir(), &write, Side::Before).is_some());
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "trip.css", "a {}\n");
    report(baaz, vc, &write, root, json!({"result": "calm", "criteria": [{"criterion": TRIP, "met": true, "evidence": "I looked"}]}));
    walk_until(baaz, vc, "the after", || status_of(&write).status.settled());
    write
}

/// Plan 101 V4 · Baaz captures the lead's folder as the worktree is cut and
/// the worktree as the writer reports, and the lead hears which screens
/// nobody opened.
#[gpui::test]
fn a_walk_captures_before_at_cut_and_after_at_report(cx: &mut gpui::TestAppContext) {
    use baaz_core::walks::{contact_sheet, load, picture, Side};
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-walk");
    let mut tally = Tally::default();
    let write = trip_sheet(&baaz, vc, &lead, &root);
    tally.step(&baaz, vc, &lead);
    let dir = crate::store::support_dir();
    let (before, after) = (load(&dir, &write, Side::Before).unwrap(), load(&dir, &write, Side::After).expect("an after"));
    assert_eq!((before.captured(), after.captured()), (2, 2), "{before:?} {after:?}");
    assert_eq!(before.commit, tip(&root), "the before is the lead's folder");
    let made = tip(std::path::Path::new(status_of(&write).worktree.as_deref().unwrap()));
    assert!(made.is_some() && made != before.commit && after.commit == made, "the after is the worker's commit: {after:?}");
    assert!(picture(&dir, &write, Side::After, "trip-sheet-390").is_some() && contact_sheet(&dir, &write).is_some_and(|sheet| sheet.is_file()));
    let screens = status_of(&write).verdict.unwrap()["screens"].clone();
    assert!(screens["captured"] == 2 && screens["shots"][0]["found"].as_str().unwrap().contains("14 px wider"), "{screens}");
    let woken = wakes(&to, &lead).join("\n");
    assert!(woken.contains("2 screens, 2 captured, 0 opened by a reviewer") && woken.contains("Trip sheet at 390 px (trip-sheet-390): no reviewer opened it"), "{woken}");
    // The person sees the pairs in the pane.
    let shown = pane_call(&baaz, vc, &lead, &root, "pane_show", json!({"view": "screens", "task": write}));
    settle(vc);
    assert_eq!(reply(&shown)["ok"], true);
    let pairs = vc.update(|_, cx| {
        let pane = baaz.read(cx).right_pane.read(cx);
        let files = crate::right::screen_index(crate::layout::RightKind::Files);
        match pane.cache.pushed.get(files) {
            Some(crate::right_views::Pushed::Screens(screens)) => screens.pairs.iter().map(|pair| (pair.title.clone(), pair.before.is_some(), pair.after.is_some())).collect::<Vec<_>>(),
            other => panic!("the pane shows {other:?}"),
        }
    });
    assert_eq!(pairs, [("Trip sheet at 1280 px".to_owned(), true, true), ("Trip sheet at 390 px".to_owned(), true, true)]);
    tally.assert(0, 0, "a walk");
    cleanup(&root, state);
}

/// R15, its second half · The reviewer finds the work running, opens a
/// capture and cites it: the criterion is met, the work lands on it, and
/// `screens_walk` captures what landed.
#[gpui::test]
fn r15_a_capture_the_reviewer_opened_proves_the_screen(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, to) = replay(cx, "m35-r15b");
    let mut tally = Tally::default();
    let write = trip_sheet(&baaz, vc, &lead, &root);
    tally.step(&baaz, vc, &lead);
    super::goals::finish_turn(&runtime(&baaz, vc, &lead), vc, 1, "Noted.");
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review the trip sheet", "provider": "codex", "role": "reviewer", "reviews": write}));
    tally.step(&baaz, vc, &lead);
    let reviewer = worker_of(&baaz, vc, &review);
    let told = sent_to(&to, &reviewer).join("\n");
    assert!(told.contains(&format!("runs at {} until you report", crate::walks::seam::AT)) && told.contains("trip-sheet-390"), "{told}");
    // Its server stays while a question of its waits, and goes with it.
    let serves = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).registry.orchestra.walks.serves(&review));
    ok(&baaz, vc, &reviewer, &root, "escalate", json!({"question": "Is the menu in scope?", "options": ["Yes", "No"]}));
    tally.step(&baaz, vc, &lead);
    assert!(status_of(&review).status == Status::NeedsYou && serves(vc), "it waits for an answer, and its app runs on");
    // As after a restart, its server is gone: it goes on with another.
    vc.update(|_, cx| baaz.update(cx, |harness, cx| harness.stop_served(&lead, &[], cx)));
    assert!(!serves(vc));
    ok(&baaz, vc, &lead, &root, "task_send", json!({"task": review, "text": "No."}));
    tally.step(&baaz, vc, &lead);
    walk_until(&baaz, vc, "its app again", || sent_to(&to, &reviewer).iter().filter(|words| words.contains("runs at ")).count() == 2);
    assert!(status_of(&review).status == Status::Running && serves(vc));
    // Its row has the last it heard: no address is news once, not twice.
    let say = |address: &str| {
        let (id, words) = (review.clone(), format!("{}{address}", crate::walks::RUNS_AT));
        crate::orchestra::with_db(move |conn| crate::walks::to_say(conn, &id, words)).unwrap()
    };
    assert_eq!([say("no address: a"), say("no address: b"), say(crate::walks::seam::AT), say("no address: c"), say(crate::walks::seam::AT)], [true, false, true, true, true]);
    // A file the server wrote there takes no good capture away.
    let left = std::path::Path::new(&status_of(&write).worktree.unwrap()).join("left.log");
    std::fs::write(&left, "x").unwrap();
    let again = pane_call(&baaz, vc, &lead, &root, "screens_walk", json!({"task": write}));
    let mut said = None;
    walk_until(&baaz, vc, "the second look", || {
        said = said.take().or_else(|| again.try_recv().ok());
        said.is_some()
    });
    assert!(said.as_ref().unwrap().contains("uncommitted changes"), "{said:?}");
    assert!(baaz_core::walks::load(&crate::store::support_dir(), &write, baaz_core::walks::Side::After).unwrap().commit.is_some());
    std::fs::remove_file(&left).unwrap();
    let opened = call(&baaz, vc, &reviewer, &root, "screens_open", json!({"task": write, "shot": "trip-sheet-390"}));
    assert!(opened["ok"] == true && opened.to_string().contains("recorded that you opened it"), "{opened}");
    report(&baaz, vc, &review, &root, json!({"result": "calm", "outcome": "accept", "criteria": [{"criterion": TRIP, "met": true, "evidence": "trip-sheet-390 has one border"}]}));
    tally.step(&baaz, vc, &lead);
    let line = status_of(&write).verdict.expect("a verdict")["criteria"][0].clone();
    assert_eq!(line["state"], "met", "{line}");
    assert!(!serves(vc), "the review is over, and so is its server");
    let landed = ok(&baaz, vc, &lead, &root, "task_land", json!({"tasks": [write]}));
    assert!(landed["result"]["screens"][0]["seen"].as_str().is_some_and(|seen| seen.contains("1 opened by a reviewer")), "{landed}");
    let walk = pane_call(&baaz, vc, &lead, &root, "screens_walk", json!({"task": write}));
    let mut said = None;
    walk_until(&baaz, vc, "the walk after the land", || {
        said = said.take().or_else(|| walk.try_recv().ok());
        said.is_some()
    });
    let said: Value = serde_json::from_str(&said.unwrap()).unwrap();
    assert!(said["result"]["side"] == "landed" && said["result"]["captured"] == 2, "{said}");
    tally.assert(0, 0, "R15");
    cleanup(&root, state);
}

/// A picture of more than the commit proves nothing, and says so; and a
/// task stopped while Baaz captures it stays stopped.
#[gpui::test]
fn a_walk_of_uncommitted_work_proves_nothing_and_a_stop_during_one_holds(cx: &mut gpui::TestAppContext) {
    use baaz_core::walks::{load, Side};
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-walk-loose");
    let mut tally = Tally::default();
    crate::walks::seam::serve(&crate::store::support_dir());
    crate::walks::seam::serve(&root);
    let started = |vc: &mut gpui::VisualTestContext, title: &str| {
        let write = delegate(&baaz, vc, &lead, &root, json!({"task": title, "title": title, "provider": "codex", "criteria": [{"text": TRIP, "proof": "screen"}], "walk": [{"name": "Trip sheet", "path": "/trip"}]}));
        walk_until(&baaz, vc, "the before", || load(&crate::store::support_dir(), &write, Side::Before).is_some());
        let folder = status_of(&write).worktree.unwrap();
        commit_in(&folder, "trip.css", "a {}\n");
        (write, folder)
    };
    let (write, folder) = started(vc, "Calm trip sheet");
    std::fs::write(std::path::Path::new(&folder).join("left.css"), "b {}\n").unwrap();
    report(&baaz, vc, &write, &root, json!({"result": "calm"}));
    walk_until(&baaz, vc, "the after", || status_of(&write).status.settled());
    let after = load(&crate::store::support_dir(), &write, Side::After).unwrap();
    assert!(after.captured() == 2 && after.commit.is_none() && after.shots[0].found().contains("uncommitted changes"), "{after:?}");
    tally.step(&baaz, vc, &lead);

    let (write, _) = started(vc, "Calm menu");
    report(&baaz, vc, &write, &root, json!({"result": "calm"}));
    assert_eq!(status_of(&write).status, Status::Reported, "its screens are being captured");
    ok(&baaz, vc, &lead, &root, "task_stop", json!({"task": write}));
    walk_until(&baaz, vc, "the after", || load(&crate::store::support_dir(), &write, Side::After).is_some());
    tally.step(&baaz, vc, &lead);
    assert_eq!(status_of(&write).status, Status::Stopped, "the stop holds");
    cleanup(&root, state);
}

/// A project's run the person has not agreed to is asked about once, holds
/// up nothing, and the verdict says why there is no picture.
#[gpui::test]
fn a_walk_asks_once_for_the_projects_run_and_holds_nothing_up(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-walk-ask");
    let mut tally = Tally::default();
    std::fs::write(root.join(".baaz/project.toml"), "check = \"true\"\nrun = \"serve $BAAZ_PORT\"\npreview_url = \"http://localhost:$BAAZ_PORT\"\n[[walk.screen]]\nname = \"Home\"\npath = \"/\"\n").unwrap();
    git(&root, &["commit", "-qam", "run"]);
    let out = ok(&baaz, vc, &lead, &root, "delegate", json!({"task": "Calm home", "title": "Calm home", "provider": "codex"}));
    assert_eq!(out["result"]["screens"], json!(["home-1280", "home-390"]), "the project's own walk: {out}");
    let write = out["result"]["task"].as_str().unwrap().to_owned();
    tally.step(&baaz, vc, &lead);
    assert_eq!(tally.cards.len(), 1, "asked on the lead's card");
    assert_eq!(status_of(&write).status, Status::Running, "its worker did not wait for the answer");
    commit_in(status_of(&write).worktree.as_deref().unwrap(), "home.css", "a {}\n");
    report(&baaz, vc, &write, &root, json!({"result": "calm"}));
    tally.step(&baaz, vc, &lead);
    let task = status_of(&write);
    let screens = task.verdict.clone().expect("a verdict")["screens"].clone();
    assert!(task.status == Status::Passed && screens["captured"] == 0 && screens["problem"].as_str().is_some_and(|why| why.contains("has not agreed to run")), "{screens}");
    let asked = ok(&baaz, vc, &lead, &root, "screens_walk", json!({"task": write}));
    assert!(asked["result"]["waiting_for_you"].as_str().is_some_and(|step| step.contains("serve $BAAZ_PORT")), "{asked}");
    tally.step(&baaz, vc, &lead);
    tally.assert(1, 0, "one card for the run");
    // A no holds for the writers after it.
    super::agent_limits::answer(&baaz, vc, &lead, "deny");
    delegate(&baaz, vc, &lead, &root, json!({"task": "Calm menu", "title": "Calm menu", "provider": "codex"}));
    tally.step(&baaz, vc, &lead);
    tally.assert(1, 0, "no second card for the same run");
    cleanup(&root, state);
}

/// R16 · A reviewer delegated with `reviews:` and no `after` opens in the
/// writer's worktree, with the diff as an input.
#[gpui::test]
fn r16_a_reviewer_with_reviews_opens_on_the_writers_work(cx: &mut gpui::TestAppContext) {
    let (state, root, baaz, vc, lead, _to) = replay(cx, "m35-r16");
    let mut tally = Tally::default();
    let write = delegate(&baaz, vc, &lead, &root, json!({"task": "Phase A", "provider": "codex"}));
    tally.step(&baaz, vc, &lead);
    let folder = status_of(&write).worktree.clone().unwrap();
    commit_in(&folder, "check-guide.mjs", "audit\n");
    let review = delegate(&baaz, vc, &lead, &root, json!({"task": "Review Phase A", "provider": "codex", "role": "reviewer", "reviews": write}));
    tally.step(&baaz, vc, &lead);
    let reviewer = worker_of(&baaz, vc, &review);
    let rt = runtime(&baaz, vc, &reviewer);
    let place = vc.update(|_, cx| rt.read(cx).workspace_path().to_owned());
    let real = |p: &str| std::fs::canonicalize(p).unwrap_or_else(|_| p.into());
    assert_eq!(real(&place), real(&folder), "the reviewer reads the writer's worktree");
    let inputs = status_of(&review).inputs;
    assert!(inputs.iter().any(|i| i.contains("check-guide.mjs") && i.contains("+audit")), "the diff is an input: {inputs:?}");
    tally.assert(0, 0, "R16");
    cleanup(&root, state);
}

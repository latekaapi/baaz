//! Branch from here over the scripted provider: a branch at
//! a user message forks through that message's answer, opens as its own
//! session, nests under its source in the sidebar, counts under the
//! message and is recorded in baaz.db.

use super::checkpoints::{cleanup, folder, git, session_on, session_uuid_on, session_with, turn};
use super::undo::recording_factory_numbered;
use super::*;

#[gpui::test]
fn a_branch_forks_through_the_answer_nests_and_counts(cx: &mut gpui::TestAppContext) {
    use aui_protocol::{Block, Delta, Turn, TurnMeta};
    let state = hermetic_state("branch");
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, source) = session_with(cx, &root, factory);
    let rt = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    // Two exchanges, folded as the provider would.
    let mut deltas = Vec::new();
    for n in 1..=2 {
        deltas.push(Delta::TurnStarted { turn: Turn::User { id: format!("u-{n}"), text: format!("ask {n}"), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } });
        deltas.push(Delta::TurnStarted { turn: Turn::Assistant { id: format!("a-{n}"), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } });
        deltas.push(Delta::BlockAdded { turn_id: format!("a-{n}"), block: Block::Text { text: format!("answer {n}"), streaming: false } });
        deltas.push(Delta::TurnFinished { turn_id: format!("a-{n}"), meta: TurnMeta::default() });
    }
    let sid = source.clone();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(sid), deltas }], cx)));
    vc.run_until_parked();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.branch_from("u-1", cx)));
    vc.run_until_parked();
    assert!(sent.lock().unwrap().iter().any(|s| s.0 == "fork:a-1"), "the fork cuts at the first message's answer: {:?}", sent.lock().unwrap());
    let (counts, leads) = vc.update(|_, cx| (rt.read(cx).folder.branch_counts.clone(), baaz.read(cx).session_list.read(cx).worker_leads.clone()));
    assert_eq!(counts.get("u-1"), Some(&1));
    let branch = leads.iter().find(|(_, s)| **s == source).map(|(b, _)| b.clone()).expect("the branch nests under its source");
    let src = source.clone();
    let stored = crate::db::call(crate::db::path(), move |opened| baaz_core::db::branches::counts(&opened.conn, &src).unwrap()).unwrap_or_default();
    assert_eq!(stored, vec![("u-1".to_owned(), 1)]);
    assert_ne!(branch, source);
    // A message whose answer is still running has nothing to branch from.
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.branch_from("u-9", cx)));
    let banner = vc.update(|_, cx| rt.read(cx).notices.banner_text().map(str::to_owned));
    assert!(banner.unwrap_or_default().contains("nothing to branch from"));
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.delete_provider_session(&branch, cx)));
    vc.run_until_parked();
    vc.update(|_, cx| assert_eq!(rt.read(cx).folder.branch_counts.get("u-1").copied().unwrap_or_default(), 0, "deleting the branch updates its parent"));
    cleanup(&root, state);
}

/// On Codex and on Claude Code, in a git folder, a branch at
/// the first message runs in its own worktree cut at that turn's
/// checkpoint: the fork names the worktree, the branch resumes there, and
/// the worktree's files are the checkpoint's, not the folder's later ones.
#[gpui::test]
fn a_codex_branch_opens_in_its_own_worktree_at_the_turns_checkpoint(cx: &mut gpui::TestAppContext) {
    branch_in_worktree(cx, ProviderId::Codex, "branch-wt-codex");
}

#[gpui::test]
fn a_claude_branch_opens_in_its_own_worktree_at_the_turns_checkpoint(cx: &mut gpui::TestAppContext) {
    branch_in_worktree(cx, ProviderId::ClaudeCode, "branch-wt-claude");
}

/// And on Muse, whose fork takes no folder — its
/// turns carry it (provider-muse `tests/modes.rs`).
#[gpui::test]
fn a_muse_branch_opens_in_its_own_worktree_at_the_turns_checkpoint(cx: &mut gpui::TestAppContext) {
    branch_in_worktree(cx, ProviderId::Muse, "branch-wt-muse");
}

fn branch_in_worktree(cx: &mut gpui::TestAppContext, provider_id: ProviderId, name: &str) {
    use aui_protocol::{Delta, Turn};
    let state = hermetic_state(name);
    let root = folder(&state.2, true);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, source) = session_on(cx, &root, factory, provider_id);
    let rt = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    assert_eq!(vc.update(|_, cx| rt.read(cx).provider_kind()), provider_id);
    let file = root.join("a.txt");
    let ask = |vc: &mut gpui::VisualTestContext, n: usize| {
        let sid = source.clone();
        let user = Turn::User { id: format!("u-{n}"), text: format!("ask {n}"), attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(sid), deltas: vec![Delta::TurnStarted { turn: user }] }], cx)));
        vc.run_until_parked();
    };
    ask(vc, 1);
    turn(&baaz, vc, &source, "a-1", || std::fs::write(&file, "one\ntwo\nthree\n").expect("turn 1 edits"));
    ask(vc, 2);
    turn(&baaz, vc, &source, "a-2", || std::fs::write(&file, "ONE\ntwo\nthree\n").expect("turn 2 edits"));
    let uuid = session_uuid_on(&source, provider_id.as_str());
    let checkpoint = git(&root, &["rev-parse", &format!("refs/baaz/{uuid}/a-1")]);
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.branch_from("u-1", cx)));
    // The worktree is cut off the UI thread; then the fork and its resume.
    for _ in 0..50 {
        vc.run_until_parked();
        if sent.lock().unwrap().iter().any(|s| s.0.starts_with("resumed:") && !s.1.is_empty()) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let seen = sent.lock().unwrap().clone();
    let fork = seen.iter().find(|s| s.0 == "fork:a-1").expect("the fork cuts at the first answer");
    let worktree = std::path::PathBuf::from(&fork.1);
    assert!(!fork.1.is_empty() && worktree != root, "the fork names its own folder: {seen:?}");
    assert!(seen.iter().any(|s| s.0.starts_with("resumed:") && s.1 == fork.1), "the branch resumes in the worktree: {seen:?}");
    assert_eq!(git(&worktree, &["rev-parse", "HEAD"]), git(&root, &["rev-parse", &format!("{checkpoint}^")]), "cut from the person's commit, never Baaz's checkpoint (docs/90 F-327)");
    assert_eq!(std::fs::read_to_string(worktree.join("a.txt")).expect("worktree file"), "one\ntwo\nthree\n", "the checkpoint's files");
    vc.run_until_parked();
    let branch = vc.update(|_, cx| baaz.read(cx).active.clone().expect("the branch").read(cx).rt(cx).session_id.clone());
    let told = crate::download_notes::take(&branch);
    assert!(told.len() == 1 && told[0].contains(&format!("own copy of the project in {}", fork.1)) && told[0].contains(&*root.to_string_lossy()), "told which folder is its own: {told:?}");
    assert_eq!(std::fs::read_to_string(&file).expect("folder file"), "ONE\ntwo\nthree\n", "the session's own folder is untouched");
    let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force"]).arg(&worktree).output();
    cleanup(&root, state);
}

/// A folder that is not a git repository has no checkpoint
/// to cut at, so the branch shares the session's folder (no worktree).
#[gpui::test]
fn a_branch_in_a_folder_without_git_shares_it(cx: &mut gpui::TestAppContext) {
    use aui_protocol::{Delta, Turn};
    let state = hermetic_state("branch-nogit");
    let root = folder(&state.2, false);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, source) = session_with(cx, &root, factory);
    let rt = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    let sid = source.clone();
    let user = Turn::User { id: "u-1".into(), text: "ask".into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None };
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(sid), deltas: vec![Delta::TurnStarted { turn: user }] }], cx)));
    turn(&baaz, vc, &source, "a-1", || {});
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.branch_from("u-1", cx)));
    for _ in 0..50 {
        vc.run_until_parked();
        if sent.lock().unwrap().iter().any(|s| s.0 == "fork:a-1") {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    let seen = sent.lock().unwrap().clone();
    let fork = seen.iter().find(|s| s.0 == "fork:a-1").expect("the branch forks");
    assert!(fork.1.is_empty(), "no worktree: the branch shares the folder: {seen:?}");
    assert!(vc.update(|_, cx| rt.read(cx).folder.branches_share_folder()), "the chip says so");
    cleanup(&root, state);
}

/// On every provider a branch lands in its source's
/// project, named from the source (never from its next message), recorded
/// under the id it opened as, with a first row naming where it branched;
/// and the picker lists a message answered in two turns once.
#[gpui::test]
fn a_claude_branch_lands_named_from_its_source(cx: &mut gpui::TestAppContext) {
    branch_lands_named(cx, ProviderId::ClaudeCode, "branch-named-claude");
}

#[gpui::test]
fn a_codex_branch_lands_named_from_its_source(cx: &mut gpui::TestAppContext) {
    branch_lands_named(cx, ProviderId::Codex, "branch-named-codex");
}

#[gpui::test]
fn a_muse_branch_lands_named_from_its_source(cx: &mut gpui::TestAppContext) {
    branch_lands_named(cx, ProviderId::Muse, "branch-named-muse");
}

fn branch_lands_named(cx: &mut gpui::TestAppContext, provider_id: ProviderId, name: &str) {
    use aui_protocol::{Block, Delta, ReasoningEffort, Turn, TurnMeta};
    let state = hermetic_state(name);
    let root = folder(&state.2, false);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, source) = session_on(cx, &root, factory, provider_id);
    let rt = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.set_override(&source, |meta| { meta.name = Some("Tally export".into()); meta.project = Some("p-tally".into()); }, cx);
    }));
    // The first message is answered in two turns (a reminder tail).
    let mut deltas = vec![Delta::TurnStarted { turn: Turn::User { id: "u-1".into(), text: "add CSV export".into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } }];
    for id in ["a-1", "a-1b"] {
        deltas.push(Delta::TurnStarted { turn: Turn::Assistant { id: id.into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } });
        deltas.push(Delta::BlockAdded { turn_id: id.into(), block: Block::Text { text: "done".into(), streaming: false } });
        deltas.push(Delta::TurnFinished { turn_id: id.into(), meta: TurnMeta::default() });
    }
    let sid = source.clone();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(sid), deltas }], cx)));
    vc.run_until_parked();
    let rows = vc.update(|_, cx| rt.read(cx).fork_turns());
    assert_eq!(rows.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(), vec!["a-1b"], "one row per message: {rows:?}");
    // The source runs on a picked model, at High, when it is forked.
    vc.update(|_, cx| rt.update(cx, |rt, cx| {
        rt.set_model("picked-model", cx);
        rt.set_initial_effort(Some(ReasoningEffort::High), cx);
        rt.test_provider_event(provider::ProviderEvent::ApprovalModeChanged { session_id: rt.session_id.clone(), mode: aui_protocol::PermissionMode::DenyUnmatched }, cx);
    }));
    vc.run_until_parked();
    sent.lock().unwrap().clear();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fork(Some("a-1b".into()), cx)));
    for _ in 0..50 {
        vc.run_until_parked();
        if sent.lock().unwrap().iter().any(|s| s.0.starts_with("resumed:")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    vc.run_until_parked();
    assert!(sent.lock().unwrap().iter().any(|s| s.0 == "fork:a-1b"), "{:?}", sent.lock().unwrap());
    let (branch, meta, leads) = vc.update(|_, cx| {
        let h = baaz.read(cx);
        let branch = h.active.clone().expect("the branch is open").read(cx).rt(cx).session_id.clone();
        (branch.clone(), h.session_list.read(cx).overrides.get(&branch).cloned().unwrap_or_default(), h.session_list.read(cx).worker_leads.clone())
    });
    assert_ne!(branch, source, "the branch opened as its own session");
    assert_eq!(meta.name.as_deref(), Some("Tally export (branch)"), "named from its source");
    assert_eq!(meta.project.as_deref(), Some("p-tally"), "in its source's project");
    assert_eq!(leads.get(&branch), Some(&source), "recorded under the id it opened as, nested under its source");
    // A-018: the fork it opened as is kept, so a reopen before its first
    // turn (Claude Code has saved nothing for it yet) opens as that fork.
    let kept_for = branch.clone();
    let kept = crate::db::call(crate::db::path(), move |opened| baaz_core::db::branches::fork_of(&opened.conn, &kept_for).unwrap()).flatten();
    if matches!(provider_id, ProviderId::ClaudeCode | ProviderId::Codex) {
        assert_eq!(kept.as_ref().map(|fork| fork.source.as_str()), Some(source.as_str()), "the branch keeps its fork: {kept:?}");
    } else {
        assert_eq!(kept, None, "a provider that forks at once has no fork to keep");
    }
    let marks = vc.update(|_, cx| {
        let h = baaz.read(cx);
        let parked = h.registry.find_runtime(h.active.as_ref(), &source, cx).expect("the source is still open");
        (parked.read(cx).folder.branch_counts.clone(), h.session_list.read(cx).branch_counts.get(&source).cloned())
    });
    assert_eq!(Some(marks.0), marks.1, "the source's own rows count it at once");
    // On its source's model and effort, its history drawn, and
    // no draft a later ⌘N would reuse.
    let seen = sent.lock().unwrap().clone();
    assert!(seen.iter().any(|s| s.0 == "model:picked-model"), "the source's model: {seen:?}");
    let paged = seen.iter().any(|s| s.0 == format!("page:{branch}"));
    assert_eq!(paged, provider_id.has(provider::ProviderTrait::PagesHistory), "a provider that pages its history pages the branch's: {seen:?}");
    let branch_rt = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());
    let effort = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| branch_rt.read(cx).draft_settings().1);
    assert_eq!(effort(vc), Some(ReasoningEffort::High), "the source's effort");
    assert_eq!((meta.mode.as_deref(), meta.effort.as_deref()), (Some("denyUnmatched"), Some("high")), "its source's mode, kept for its next open (F-227)");
    let report = provider::ProviderEvent::EffortInForce { session_id: branch.clone(), effort: Some("low".into()) };
    vc.update(|_, cx| branch_rt.update(cx, |rt, cx| rt.test_provider_event(report.clone(), cx)));
    assert_eq!(effort(vc), Some(ReasoningEffort::High), "the fork's own level is nobody's pick");
    vc.update(|_, cx| branch_rt.update(cx, |rt, cx| rt.send_or_queue("go on".into(), cx)));
    vc.update(|_, cx| branch_rt.update(cx, |rt, cx| rt.test_provider_event(report, cx)));
    assert_eq!(effort(vc), Some(ReasoningEffort::Low), "from its first turn on, the level in force is");
    let first = vc.update(|_, cx| {
        let view = baaz.read(cx).active.clone().unwrap();
        view.read(cx).rt(cx).branch_origin_row()
    });
    match first {
        Some(Block::Marker { kind: aui_protocol::MarkerKind::ForkedFrom, text }) => {
            assert_eq!(text, format!("Forked from {source} at add CSV export"), "the first row");
        }
        other => panic!("no first row: {other:?}"),
    }
    cleanup(&root, state);
}

#[test]
fn a_second_branch_of_a_session_is_numbered() {
    use crate::app::sessions::provider_open::branch_name;
    assert_eq!(branch_name("Tally", |_| false), "Tally (branch)");
    assert_eq!(branch_name("Tally", |name| name == "Tally (branch)" || name == "Tally (branch 2)"), "Tally (branch 3)");
}

/// 10 Dec live (Codex): a turn the person steered and then stopped keeps
/// both its answers on screen; Codex's fork returns that turn as the two
/// messages alone. The settle keeps the answers in Baaz's store, and a
/// branch cut after the turn takes them back where they stood.
#[gpui::test]
fn a_branch_shows_the_answers_of_a_steered_and_stopped_turn(cx: &mut gpui::TestAppContext) {
    use aui_protocol::{Block, Delta, MarkerKind, Turn, TurnMeta};
    let state = hermetic_state("branch-steered");
    let root = folder(&state.2, false);
    let (factory, sent) = recording_factory_numbered(true);
    let (baaz, vc, source) = session_on(cx, &root, factory, ProviderId::Codex);
    let rt = vc.update(|_, cx| baaz.read(cx).active.clone().expect("open").read(cx).runtime().clone());
    let user = |id: &str| Delta::TurnStarted { turn: Turn::User { id: id.into(), text: id.into(), attachments: Vec::new(), mentions: Vec::new(), timestamp: None } };
    let fold = |vc: &mut gpui::VisualTestContext, deltas: Vec<Delta>| {
        let sid = source.clone();
        vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(sid), deltas }], cx)));
        vc.run_until_parked();
    };
    // Answering, the steer's echo, the restarted answer, then Stop.
    fold(vc, vec![
        user("U1"),
        Delta::TurnStarted { turn: Turn::Assistant { id: "T".into(), blocks: Vec::new(), meta: TurnMeta::default(), timestamp: None } },
        Delta::BlockAdded { turn_id: "T".into(), block: Block::Text { text: "1\n2\n3".into(), streaming: false } },
    ]);
    fold(vc, vec![user("S")]);
    fold(vc, vec![
        Delta::BlockAdded { turn_id: "T".into(), block: Block::Text { text: "1\n2".into(), streaming: false } },
        Delta::BlockAdded { turn_id: "T".into(), block: Block::Marker { kind: MarkerKind::TurnCancelled, text: "Stopped".into() } },
        Delta::TurnFinished { turn_id: "T".into(), meta: TurnMeta::default() },
    ]);
    let shown = vc.update(|_, cx| rt.read(cx).session().expect("session").turns.clone());
    let part = crate::session::SessionRuntime::steer_part_id("T", 1);
    assert_eq!(shown.iter().map(|turn| turn.id()).collect::<Vec<_>>(), vec!["U1", "T", "S", part.as_str()], "as on screen");
    // The settle's write lands before the branch reads it.
    let _ = crate::db::call(crate::db::path(), |_| ());
    sent.lock().unwrap().clear();
    vc.update(|_, cx| rt.update(cx, |rt, cx| rt.fork(Some("T".into()), cx)));
    for _ in 0..50 {
        vc.run_until_parked();
        if sent.lock().unwrap().iter().any(|s| s.0.starts_with("resumed:")) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    vc.run_until_parked();
    let branch = vc.update(|_, cx| baaz.read(cx).active.clone().expect("the branch is open").read(cx).runtime().clone());
    let branch_id = vc.update(|_, cx| branch.read(cx).session_id.clone());
    assert_ne!(branch_id, source);
    // Codex's fork: the interrupted turn as its two messages, no answer.
    let sid = branch_id.clone();
    vc.update(|_, cx| branch.update(cx, |rt, cx| rt.fold_provider_events(vec![provider::ProviderEvent::Deltas { session_id: Some(sid), deltas: vec![user("U1"), user("S")] }], cx)));
    vc.run_until_parked();
    let turns = vc.update(|_, cx| branch.read(cx).session().expect("session").turns.clone());
    let ids: Vec<&str> = turns.iter().map(|turn| turn.id()).collect();
    let answers: Vec<&str> = ids.iter().copied().filter(|id| *id == "T" || *id == part.as_str()).collect();
    assert_eq!(answers, vec!["T", part.as_str()], "both answers back in the branch: {ids:?}");
    let at = |id: &str| ids.iter().position(|turn| *turn == id).unwrap_or_else(|| panic!("{id} in {ids:?}"));
    assert!(at("U1") < at("T") && at("T") < at("S") && at("S") < at(&part), "in place: {ids:?}");
    cleanup(&root, state);
}

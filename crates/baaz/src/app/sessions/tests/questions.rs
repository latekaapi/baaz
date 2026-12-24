//! Plan 101 F6: the person's card for a worker's question — Skip, typed
//! words on Continue, and a card drawn by a session that opened again.

use super::checkpoints::{cleanup, folder, session_with};
use super::orchestra::{forget_worker, settle, status_of, worker_of};
use super::undo::{pane_call, recording_factory_to, reply, Sent};
use super::*;
use aui_protocol::{Block, Turn};
use baaz_core::tasks::Status;
use serde_json::json;

/// A lead, its worker's task and the open card asking the person
/// "Keep it?", which offers Keep and Drop.
struct Asked<'a> {
    state: ReplayState,
    root: std::path::PathBuf,
    baaz: gpui::Entity<Harness>,
    vc: &'a mut gpui::VisualTestContext,
    lead: String,
    task: String,
    worker: String,
    card: String,
    to: Sent,
}

type ReplayState = (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, std::path::PathBuf);

fn asked<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> Asked<'a> {
    let state = hermetic_state(name);
    let root = folder(&state.2, true);
    let (factory, _sent, to) = recording_factory_to(true);
    let (baaz, vc, lead) = session_with(cx, &root, factory);
    let out = reply(&pane_call(&baaz, vc, &lead, &root, "delegate", json!({"task": "Tidy the drafts", "title": "Tidy", "provider": "codex", "role": "helper"})));
    let task = out["result"]["task"].as_str().expect("a task").to_owned();
    settle(vc);
    let worker = worker_of(&baaz, vc, &task);
    let out = reply(&pane_call(&baaz, vc, &worker, &root, "escalate", json!({"question": "Keep it?", "options": ["Keep", "Drop"], "to": "person"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(vc);
    let card = runtime(&baaz, vc, &lead, |rt| rt.asks.escalation_of_any()).expect("the person's card");
    Asked { state, root, baaz, vc, lead, task, worker, card, to }
}

fn runtime<R>(baaz: &gpui::Entity<Harness>, vc: &mut gpui::VisualTestContext, session: &str, read: impl FnOnce(&crate::session::SessionRuntime) -> R) -> R {
    vc.update(|_, cx| {
        let harness = baaz.read(cx);
        read(harness.registry.find_runtime(harness.active.as_ref(), session, cx).expect("open").read(cx))
    })
}

impl Asked<'_> {
    /// What `session` was sent that contains `words`.
    fn heard(&self, session: &str, words: &str) -> usize {
        self.to.lock().unwrap().iter().filter(|s| s.0 == session && s.1.contains(words)).count()
    }

    fn view(&mut self) -> gpui::Entity<crate::session::SessionView> {
        self.vc.update(|_, cx| self.baaz.read(cx).active.clone()).expect("the lead is open")
    }

    /// The worker's cards settled, it runs again, and nothing went to a
    /// provider as its own question.
    fn assert_settled(&mut self) {
        settle(self.vc);
        assert_eq!(status_of(&self.task).status, Status::Running);
        for session in [self.lead.clone(), self.worker.clone()] {
            assert_eq!(runtime(&self.baaz, self.vc, &session, |rt| rt.asks.escalation_cards().len()), 0, "{session}");
        }
        assert_eq!(runtime(&self.baaz, self.vc, &self.lead, |rt| rt.notices.banner_text().map(str::to_owned)), None, "no refusal is shown");
    }
}

#[gpui::test]
fn skip_on_an_escalation_settles_it(cx: &mut gpui::TestAppContext) {
    let mut asked = asked(cx, "question-skip");
    let (view, card) = (asked.view(), asked.card.clone());
    asked.vc.update(|window, cx| view.update(cx, |v, cx| v.skip_question(card, window, cx)));
    asked.assert_settled();
    assert_eq!(asked.heard(&asked.worker, "The person skipped your question"), 1);
    assert_eq!(asked.heard(&asked.lead, "the person skipped it"), 1, "the lead is told");
    cleanup(&asked.root, asked.state);
}

/// Continue with words in the field and nothing ticked; and with both.
#[gpui::test]
fn continue_sends_typed_text_with_nothing_ticked(cx: &mut gpui::TestAppContext) {
    let mut asked = asked(cx, "question-typed");
    let (view, card) = (asked.view(), asked.card.clone());
    let press = |vc: &mut gpui::VisualTestContext, card: String, tick: Option<usize>, words: &str| {
        vc.update(|window, cx| view.update(cx, |v, cx| {
            assert_eq!(v.open_clarify(cx).as_ref(), Some(&card), "its field is there from the start");
            if let Some(index) = tick {
                v.select_option(card.clone(), index, window, cx);
            }
            v.clarify.update(cx, |state, cx| state.set_value(words.to_owned(), window, cx));
            v.answer_question(card, window, cx);
            assert_eq!(v.clarify.read(cx).value(), "", "the field is empty for the next question");
        }));
    };
    press(asked.vc, card, None, " Keep it gated. ");
    asked.assert_settled();
    assert_eq!(asked.heard(&asked.worker, "The person answered your question: Keep it gated."), 1);
    assert_eq!(asked.heard(&asked.lead, "asked \"Keep it?\", and the person answered it: Keep it gated."), 1, "the lead gets a copy");

    let out = reply(&pane_call(&asked.baaz, asked.vc, &asked.worker, &asked.root, "escalate", json!({"question": "And this?", "options": ["Keep", "Drop"], "to": "person"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(asked.vc);
    let card = runtime(&asked.baaz, asked.vc, &asked.lead, |rt| rt.asks.escalation_of_any()).expect("the second card");
    press(asked.vc, card, Some(1), "It is a duplicate");
    asked.assert_settled();
    assert_eq!(asked.heard(&asked.worker, "The person answered your question: Drop. It is a duplicate"), 1, "a pick and words both go");
    cleanup(&asked.root, asked.state);
}

/// A session opened again draws the card and knows nothing of it: opening
/// makes it answerable, once, and a card it does not draw is put back.
#[gpui::test]
fn an_escalation_survives_a_runtime_reopen(cx: &mut gpui::TestAppContext) {
    let mut asked = asked(cx, "question-reopen");
    let (lead, card) = (asked.lead.clone(), asked.card.clone());
    let lead_rt = asked.view().read_with(asked.vc, |view, _| view.runtime().clone());
    asked.vc.update(|_, cx| lead_rt.update(cx, |rt, _| rt.asks.forget_escalations()));
    asked.vc.update(|_, cx| asked.baaz.update(cx, |h, cx| {
        h.catch_up_session(&lead, cx);
        h.catch_up_session(&lead, cx);
    }));
    settle(asked.vc);
    let shown = runtime(&asked.baaz, asked.vc, &lead, |rt| {
        let blocks = rt.session().into_iter().flat_map(|s| s.turns.iter()).filter_map(|t| match t { Turn::Assistant { blocks, .. } => Some(blocks), Turn::User { .. } => None }).flatten();
        blocks.filter(|b| matches!(b, Block::Question { id, answer: None, .. } if *id == card)).count()
    });
    assert_eq!(shown, 1, "the same card, not a second one");
    let view = asked.view();
    asked.vc.update(|window, cx| view.update(cx, |v, cx| {
        v.select_option(card.clone(), 0, window, cx);
        v.answer_question(card.clone(), window, cx);
    }));
    asked.assert_settled();
    assert_eq!(asked.heard(&asked.worker, "The person answered your question: Keep"), 1);
    cleanup(&asked.root, asked.state);
}

/// After a restart nobody has the worker open: the person's answer opens it
/// and reaches it, and its budget is watched again.
#[gpui::test]
fn an_answer_reaches_a_worker_nobody_has_open(cx: &mut gpui::TestAppContext) {
    let mut asked = asked(cx, "question-closed-worker");
    let (view, card, worker) = (asked.view(), asked.card.clone(), asked.worker.clone());
    forget_worker(&asked.baaz, asked.vc, &worker);
    asked.vc.update(|window, cx| view.update(cx, |v, cx| {
        v.select_option(card.clone(), 0, window, cx);
        v.answer_question(card.clone(), window, cx);
    }));
    settle(asked.vc);
    assert_eq!(asked.heard(&worker, "The person answered your question: Keep"), 1, "{:#?}", asked.to.lock().unwrap());
    assert!(asked.baaz.read_with(asked.vc, |h, _| h.registry.orchestra.workers.contains_key(&worker)));
    asked.assert_settled();
    cleanup(&asked.root, asked.state);
}

/// What the person types stays on its card when another question comes up,
/// and goes with it when its lead answers first.
#[gpui::test]
fn typed_words_stay_on_their_own_card(cx: &mut gpui::TestAppContext) {
    let mut asked = asked(cx, "question-two-cards");
    let (view, card) = (asked.view(), asked.card.clone());
    let press = |vc: &mut gpui::VisualTestContext, words: &str| vc.update(|window, cx| view.update(cx, |v, cx| {
        v.clarify.update(cx, |state, cx| state.replace(words.to_owned(), window, cx));
    }));
    press(asked.vc, "Keep it, but");
    settle(asked.vc);
    // Another worker asks: its card has no claim on the field.
    let out = reply(&pane_call(&asked.baaz, asked.vc, &asked.lead, &asked.root, "delegate", json!({"task": "Sort the drafts", "title": "Sort", "provider": "codex", "role": "helper"})));
    let other = out["result"]["task"].as_str().expect("a task").to_owned();
    settle(asked.vc);
    let worker = worker_of(&asked.baaz, asked.vc, &other);
    let out = reply(&pane_call(&asked.baaz, asked.vc, &worker, &asked.root, "escalate", json!({"question": "By date?", "to": "person"})));
    assert_eq!(out["ok"], true, "{out}");
    settle(asked.vc);
    let field = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| (view.read(cx).open_clarify(cx), view.read(cx).clarify.read(cx).value().to_string()));
    assert_eq!(field(asked.vc), (Some(card.clone()), "Keep it, but".to_owned()));
    // The first one's lead answers it: the words are not the second's.
    let out = reply(&pane_call(&asked.baaz, asked.vc, &asked.lead, &asked.root, "task_send", json!({"task": asked.task, "text": "Keep it."})));
    assert_eq!(out["ok"], true, "{out}");
    settle(asked.vc);
    let (open, words) = field(asked.vc);
    assert!(open.as_ref().is_some_and(|open| *open != card), "the second question has the field now, not {open:?} with {words:?}; {card} is the first");
    assert_eq!(words, "");
    cleanup(&asked.root, asked.state);
}

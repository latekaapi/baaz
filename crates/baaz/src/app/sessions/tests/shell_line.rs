//! docs/90 10.4 (F-040): `!` runs a shell line on every provider. Baaz runs
//! it in the session's folder, draws the `$` command card, and the person's
//! next message — never a turn of its own — carries the command and its
//! output in Claude Code's `<bash-input>` shape. Scripted provider only (rule
//! 4); the line itself runs through `/bin/sh` in a scratch folder.

use super::checkpoints::{cleanup, folder, session_on};
use super::undo::{recording_factory, Sent};
use super::*;

/// The `$` cards Baaz drew for its own shell lines: (command, status, output).
fn shell_cards(vc: &mut gpui::VisualTestContext, runtime: &gpui::Entity<crate::session::SessionRuntime>) -> Vec<(String, aui::protocol::ToolStatus, Vec<String>)> {
    vc.update(|_, cx| {
        runtime.read(cx).session().map(|session| {
            session
                .turns
                .iter()
                .filter(|turn| turn.id().starts_with("baaz-shell-"))
                .flat_map(|turn| turn.blocks().iter().filter_map(aui::protocol::Block::as_tool_call))
                .map(|call| {
                    let output = match call.body {
                        aui::protocol::ToolBody::Shell { output_lines, .. } => output_lines,
                        _ => Vec::new(),
                    };
                    assert_eq!(call.verb, "$", "the face Muse's own shell line folds to");
                    (call.target, call.status, output)
                })
                .collect()
        }).unwrap_or_default()
    })
}

fn submitted(sent: &Sent) -> Vec<String> {
    sent.lock().unwrap().iter().map(|s| s.0.clone()).filter(|text| !text.starts_with("effort:")).collect()
}

/// Enter on `text` in the session's composer, as the person would.
fn enter(vc: &mut gpui::VisualTestContext, baaz: &gpui::Entity<Harness>, text: &str) {
    vc.update(|window, cx| {
        let view = baaz.read(cx).active.clone().expect("a session is up");
        view.update(cx, |view, cx| {
            view.set_draft(text.to_owned(), window, cx);
            view.send(window, cx);
        });
    });
    vc.run_until_parked();
}

fn a_shell_line_reaches_the_next_message(cx: &mut gpui::TestAppContext, provider_id: ProviderId, name: &str) {
    let state = hermetic_state(name);
    let root = folder(&state.2, false);
    let (factory, sent) = recording_factory();
    let (baaz, vc, _id) = session_on(cx, &root, factory, provider_id);
    let runtime = vc.update(|_, cx| baaz.read(cx).active.clone().unwrap().read(cx).runtime().clone());
    let before = submitted(&sent);

    enter(vc, &baaz, "!ls; echo oops >&2; exit 2");
    // The line ran in the session's folder (a.txt is the fixture's file) and
    // drew its card; nothing reached the provider: no turn of its own (D25),
    // and not the provider's own shell either.
    let cards = shell_cards(vc, &runtime);
    assert_eq!(cards.len(), 1, "{}: one $ card: {cards:?}", provider_id.label());
    assert_eq!(cards[0].0, "ls; echo oops >&2; exit 2");
    assert_eq!(cards[0].1, aui::protocol::ToolStatus::Error, "exit 2 settles as a failure");
    assert_eq!(cards[0].2, vec!["a.txt".to_owned(), "oops".to_owned()]);
    assert_eq!(submitted(&sent), before, "{}: the line alone sends nothing", provider_id.label());

    enter(vc, &baaz, "why did it fail?");
    let sent_now = submitted(&sent);
    let message = sent_now.last().expect("the message went");
    assert!(message.starts_with("why did it fail?"), "the person's words first (rule 17): {message}");
    assert!(message.contains("<bash-input>ls; echo oops >&2; exit 2</bash-input>"), "{message}");
    assert!(message.contains("<bash-stdout>a.txt\n</bash-stdout><bash-stderr>oops\n</bash-stderr>"), "{message}");
    assert!(message.contains("Exit code 2."), "{message}");
    let bubble = sent.lock().unwrap().last().unwrap().1.clone();
    assert_eq!(bubble, "why did it fail?", "the bubble is the person's words only");

    enter(vc, &baaz, "and now?");
    assert_eq!(submitted(&sent).last().map(String::as_str), Some("and now?"), "a line goes with one message, once");
    cleanup(&root, state);
}

#[gpui::test]
fn a_shell_line_on_claude_code_reaches_the_next_message(cx: &mut gpui::TestAppContext) {
    a_shell_line_reaches_the_next_message(cx, ProviderId::ClaudeCode, "shell-line-claude");
}

#[gpui::test]
fn a_shell_line_on_codex_reaches_the_next_message(cx: &mut gpui::TestAppContext) {
    a_shell_line_reaches_the_next_message(cx, ProviderId::Codex, "shell-line-codex");
}

#[gpui::test]
fn a_shell_line_on_muse_reaches_the_next_message(cx: &mut gpui::TestAppContext) {
    a_shell_line_reaches_the_next_message(cx, ProviderId::Muse, "shell-line-muse");
}

/// The composer marks a leading `!` with its Shell chip; a lone `!` with
/// nothing after it is not a command and goes as typed.
#[gpui::test]
fn a_lone_bang_is_words(cx: &mut gpui::TestAppContext) {
    assert!(crate::session::is_shell_line("!git status"));
    assert!(crate::session::is_shell_line("!"));
    assert!(!crate::session::is_shell_line("git status!"));
    let state = hermetic_state("shell-line-bang");
    let root = folder(&state.2, false);
    let (factory, sent) = recording_factory();
    let (baaz, vc, _id) = session_on(cx, &root, factory, ProviderId::Codex);
    enter(vc, &baaz, "!");
    assert_eq!(submitted(&sent).last().map(String::as_str), Some("!"));
    cleanup(&root, state);
}

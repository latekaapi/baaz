//! Tests for the scripted run: boot decisions and step readiness.

use super::*;

/// The whole matrix behind `ensure_boot_session`, from a scripted boot
/// with no session named and no list yet.
fn boot_state() -> BootState<'static> {
    BootState {
        active: false,
        switch_pending: false,
        attempted: false,
        connected: true,
        session_arg: None,
        send: false,
        steps_pending: true,
        steps_begin_with_new: false,
        sessions_loaded: false,
    }
}

#[test]
fn the_boot_session_opens_once_on_a_live_wire() {
    // Steps with no session named: open without the list.
    assert_eq!(boot_decision(boot_state()), BootDecision::Open);
    // A scripted turn wants its session the same way.
    assert_eq!(boot_decision(BootState { send: true, steps_pending: false, ..boot_state() }), BootDecision::Open);
    // An explicit id resumes without the list too.
    assert_eq!(
        boot_decision(BootState { session_arg: Some("s-1"), ..boot_state() }),
        BootDecision::Open
    );
    // The second frame, the second caller, the late list reply: idle.
    assert_eq!(
        boot_decision(BootState { active: true, attempted: true, sessions_loaded: true, ..boot_state() }),
        BootDecision::Idle
    );
    assert_eq!(
        boot_decision(BootState { switch_pending: true, attempted: true, ..boot_state() }),
        BootDecision::Idle
    );
    assert_eq!(
        boot_decision(BootState { attempted: true, sessions_loaded: true, ..boot_state() }),
        BootDecision::Idle
    );
}

#[test]
fn only_latest_waits_for_the_list() {
    assert_eq!(
        boot_decision(BootState { session_arg: Some("latest"), ..boot_state() }),
        BootDecision::WaitForList
    );
    assert_eq!(
        boot_decision(BootState {
            session_arg: Some("latest"),
            sessions_loaded: true,
            ..boot_state()
        }),
        BootDecision::Open
    );
}

#[test]
fn a_script_headed_by_new_boots_no_session() {
    // `new;setprovider:codex` starts its own session: booting one
    // eagerly ahead of it opened two (two lane-open lines, two rows).
    // Remove the arm and boot opens again beside the head's `new`.
    assert_eq!(
        boot_decision(BootState { steps_begin_with_new: true, ..boot_state() }),
        BootDecision::Idle
    );
    // Any other script still boots: the session has to come from
    // somewhere.
    assert_eq!(boot_decision(boot_state()), BootDecision::Open);
    // An explicit `--session` resumes even when the steps begin with
    // `new`: the head's `new` then reuses or replaces, never doubles
    // the boot.
    assert_eq!(
        boot_decision(BootState {
            session_arg: Some("s-1"),
            steps_begin_with_new: true,
            ..boot_state()
        }),
        BootDecision::Open
    );
}

#[test]
fn an_unscripted_boot_opens_nothing() {
    assert_eq!(
        boot_decision(BootState { steps_pending: false, sessions_loaded: true, ..boot_state() }),
        BootDecision::Idle
    );
    // And nothing opens while the wire is down, however scripted.
    assert_eq!(
        boot_decision(BootState { connected: false, ..boot_state() }),
        BootDecision::Idle
    );
    assert_eq!(
        boot_decision(BootState {
            connected: false,
            session_arg: Some("s-1"),
            sessions_loaded: true,
            ..boot_state()
        }),
        BootDecision::Idle
    );
}

#[test]
fn steps_run_live_only_with_a_wire_and_a_session() {
    // Live: both.
    assert!(steps_ready_for(true, false, false, true, true, false, false));
    assert!(!steps_ready_for(true, false, false, true, false, false, false));
    assert!(!steps_ready_for(true, false, false, false, true, false, false));
    assert!(!steps_ready_for(true, false, false, false, false, false, false));
    // Replay and offline have no wire: the open session alone decides,
    // connected or not.
    assert!(steps_ready_for(true, true, false, false, true, false, false));
    assert!(steps_ready_for(true, false, true, false, true, false, false));
    assert!(!steps_ready_for(true, true, false, false, false, false, false));
    assert!(!steps_ready_for(true, false, true, false, false, false, false));
    // A window-only script needs no session at all. This is the arm that
    // was missing: `--login signed-in --no-connect` opens no session, so
    // every window verb was silently skipped and the capture still
    // exited 0. Five right-pane entries were written against that and
    // produced five identical screenshots of an empty shell.
    assert!(steps_ready_for(true, false, true, false, false, true, false));
    assert!(steps_ready_for(true, false, false, false, false, true, false));
    assert!(steps_ready_for(true, true, false, false, false, true, false));
    // An in-flight open — `session/start` or a provider lane — holds
    // session verbs until it lands, exactly like a missing session
    // does: `new;setprovider:codex;send:` failed with `no open
    // session` because `send` ran before the lane finished. Window
    // verbs never touch the session, so they run on regardless.
    assert!(!steps_ready_for(true, false, false, true, true, false, true));
    assert!(!steps_ready_for(true, false, true, false, true, false, true));
    assert!(steps_ready_for(true, false, true, false, false, true, true));
    assert!(steps_ready_for(true, false, false, true, false, true, true));
    // Still nothing to do with no steps pending, whatever else holds.
    assert!(!steps_ready_for(false, false, true, false, false, true, false));
    // No script left, nowhere: never ready, in every mode.
    assert!(!steps_ready_for(false, false, false, true, true, false, false));
    assert!(!steps_ready_for(false, true, false, false, true, false, false));
    assert!(!steps_ready_for(false, false, true, false, true, false, false));
}

#[test]
fn the_second_drain_finds_nothing_to_do() {
    let mut holder = vec!["new".to_owned(), "wait:3000".to_owned()];
    assert_eq!(drain_steps(&mut holder), vec!["new".to_owned(), "wait:3000".to_owned()]);
    assert!(holder.is_empty());
    assert!(drain_steps(&mut holder).is_empty());
}

/// An online script waits for the open session's own lane, not for the shared
/// Muse child a Claude Code or Codex session never uses.
#[test]
fn a_provider_off_the_shared_child_does_not_wait_for_it() {
    use crate::app::sessions::steps::session_lane_up;
    assert!(session_lane_up(false, false), "a Claude Code / Codex lane needs no Muse child");
    assert!(!session_lane_up(true, false), "a Muse session waits for its child");
    assert!(session_lane_up(true, true));
}

/// Task 2.1's refused send, scripted: `refuse-send` makes the scripted
/// lane refuse what it is handed, and the words come back to the composer
/// under the refusal. Off again, the next send goes. The verb fails on a
/// payload it does not know, and on a run whose lanes are not scripted.
#[gpui::test]
fn a_scripted_lane_refuses_a_send_and_the_words_come_back(cx: &mut gpui::TestAppContext) {
    use super::checkpoints::{cleanup, folder, session_with};
    let state = hermetic_state("refuse-send");
    let root = folder(&state.2, false);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    let step = |vc: &mut gpui::VisualTestContext, step: &str| {
        vc.update(|window, cx| baaz.update(cx, |h, cx| crate::steps::run_one_step(h, step, window, cx)))
    };
    // The refusal and the capture switch are process-wide: put both back
    // however the test ends, so one failed assertion here never leaves
    // every later scripted send in this binary refused.
    struct Restore(Option<std::ffi::OsString>);
    impl Drop for Restore {
        fn drop(&mut self) {
            provider::scripted::refuse_submits(false);
            match self.0.take() {
                Some(value) => std::env::set_var("BAAZ_DETERMINISTIC", value),
                None => std::env::remove_var("BAAZ_DETERMINISTIC"),
            }
        }
    }
    let _restore = Restore(std::env::var_os("BAAZ_DETERMINISTIC"));
    std::env::remove_var("BAAZ_DETERMINISTIC");
    assert!(step(vc, "refuse-send").is_err(), "a run with a wire has no lane to refuse");
    std::env::set_var("BAAZ_DETERMINISTIC", "1");
    assert!(step(vc, "refuse-send:maybe").is_err(), "on or off only");
    step(vc, "refuse-send").expect("the scripted lanes refuse");
    step(vc, "draft:please review").expect("the draft");
    let view = vc.update(|_, cx| baaz.read(cx).active.clone().expect("the session"));
    vc.update(|_, cx| baaz.update(cx, |h, cx| {
        h.args.steps = vec!["submit".into(), "settings:providers".into()];
        crate::steps::run_steps(h, cx);
    }));
    vc.run_until_parked();
    let following_step_ran = vc.update(|_, cx| baaz.read(cx).settings_page.read(cx).state.open);
    vc.update(|window, cx| {
        view.update(cx, |view, cx| {
            let _ = view.render_composer_band(window, cx);
            assert_eq!(view.draft_text(cx), "please review", "the refused words are back in the composer");
            assert!(!view.rt(cx).has_turns(), "no turn was taken");
        })
    });
    let finish = |vc: &mut gpui::VisualTestContext, verb| {
        let crate::steps::StepOutcome::Pending(mut completion) = step(vc, verb).expect("Enter starts a send") else {
            panic!("the step needs a provider reply");
        };
        vc.run_until_parked();
        assert_eq!(completion.try_recv().unwrap(), Some(Ok(())));
    };
    finish(vc, "submit-refused");
    step(vc, "refuse-send:off").expect("the lanes take sends again");
    finish(vc, "submit");
    assert!(vc.update(|_, cx| view.read(cx).draft_text(cx).is_empty()), "the send went");
    cleanup(&root, state);
    assert!(!following_step_ran, "a provider refusal must stop the script");
}

#[gpui::test]
fn bench_wait_requires_the_named_provider_in_the_requested_workspace(cx: &mut gpui::TestAppContext) {
    use super::checkpoints::{cleanup, folder, session_with};
    let state = hermetic_state("bench-ready");
    let root = folder(&state.2, false);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let target = format!("wait-session:codex:{}", root.display());
        crate::steps::run_one_step(h, &target, window, cx).expect("the scripted lane is ready");
        let other = format!("wait-session:muse:{}", root.display());
        assert!(crate::steps::run_one_step(h, &other, window, cx).is_err());
        assert!(crate::steps::run_one_step(h, "wait-session:codex:/", window, cx).is_err());
        let active = h.active.take();
        assert!(crate::steps::run_one_step(h, &target, window, cx).is_err());
        h.active = active;
    }));
    cleanup(&root, state);
}

#[gpui::test]
fn submit_reports_a_billing_hold_despite_clearing_the_composer(cx: &mut gpui::TestAppContext) {
    use super::checkpoints::{cleanup, folder, session_with};
    use baaz_core::billing::{self, BillingMode};
    let state = hermetic_state("submit-held");
    let root = folder(&state.2, false);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    let step = |vc: &mut gpui::VisualTestContext, step: &str| {
        vc.update(|window, cx| baaz.update(cx, |h, cx| crate::steps::run_one_step(h, step, window, cx)))
    };
    let provider = vc.update(|_, cx| baaz.read(cx).active.as_ref().unwrap().read(cx).rt(cx).provider_kind());
    billing::fixture_last_send(provider, BillingMode::Subscription);
    billing::report(provider, Some(BillingMode::PerToken));
    step(vc, "draft:please review").expect("the draft");
    let result = step(vc, "submit");
    billing::reset();
    cleanup(&root, state);
    assert!(result.unwrap_err().contains("billing changed"));
}

#[gpui::test]
fn delete_confirm_fails_if_its_target_disappeared(cx: &mut gpui::TestAppContext) {
    use super::checkpoints::{cleanup, folder, session_with};
    let state = hermetic_state("delete-gone");
    let root = folder(&state.2, false);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    let result = vc.update(|window, cx| baaz.update(cx, |h, cx| {
        let id = "disappearing-session";
        h.session_list.update(cx, |list, _| {
            crate::provider_sessions::upsert_open(&mut list.provider_sessions, &mut list.overrides, "codex", id, None, None, None);
        });
        h.open_delete_dialog(id.into(), cx);
        h.session_list.update(cx, |list, _| {
            assert!(list.provider_sessions.remove(id).is_some());
        });
        crate::steps::run_one_step(h, "delete-confirm", window, cx)
    }));
    cleanup(&root, state);
    assert!(result.unwrap_err().contains("disappearing-session"));
}

/// `delete-confirm` presses the Delete confirm's own button; with no
/// confirm open it fails rather than doing nothing. `setprovider:acp:<x>`
/// fails for an agent that is not configured.
#[gpui::test]
fn delete_confirm_and_agent_picks_fail_where_they_do_nothing(cx: &mut gpui::TestAppContext) {
    use super::checkpoints::{cleanup, folder, session_with};
    let state = hermetic_state("verbs-nothing");
    let root = folder(&state.2, false);
    let (baaz, vc, _) = session_with(cx, &root, scripted_factory());
    let step = |vc: &mut gpui::VisualTestContext, step: &str| {
        vc.update(|window, cx| baaz.update(cx, |h, cx| crate::steps::run_one_step(h, step, window, cx)))
    };
    assert!(step(vc, "submit").is_err(), "an empty composer has nothing to send");
    let err = step(vc, "delete-confirm").expect_err("no confirm open");
    assert!(err.contains("no Delete confirm"), "{err}");
    assert!(step(vc, "setprovider:acp:no-such-agent").is_err(), "not configured");
    cleanup(&root, state);
}

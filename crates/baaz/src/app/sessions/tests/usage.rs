//! Settings › Usage over a fixture ledger: the page opens
//! by model over 30 days, and a split or range picked on it gathers the
//! table again from baaz.db's roll-up.

use super::checkpoints::{cleanup, folder, session_with};
use super::undo::recording_factory_numbered;
use super::*;

#[gpui::test]
fn the_usage_page_splits_the_ledger_and_follows_its_controls(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("usage-page");
    let root = folder(&state.2, true);
    let (factory, _) = recording_factory_numbered(true);
    let (baaz, vc, _) = session_with(cx, &root, factory);
    let now = baaz_core::clock::now_ms() as i64;
    crate::db::call(crate::db::path(), move |opened| baaz_core::db::usage_daily::insert_fixture(&opened.conn, now).unwrap());
    // The account menu's "Usage…" row opens the page.
    vc.update(|window, cx| baaz.update(cx, |h, cx| {
        h.sidebar_intent(aui::screens::sidebar::SidebarIntent::AccountAction(aui::screens::sidebar::AccountAction::Usage), window, cx)
    }));
    vc.run_until_parked();
    let section = vc.update(|_, cx| baaz.read(cx).settings_page.read(cx).state.section.clone());
    assert_eq!(section, "usage", "Usage… opens Settings › Usage");
    let usage = |vc: &mut gpui::VisualTestContext| vc.update(|_, cx| baaz.read(cx).settings_facts(cx).usage.expect("the usage facts"));
    let first = usage(vc);
    assert_eq!((first.range, first.split), (1, 1), "30 days by model on first open");
    let keys: Vec<String> = first.lines.iter().map(|l| l.key.to_string()).collect();
    assert_eq!(keys.first().map(String::as_str), Some("Sonnet 5.5"), "{keys:?}");
    assert!(first.total.contains("in the last 30 days"), "{}", first.total);
    // The page's own controls: by day over 7 days.
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.settings_page.update(cx, |page, _| {
        page.state.usage_split = Some(0);
        page.state.usage_range = Some(0);
    })));
    let by_day = usage(vc);
    assert_eq!(by_day.lines.len(), 7, "seven days, each with turns");
    assert_eq!(by_day.lines[0].key.as_ref(), "Today", "days, newest first");
    assert!(by_day.total.contains("in the last 7 days"));
    cleanup(&root, state);
}

#[gpui::test]
fn pricing_history_keeps_a_per_token_tier_after_the_login_changes(cx: &mut gpui::TestAppContext) {
    let state = hermetic_state("usage-tier");
    let root = folder(&state.2, false);
    let (baaz, vc, _) = super::checkpoints::session_on(cx, &root, scripted_factory(), ProviderId::Muse);
    let rt = vc.update(|_, cx| baaz.read(cx).active.as_ref().unwrap().read(cx).runtime().clone());
    baaz_core::billing::report(ProviderId::Muse, Some(provider::BillingMode::PerToken));
    super::goals::finish_turn(&rt, vc, 1, "Done.");
    baaz_core::billing::reset();
    let rows = crate::usage_page::totals(baaz_core::db::usage_daily::By::Provider, 7);
    assert_eq!(crate::usage_page::lines(&rows, &str::to_owned)[0].cost.as_ref(), "billed · amount not reported");
    cleanup(&root, state);
}

/// The lane state, the window, the root, the lane's view and its session id.
type ClaudeMaxLane<'a> = (
    (std::sync::MutexGuard<'static, ()>, Option<std::ffi::OsString>, std::path::PathBuf),
    &'a mut gpui::VisualTestContext,
    gpui::Entity<Harness>,
    gpui::Entity<SessionView>,
    String,
);

/// A Claude Code lane opened in a fresh state with Claude signed in to a
/// subscription (Claude Max, through claude.ai) and Muse on a plan of its
/// own: the window, the lane's view and its session id.
fn claude_max_lane<'a>(cx: &'a mut gpui::TestAppContext, name: &str) -> ClaudeMaxLane<'a> {
    use crate::provider_status::{Auth, ProviderStatus};
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state(name);
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            harness.providers = harness.providers.with_opens_of(&scripted_factory());
            mark_muse_up(harness);
            harness.provider_model.update(cx, |model, _| model.tier = Some(baaz_core::tier::Tier::Subscription {
                plan: "Muse Code High Usage".into(),
                current_pct: None,
                weekly_pct: None,
                resets: Vec::new(),
                usage_unavailable: true,
            }));
            let mut claude = ProviderStatus::checking(ProviderId::ClaudeCode);
            claude.auth = Auth::SignedIn {
                email: Some("me@example.com".into()),
                plan: Some("Claude Max".into()),
                method: Some("claude.ai".into()),
                source: None,
            };
            harness.provider_model.update(cx, |model, _| {
                model.statuses.retain(|status| status.provider != ProviderId::ClaudeCode);
                model.statuses.push(claude);
            });
            let workspace = harness.workspace(cx);
            harness.open_on_provider(ProviderId::ClaudeCode, None, workspace, window, cx);
        });
    });
    vc.run_until_parked();
    let (view, id) = vc.update(|_, cx| {
        let view = baaz.read(cx).active.clone().expect("the lane opened");
        let id = view.read(cx).rt(cx).session_id.clone();
        (view, id)
    });
    (state, vc, baaz, view, id)
}

/// On a fresh state, a Claude Code turn on a Claude
/// Max login (a subscription) is stored with its billing mode and reads
/// "≈ $… at API prices" on Settings › Usage, never "billed".
#[gpui::test]
fn a_fresh_claude_subscription_turn_reads_at_api_prices(cx: &mut gpui::TestAppContext) {
    let (state, vc, baaz, view, id) = claude_max_lane(cx, "usage-claude-max");
    vc.update(|_, cx| {
        view.update(cx, |_, cx| {
            cx.emit(SessionEvent::ProviderTurnFinished {
                session_id: id.clone(),
                turn_id: "msg-1".into(),
                meta: aui_protocol::TurnMeta { model: "claude-opus-5".into(), tokens_in: 27_583, tokens_out: 12, cost_usd: 0.277, ..Default::default() },
            });
        });
    });
    vc.run_until_parked();
    assert!(crate::usage::find_recorded(&id, "msg-1").is_some(), "the ledger got its row");
    // A fresh state: the one turn the ledger holds is this one.
    let billing = crate::db::call(crate::db::path(), |opened| {
        opened.conn.query_row("SELECT billing FROM turn WHERE turn_id = 'msg-1'", [], |row| row.get::<_, Option<String>>(0)).ok().flatten()
    })
    .flatten();
    assert_eq!(billing.as_deref(), Some("subscription"), "the turn keeps how its login paid");
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("usage", cx)));
    let usage = vc.update(|_, cx| baaz.read(cx).settings_facts(cx).usage.expect("the usage facts"));
    assert!(usage.total.contains("\u{2248} $0.28 at API prices"), "{}", usage.total);
    assert!(!usage.total.contains("billed"), "{}", usage.total);
    restore_state(state);
}

/// `/status` in a Claude Code session names Claude's
/// own sign-in and plan, never Muse's plan or usage lines.
#[gpui::test]
fn status_in_a_claude_session_names_claudes_plan(cx: &mut gpui::TestAppContext) {
    let (state, vc, baaz, view, _) = claude_max_lane(cx, "status-claude-max");
    vc.update(|_, cx| view.update(cx, |_, cx| cx.emit(SessionEvent::Status { detail: "Model: Opus 5".into() })));
    vc.run_until_parked();
    let detail = vc.update(|_, cx| baaz.read(cx).overlays.read(cx).dialog().map(|d| d.detail.to_string())).expect("the status sheet");
    assert!(detail.starts_with("Account: me@example.com \u{b7} Claude Max"), "{detail}");
    assert!(!detail.contains("Muse"), "{detail}");
    assert!(!detail.contains("Current usage"), "{detail}");
    restore_state(state);
}

/// MacOS refusing the launch's request — with an
/// error, as live on 2 Dec — stores Off, and the answer landing redraws
/// Settings › Notifications, which then says "macOS notifications are off
/// for Baaz" with Open System Settings.
#[gpui::test]
fn a_refused_notification_request_reads_off_and_the_page_says_so(cx: &mut gpui::TestAppContext) {
    use crate::attention::{Notifier, NotifyAuth};
    let _auth = crate::attention::AUTH_TEST_LOCK.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cx.update(|cx| aui::init(aui_tokens::ThemeKind::Dark, cx));
    let state = hermetic_state("notify-refused");
    let vc = cx.add_empty_window();
    let baaz = boot_harness(vc, &state.2);
    Notifier::stub_authorization(NotifyAuth::Allowed);
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.open_settings_page("notifications", cx)));
    vc.run_until_parked();
    let draw = |vc: &mut gpui::VisualTestContext| {
        use gpui::IntoElement as _;
        vc.draw(gpui::point(gpui::px(0.), gpui::px(0.)), gpui::size(gpui::px(1440.), gpui::px(900.)), |_, _| baaz.clone().into_any_element());
    };
    draw(vc);
    assert!(vc.debug_bounds("settings-notifications-open-system").is_none(), "allowed: no line");
    let redraws = std::rc::Rc::new(std::cell::Cell::new(0usize));
    let page = vc.update(|_, cx| baaz.read(cx).settings_page.clone());
    let _observe = vc.update(|_, cx| {
        let redraws = redraws.clone();
        cx.observe(&page, move |_, _| redraws.set(redraws.get() + 1))
    });
    crate::attention::request_answered(false, true);
    assert!(Notifier::authorization().off(), "a refusal with an error is Off at once");
    vc.run_until_parked();
    assert!(redraws.get() >= 1, "the answer landing redraws the open page");
    draw(vc);
    assert!(vc.debug_bounds("settings-notifications-open-system").is_some(), "the page says macOS has them off");
    // A grant reads as allowed again, and the line goes.
    crate::attention::request_answered(true, false);
    vc.run_until_parked();
    draw(vc);
    assert!(vc.debug_bounds("settings-notifications-open-system").is_none(), "granted: no line");
    restore_state(state);
}

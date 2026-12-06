//! What the window's and the sessions' tests build their worlds from: a
//! hermetic state dir, a [`Harness`] root over it, and the session views a
//! test drives without a child. One copy of each, so a fix to a helper
//! reaches every test that leans on it.
//!
//! The arguments themselves are [`crate::Args::test`].

use crate::app::Harness;
use crate::session::{SessionHost, SessionRuntime, SessionView};
use gpui::{AppContext as _, Context, Entity, VisualTestContext, Window};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::MutexGuard;

// ------------------------------------------------------- hermetic state

/// What [`hermetic_state`] hands back: the store's env lock, the old
/// `BAAZ_STATE_DIR`, and the fresh dir. The caller gives it to
/// [`restore_state`] at the end of the test.
pub(crate) type StateGuard = (MutexGuard<'static, ()>, Option<OsString>, PathBuf);

/// A fresh, empty temp dir for one test, named after `prefix` and `name`
/// and unique within the process, so no two tests ever share one.
fn fresh_dir(prefix: &str, name: &str) -> PathBuf {
    static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
    let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("{prefix}-{name}-{}-{n}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).expect("probe state dir");
    dir
}

/// Point `BAAZ_STATE_DIR` at a fresh temp dir for the test's duration,
/// holding the store's env lock so no other test points it elsewhere
/// meanwhile. [`restore_state`] undoes it.
pub(crate) fn hermetic_state(name: &str) -> StateGuard {
    let dir = fresh_dir("baaz-test", name);
    let guard = crate::store::test_env_lock();
    let old = std::env::var_os("BAAZ_STATE_DIR");
    std::env::set_var("BAAZ_STATE_DIR", &dir);
    (guard, old, dir)
}

/// Undo [`hermetic_state`]: remove the temp dir and put the old value
/// back. The lock stays held until the test's thread ends, so what the
/// window writes as gpui shuts it down cannot land in the dir the next
/// test has just named.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn restore_state(state: StateGuard) {
    let (guard, old, dir) = state;
    let _ = std::fs::remove_dir_all(&dir);
    put_back("BAAZ_STATE_DIR", old);
    crate::store::hold_test_env_until_the_test_ends(guard);
}

/// What [`hermetic_scripted`] hands back: the lock, the old
/// `BAAZ_STATE_DIR`, `BAAZ_DETERMINISTIC` and
/// `BAAZ_PROVIDER_STATUS_SCRIPT`, and the fresh dir.
pub(crate) type ScriptedGuard = (MutexGuard<'static, ()>, Option<OsString>, Option<OsString>, Option<OsString>, PathBuf);

/// [`hermetic_state`] for the provider-status tests: also turns
/// determinism on and points the scripted statuses at `script` (or none).
/// [`restore_scripted`] undoes it.
pub(crate) fn hermetic_scripted(script: Option<&str>) -> ScriptedGuard {
    let dir = fresh_dir("baaz-connect", "scripted");
    let guard = crate::store::test_env_lock();
    let old_state = std::env::var_os("BAAZ_STATE_DIR");
    let old_det = std::env::var_os("BAAZ_DETERMINISTIC");
    let old_script = std::env::var_os("BAAZ_PROVIDER_STATUS_SCRIPT");
    std::env::set_var("BAAZ_STATE_DIR", &dir);
    std::env::set_var("BAAZ_DETERMINISTIC", "1");
    match script {
        Some(script) => std::env::set_var("BAAZ_PROVIDER_STATUS_SCRIPT", script),
        None => std::env::remove_var("BAAZ_PROVIDER_STATUS_SCRIPT"),
    }
    (guard, old_state, old_det, old_script, dir)
}

/// Undo [`hermetic_scripted`], holding the lock as [`restore_state`] does.
#[allow(clippy::needless_pass_by_value)]
pub(crate) fn restore_scripted(state: ScriptedGuard) {
    let (guard, old_state, old_det, old_script, dir) = state;
    let _ = std::fs::remove_dir_all(&dir);
    put_back("BAAZ_STATE_DIR", old_state);
    put_back("BAAZ_DETERMINISTIC", old_det);
    put_back("BAAZ_PROVIDER_STATUS_SCRIPT", old_script);
    crate::store::hold_test_env_until_the_test_ends(guard);
}

fn put_back(name: &str, old: Option<OsString>) {
    match old {
        Some(value) => std::env::set_var(name, value),
        None => std::env::remove_var(name),
    }
}

// ------------------------------------------------------------ the root

/// A [`Harness`] root over `args` in the test's empty window.
pub(crate) fn harness_with(vc: &mut VisualTestContext, args: crate::Args) -> Entity<Harness> {
    vc.update(|window, cx| cx.new(|cx| Harness::new(args, crate::runtime::CaptureToken::default(), window, cx)))
}

/// A [`Harness`] root on [`crate::Args::test`] for `dir`, on the login
/// screen as an offline boot leaves it.
pub(crate) fn boot_harness(vc: &mut VisualTestContext, dir: &Path) -> Entity<Harness> {
    harness_with(vc, crate::Args::test(dir))
}

/// Past the login screen to the signed-in shell, as a capture's
/// `--login signed-in` does.
pub(crate) fn sign_in(vc: &mut VisualTestContext, baaz: &Entity<Harness>) {
    vc.update(|window, cx| {
        baaz.update(cx, |h, cx| {
            h.args.login = crate::LoginSample::SignedIn;
            h.apply_login_sample(window, cx);
        })
    });
}

/// [`boot_harness`], then [`sign_in`].
pub(crate) fn boot_signed_in(vc: &mut VisualTestContext, dir: &Path) -> Entity<Harness> {
    let baaz = boot_harness(vc, dir);
    sign_in(vc, &baaz);
    baaz
}

// ------------------------------------------------------- session views

/// The open session's runtime.
pub(crate) fn runtime_of(baaz: &Entity<Harness>, vc: &mut VisualTestContext) -> Entity<SessionRuntime> {
    vc.update(|_, cx| active_runtime(baaz.read(cx), cx))
}

/// [`runtime_of`], from inside an update of the root.
pub(crate) fn active_runtime(harness: &Harness, cx: &gpui::App) -> Entity<SessionRuntime> {
    harness.active.clone().expect("open").read(cx).runtime().clone()
}

/// The runtime of session `id`, open or parked, as the registry finds it.
pub(crate) fn runtime_by_id(baaz: &Entity<Harness>, vc: &mut VisualTestContext, id: &str) -> Entity<SessionRuntime> {
    vc.update(|_, cx| baaz.update(cx, |h, cx| h.registry.find_runtime(h.active.as_ref(), id, cx))).expect("open")
}

/// A session view on the scripted stand-in, not registered anywhere.
pub(crate) fn view_for(harness: &mut Harness, id: &str, dir: &Path, window: &mut Window, cx: &mut Context<Harness>) -> Entity<SessionView> {
    let host = SessionHost {
        provider_id: "echo".to_owned(),
        workspace: dir.to_string_lossy().into_owned(),
        overlays: harness.overlays.clone(),
        capture: crate::runtime::CaptureToken::default(),
        terminal_host: None,
    };
    cx.new(|cx| SessionView::new(id.to_owned(), host, window, cx))
}

/// A plain view standing in for a browser chat, with its record marked.
pub(crate) fn chat_view(
    harness: &mut Harness,
    id: &str,
    window: &mut Window,
    cx: &mut Context<Harness>,
) -> Entity<SessionView> {
    let host = SessionHost {
        provider_id: crate::providers::ProviderId::Codex.as_str().to_owned(),
        workspace: harness.workspace(cx),
        overlays: harness.overlays.clone(),
        capture: crate::runtime::CaptureToken::default(),
        terminal_host: None,
    };
    harness.set_override(id, |meta| {
        meta.hidden = true;
        meta.browser_chat = true;
    }, cx);
    cx.new(|cx| SessionView::new(id.to_owned(), host, window, cx))
}

/// A view on one provider lane with no provider behind it: no child, no
/// wire — the catalog and the pick are what its tests drive, offline
/// throughout.
pub(crate) fn lane_view(
    vc: &mut VisualTestContext,
    provider_id: &str,
    session_id: &str,
) -> Entity<SessionView> {
    let provider_id = provider_id.to_owned();
    let session_id = session_id.to_owned();
    vc.update(|window, cx| {
        let host = SessionHost {
            provider_id,
            workspace: "/tmp/p3-model-picker".to_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| SessionView::new(session_id, host, window, cx))
    })
}

/// The lane channel's sender, held back for a test to drive the view with.
pub(crate) type LaneSender = futures::channel::mpsc::UnboundedSender<provider::ProviderEvent>;

/// A provider-lane view over a connected scripted provider, with the
/// sender half of its lane channel held back for the test to drive.
pub(crate) fn open_lane_view(vc: &mut VisualTestContext, session_id: &str) -> (Entity<SessionView>, LaneSender) {
    open_lane_view_as(vc, session_id, "codex")
}

/// [`open_lane_view`] on a named provider lane.
pub(crate) fn open_lane_view_as(
    vc: &mut VisualTestContext,
    session_id: &str,
    provider_id: &str,
) -> (Entity<SessionView>, LaneSender) {
    open_lane_view_on(vc, session_id, provider_id, provider::scripted::ScriptedProvider::new())
}

/// [`open_lane_view_as`] over a given stand-in — one with a capability
/// taken away ([`provider::scripted::ScriptedProvider::refusing`]), for
/// the tests of how a refusal reads.
pub(crate) fn open_lane_view_on(
    vc: &mut VisualTestContext,
    session_id: &str,
    provider_id: &str,
    adapter: provider::scripted::ScriptedProvider,
) -> (Entity<SessionView>, LaneSender) {
    lane_over(vc, session_id, provider_id, adapter, "/tmp/w1-lane")
}

/// A provider-lane view over a recording double, with the sender half of
/// its lane channel held back for the test to drive. Unlike
/// [`open_lane_view_on`], it runs the executor until parked once the view
/// is up.
pub(crate) fn open_recording_view(
    vc: &mut VisualTestContext,
    session_id: &str,
    provider_id: &str,
    adapter: impl provider::ProviderAdapter + 'static,
) -> (Entity<SessionView>, LaneSender) {
    open_recording_view_in(vc, session_id, provider_id, adapter, "/tmp/w3-lane")
}

/// [`open_recording_view`] in a folder of the test's own: what a test
/// that writes project state (memory notes) needs, so lane tests sharing
/// `/tmp/w3-lane` never see it.
pub(crate) fn open_recording_view_in(
    vc: &mut VisualTestContext,
    session_id: &str,
    provider_id: &str,
    adapter: impl provider::ProviderAdapter + 'static,
    workspace: &str,
) -> (Entity<SessionView>, LaneSender) {
    let lane = lane_over(vc, session_id, provider_id, adapter, workspace);
    vc.run_until_parked();
    lane
}

/// Connect `adapter` and open a lane view on it in `workspace`.
fn lane_over(
    vc: &mut VisualTestContext,
    session_id: &str,
    provider_id: &str,
    mut adapter: impl provider::ProviderAdapter + 'static,
    workspace: &str,
) -> (Entity<SessionView>, LaneSender) {
    adapter
        .connect(&provider::ConnectInfo::new("baaz", "0.0.0"))
        .expect("a test provider connects");
    let provider = provider::Provider::new(adapter);
    let (tx, rx) = futures::channel::mpsc::unbounded();
    let session_id = session_id.to_owned();
    let view = vc.update(|window, cx| {
        let host = SessionHost {
            provider_id: provider_id.to_owned(),
            workspace: workspace.to_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| SessionView::new_on_provider(session_id, provider, rx, host, window, cx))
    });
    (view, tx)
}

/// A view on a Muse lane of `hub`, attached to `s-1`.
pub(crate) fn open_live_view(vc: &mut VisualTestContext, hub: provider_muse::MuseHub, workspace: &str) -> Entity<SessionView> {
    use provider::ProviderAdapter as _;
    let mut lane = hub.lane();
    lane.connect(&crate::conn::connect_info()).expect("the stub shakes hands");
    let provider = provider::Provider::new(lane);
    provider
        .send(provider::Command::ResumeSession {
            fork: None,
            request_id: "r-1".into(),
            session_id: "s-1".into(),
            cursor: None,
            metadata_only: true,
            mode: None,
            workspace: None,
            env: Vec::new(),
        })
        .expect("the stub resumes");
    let (provider, events) = crate::conn::gate_quiet(provider);
    vc.update(|window, cx| {
        let host = SessionHost {
            provider_id: "meta".to_owned(),
            workspace: workspace.to_owned(),
            overlays: cx.new(|_| crate::overlays::Overlays::default()),
            capture: crate::runtime::CaptureToken::default(),
            terminal_host: None,
        };
        cx.new(|cx| SessionView::new_on_provider("s-1".to_owned(), provider, events, host, window, cx))
    })
}

/// Open a Codex lane through the root (over whatever stand-in its
/// registry opens) and return its id, runtime and view: the session the
/// no-view tests drive by folding the lane's events into the runtime, as
/// the drain task would.
pub(crate) fn open_quiet_lane(
    vc: &mut VisualTestContext,
    baaz: &Entity<Harness>,
) -> (String, Entity<SessionRuntime>, Entity<SessionView>) {
    vc.update(|window, cx| {
        baaz.update(cx, |harness, cx| {
            let workspace = harness.workspace(cx);
            harness.open_on_provider(crate::providers::ProviderId::Codex, None, workspace, window, cx);
        });
    });
    vc.run_until_parked();
    vc.update(|_, cx| {
        let view = baaz.read(cx).active.clone().expect("the lane opened");
        let runtime = view.read(cx).runtime().clone();
        (runtime.read(cx).session_id.clone(), runtime, view)
    })
}

/// Write a pre-migration pane as authored bytes and read back the actual row.
pub(crate) fn store_legacy_right_state(session: &'static str, legacy: &'static str) -> String {
    crate::db::call(crate::db::path(), move |db| {
        let row = crate::db::sessions::ensure_session(&db.conn, "", session, crate::db::sessions::ORIGIN_LISTED).unwrap();
        db.conn.execute("UPDATE session SET has_meta = 1, right_state = ?1 WHERE id = ?2", [legacy, &row]).unwrap();
        db.conn.query_row("SELECT right_state FROM session WHERE id = ?1", [&row], |r| r.get(0)).unwrap()
    }).unwrap()
}

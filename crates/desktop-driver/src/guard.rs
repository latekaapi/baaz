//! The focus guard: while a session holds an app, that app bringing itself
//! to the front (a timer, a finished load, a launch that activates) is
//! undone at once, back to whatever the person had in front.
//!
//! It rides cua's focus-steal preventer: one targeted lease per held pid,
//! restoring the app that was frontmost when it was armed. cua's leases end
//! after 5 s, so a thread re-arms each held pid every [`RENEW`]. A switch
//! the person makes is never undone (cua's `UndoWatch`), and an app already
//! in front when it is armed (the person put it there, or a foreground step
//! did) is not guarded until something else is in front again.

use platform_macos::focus_steal::{FocusStealPreventer, SuppressionLease};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// How often a held pid's lease is renewed: under cua's 5 s deadline.
const RENEW: Duration = Duration::from_secs(3);

#[derive(Default)]
pub struct Guard {
    held: Arc<Mutex<HashMap<i32, Option<SuppressionLease>>>>,
    renewing: bool,
}

/// The app in front now, by pid.
fn frontmost() -> Option<i32> {
    platform_macos::apps::list_running_apps().into_iter().find(|app| app.active).map(|app| app.pid)
}

/// A lease for `pid` restoring what is in front now; none while `pid` is.
fn arm(pid: i32) -> Option<SuppressionLease> {
    let front = frontmost()?;
    (front != pid).then(|| FocusStealPreventer::begin_suppression(Some(pid), front, "baaz.hold"))
}

impl Guard {
    /// Guards exactly `pids` from now on.
    pub fn set(&mut self, pids: &[i32]) {
        {
            let mut held = self.held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            held.retain(|pid, _| pids.contains(pid));
            for &pid in pids {
                held.entry(pid).or_insert_with(|| arm(pid));
            }
        }
        if !self.renewing && !pids.is_empty() {
            self.renewing = true;
            let held = Arc::downgrade(&self.held);
            std::thread::Builder::new()
                .name("desktop-focus-guard".into())
                .spawn(move || loop {
                    std::thread::sleep(RENEW);
                    let Some(held) = held.upgrade() else { return };
                    let pids: Vec<i32> = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner).keys().copied().collect();
                    // Armed outside the lock: reading the frontmost app
                    // walks the running apps.
                    let fresh: Vec<(i32, Option<SuppressionLease>)> = pids.into_iter().map(|pid| (pid, arm(pid))).collect();
                    let mut held = held.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                    for (pid, lease) in fresh {
                        // A pid let go meanwhile stays gone.
                        if let Some(slot) = held.get_mut(&pid) {
                            *slot = lease;
                        }
                    }
                })
                .expect("start the focus guard");
        }
    }
}

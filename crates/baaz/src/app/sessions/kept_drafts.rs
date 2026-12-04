//! Unsent words outlive the app (docs/90 F-207, F-238): what each session's
//! composer holds, and the messages waiting in its queue, are written a
//! moment after typing stops and again at quit, and put back when the
//! session opens.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use gpui::{Context, Entity, EntityId, Task, Window};

use crate::app::Harness;
use crate::session::{Draft, SessionView};

/// How long after the last change the words are written.
const SETTLE: Duration = Duration::from_millis(800);

/// What the store was last told. Rule 10: `restored` holds views, not
/// session ids, so nothing re-keys it; `new` is by session id, and one that
/// is no draft any more leaves at the next write.
#[derive(Default)]
pub(crate) struct KeptDrafts {
    /// Views whose session's kept words were put back: the composer is the
    /// truth from then on, so words sent since never come back.
    restored: HashSet<EntityId>,
    /// New sessions not sent yet: the folder, and the words its prompt
    /// history holds for them.
    new: HashMap<String, (String, String)>,
    write: Option<Task<()>>,
}

impl Harness {
    /// A composer or a queue changed: write what they hold once it settles.
    pub(crate) fn draft_changed(&mut self, cx: &mut Context<Self>) {
        if crate::runtime::captures() {
            return;
        }
        self.registry.kept_drafts.write = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SETTLE).await;
            let _ = this.update(cx, |this: &mut Self, cx| this.keep_drafts_now(cx));
        }));
    }

    /// [`Self::draft_changed`]'s write, without its wait: a session is about
    /// to open again and reads what is kept.
    pub(super) fn keep_drafts_now(&mut self, cx: &mut Context<Self>) {
        let history = self.keep_drafts(cx);
        if !history.is_empty() {
            cx.background_executor().spawn(async move { write_history(history) }).detach();
        }
    }

    /// Keep every open session's unsent words for the next launch, now.
    pub(crate) fn keep_drafts_at_quit(&mut self, cx: &mut Context<Self>) {
        self.registry.kept_drafts.write = None;
        write_history(self.keep_drafts(cx));
        crate::sessions::write(&self.session_list.read(cx).overrides);
    }

    /// Put each session's unsent words on its row, and say what the prompt
    /// histories must change. Rule 10: enumerated by `registry.live`, the
    /// sessions with a view; one without a view has no composer, and is
    /// never left without one while it holds words
    /// ([`crate::app::registry::SessionRegistry::parked_with_words`]). A new
    /// session not sent yet has no row to keep them on, so its text goes to
    /// the folder's prompt history, where ↑ finds it. A browser chat's box
    /// is never restored; skipped.
    fn keep_drafts(&mut self, cx: &mut Context<Self>) -> Vec<HistoryEdit> {
        let mut rows = Vec::new();
        let mut new = HashMap::new();
        for view in self.registry.live(self.active.as_ref()) {
            let view = view.read(cx);
            let rt = view.rt(cx);
            let id = rt.session_id.clone();
            if rt.is_replay() || self.registry.browser_chat().is_some_and(|chat| chat.read(cx).rt(cx).session_id == id) {
                continue;
            }
            if self.open_state.drafts.values().any(|draft| *draft == id) || rt.is_opening_lane() {
                let text = view.words_in_hand(cx).trim().to_owned();
                if !text.is_empty() {
                    new.insert(id, (rt.workspace_path().to_owned(), text));
                }
            } else {
                rows.push((id, view.draft_to_keep(cx)));
            }
        }
        self.session_list.update(cx, |list, _| {
            let mut changed = false;
            for (id, draft) in rows {
                if list.overrides.get(&id).and_then(|meta| meta.draft.as_ref()) != draft.as_ref() {
                    list.overrides.entry(id).or_default().draft = draft;
                    changed = true;
                }
            }
            if changed {
                crate::sessions::save(&list.overrides);
            }
        });
        let was = std::mem::replace(&mut self.registry.kept_drafts.new, new.clone());
        let gone = was.iter().filter(|(id, _)| !new.contains_key(*id)).map(|(_, (folder, text))| (folder.clone(), Some(text.clone()), None));
        let moved = new.iter().filter(|(id, now)| was.get(*id) != Some(*now)).map(|(id, (folder, text))| {
            let before = was.get(id).filter(|(old, _)| old == folder).map(|(_, text)| text.clone());
            (folder.clone(), before, Some(text.clone()))
        });
        gone.chain(moved).collect()
    }

    /// Put back what was kept for the session `view` opened, once for each
    /// view. A composer already holding something wins, and so does a
    /// session still holding its queue.
    pub(super) fn restore_kept_draft(&mut self, session_id: &str, view: &Entity<SessionView>, window: &mut Window, cx: &mut Context<Self>) {
        if !self.registry.kept_drafts.restored.insert(view.entity_id()) || view.read(cx).rt(cx).holds_messages() {
            return;
        }
        let Some(kept) = self.session_list.read(cx).overrides.get(session_id).and_then(|meta| meta.draft.clone()) else { return };
        match serde_json::from_str::<Draft>(&kept) {
            Ok(draft) => Self::land_moving_draft(view, Some(draft), window, cx),
            Err(error) => crate::baaz_log!("the unsent words kept for {session_id} do not read ({error})"),
        }
    }
}

/// A folder, the unsent words its prompt history holds, and what they are now.
type HistoryEdit = (String, Option<String>, Option<String>);

/// Blocks on the database's writer.
fn write_history(edits: Vec<HistoryEdit>) {
    for (folder, was, now) in edits {
        crate::history::keep_unsent(&folder, was.as_deref(), now.as_deref());
    }
}

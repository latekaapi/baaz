//! Settings › Memory: the page and the memory groups it lists.
use super::*;

impl SettingsPage {
    pub(super) fn settings_memory_page(&self, cx: &mut Context<Self>) -> AnyElement {
        let mut stack = settings_sections_stack();
        for (g, group) in self.facts.memory.iter().enumerate() {
            let rows: Vec<AnyElement> = group
                .notes
                .iter()
                .enumerate()
                .map(|(n, note)| {
                    let path = group.dir.join(&note.file);
                    let open = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| cx.emit(SettingsEvent::OpenNote(path.clone())));
                    let (dir, title) = (group.dir.clone(), note.title.clone());
                    let delete = cx.listener(move |_: &mut Self, _: &gpui::ClickEvent, _, cx| {
                        cx.emit(SettingsEvent::DeleteNote { dir: dir.clone(), title: title.clone() })
                    });
                    let kind = if note.kind.is_empty() { "note".to_owned() } else { note.kind.clone() };
                    settings_row(note.title.clone())
                        .description(format!("{kind} \u{b7} {}", note.date))
                        .control(
                            h_flex()
                                .gap(px(scale::SP_2))
                                .child(button(format!("memory-open-{g}-{n}"), "Open").accessibility_label(format!("Open the note {}", note.title)).on_click(open))
                                .child(
                                    icon_button(format!("memory-delete-{g}-{n}"), IconName::Trash)
                                        .ghost()
                                        .muted()
                                        .accessibility_label(format!("Delete the note {}", note.title))
                                        .on_click(delete),
                                ),
                        )
                        .into_any_element()
                })
                .collect();
            let note = if group.notes.is_empty() {
                if group.name == "Personal" { "No personal notes yet. Agents save notes about you here." } else { "No notes yet. Agents save notes here as they learn." }.to_owned()
            } else if group.name == "Personal" {
                "Notes about you, in every project.".to_owned()
            } else {
                "Shared by every agent in this project.".to_owned()
            };
            stack = stack.child(section(group.name.clone()).rows(rows).note(note));
        }
        stack.into_any_element()
    }
}

/// The Memory page's groups, read at most every two seconds: the page's
/// facts are asked for on every frame, and the notes are files.
/// [`forget_memory_groups`] drops the copy after a delete.
pub(super) fn memory_groups_cached(projects: impl Iterator<Item = (String, std::path::PathBuf)>) -> Vec<MemoryGroup> {
    use std::sync::Mutex;
    type Kept = (std::time::Instant, Vec<(String, std::path::PathBuf)>, Vec<MemoryGroup>);
    static KEPT: Mutex<Option<Kept>> = Mutex::new(None);
    let projects: Vec<(String, std::path::PathBuf)> = projects.collect();
    let mut kept = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some((at, for_projects, groups)) = kept.as_ref() {
        if *for_projects == projects && at.elapsed() < std::time::Duration::from_secs(2) && !MEMORY_STALE.load(std::sync::atomic::Ordering::Relaxed) {
            return groups.clone();
        }
    }
    MEMORY_STALE.store(false, std::sync::atomic::Ordering::Relaxed);
    let groups = memory_groups(projects.clone().into_iter());
    *kept = Some((std::time::Instant::now(), projects, groups.clone()));
    groups
}

/// A note was deleted: the next frame reads the notes again.
pub(super) fn forget_memory_groups() {
    MEMORY_STALE.store(true, std::sync::atomic::Ordering::Relaxed);
}

/// The Memory page's groups: each adopted project's notes (shared with its
/// worktrees), then the personal notes. Each note's type is read from its
/// file and its day from the file's time.
pub(super) fn memory_groups(projects: impl Iterator<Item = (String, std::path::PathBuf)>) -> Vec<MemoryGroup> {
    let read = |name: String, dir: std::path::PathBuf| {
        let notes = baaz_core::memory::list(&dir)
            .into_iter()
            .map(|(title, file, _)| {
                let path = dir.join(&file);
                let kind = std::fs::read_to_string(&path).map(|text| baaz_core::memory::parse(&text, &file).kind).unwrap_or_default();
                let date = std::fs::metadata(&path)
                    .and_then(|meta| meta.modified())
                    .ok()
                    .map(|at| chrono::DateTime::<chrono::Local>::from(at).format("%-d %b %Y").to_string())
                    .unwrap_or_default();
                MemoryNoteRow { title, file, kind, date }
            })
            .collect();
        MemoryGroup { name, dir, notes }
    };
    let mut seen = std::collections::HashSet::new();
    // By name: the page is a reference list, and recency would reorder it
    // under the person's eye.
    let mut projects: Vec<(String, std::path::PathBuf)> = projects.collect();
    projects.sort_by_key(|project| project.0.to_lowercase());
    let mut groups: Vec<MemoryGroup> = projects
        .into_iter()
        .filter_map(|(name, root)| {
            let dir = baaz_core::memory::project_dir(&root);
            seen.insert(dir.clone()).then(|| read(name, dir))
        })
        .collect();
    groups.push(read("Personal".to_owned(), baaz_core::memory::personal_dir()));
    groups
}

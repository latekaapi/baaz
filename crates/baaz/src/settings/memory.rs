//! Settings › Memory: the page and the memory groups it lists.
use super::*;
use crate::sidebar::SessionEntry;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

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
            } else if let Some(root) = &group.unfiled_folder {
                tilde_path(root)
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

struct Kept {
    at: std::time::Instant,
    projects: Vec<(String, PathBuf)>,
    visible: Weak<Vec<SessionEntry>>,
    groups: Vec<MemoryGroup>,
}

thread_local! {
    static KEPT: std::cell::RefCell<Option<Kept>> = const { std::cell::RefCell::new(None) };
}

/// For unchanged folders, read files at most every two seconds. The
/// sidebar shares its visible rows until invalidation. A weak reference
/// lets us reuse the result without sorting or retaining all those rows.
pub(super) fn memory_groups_cached(projects: impl Iterator<Item = (String, PathBuf)>, visible: &Rc<Vec<SessionEntry>>) -> Vec<MemoryGroup> {
    let projects: Vec<_> = projects.collect();
    let rows = Rc::downgrade(visible);
    KEPT.with_borrow_mut(|slot| {
        if let Some(kept) = slot.as_ref() {
            if kept.visible.ptr_eq(&rows) && kept.projects == projects && kept.at.elapsed() < std::time::Duration::from_secs(2) {
                return kept.groups.clone();
            }
        }
        let groups = memory_groups(projects.iter().cloned(), visible);
        *slot = Some(Kept { at: std::time::Instant::now(), projects, visible: rows, groups: groups.clone() });
        groups
    })
}

/// A note was deleted. Read the files again on the next frame.
pub(super) fn forget_memory_groups() {
    KEPT.set(None);
}

/// List adopted projects, then visible unfiled folders with notes, then
/// personal notes. A shared memory directory belongs to its first group.
pub(super) fn memory_groups(projects: impl Iterator<Item = (String, PathBuf)>, visible: &[SessionEntry]) -> Vec<MemoryGroup> {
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
        MemoryGroup { name, dir, notes, unfiled_folder: None }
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
    for (root, _) in crate::sidebar::shown_workspaces(visible) {
        let folder = PathBuf::from(&root);
        if !folder.is_absolute() {
            continue;
        }
        let dir = baaz_core::memory::project_dir(&folder);
        if seen.insert(dir.clone()) {
            let mut group = read(format!("{} · Unfiled", crate::sidebar::workspace_folder(&root)), dir);
            if !group.notes.is_empty() {
                group.unfiled_folder = Some(folder);
                groups.push(group);
            }
        }
    }
    groups.push(read("Personal".to_owned(), baaz_core::memory::personal_dir()));
    groups
}

//! The skill folders every provider shares, the app's half (docs/85 16.2):
//! the catalog read from disk (cached briefly — the `/` menu asks on every
//! keystroke) with Codex's built-ins from Baaz's Codex home (docs/90 4.5),
//! each provider's own switches, and what the `/` menu offers on a
//! session: the folder skills its provider loads (with their descriptions;
//! a switched-off one hidden), and on a provider that loads no folder, the
//! same skills as text to paste (never another provider's built-in).
//!
//! Not keyed by session id: per workspace and provider.

use baaz_core::skill_catalog::{CatalogSkill, Source};
use std::sync::atomic::{AtomicBool, Ordering};

/// The `/` menu row's scope for a pasted skill.
pub(crate) const PASTE_SCOPE: &str = "paste";

/// Set by the capture fixture: captures read these instead of the
/// machine's folders (which would differ run to run).
static FIXTURE: AtomicBool = AtomicBool::new(false);

const SOURCES: [Source; 7] = [Source::Agents, Source::RepoAgents, Source::Claude, Source::RepoClaude, Source::Codex, Source::RepoCodex, Source::CodexBuiltin];

/// Whether `wire` loads any skill folder itself.
pub(crate) fn loads_folders(wire: &str) -> bool {
    SOURCES.iter().any(|s| s.seen_by().contains(&wire))
}

/// The key `wire`'s own switch names a skill by: Codex's SKILL.md path —
/// its real path, the one Codex lists a linked skill by (probed 1 Dec 2026,
/// docs/90-evidence/4.2), so a skill folder that is itself a link still
/// switches — and Claude Code's skill name.
pub(crate) fn switch_key(wire: &str, skill: &CatalogSkill) -> String {
    if wire == "codex" {
        #[cfg(test)]
        note_disk_read();
        std::fs::canonicalize(&skill.path).unwrap_or_else(|_| skill.path.clone()).to_string_lossy().into_owned()
    } else {
        skill.name.clone()
    }
}

/// How `wire` sees `skill`, for its cell on the Skills page (docs/90 4.5):
/// its own switch where it loads the skill, "built in" for its own
/// built-in, "pasted" where it loads no folder, else "not seen" with the
/// reason. Every provider gets a cell on every row.
pub(crate) fn reach(wire: &str, skill: &CatalogSkill, key: &str, switches: &provider::skill_switches::SkillSwitches) -> aui::skills::CatalogReach {
    use aui::skills::CatalogReach;
    if skill.seen_by().contains(&wire) {
        if skill.source.built_in() {
            CatalogReach::BuiltIn
        } else {
            CatalogReach::Loads { on: switches.is_on(wire, key) }
        }
    } else if !loads_folders(wire) && !skill.source.built_in() {
        CatalogReach::Pasted
    } else {
        let why = baaz_core::skill_catalog::not_seen_reason(skill.source, wire).unwrap_or_else(|| "Not in a folder this agent reads.".to_owned());
        CatalogReach::NotSeen { reason: why.into() }
    }
}

#[cfg(test)]
thread_local! {
    /// How many folder scans and switch-file reads ran on this thread: a
    /// test's proof that a path read none.
    static DISK_READS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// How many folder scans and switch-file reads ran on the calling thread.
#[cfg(test)]
pub(crate) fn disk_reads_here() -> u64 {
    DISK_READS.with(std::cell::Cell::get)
}

#[cfg(test)]
pub(crate) fn note_disk_read() {
    DISK_READS.with(|reads| reads.set(reads.get() + 1));
}

type Kept = (std::time::Instant, String, Vec<CatalogSkill>);
static KEPT: std::sync::Mutex<(u64, Option<Kept>)> = std::sync::Mutex::new((0, None));

/// Baaz itself changed a skill (F-195): the next [`catalog`] reads the disk.
pub(crate) fn forget() {
    let mut cache = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    cache.0 += 1;
    cache.1 = None;
}

/// The folders' skills for a session in `repo`: the machine's, cached two
/// seconds; none in a capture unless its fixture is on.
pub(crate) fn catalog(repo: &str) -> Vec<CatalogSkill> {
    #[cfg(test)]
    DISK_READS.with(|reads| reads.set(reads.get() + 1));
    // A capture or a test never reads the machine's folders.
    if (crate::runtime::captures() || cfg!(test)) && !FIXTURE.load(Ordering::Relaxed) {
        return Vec::new();
    }
    cached_catalog(repo, || if FIXTURE.load(Ordering::Relaxed) { fixture() } else {
        let home = std::env::var_os("HOME").map(std::path::PathBuf::from).unwrap_or_default();
        let mut found = baaz_core::skill_catalog::scan(&home, (!repo.is_empty()).then(|| std::path::Path::new(repo)));
        found.extend(baaz_core::skill_catalog::scan_codex_builtins(&crate::providers::codex_home(&crate::store::support_dir())));
        found
    })
}

fn cached_catalog(repo: &str, scan: impl FnOnce() -> Vec<CatalogSkill>) -> Vec<CatalogSkill> {
    let generation = {
        let cache = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some((at, for_repo, skills)) = &cache.1 {
            if for_repo == repo && at.elapsed() < std::time::Duration::from_secs(2) {
                return skills.clone();
            }
        }
        cache.0
    };
    let skills = scan();
    let mut cache = KEPT.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if cache.0 == generation {
        cache.1 = Some((std::time::Instant::now(), repo.to_owned(), skills.clone()));
    }
    skills
}

/// Each provider's skill switches, from the switch file. Blocking.
pub(crate) fn switches() -> provider::skill_switches::SkillSwitches {
    #[cfg(test)]
    DISK_READS.with(|reads| reads.set(reads.get() + 1));
    provider::skill_switches::load(&crate::store::support_dir())
}

/// The `/` menu's skills on a `wire` session: `base` (the provider's own
/// list, or the managed catalog) with the folder skills it loads added or
/// described, switched-off ones hidden; on a provider that loads no
/// folder, the folder skills as paste rows it does not already have.
pub(crate) fn menu_rows(wire: &str, repo: &str, base: Vec<crate::skills::Skill>) -> Vec<crate::skills::Skill> {
    let folders = catalog(repo);
    if folders.is_empty() {
        return base;
    }
    merge(wire, folders, &switches(), base)
}

/// [`menu_rows`]' merge, given the folders and the switches.
fn merge(wire: &str, folders: Vec<CatalogSkill>, switches: &provider::skill_switches::SkillSwitches, mut base: Vec<crate::skills::Skill>) -> Vec<crate::skills::Skill> {
    let native = loads_folders(wire);
    for skill in folders {
        if skill.seen_by().contains(&wire) {
            if !switches.is_on(wire, &switch_key(wire, &skill)) {
                base.retain(|s| s.name != skill.name);
                continue;
            }
            match base.iter_mut().find(|s| s.name == skill.name) {
                Some(row) if row.description.is_none() => row.description = skill.description.clone(),
                Some(_) => {}
                None => base.push(crate::skills::Skill { id: skill.name.clone(), name: skill.name.clone(), description: skill.description.clone(), ..Default::default() }),
            }
        } else if !native && !skill.source.built_in() && !base.iter().any(|s| s.name == skill.name) {
            base.push(crate::skills::Skill {
                id: format!("paste:{}", skill.path.display()),
                name: skill.name.clone(),
                description: skill.description.clone(),
                scope: Some(PASTE_SCOPE.to_owned()),
                path: Some(skill.path.to_string_lossy().into_owned()),
                ..Default::default()
            });
        }
    }
    base
}

/// How a message on `wire` names a skill so the provider runs it: Codex
/// mentions a skill as `$name` (its own syntax; F-122, seen live at Gate 4b:
/// `/walkthrough` never reached the skill, `$walkthrough` did); Claude Code
/// runs `/name`, and Muse runs its own catalog's `/name`.
fn mention_sigil(wire: &str) -> char {
    if wire == "codex" { '$' } else { '/' }
}

/// What picking `skill` from the `/` menu on a `wire` session puts in the
/// composer (docs/90 4.11): a paste row's body, capped (a provider that
/// loads no folder, docs/85 16.2); otherwise the mention `wire` runs —
/// `$name ` on Codex, `/name ` elsewhere. Enter and a click both use it.
pub(crate) fn insertion(wire: &str, skill: &crate::skills::Skill) -> String {
    if skill.scope.as_deref() == Some(PASTE_SCOPE) {
        if let Some(paste) = paste_for(skill) {
            return paste;
        }
    }
    format!("{} ", mention(wire, skill))
}

/// A `/` menu skill row's name as `wire` mentions it (docs/90 4.11): what
/// the row is labelled and what a pick inserts — `$name` on Codex, `/name`
/// elsewhere and on a paste row (its body goes, not a mention).
pub(crate) fn mention(wire: &str, skill: &crate::skills::Skill) -> String {
    let sigil = if skill.scope.as_deref() == Some(PASTE_SCOPE) { '/' } else { mention_sigil(wire) };
    format!("{sigil}{}", skill.name)
}

/// The model-visible form of a message the person typed on `wire`
/// (docs/90 4.11): on a provider whose skill mention is not `/`, a message
/// that opens with `/name` naming one of `skills` opens with that
/// provider's mention instead (`$name` on Codex). Only the first token: a
/// `/word` later in a message is a path as often as a skill. Anything else,
/// and every message on a `/` provider, is returned as typed.
/// `skills` (the session's `/` menu skills) is asked only for such a message.
pub(crate) fn wire_text(wire: &str, text: &str, skills: impl FnOnce() -> Vec<crate::skills::Skill>) -> String {
    let sigil = mention_sigil(wire);
    if sigil == '/' {
        return text.to_owned();
    }
    let Some(rest) = text.strip_prefix('/') else { return text.to_owned() };
    let name = rest.split(char::is_whitespace).next().unwrap_or_default();
    if name.is_empty() || !skills().iter().any(|s| s.name == name && s.scope.as_deref() != Some(PASTE_SCOPE)) {
        return text.to_owned();
    }
    format!("{sigil}{rest}")
}

/// What a chosen paste row puts in the composer: the skill's body, capped.
pub(crate) fn paste_for(skill: &crate::skills::Skill) -> Option<String> {
    let path = skill.path.as_deref()?;
    let catalog_skill = CatalogSkill { name: skill.name.clone(), description: skill.description.clone(), path: path.into(), source: Source::Agents };
    baaz_core::skill_catalog::paste_text(&catalog_skill)
}

/// The capture fixture's skills (docs/85 16.2, docs/90 4.5): four folders
/// and a Codex built-in, no disk.
fn fixture() -> Vec<CatalogSkill> {
    let skill = |name: &str, desc: &str, path: &str, source| CatalogSkill { name: name.into(), description: Some(desc.into()), path: path.into(), source };
    vec![
        skill("deploy", "Ship the web app to staging", "/fixture/acme-web/.agents/skills/deploy/SKILL.md", Source::RepoAgents),
        skill("review-pr", "Review a pull request against the team checklist", "/fixture/home/.agents/skills/review-pr/SKILL.md", Source::Agents),
        skill("lint-fix", "Fix lint errors the project's way", "/fixture/acme-web/.claude/skills/lint-fix/SKILL.md", Source::RepoClaude),
        skill("release-notes", "Draft release notes from the merged PRs", "/fixture/home/.claude/skills/release-notes/SKILL.md", Source::Claude),
        skill("imagegen", "Generate or edit images", "/fixture/state/codex-home/skills/.system/imagegen/SKILL.md", Source::CodexBuiltin),
    ]
}

#[cfg(feature = "probe")]
pub(crate) fn fixture_enabled() -> bool {
    FIXTURE.load(Ordering::Relaxed)
}

/// `skills-folders-fixture` (captures): the Skills page's folder section
/// and the `/` menu read the fixture skills.
#[cfg(feature = "probe")]
pub(crate) fn step_fixture() -> crate::steps::StepResult {
    if !crate::runtime::captures() {
        return Err("skills-folders-fixture: captures only".into());
    }
    FIXTURE.store(true, Ordering::Relaxed);
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn focus_can_invalidate_while_directory_discovery_is_running() {
        super::cached_catalog("/fixture/cache-order", || {
            assert!(super::KEPT.try_lock().is_ok(), "the scanner owns the mutex needed by focus");
            super::forget();
            super::fixture()
        });
        assert!(super::cached_catalog("/fixture/cache-order", Vec::new).is_empty());
    }

    use super::*;

    #[test]
    fn the_menu_adds_described_folder_skills_hides_switched_off_and_pastes_elsewhere() {
        let folders = fixture();
        let mut switches = provider::skill_switches::SkillSwitches::default();
        switches.off.entry("codex".into()).or_default().insert("/fixture/acme-web/.agents/skills/deploy/SKILL.md".into());
        // Claude Code listed review-pr by name only: the folder describes it.
        let base = vec![crate::skills::Skill { id: "review-pr".into(), name: "review-pr".into(), ..Default::default() }];
        let claude = merge("claude-code", folders.clone(), &switches, base);
        let names: Vec<(&str, Option<&str>)> = claude.iter().map(|s| (s.name.as_str(), s.description.as_deref())).collect();
        // A repo's .agents/skills reaches Claude Code too (through Baaz's
        // --add-dir links, probed 26 Nov 2026), so deploy is offered.
        assert_eq!(names, vec![
            ("review-pr", Some("Review a pull request against the team checklist")),
            ("deploy", Some("Ship the web app to staging")),
            ("lint-fix", Some("Fix lint errors the project's way")),
            ("release-notes", Some("Draft release notes from the merged PRs")),
        ], "never Codex's built-in");
        let codex: Vec<String> = merge("codex", folders.clone(), &switches, Vec::new()).into_iter().map(|s| s.name).collect();
        assert_eq!(codex, vec!["review-pr", "release-notes", "imagegen"], "deploy is switched off for Codex");
        let muse = merge("muse", folders, &switches, Vec::new());
        let pasted: Vec<&str> = muse.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(pasted, vec!["deploy", "review-pr", "lint-fix", "release-notes"], "every folder skill, never a built-in");
        assert!(muse.iter().all(|s| s.scope.as_deref() == Some(PASTE_SCOPE) && s.path.is_some()), "Muse loads no folder: every one pastes");
    }

    /// docs/90 4.5 (F-044): `/` on Codex lists the skills Codex sees — the
    /// person's Claude Code skills through its home's links, its own
    /// built-ins — with nothing from Codex itself as the base; a project's
    /// `.claude/skills` it cannot see stays out.
    #[test]
    fn the_codex_menu_lists_the_skills_codex_sees() {
        let switches = provider::skill_switches::SkillSwitches::default();
        let rows = merge("codex", fixture(), &switches, Vec::new());
        let names: Vec<(&str, Option<&str>, Option<&str>)> = rows.iter().map(|s| (s.name.as_str(), s.description.as_deref(), s.scope.as_deref())).collect();
        assert_eq!(names, vec![
            ("deploy", Some("Ship the web app to staging"), None),
            ("review-pr", Some("Review a pull request against the team checklist"), None),
            ("release-notes", Some("Draft release notes from the merged PRs"), None),
            ("imagegen", Some("Generate or edit images"), None),
        ]);
    }

    /// docs/90 4.11 (F-122): the pick's text per provider and the typed
    /// rewrite — Codex mentions `$name`, the others `/name`; only a leading
    /// `/name` naming a listed (not pasted) skill changes, only on Codex.
    #[test]
    fn a_skill_mention_is_the_one_each_provider_runs() {
        let row = crate::skills::Skill { id: "review-pr".into(), name: "review-pr".into(), ..Default::default() };
        assert_eq!(insertion("codex", &row), "$review-pr ");
        assert_eq!(insertion("claude-code", &row), "/review-pr ");
        assert_eq!(insertion("muse", &row), "/review-pr ");
        assert_eq!(mention("codex", &row), "$review-pr", "the row reads what the pick inserts");
        assert_eq!(mention("codex", &crate::skills::Skill { scope: Some(PASTE_SCOPE.into()), ..row.clone() }), "/review-pr");
        let listed = || vec![row.clone()];
        assert_eq!(wire_text("codex", "/review-pr #42 please", listed), "$review-pr #42 please");
        assert_eq!(wire_text("codex", "/review-pr", listed), "$review-pr");
        assert_eq!(wire_text("codex", "/review-prs", listed), "/review-prs", "a longer word is not the skill");
        assert_eq!(wire_text("codex", "look at /review-pr", listed), "look at /review-pr", "only the first token");
        assert_eq!(wire_text("claude-code", "/review-pr", listed), "/review-pr");
        assert_eq!(wire_text("muse", "/review-pr", || panic!("a `/` provider never asks for the list")), "/review-pr");
        let pasted = crate::skills::Skill { scope: Some(PASTE_SCOPE.into()), ..row.clone() };
        assert_eq!(wire_text("codex", "/review-pr", || vec![pasted.clone()]), "/review-pr", "a paste row is no mention");
    }

    /// A skill folder that is itself a link switches on Codex by the real
    /// path Codex lists it by.
    #[test]
    fn a_codex_switch_names_the_skills_real_path() {
        let root = std::env::temp_dir().join(format!("skill-switch-key-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let real = root.join("elsewhere/decoction");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("SKILL.md"), "x").unwrap();
        std::fs::create_dir_all(root.join("home/.claude/skills")).unwrap();
        std::os::unix::fs::symlink(&real, root.join("home/.claude/skills/decoction")).unwrap();
        let s = CatalogSkill { name: "decoction".into(), description: None, path: root.join("home/.claude/skills/decoction/SKILL.md"), source: Source::Claude };
        assert_eq!(switch_key("codex", &s), std::fs::canonicalize(real.join("SKILL.md")).unwrap().to_string_lossy());
        assert_eq!(switch_key("claude-code", &s), "decoction");
        let _ = std::fs::remove_dir_all(&root);
    }

    /// docs/90 4.5 (F-044): every row shows Claude Code, Codex and Muse;
    /// a skill only in `~/.claude/skills` is Codex's own switch, not "not
    /// seen"; a project's `.claude/skills` is not seen by Codex, with why;
    /// Codex's built-in is read-only and nobody else's; Muse pastes the rest.
    #[test]
    fn every_skill_shows_all_three_providers() {
        use aui::skills::CatalogReach;
        let mut switches = provider::skill_switches::SkillSwitches::default();
        switches.off.entry("codex".into()).or_default().insert("/fixture/home/.claude/skills/release-notes/SKILL.md".into());
        let cells = |name: &str| -> Vec<CatalogReach> {
            let skill = fixture().into_iter().find(|s| s.name == name).unwrap();
            ["claude-code", "codex", "muse"].iter().map(|wire| reach(wire, &skill, &switch_key(wire, &skill), &switches)).collect()
        };
        let on = |on| CatalogReach::Loads { on };
        assert_eq!(cells("review-pr"), vec![on(true), on(true), CatalogReach::Pasted]);
        assert_eq!(cells("release-notes"), vec![on(true), on(false), CatalogReach::Pasted], "Codex sees a ~/.claude/skills skill and switches it");
        let lint = cells("lint-fix");
        assert_eq!((&lint[0], &lint[2]), (&on(true), &CatalogReach::Pasted));
        assert!(matches!(&lint[1], CatalogReach::NotSeen { reason } if reason.contains(".agents/skills")), "{lint:?}");
        let built = cells("imagegen");
        assert_eq!(built[1], CatalogReach::BuiltIn);
        for cell in [&built[0], &built[2]] {
            assert!(matches!(cell, CatalogReach::NotSeen { reason } if reason.as_ref() == "Built into Codex."), "{cell:?}");
        }
    }

    /// docs/90 4.5: what the page's catalog says about each personal
    /// folder is what the two private homes actually link — a folder seen
    /// by a CLI is one of that CLI's home's skill sources, so the page's
    /// "every agent" never claims a link that is not made.
    #[test]
    fn the_catalog_matches_the_links_the_private_homes_make() {
        let home = std::path::Path::new("/h");
        let claude = crate::providers::skill_link_sources(crate::providers::ProviderId::ClaudeCode, home);
        let codex = crate::providers::skill_link_sources(crate::providers::ProviderId::Codex, home);
        for (source, folder) in [(Source::Agents, "/h/.agents/skills"), (Source::Claude, "/h/.claude/skills"), (Source::Codex, "/h/.codex/skills")] {
            let folder = std::path::PathBuf::from(folder);
            assert_eq!(source.seen_by().contains(&"claude-code"), claude.contains(&folder), "{source:?} for Claude Code");
            assert_eq!(source.seen_by().contains(&"codex"), codex.contains(&folder), "{source:?} for Codex");
        }
    }

    #[test]
    fn who_loads_folders_and_how_switches_name_a_skill() {
        assert!(loads_folders("codex") && loads_folders("claude-code"));
        assert!(!loads_folders("muse") && !loads_folders("acp"));
        let s = CatalogSkill { name: "deploy".into(), description: None, path: "/r/.agents/skills/deploy/SKILL.md".into(), source: Source::RepoAgents };
        assert_eq!(switch_key("codex", &s), "/r/.agents/skills/deploy/SKILL.md");
        assert_eq!(switch_key("claude-code", &s), "deploy");
    }
}

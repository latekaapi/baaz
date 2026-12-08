//! One catalog of skills across providers: every
//! skill folder Baaz knows, read from disk, each skill with the providers
//! that see it — so one page can list them all and the `/` menu can offer
//! them on any provider. Muse's own list stays its CLI's
//! ([`crate::skills`]); this covers the folders.
//!
//! Who sees what (probed 25 Nov 2026 where it says so). The person's three
//! folders reach both CLIs through Baaz's private homes (docs/90 4.5): each
//! home's `skills/` holds one link per skill of all three
//! (`provider_claude_code::home::skill_sources`,
//! `provider_codex::home::skill_sources`), so sharing needs no control.
//! * `~/.agents/skills` — Codex natively (probed, codex 0.144.6) and
//!   through its home's links, Claude Code through its home's links.
//! * `~/.claude/skills` — Claude Code; Codex through its home's links.
//! * `~/.codex/skills` — Codex; Claude Code through its home's links.
//! * a repo's `.agents/skills` — Codex natively (probed). Claude Code does
//!   not read it (probed 26 Nov 2026, claude 2.1.276); it sees it through
//!   Baaz's per-repo folder of links handed over with `--add-dir`.
//! * a repo's `.claude/skills` — Claude Code only; a repo's
//!   `.codex/skills` — Codex only ([`not_seen_reason`] says why).
//! * Codex's built-in skills (`<codex home>/skills/.system`, written by
//!   Codex) — Codex only, listed read-only ([`scan_codex_builtins`]).
//!
//! * Muse loads the person's three folders itself, and a trusted project's
//!   (probed 3 Dec 2026, muse 1.4.25): its own list says which, so its cell
//!   on the page and its `/` menu follow that list, not this one.
//!
//! A provider that does not load a skill (ACP; Muse in a project it does
//! not trust) is
//! offered a skill as its SKILL.md pasted into the prompt, capped
//! ([`paste_text`]); never a built-in, which is Codex's own.

use std::path::{Path, PathBuf};

/// Where a skill lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    /// `~/.agents/skills`.
    Agents,
    /// A repo's `.agents/skills`.
    RepoAgents,
    /// `~/.claude/skills`.
    Claude,
    /// A repo's `.claude/skills`.
    RepoClaude,
    /// `~/.codex/skills`.
    Codex,
    /// A repo's `.codex/skills`.
    RepoCodex,
    /// Codex's own built-in skills: listed, never switched or pasted.
    CodexBuiltin,
}

impl Source {
    /// The providers (wire ids) that load skills from here themselves.
    pub fn seen_by(self) -> &'static [&'static str] {
        match self {
            Self::Agents | Self::Claude | Self::Codex | Self::RepoAgents => &["claude-code", "codex"],
            Self::RepoCodex | Self::CodexBuiltin => &["codex"],
            Self::RepoClaude => &["claude-code"],
        }
    }

    /// The folder's own words for the page (`~/.agents/skills`).
    pub fn label(self) -> &'static str {
        match self {
            Self::Agents => "~/.agents/skills",
            Self::RepoAgents => ".agents/skills",
            Self::Claude => "~/.claude/skills",
            Self::RepoClaude => ".claude/skills",
            Self::Codex => "~/.codex/skills",
            Self::RepoCodex => ".codex/skills",
            Self::CodexBuiltin => "built in",
        }
    }

    /// Whether the folder belongs to the project rather than the person.
    pub fn in_repo(self) -> bool {
        matches!(self, Self::RepoAgents | Self::RepoClaude | Self::RepoCodex)
    }

    /// Whether it is a provider's own built-in: read-only on the page, never
    /// pasted into another provider's prompt.
    pub fn built_in(self) -> bool {
        matches!(self, Self::CodexBuiltin)
    }
}

/// Why `wire` (a provider that loads skill folders) does not see a skill
/// from `source`, in words for that provider's own cell, its name read
/// from the registry; `None` when it does. A provider that loads
/// no folder is not asked: it gets a paste.
pub fn not_seen_reason(source: Source, wire: &str) -> Option<String> {
    use crate::providers::ProviderId;
    if source.seen_by().contains(&wire) {
        return None;
    }
    let reader = |id: ProviderId, own: &str| format!("{} reads this project's .agents/skills and {own}. Move the skill to .agents/skills to share it.", id.label());
    Some(match source {
        Source::RepoClaude => reader(ProviderId::Codex, ".codex/skills"),
        Source::RepoCodex => reader(ProviderId::ClaudeCode, ".claude/skills"),
        Source::CodexBuiltin => format!("Built into {}.", ProviderId::Codex.label()),
        _ => "Not in a folder this agent reads.".to_owned(),
    })
}

/// One skill in the catalog.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogSkill {
    /// Its name (the frontmatter's, else its folder's).
    pub name: String,
    /// Its one-line description, when the frontmatter has one.
    pub description: Option<String>,
    /// Its SKILL.md.
    pub path: PathBuf,
    /// Where it lives.
    pub source: Source,
}

impl CatalogSkill {
    /// The providers that load it themselves.
    pub fn seen_by(&self) -> &'static [&'static str] {
        self.source.seen_by()
    }
}

/// A SKILL.md's `name` and `description` from its frontmatter, read by the
/// same parser as the skills page (a folded `>` or literal `|` description
/// is its indented lines); an empty value is none.
pub fn frontmatter(text: &str) -> (Option<String>, Option<String>) {
    let (name, description) = crate::skills::frontmatter_meta(text);
    let some = |v: Option<String>| v.filter(|v| !v.is_empty());
    (some(name), some(description))
}

fn scan_dir(dir: &Path, source: Source, out: &mut Vec<CatalogSkill>) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    let mut found: Vec<CatalogSkill> = entries
        .filter_map(Result::ok)
        .filter_map(|e| {
            // A per-skill link (Baaz's Claude home) or a real folder.
            let path = e.path().join("SKILL.md");
            let text = std::fs::read_to_string(&path).ok()?;
            let (name, description) = frontmatter(&text);
            Some(CatalogSkill { name: name.unwrap_or_else(|| e.file_name().to_string_lossy().into_owned()), description, path, source })
        })
        .collect();
    found.sort_by(|a, b| a.name.cmp(&b.name));
    out.extend(found);
}

/// Every skill in the folders above, for the person at `home` and the
/// project at `repo`: the project's first, then the person's, each folder
/// in name order.
pub fn scan(home: &Path, repo: Option<&Path>) -> Vec<CatalogSkill> {
    let mut out = Vec::new();
    if let Some(repo) = repo {
        scan_dir(&repo.join(".agents/skills"), Source::RepoAgents, &mut out);
        scan_dir(&repo.join(".claude/skills"), Source::RepoClaude, &mut out);
        scan_dir(&repo.join(".codex/skills"), Source::RepoCodex, &mut out);
    }
    scan_dir(&home.join(".agents/skills"), Source::Agents, &mut out);
    scan_dir(&home.join(".claude/skills"), Source::Claude, &mut out);
    scan_dir(&home.join(".codex/skills"), Source::Codex, &mut out);
    out
}

/// Codex's built-in skills in `codex_home` (Baaz's private Codex home):
/// what Codex itself writes to `skills/.system` and lists in `skills/list`
///. None until Codex first ran.
pub fn scan_codex_builtins(codex_home: &Path) -> Vec<CatalogSkill> {
    let mut out = Vec::new();
    scan_dir(&codex_home.join("skills").join(".system"), Source::CodexBuiltin, &mut out);
    out
}

/// How much of a SKILL.md a pasted skill carries.
pub const PASTE_CAP: usize = 8_000;

/// A skill pasted into the prompt for a provider that loads none: its body
/// (frontmatter off), capped at [`PASTE_CAP`] characters.
pub fn paste_text(skill: &CatalogSkill) -> Option<String> {
    let text = std::fs::read_to_string(&skill.path).ok()?;
    let body = crate::skills::strip_frontmatter(&text).trim();
    let capped: String = body.chars().take(PASTE_CAP).collect();
    let cut = if body.chars().count() > PASTE_CAP { "\n\n[…the rest of the skill is cut here]" } else { "" };
    Some(format!("Use the skill \"{}\":\n\n{capped}{cut}\n\n", skill.name))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn skill(dir: &Path, folder: &str, text: &str) {
        std::fs::create_dir_all(dir.join(folder)).unwrap();
        std::fs::write(dir.join(folder).join("SKILL.md"), text).unwrap();
    }

    #[test]
    fn a_folded_description_is_read_whole_not_as_its_marker() {
        // A SKILL.md whose description is a YAML block (`description: >`
        // then indented lines) showed `>` in the / menu (regression run
        // 2026-12-08, R-002).
        let text = "---\nname: glasser\ndescription: >\n  Use this whenever a task\n  needs external data.\n---\nbody\n";
        assert_eq!(frontmatter(text), (Some("glasser".into()), Some("Use this whenever a task needs external data.".into())));
        let literal = "---\nname: x\ndescription: |\n  One line.\n---\n";
        assert_eq!(frontmatter(literal).1.as_deref(), Some("One line."));
        // An empty value is no value, as before.
        assert_eq!(frontmatter("---\nname: x\ndescription:\n---\n").1, None);
    }

    #[test]
    fn the_catalog_reads_every_folder_and_says_who_sees_each_skill() {
        let root = std::env::temp_dir().join(format!("skill-catalog-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let (home, repo) = (root.join("home"), root.join("repo"));
        skill(&home.join(".agents/skills"), "shared", "---\nname: shared\ndescription: \"Shared by all\"\n---\n\nDo the shared thing.");
        skill(&home.join(".claude/skills"), "review", "---\nname: review\n---\nReview.");
        skill(&home.join(".codex/skills"), "lint", "no frontmatter");
        skill(&repo.join(".agents/skills"), "deploy", "---\ndescription: Ship it\n---\nShip.");
        std::fs::create_dir_all(home.join(".agents/skills/not-a-skill")).unwrap();
        let all = scan(&home, Some(&repo));
        let rows: Vec<(&str, Source, &[&str])> = all.iter().map(|s| (s.name.as_str(), s.source, s.seen_by())).collect();
        assert_eq!(rows, vec![
            ("deploy", Source::RepoAgents, &["claude-code", "codex"][..]),
            ("shared", Source::Agents, &["claude-code", "codex"][..]),
            ("review", Source::Claude, &["claude-code", "codex"][..]),
            ("lint", Source::Codex, &["claude-code", "codex"][..]),
        ]);
        assert_eq!(all[1].description.as_deref(), Some("Shared by all"));
        assert_eq!(all[0].description.as_deref(), Some("Ship it"), "a name from its folder, a description from the file");
        let pasted = paste_text(&all[1]).unwrap();
        assert!(pasted.starts_with("Use the skill \"shared\":") && pasted.contains("Do the shared thing.") && !pasted.contains("description:"));
        let _ = std::fs::remove_dir_all(&root);
    }

    /// docs/90 4.5: the person's folders reach both CLIs (a skill only in
    /// `~/.claude/skills` is Codex's too, through its home's links); a
    /// project's CLI-named folder is its own CLI's, with a reason on the
    /// other's cell; Codex's built-ins are read from its home, Codex's only.
    #[test]
    fn every_personal_skill_reaches_both_clis_and_codex_builtins_are_listed() {
        for source in [Source::Agents, Source::Claude, Source::Codex, Source::RepoAgents] {
            assert_eq!(source.seen_by(), &["claude-code", "codex"][..], "{source:?}");
            assert_eq!(not_seen_reason(source, "codex"), None);
            assert_eq!(not_seen_reason(source, "claude-code"), None);
        }
        assert!(not_seen_reason(Source::RepoClaude, "codex").is_some_and(|why| why.contains(".agents/skills")));
        assert!(not_seen_reason(Source::RepoCodex, "claude-code").is_some_and(|why| why.contains(".agents/skills")));
        assert_eq!(not_seen_reason(Source::CodexBuiltin, "claude-code").as_deref(), Some("Built into Codex."));
        assert_eq!(not_seen_reason(Source::CodexBuiltin, "codex"), None);
        assert!(Source::CodexBuiltin.built_in() && !Source::Claude.built_in());

        let root = std::env::temp_dir().join(format!("skill-builtins-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        skill(&root.join("skills/.system"), "imagegen", "---\nname: imagegen\ndescription: Make images\n---\nDraw.");
        skill(&root.join("skills"), "linked", "---\nname: linked\n---\n");
        std::fs::write(root.join("skills/.system/.codex-system-skills.marker"), "x").unwrap();
        let built: Vec<(String, Source)> = scan_codex_builtins(&root).into_iter().map(|s| (s.name, s.source)).collect();
        assert_eq!(built, vec![("imagegen".to_owned(), Source::CodexBuiltin)], "only .system, never the home's links");
        assert!(scan_codex_builtins(&root.join("missing")).is_empty(), "none before Codex first ran");
        let _ = std::fs::remove_dir_all(&root);
    }
}

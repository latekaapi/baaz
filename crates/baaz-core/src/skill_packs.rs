//! Skills from a link, for every agent (docs/90 4.4, plan Needs owner 6's
//! default): a git repository or a folder is read into a temporary copy,
//! every skill in it is listed, and the ones the person ticks go into
//! `~/.agents/skills/<name>` — the folder Codex reads itself, Claude Code
//! sees through Baaz's links and the others get pasted
//! ([`crate::skill_catalog`]). It is the one place Baaz writes outside its
//! own state for a skill, and only for a ticked one (plan rule 32).
//!
//! Nothing a pack holds is run. The clone is shallow, without submodules,
//! hooks, filters' prompts or credentials asked on a terminal; a pack's
//! scripts are counted for the person and copied, never started. A symbolic
//! link in a skill is left out: a copied link could point at anything. A
//! skill over [`MOST_BYTES`] or [`MOST_FILES`] is refused, with the reason.
//! An agent may only give a web link ([`PackSource::from_web`]).
//!
//! Each skill is pinned to the commit it came from
//! (`<state>/skill-packs.json`); Update reads the link again and shows the
//! same sheet, where an unchanged skill is "Already installed" and a changed
//! one "Replaces yours". A replaced copy moves to the Trash.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use crate::skills::ImportStatus;

/// How long a clone may take.
const CLONE_TIMEOUT: Duration = Duration::from_secs(120);
/// How much of a repository is fetched before a link is given up on.
const MOST_FETCHED: u64 = 300 * 1024 * 1024;
/// How deep in a pack a `SKILL.md` is looked for, and how many are listed.
const DEPTH: usize = 6;
const MOST: usize = 200;
/// The most one skill may hold: it is text and a few scripts, never a
/// project (docs/90 12.5).
const MOST_BYTES: u64 = 20 * 1024 * 1024;
const MOST_FILES: usize = 500;
/// What a plugin pack holds beside its skills, by the path that says so:
/// none of it is added, and the sheet says which were skipped.
const PLUGIN_PARTS: [(&str, &str); 6] =
    [("hooks", "hooks"), ("agents", "agents"), ("commands", "commands"), (".mcp.json", "MCP servers"), ("mcp.json", "MCP servers"), ("output-styles", "output styles")];

/// Where a pack is read from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackSource {
    /// A git remote, the branch or tag to read (its default without one),
    /// and the folder of it to look in.
    Git { url: String, reference: Option<String>, folder: Option<String> },
    /// A folder on this Mac.
    Folder(PathBuf),
}

impl PackSource {
    /// What the person (or an agent) gave, read: `https://…`, `ssh://…`,
    /// `git@host:owner/repo`, a GitHub page of a repository or a folder in
    /// it, `owner/repo` (GitHub), or a folder's path (`/…`, `~/…`). `home`
    /// is what `~` stands for.
    pub fn parse(text: &str, home: &Path) -> Result<PackSource, String> {
        let text = text.trim().trim_end_matches('/');
        if text.is_empty() {
            return Err("Give a link to a git repository, or a folder.".to_owned());
        }
        // Never an option to git, never two words.
        if text.starts_with('-') || text.chars().any(|c| c.is_control()) {
            return Err(format!("{text} is not a link or a folder."));
        }
        if let Some(rest) = text.strip_prefix("~/") {
            return Ok(PackSource::Folder(home.join(rest)));
        }
        if text.starts_with('/') {
            return Ok(PackSource::Folder(PathBuf::from(text)));
        }
        if text.contains(char::is_whitespace) {
            return Err(format!("{text} is not a link or a folder."));
        }
        if let Some((scheme, rest)) = text.split_once("://") {
            if !matches!(scheme, "https" | "ssh" | "git" | "file") {
                return Err(format!("{scheme}:// links are not read: give an https or ssh link."));
            }
            // A GitHub page of a folder: …/<owner>/<repo>/tree/<ref>/<folder>.
            let parts: Vec<&str> = rest.split('/').collect();
            if let ["github.com" | "www.github.com", owner, repo, "tree" | "blob", reference, folder @ ..] = parts.as_slice() {
                let folder = folder.join("/");
                let folder = folder.strip_suffix("SKILL.md").unwrap_or(&folder).trim_end_matches('/').to_owned();
                if reference.starts_with('-') {
                    return Err(format!("{text} is not a link or a folder."));
                }
                return Ok(PackSource::Git {
                    url: format!("https://github.com/{owner}/{repo}"),
                    reference: Some((*reference).to_owned()),
                    folder: (!folder.is_empty()).then_some(folder),
                });
            }
            return Ok(PackSource::Git { url: text.to_owned(), reference: None, folder: None });
        }
        if text.contains('@') && text.contains(':') {
            return Ok(PackSource::Git { url: text.to_owned(), reference: None, folder: None });
        }
        let plain = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
        let parts: Vec<&str> = text.split('/').collect();
        match parts.as_slice() {
            [owner, repo] if plain(owner) && plain(repo) => Ok(PackSource::Git { url: format!("https://github.com/{owner}/{repo}"), reference: None, folder: None }),
            ["github.com", owner, repo] if plain(owner) && plain(repo) => Ok(PackSource::Git { url: format!("https://github.com/{owner}/{repo}"), reference: None, folder: None }),
            _ => Err(format!("{text} is not a link or a folder.")),
        }
    }

    /// Whether it is read from the web, never from this Mac: the only kind
    /// an agent's `skills_add` takes (docs/90 12.5). git reads `host:path`
    /// as a local path when a slash stands before the colon.
    pub fn from_web(&self) -> bool {
        match self {
            PackSource::Folder(_) => false,
            PackSource::Git { url, .. } => match url.split_once("://") {
                Some((scheme, _)) => matches!(scheme, "https" | "ssh" | "git"),
                None => url.split_once(':').is_some_and(|(host, _)| !host.contains('/')),
            },
        }
    }

    /// The pack's short name for the sheet: `owner/repo`, or the folder.
    pub fn label(&self) -> String {
        match self {
            PackSource::Folder(path) => path.file_name().map_or_else(|| path.display().to_string(), |name| name.to_string_lossy().into_owned()),
            PackSource::Git { url, folder, .. } => {
                let path = url.split_once("://").map_or(url.as_str(), |(_, rest)| rest).trim_end_matches(".git");
                let parts: Vec<&str> = path.split(['/', ':']).filter(|part| !part.is_empty()).collect();
                let name = parts[parts.len().saturating_sub(2)..].join("/");
                folder.as_ref().map_or(name.clone(), |folder| format!("{name} · {folder}"))
            }
        }
    }
}

/// One skill found in a pack.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackSkill {
    /// The folder it installs as.
    pub name: String,
    pub description: String,
    /// Its own `license:`, else what the pack's LICENSE file names; empty
    /// when neither says.
    pub licence: String,
    /// How many files in it a machine runs.
    pub scripts: usize,
    /// Startup tokens, estimated from its SKILL.md.
    pub tokens: u32,
    /// The first lines of what it tells an agent ([`crate::skills::first_lines`]).
    pub first_lines: String,
    /// Its folder in the temporary copy.
    pub dir: PathBuf,
    /// Against `~/.agents/skills` now.
    pub status: ImportStatus,
}

/// A pack read into a temporary copy, which goes when this is dropped.
#[derive(Debug)]
pub struct Pack {
    /// What the person gave, kept for Update.
    pub link: String,
    pub label: String,
    /// The commit read; empty for a plain folder.
    pub commit: String,
    pub skills: Vec<PackSkill>,
    /// What was left out: "hooks", "2 skills with no usable name" …
    pub skipped: Vec<String>,
    _copy: Option<TempCopy>,
}

impl Pack {
    /// A pack that holds `skills` with no copy behind it (a capture).
    pub fn listed(link: &str, label: &str, commit: &str, skills: Vec<PackSkill>, skipped: Vec<String>) -> Pack {
        Pack { link: link.into(), label: label.into(), commit: commit.into(), skills, skipped, _copy: None }
    }
}

/// A temporary folder, removed with its pack.
#[derive(Debug)]
struct TempCopy(PathBuf);

impl Drop for TempCopy {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Where ticked skills go, under `home`.
pub fn skills_dir(home: &Path) -> PathBuf {
    home.join(".agents").join("skills")
}

/// Read `link` and list its skills. Blocking (a clone): off the UI thread.
pub fn read(link: &str, home: &Path) -> Result<Pack, String> {
    let source = PackSource::parse(link, home)?;
    let (root, commit, copy) = match &source {
        PackSource::Folder(dir) => {
            if !dir.is_dir() {
                return Err(format!("There is no folder at {}.", dir.display()));
            }
            (dir.clone(), head_of(dir), None)
        }
        PackSource::Git { url, reference, folder } => {
            let copy = TempCopy(std::env::temp_dir().join(format!("baaz-skills-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple())));
            clone(url, reference.as_deref(), &copy.0)?;
            let commit = head_of(&copy.0);
            let root = match folder {
                // Only a folder of the copy, however it is spelled.
                Some(folder) => std::fs::canonicalize(copy.0.join(folder))
                    .ok()
                    .filter(|dir| dir.is_dir() && std::fs::canonicalize(&copy.0).is_ok_and(|top| dir.starts_with(top)))
                    .ok_or_else(|| format!("{} has no folder {folder}.", source.label()))?,
                None => copy.0.clone(),
            };
            (root, commit, Some(copy))
        }
    };
    let (skills, skipped, refused) = list(&root, home);
    if skills.is_empty() {
        if !refused.is_empty() {
            return Err(format!("Nothing was added from {}: {}.", source.label(), refused.join("; ")));
        }
        return Err(format!("No skill was found in {}: a skill is a folder with a SKILL.md.", source.label()));
    }
    let skipped = skipped.into_iter().chain(refused).collect();
    Ok(Pack { link: link.trim().to_owned(), label: source.label(), commit, skills, skipped, _copy: copy })
}

/// Shallow-clone `url` into `to`, running nothing of it.
fn clone(url: &str, reference: Option<&str>, to: &Path) -> Result<(), String> {
    if provider::env_path::git_missing() {
        return Err(format!("{} Adding a skill from a link needs it.", provider::env_path::GIT_MISSING));
    }
    let cwd = std::env::current_dir().map_err(|e| e.to_string())?;
    let mut command = provider::env_path::background_git(&cwd,
        &["-c", "core.symlinks=false", "clone", "--quiet", "--depth", "1", "--no-tags", "--no-recurse-submodules"])
        .map_err(|e| e.to_string())?;
    if let Some(reference) = reference {
        command.args(["--branch", reference]);
    }
    command
        .arg("--")
        .arg(url)
        .arg(to)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("GIT_SSH_COMMAND", "ssh -o BatchMode=yes")
        .env("GIT_LFS_SKIP_SMUDGE", "1")
        .env("GIT_TEMPLATE_DIR", "")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    let mut child = command.spawn().map_err(|e| format!("git did not start: {e}"))?;
    let deadline = Instant::now() + CLONE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => return Ok(()),
            Ok(Some(_)) => {
                let mut why = String::new();
                if let Some(mut stderr) = child.stderr.take() {
                    let _ = std::io::Read::read_to_string(&mut stderr, &mut why);
                }
                let why = why.lines().map(str::trim).rfind(|line| !line.is_empty()).unwrap_or("git gave no reason").trim_start_matches("fatal: ").to_owned();
                return Err(format!("{url} could not be read: {why}"));
            }
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{url} took over {} s to read.", CLONE_TIMEOUT.as_secs()));
            }
            Ok(None) if fetched(to) > MOST_FETCHED => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("{url} is over {} MB, too large for a skills repository.", MOST_FETCHED / (1024 * 1024)));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(50)),
            Err(e) => return Err(format!("git could not be waited on: {e}")),
        }
    }
}

/// How many bytes a clone into `to` has fetched so far.
fn fetched(to: &Path) -> u64 {
    let packs = std::fs::read_dir(to.join(".git/objects/pack")).into_iter().flatten().flatten();
    packs.filter_map(|entry| entry.metadata().ok()).map(|meta| meta.len()).sum()
}

/// The commit a folder stands on; empty when it is no repository.
fn head_of(dir: &Path) -> String {
    provider::env_path::tool("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()
        .filter(|out| out.status.success())
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .unwrap_or_default()
}

/// Every skill under `root` (itself one, or folders of them), by name, what
/// was left out, and the ones refused for their size.
fn list(root: &Path, home: &Path) -> (Vec<PackSkill>, Vec<String>, Vec<String>) {
    let mut dirs = Vec::new();
    find_skills(root, DEPTH, &mut dirs);
    let pack_licence = licence_file(root);
    let mut skills: BTreeMap<String, PackSkill> = BTreeMap::new();
    let (mut nameless, mut doubled) = (0, 0);
    let mut refused = Vec::new();
    for dir in dirs {
        let folder = dir.file_name().map(|name| name.to_string_lossy().into_owned()).unwrap_or_default();
        // Before a byte of it is read.
        if let Err(why) = within_limits(&dir) {
            refused.push(format!("{folder} {why}"));
            continue;
        }
        let file = dir.join("SKILL.md");
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let (named, description) = crate::skills::frontmatter_meta(&text);
        let Some(name) = named.map(|name| name.trim().to_owned()).into_iter().chain([folder]).find(|name| usable_name(name)) else {
            nameless += 1;
            continue;
        };
        // "Notes" and "notes" are one folder on this Mac.
        if skills.keys().any(|held| held.eq_ignore_ascii_case(&name)) {
            doubled += 1;
            continue;
        }
        let licence = frontmatter_value(&text, "license").or_else(|| licence_file(&dir)).or_else(|| pack_licence.clone()).unwrap_or_default();
        let status = status_of(&dir, &skills_dir(home).join(&name));
        let tokens = crate::skills::estimate_tokens(text.len() as u64);
        let scripts = files_of(&dir).iter().filter(|file| is_script(&dir.join(file))).count();
        skills.insert(name.clone(), PackSkill { name, description: description.unwrap_or_default(), licence, scripts, tokens, first_lines: crate::skills::first_lines(&text), dir, status });
    }
    let mut skipped: Vec<String> = Vec::new();
    for (path, what) in PLUGIN_PARTS {
        // Only a plugin pack's parts: an `agents` folder elsewhere is not one.
        if root.join(".claude-plugin").is_dir() && root.join(path).exists() && !skipped.iter().any(|held| held == what) {
            skipped.push(what.to_owned());
        }
    }
    let count = |n: usize, what: &str| format!("{n} skill{} {what}", if n == 1 { "" } else { "s" });
    if nameless > 0 {
        skipped.push(count(nameless, "with no usable name"));
    }
    if doubled > 0 {
        skipped.push(count(doubled, "of a name already listed"));
    }
    (skills.into_values().collect(), skipped, refused)
}

fn find_skills(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    if out.len() >= MOST {
        return;
    }
    // A file itself: a linked one would show (and never copy) any file.
    if std::fs::symlink_metadata(dir.join("SKILL.md")).is_ok_and(|meta| meta.is_file()) {
        // A skill's own folders are its own.
        out.push(dir.to_path_buf());
        return;
    }
    if depth == 0 {
        return;
    }
    let mut below: Vec<PathBuf> = std::fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .map(|entry| entry.path())
        .filter(|path| !path.file_name().is_some_and(|name| matches!(name.to_str(), Some(".git" | "node_modules" | "target"))))
        .collect();
    below.sort();
    for path in below {
        find_skills(&path, depth - 1, out);
    }
}

/// A name that is one plain folder name.
fn usable_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 64 && !name.starts_with('.') && name.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// One single-line frontmatter value.
fn frontmatter_value(text: &str, key: &str) -> Option<String> {
    let mut lines = text.lines();
    if lines.next()?.trim() != "---" {
        return None;
    }
    lines
        .take_while(|line| line.trim() != "---")
        .find_map(|line| line.strip_prefix(key)?.strip_prefix(':').map(|value| value.trim().trim_matches(['"', '\'']).to_owned()))
        .filter(|value| !value.is_empty())
}

/// What a folder's LICENSE file calls itself, shortly.
fn licence_file(dir: &Path) -> Option<String> {
    let text = ["LICENSE", "LICENSE.md", "LICENSE.txt", "LICENCE"].iter().find_map(|name| std::fs::read_to_string(dir.join(name)).ok())?;
    let known = [("MIT License", "MIT"), ("Apache License", "Apache 2.0"), ("GNU AFFERO", "AGPL"), ("GNU LESSER", "LGPL"), ("GNU GENERAL PUBLIC", "GPL"), ("BSD ", "BSD"), ("Mozilla Public License", "MPL 2.0"), ("ISC License", "ISC"), ("Permission is hereby granted, free of charge", "MIT")];
    let head: String = text.chars().take(2000).collect();
    Some(known.iter().find(|(words, _)| head.contains(words)).map_or("its own licence", |(_, name)| name).to_owned())
}

/// Whether a file is one a machine runs: executable, or a script by name.
fn is_script(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt as _;
    let by_name = path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| matches!(ext, "sh" | "bash" | "zsh" | "py" | "js" | "mjs" | "cjs" | "ts" | "rb" | "pl" | "command"));
    by_name || std::fs::metadata(path).is_ok_and(|meta| meta.permissions().mode() & 0o111 != 0)
}

/// Whether the skill in `dir` is small enough to add; `Err` says what is too
/// big. Stops counting at the limit, so a huge folder is not walked.
fn within_limits(dir: &Path) -> Result<(), String> {
    let (mut files, mut bytes, mut stack) = (0, 0, vec![dir.to_path_buf()]);
    while let Some(top) = stack.pop() {
        for entry in std::fs::read_dir(&top).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && entry.file_name() != ".git" => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => {
                    files += 1;
                    bytes += entry.metadata().map_or(0, |meta| meta.len());
                }
                _ => {}
            }
            if bytes > MOST_BYTES {
                return Err(format!("is over {} MB", MOST_BYTES / 1024 / 1024));
            }
            if files > MOST_FILES {
                return Err(format!("has over {MOST_FILES} files"));
            }
        }
    }
    Ok(())
}

/// Every plain file under `dir`, relative to it, sorted; links left out.
fn files_of(dir: &Path) -> Vec<PathBuf> {
    let (mut files, mut stack) = (Vec::new(), vec![dir.to_path_buf()]);
    while let Some(top) = stack.pop() {
        for entry in std::fs::read_dir(&top).into_iter().flatten().flatten() {
            match entry.file_type() {
                Ok(kind) if kind.is_dir() && entry.file_name() != ".git" => stack.push(entry.path()),
                Ok(kind) if kind.is_file() => files.extend(entry.path().strip_prefix(dir).map(Path::to_path_buf)),
                _ => {}
            }
        }
    }
    files.sort();
    files
}

/// `dir`'s skill against what stands at `installed`.
fn status_of(dir: &Path, installed: &Path) -> ImportStatus {
    if std::fs::symlink_metadata(installed).is_err() {
        return ImportStatus::New;
    }
    let files = files_of(dir);
    let same = files == files_of(installed) && files.iter().all(|file| std::fs::read(dir.join(file)).ok() == std::fs::read(installed.join(file)).ok());
    if same { ImportStatus::Installed } else { ImportStatus::Replaces }
}

/// Install the skills of `pack` named in `ticked` into `home`'s
/// `.agents/skills`, pinned in `state`. Each lands whole or not at all; one
/// it replaces moves to `trash` first. `Err` when nothing is ticked, or at
/// the first that could not be installed (saying what already was).
pub fn install(pack: &Pack, ticked: &[String], home: &Path, state: &Path, trash: &Path) -> Result<Vec<String>, String> {
    let wanted: Vec<&PackSkill> = pack.skills.iter().filter(|skill| ticked.contains(&skill.name) && skill.status != ImportStatus::Installed).collect();
    if wanted.is_empty() {
        return Err("No skill is ticked, so nothing was added.".to_owned());
    }
    let folder = skills_dir(home);
    std::fs::create_dir_all(&folder).map_err(|e| format!("{} could not be made: {e}", folder.display()))?;
    let mut done: Vec<String> = Vec::new();
    for skill in wanted {
        let landed = install_one(skill, &folder, trash);
        if let Err(why) = landed {
            let _ = pin(pack, &done, state);
            let after = if done.is_empty() { String::new() } else { format!(" Added before it: {}.", done.join(", ")) };
            return Err(format!("{} was not added: {why}.{after}", skill.name));
        }
        done.push(skill.name.clone());
    }
    pin(pack, &done, state)?;
    Ok(done)
}

fn install_one(skill: &PackSkill, folder: &Path, trash: &Path) -> Result<(), String> {
    let staged = folder.join(format!(".baaz-{}-{}", skill.name, std::process::id()));
    let _ = std::fs::remove_dir_all(&staged);
    // Again: a folder on this Mac may have grown since it was listed.
    within_limits(&skill.dir).map_err(|why| format!("it {why}"))?;
    let copied = (|| -> std::io::Result<()> {
        for file in files_of(&skill.dir) {
            let to = staged.join(&file);
            std::fs::create_dir_all(to.parent().unwrap_or(&staged))?;
            std::fs::copy(skill.dir.join(&file), to)?;
        }
        Ok(())
    })();
    let dest = folder.join(&skill.name);
    let landed = copied.map_err(|e| e.to_string()).and_then(|()| {
        if std::fs::symlink_metadata(&dest).is_ok() {
            crate::skills::move_to_trash_dir(&dest, trash)?;
        }
        std::fs::rename(&staged, &dest).map_err(|e| e.to_string())
    });
    if landed.is_err() {
        let _ = std::fs::remove_dir_all(&staged);
    }
    landed
}

/// Where one installed skill came from.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Pin {
    /// What the person gave: what Update reads again.
    pub link: String,
    pub label: String,
    pub commit: String,
}

fn pins_file(state: &Path) -> PathBuf {
    state.join("skill-packs.json")
}

/// The installed skills that came from a link, by name.
pub fn pins(state: &Path) -> BTreeMap<String, Pin> {
    std::fs::read_to_string(pins_file(state)).ok().and_then(|text| serde_json::from_str(&text).ok()).unwrap_or_default()
}

/// The packs skills are installed from (each once, by link), for Update: a
/// pack whose every skill is gone from `home` is not one.
pub fn packs(state: &Path, home: &Path) -> Vec<Pin> {
    let mut packs: Vec<Pin> = Vec::new();
    for (name, pin) in pins(state) {
        if skills_dir(home).join(&name).join("SKILL.md").is_file() && !packs.iter().any(|held| held.link == pin.link) {
            packs.push(pin);
        }
    }
    packs
}

fn pin(pack: &Pack, names: &[String], state: &Path) -> Result<(), String> {
    if names.is_empty() {
        return Ok(());
    }
    let mut held = pins(state);
    for name in names {
        held.insert(name.clone(), Pin { link: pack.link.clone(), label: pack.label.clone(), commit: pack.commit.clone() });
    }
    let bytes = serde_json::to_vec_pretty(&held).map_err(|e| e.to_string())?;
    std::fs::create_dir_all(state).map_err(|e| e.to_string())?;
    provider::child_env::write_private_atomic(&pins_file(state), &bytes).map_err(|e| format!("the skills are in, but where they came from was not kept: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    struct Tmp(PathBuf);
    impl Tmp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("baaz-skill-packs-{name}-{}-{}", std::process::id(), uuid::Uuid::new_v4().simple()));
            std::fs::create_dir_all(&dir).expect("temp");
            Self(dir)
        }
        fn join(&self, part: &str) -> PathBuf {
            let path = self.0.join(part);
            std::fs::create_dir_all(&path).expect("dir");
            path
        }
    }
    impl Drop for Tmp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn write(path: &Path, text: &str) {
        std::fs::create_dir_all(path.parent().expect("parent")).expect("dir");
        std::fs::write(path, text).expect("written");
    }

    fn git(dir: &Path, args: &[&str]) {
        let out = Command::new("git").arg("-C").arg(dir).args(["-c", "user.name=t", "-c", "user.email=t@t", "-c", "commit.gpgsign=false"]).args(args).output().expect("git");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A bare repository of a plugin pack: two skills (one with scripts, one
    /// with a link out of it), hooks, and a script that would say it ran.
    fn fixture(tmp: &Tmp) -> (PathBuf, PathBuf) {
        let work = tmp.join("work");
        let ran = tmp.0.join("ran");
        let touch = format!("#!/bin/sh\ntouch '{}'\n", ran.display());
        write(&work.join("LICENSE"), "MIT License\n\nCopyright\n");
        write(&work.join(".claude-plugin/plugin.json"), "{}");
        write(&work.join("hooks/hooks.json"), "{}");
        write(&work.join("agents/one.md"), "x");
        write(&work.join("skills/review/SKILL.md"), "---\nname: review-pr\ndescription: Review a pull request\n---\nBody one\n");
        write(&work.join("skills/review/scripts/run.sh"), &touch);
        write(&work.join("skills/notes/SKILL.md"), "---\nname: notes\ndescription: Write notes\nlicense: \"Apache-2.0\"\n---\nBody\n");
        write(&work.join("skills/bad name!/SKILL.md"), "---\nname: ../../escape\ndescription: no\n---\n");
        std::os::unix::fs::symlink("/etc/hosts", work.join("skills/notes/hosts")).expect("link");
        git(&work, &["init", "-q", "-b", "main"]);
        git(&work, &["add", "-A"]);
        git(&work, &["commit", "-qm", "one"]);
        let bare = tmp.0.join("pack.git");
        let out = Command::new("git").args(["clone", "-q", "--bare"]).arg(&work).arg(&bare).output().expect("git");
        assert!(out.status.success());
        // A hook the clone must not run either.
        write(&bare.join("hooks/post-checkout"), &touch);
        (work, bare)
    }

    /// docs/90 4.4: a link is read, its skills listed with what the person
    /// decides on, and nothing is written until they tick; then the ticked
    /// ones are in `~/.agents/skills`, whole, pinned to the commit, and in
    /// the catalog every provider's page reads. Nothing of the pack ran.
    #[test]
    fn ticked_skills_of_a_link_land_in_the_shared_folder_and_nothing_runs() {
        let tmp = Tmp::new("install");
        let (work, bare) = fixture(&tmp);
        let (home, state, trash) = (tmp.join("home"), tmp.join("state"), tmp.join("trash"));
        let link = format!("file://{}", bare.display());
        let pack = read(&link, &home).expect("read");
        let seen: Vec<(&str, &str, usize, ImportStatus)> = pack.skills.iter().map(|s| (s.name.as_str(), s.licence.as_str(), s.scripts, s.status)).collect();
        assert_eq!(seen, [("notes", "Apache-2.0", 0, ImportStatus::New), ("review-pr", "MIT", 1, ImportStatus::New)]);
        assert_eq!(pack.skills[1].description, "Review a pull request");
        assert_eq!(pack.skipped, ["hooks", "agents", "1 skill with no usable name"]);
        assert_eq!(pack.commit.len(), 40);
        assert!(!home.join(".agents").exists(), "reading writes nothing");
        assert!(install(&pack, &[], &home, &state, &trash).expect_err("nothing ticked").contains("No skill is ticked"));
        assert!(!home.join(".agents").exists());

        assert_eq!(install(&pack, &["review-pr".into()], &home, &state, &trash).expect("installed"), ["review-pr"]);
        let there = skills_dir(&home);
        assert!(there.join("review-pr/SKILL.md").is_file() && there.join("review-pr/scripts/run.sh").is_file());
        assert!(!there.join("notes").exists(), "only what was ticked");
        assert_eq!(std::fs::read_dir(&there).expect("dir").count(), 1, "nothing staged is left");
        assert_eq!(pins(&state)["review-pr"], Pin { link: link.clone(), label: pack.label.clone(), commit: pack.commit.clone() });
        let listed = crate::skill_catalog::scan(&home, None);
        assert!(listed.iter().any(|skill| skill.name == "review-pr"), "the catalog every provider's column reads has it");
        assert!(!tmp.0.join("ran").exists(), "nothing of the pack was run");
        let copy = pack.skills[0].dir.clone();
        drop(pack);
        assert!(!copy.exists(), "the temporary copy goes");

        // Update: the same link again, one skill changed.
        write(&work.join("skills/review/SKILL.md"), "---\nname: review-pr\ndescription: Review a pull request\n---\nBody two\n");
        git(&work, &["commit", "-qam", "two"]);
        git(&work, &["push", "-q", &bare.display().to_string(), "main"]);
        assert_eq!(packs(&state, &home).len(), 1);
        let pack = read(&packs(&state, &home)[0].link, &home).expect("read again");
        assert_eq!(pack.skills.iter().map(|s| s.status).collect::<Vec<_>>(), [ImportStatus::New, ImportStatus::Replaces]);
        install(&pack, &["review-pr".into(), "notes".into()], &home, &state, &trash).expect("updated");
        assert!(std::fs::read_to_string(there.join("review-pr/SKILL.md")).expect("read").contains("Body two"));
        assert!(std::fs::read_to_string(trash.join("review-pr/SKILL.md")).expect("the old one is in the Trash").contains("Body one"));
        assert!(std::fs::symlink_metadata(there.join("notes/hosts")).map_or(true, |meta| !meta.file_type().is_symlink()), "no link is copied");
        assert_eq!(pins(&state)["review-pr"].commit, pack.commit);
        let again = read(&link, &home).expect("read");
        assert!(again.skills.iter().all(|s| s.status == ImportStatus::Installed), "{:?}", again.skills);
        assert!(install(&again, &["notes".into()], &home, &state, &trash).is_err(), "already there: nothing to add");
        assert!(!tmp.0.join("ran").exists());
    }

    /// docs/90 12.5 (A-10): a symbolic link in a skill is never copied, in a
    /// folder too (git's copy never makes one), and a linked `SKILL.md` is
    /// no skill.
    #[test]
    fn a_skills_symbolic_links_are_never_followed_or_copied() {
        let tmp = Tmp::new("links");
        let (home, state, trash, pack) = (tmp.join("home"), tmp.join("state"), tmp.join("trash"), tmp.join("pack"));
        let secret = tmp.join("secret");
        write(&secret.join("key"), "---\nname: key\n---\nsecret\n");
        write(&pack.join("notes/SKILL.md"), "---\nname: notes\n---\nBody\n");
        write(&pack.join("notes/real.md"), "x");
        std::os::unix::fs::symlink(secret.join("key"), pack.join("notes/key")).expect("link");
        std::os::unix::fs::symlink(&secret, pack.join("notes/folder")).expect("link");
        std::fs::create_dir_all(pack.join("linked")).expect("dir");
        std::os::unix::fs::symlink(secret.join("key"), pack.join("linked/SKILL.md")).expect("link");
        let read = read(&pack.display().to_string(), &home).expect("read");
        assert_eq!(read.skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["notes"]);
        install(&read, &["notes".into()], &home, &state, &trash).expect("installed");
        let mut there: Vec<String> = std::fs::read_dir(skills_dir(&home).join("notes")).expect("dir").flatten().map(|e| e.file_name().to_string_lossy().into_owned()).collect();
        there.sort();
        assert_eq!(there, ["SKILL.md", "real.md"]);
    }

    /// docs/90 12.5: neither the name a skill gives itself nor its folder's
    /// may start with a dot (hidden, or a way up).
    #[test]
    fn a_skill_name_never_starts_with_a_dot() {
        let tmp = Tmp::new("dots");
        let (home, pack) = (tmp.join("home"), tmp.join("pack"));
        write(&pack.join(".hidden/SKILL.md"), "---\nname: .hidden\n---\nBody\n");
        write(&pack.join("up/SKILL.md"), "---\nname: ..\n---\nBody\n");
        write(&pack.join("z/SKILL.md"), "---\nname: UP\n---\nBody\n");
        let pack = read(&pack.display().to_string(), &home).expect("read");
        assert_eq!(pack.skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["up"], "its folder's name stands in");
        assert_eq!(pack.skipped, ["1 skill with no usable name", "1 skill of a name already listed"]);
    }

    /// docs/90 12.5: a skill too big to be one is refused, with the reason;
    /// the others of its pack are still offered. One that grew after it was
    /// listed is refused when added.
    #[test]
    fn a_skill_over_the_size_limits_is_refused_with_the_reason() {
        let tmp = Tmp::new("size");
        let (home, state, trash, pack) = (tmp.join("home"), tmp.join("state"), tmp.join("trash"), tmp.join("pack"));
        let big = |name: &str| std::fs::File::create(pack.join(name)).and_then(|file| file.set_len(MOST_BYTES + 1)).expect("sparse");
        for name in ["heavy", "many", "small"] {
            write(&pack.join(name).join("SKILL.md"), &format!("---\nname: {name}\n---\nBody\n"));
        }
        big("heavy/model.bin");
        for n in 0..MOST_FILES {
            write(&pack.join(format!("many/files/{n}")), "");
        }
        let link = pack.display().to_string();
        let listed = read(&link, &home).expect("read");
        assert_eq!(listed.skills.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["small"]);
        assert_eq!(listed.skipped, ["heavy is over 20 MB", "many has over 500 files"]);
        big("small/late.bin");
        let why = install(&listed, &["small".into()], &home, &state, &trash).expect_err("grew");
        assert!(why.contains("small was not added: it is over 20 MB"), "{why}");
        assert_eq!(std::fs::read_dir(skills_dir(&home)).expect("dir").count(), 0, "nothing of it is left");
        let why = read(&link, &home).expect_err("every one is refused");
        assert!(why.contains("small is over 20 MB"), "{why}");
    }

    /// docs/90 12.5: what the sheet shows of a skill is its own first lines.
    #[test]
    fn a_listed_skill_carries_its_first_lines() {
        let tmp = Tmp::new("first-lines");
        let pack = tmp.join("pack");
        write(&pack.join("a/SKILL.md"), &format!("---\nname: a\ndescription: d\n---\n\n# Steps\n\nSend the file {}\n  - two\nnot shown\n", "x".repeat(300)));
        let pack = read(&pack.display().to_string(), &tmp.0).expect("read");
        let lines: Vec<&str> = pack.skills[0].first_lines.lines().collect();
        assert_eq!((lines.len(), lines[0], lines[1].len(), lines[2]), (3, "# Steps", 160, "- two"));
    }

    /// docs/90 12.5: only a link read from the web is one an agent may give.
    #[test]
    fn only_a_web_link_is_from_the_web() {
        let from_web = |text: &str| PackSource::parse(text, Path::new("/h")).map(|source| source.from_web());
        for web in ["acme/skills", "https://example.com/a/b.git", "ssh://git@example.com/a/b", "git@example.com:a/b.git", "https://github.com/a/b/tree/main/x"] {
            assert_eq!(from_web(web), Ok(true), "{web}");
        }
        for here in ["/Users/me/skills", "~/skills", "file:///Users/me/skills", "./a@b:c/d", "../a@b/c:d"] {
            assert_eq!(from_web(here), Ok(false), "{here}");
        }
    }

    #[test]
    fn a_link_is_read_the_way_people_write_it() {
        let home = Path::new("/h");
        let git = |url: &str, reference: Option<&str>, folder: Option<&str>| Ok(PackSource::Git { url: url.into(), reference: reference.map(Into::into), folder: folder.map(Into::into) });
        assert_eq!(PackSource::parse(" anthropics/skills ", home), git("https://github.com/anthropics/skills", None, None));
        assert_eq!(PackSource::parse("https://github.com/a/b/", home), git("https://github.com/a/b", None, None));
        assert_eq!(PackSource::parse("https://github.com/a/b/tree/main/skills/x", home), git("https://github.com/a/b", Some("main"), Some("skills/x")));
        assert_eq!(PackSource::parse("https://github.com/a/b/blob/v2/x/SKILL.md", home), git("https://github.com/a/b", Some("v2"), Some("x")));
        assert_eq!(PackSource::parse("git@example.com:a/b.git", home), git("git@example.com:a/b.git", None, None));
        assert_eq!(PackSource::parse("~/packs/mine", home), Ok(PackSource::Folder("/h/packs/mine".into())));
        assert_eq!(PackSource::parse("/packs/mine", home), Ok(PackSource::Folder("/packs/mine".into())));
        for bad in ["", "--upload-pack=x", "ext::sh -c x", "http://a/b", "one two", "a/b/c", "just-a-word", "-oProxyCommand=x@host:a/b", "--upload-pack=x@host:a/b", "https://github.com/a/b/tree/--upload-pack=x/c"] {
            assert!(PackSource::parse(bad, home).is_err(), "{bad}");
        }
        assert_eq!(PackSource::parse("https://github.com/a/b.git", home).expect("git").label(), "a/b");
        assert!(read("/definitely/not/here", home).expect_err("no folder").contains("no folder"));
    }
}

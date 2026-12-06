//! "Track changes" for a plain folder (docs/90 8.7, F-051, concept 6): a
//! local git repository with a first commit of the folder's files, so
//! Changes and checkpoints work there. Nothing is pushed and nothing happens
//! unasked (docs/85 rule 21): [`plan`] reads the folder and writes nothing;
//! [`apply`] runs only from the person's own confirm on the sheet that shows
//! the plan.
//!
//! The plan is git's own view of the folder: `git ls-files --others
//! --exclude-standard` against a throwaway git directory outside it, with
//! [`GITIGNORE_RULES`] on top, so the folder's own `.gitignore` files count
//! exactly as they will after the commit. Blocking: run both off the UI
//! thread.

use std::path::{Path, PathBuf};
use std::process::Stdio;

/// The generated `.gitignore`'s rules, named (review P2-12): dependencies,
/// secrets, macOS litter and build output.
pub const GITIGNORE_RULES: &[&str] = &["node_modules/", ".env", ".env.*", "*.key", "*.pem", ".DS_Store", "dist/", "build/", "target/"];

/// A file larger than this is left out of the first commit and listed.
pub const FILE_CAP: u64 = 10 * 1024 * 1024;

/// The first commit stops growing here; what would pass it is left out and
/// listed.
pub const COMMIT_CAP: u64 = 100 * 1024 * 1024;

/// How many of the largest committed files the sheet names.
pub const LARGEST: usize = 5;

/// Why a file is not in the first commit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    /// Over [`FILE_CAP`].
    TooLarge,
    /// It would take the commit over [`COMMIT_CAP`].
    OverCommitCap,
}

/// What "Track changes" will commit, for the sheet that asks first.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TrackPlan {
    /// The files the first commit takes, relative to the folder, with sizes.
    pub files: Vec<(String, u64)>,
    /// Their total size.
    pub total: u64,
    /// Files left out, with their sizes and why.
    pub left_out: Vec<(String, u64, LeftOut)>,
}

impl TrackPlan {
    /// The largest committed files, largest first (at most [`LARGEST`]).
    pub fn largest(&self) -> Vec<(String, u64)> {
        let mut files = self.files.clone();
        files.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        files.truncate(LARGEST);
        files
    }
}

/// `1.2 MB`, `340 KB`, `12 B`.
pub fn size_words(bytes: u64) -> String {
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b >= KB * KB * KB {
        format!("{:.1} GB", b / (KB * KB * KB))
    } else if b >= KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else if b >= KB {
        format!("{:.0} KB", b / KB)
    } else {
        format!("{bytes} B")
    }
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    run(provider::env_path::tool("git"), dir, args)
}

fn run(mut command: std::process::Command, dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = command.current_dir(dir).args(args).stdin(Stdio::null()).output().map_err(|e| format!("git did not run: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(crate::git_ops::git_reason(&String::from_utf8_lossy(&out.stderr)))
    }
}

/// A throwaway directory under the system temp folder, removed on drop.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Result<Self, String> {
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0);
        let dir = std::env::temp_dir().join(format!("baaz-track-{}-{stamp}", std::process::id()));
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// What a first commit of `root` would take, without writing into it.
pub fn plan(root: &Path) -> Result<TrackPlan, String> {
    if !root.is_dir() {
        return Err(format!("{} is not a folder", root.display()));
    }
    let scratch = Scratch::new()?;
    let git_dir = scratch.0.join("probe.git");
    let rules = scratch.0.join("rules");
    std::fs::write(&rules, GITIGNORE_RULES.join("\n") + "\n").map_err(|e| e.to_string())?;
    git(&scratch.0, &["init", "--bare", "--quiet", &git_dir.to_string_lossy()])?;
    let listed = git(
        root,
        &[
            &format!("--git-dir={}", git_dir.display()),
            &format!("--work-tree={}", root.display()),
            "ls-files",
            "--others",
            "--exclude-standard",
            &format!("--exclude-from={}", rules.display()),
            "-z",
        ],
    )?;
    let mut paths: Vec<&str> = listed.split('\0').filter(|p| !p.is_empty()).collect();
    paths.sort_unstable();
    let mut plan = TrackPlan::default();
    for path in paths {
        let size = std::fs::symlink_metadata(root.join(path)).map(|m| m.len()).unwrap_or(0);
        if size > FILE_CAP {
            plan.left_out.push((path.to_owned(), size, LeftOut::TooLarge));
        } else if plan.total + size > COMMIT_CAP {
            plan.left_out.push((path.to_owned(), size, LeftOut::OverCommitCap));
        } else {
            plan.total += size;
            plan.files.push((path.to_owned(), size));
        }
    }
    Ok(plan)
}

/// The `.gitignore` to write: the folder's own (kept as it is) with the
/// named rules it lacks appended, or the named rules alone.
pub fn gitignore_text(existing: Option<&str>) -> String {
    let header = "# Written by Baaz's Track changes: dependencies, secrets, macOS files and build output.";
    match existing {
        None => format!("{header}\n{}\n", GITIGNORE_RULES.join("\n")),
        Some(text) => {
            let have: Vec<&str> = text.lines().map(str::trim).collect();
            let missing: Vec<&str> = GITIGNORE_RULES.iter().copied().filter(|rule| !have.contains(rule)).collect();
            if missing.is_empty() {
                return text.to_owned();
            }
            let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
            format!("{text}{sep}\n{header}\n{}\n", missing.join("\n"))
        }
    }
}

/// Makes `root` a git repository with a first commit of `plan`'s files and
/// the `.gitignore`. The left-out files go in `.git/info/exclude` (local,
/// never committed), so Changes does not list a 2 GB video as new. Nothing
/// is pushed and no remote is added. A machine with no git identity commits
/// as "Baaz" for this one commit; nothing is written to git's config.
pub fn apply(root: &Path, plan: &TrackPlan) -> Result<(), String> {
    if root.join(".git").exists() {
        return Err("this folder already has a git repository".into());
    }
    let git = |args: &[&str]| run(provider::env_path::git_for_user_action(), root, args);
    git(&["init", "--quiet"])?;
    let ignore = root.join(".gitignore");
    let existing = std::fs::read_to_string(&ignore).ok();
    std::fs::write(&ignore, gitignore_text(existing.as_deref())).map_err(|e| format!(".gitignore: {e}"))?;
    if !plan.left_out.is_empty() {
        let exclude = root.join(".git/info/exclude");
        let mut text = std::fs::read_to_string(&exclude).unwrap_or_default();
        text.push_str("# Left out of the first commit by Baaz (over the size caps)\n");
        for (path, _, _) in &plan.left_out {
            text.push('/');
            text.push_str(path);
            text.push('\n');
        }
        std::fs::write(&exclude, text).map_err(|e| e.to_string())?;
    }
    let mut add: Vec<String> = vec!["add".into(), "--".into(), ".gitignore".into()];
    add.extend(plan.files.iter().map(|(path, _)| path.clone()).filter(|p| p != ".gitignore"));
    for chunk in add[2..].chunks(500) {
        let mut args = vec!["add", "--"];
        args.extend(chunk.iter().map(String::as_str));
        git(&args)?;
    }
    let named = git(&["config", "user.email"]).is_ok_and(|e| !e.trim().is_empty());
    let mut commit = Vec::new();
    if !named {
        commit.extend(["-c", "user.name=Baaz", "-c", "user.email=baaz@localhost"]);
    }
    commit.extend(["commit", "--quiet", "-m", "Track changes: first commit (made by Baaz)"]);
    git(&commit)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-track-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// docs/90 8.7: the sheet lists what the first commit takes; a `.env`,
    /// a `node_modules/` and an oversize file stay out, the oversize one
    /// listed; the commit then holds exactly the plan and the named rules.
    #[test]
    fn a_plain_folder_gets_a_repo_with_the_planned_first_commit() {
        let dir = folder("plan");
        std::fs::write(dir.join("index.html"), "<h1>hi</h1>").unwrap();
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("src/app.ts"), "export {}").unwrap();
        std::fs::write(dir.join(".env"), "SECRET=1").unwrap();
        std::fs::create_dir_all(dir.join("node_modules/x")).unwrap();
        std::fs::write(dir.join("node_modules/x/i.js"), "x").unwrap();
        std::fs::write(dir.join("big.bin"), vec![0u8; (FILE_CAP + 1) as usize]).unwrap();
        let plan = plan(&dir).expect("a plan");
        assert!(!dir.join(".git").exists(), "planning writes nothing into the folder");
        let names: Vec<&str> = plan.files.iter().map(|(p, _)| p.as_str()).collect();
        assert_eq!(names, ["index.html", "src/app.ts"]);
        assert_eq!(plan.total, 11 + 9);
        assert_eq!(plan.left_out, [("big.bin".to_owned(), FILE_CAP + 1, LeftOut::TooLarge)]);
        assert_eq!(plan.largest()[0].0, "index.html");

        apply(&dir, &plan).expect("the repository is made");
        let committed = git(&dir, &["ls-tree", "-r", "--name-only", "HEAD"]).unwrap();
        let committed: Vec<&str> = committed.lines().collect();
        assert_eq!(committed, [".gitignore", "index.html", "src/app.ts"], "the first commit is the plan and the .gitignore");
        let ignore = std::fs::read_to_string(dir.join(".gitignore")).unwrap();
        for rule in GITIGNORE_RULES {
            assert!(ignore.lines().any(|l| l == *rule), "{rule} is named");
        }
        assert!(git(&dir, &["remote"]).unwrap().trim().is_empty(), "nothing to push to");
        let status = git(&dir, &["status", "--porcelain"]).unwrap();
        assert!(status.trim().is_empty(), "the left-out file is not listed as new: {status:?}");
        // Changes then lists a new edit.
        std::fs::write(dir.join("index.html"), "<h1>hello</h1>").unwrap();
        let status = git(&dir, &["status", "--porcelain"]).unwrap();
        assert_eq!(status.trim(), "M index.html");
        assert!(apply(&dir, &plan).is_err(), "a second run refuses an existing repository");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The first commit stops at the commit cap; what would pass it is left
    /// out and listed. Checked with the arithmetic, not 100 MB of files.
    #[test]
    fn the_commit_cap_leaves_the_rest_out() {
        let dir = folder("cap");
        let each = FILE_CAP - 1;
        for i in 0..11 {
            let f = std::fs::File::create(dir.join(format!("f{i:02}.bin"))).unwrap();
            f.set_len(each).unwrap();
        }
        let plan = plan(&dir).unwrap();
        assert_eq!(plan.files.len(), (COMMIT_CAP / each) as usize);
        assert!(plan.total <= COMMIT_CAP);
        assert!(plan.left_out.iter().all(|(_, _, why)| *why == LeftOut::OverCommitCap) && !plan.left_out.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_existing_gitignore_keeps_its_lines_and_gains_the_missing_rules() {
        let text = gitignore_text(Some("node_modules/\nlogs/\n"));
        assert!(text.starts_with("node_modules/\nlogs/\n"));
        assert_eq!(text.matches("node_modules/").count(), 1);
        assert!(text.contains(".env.*") && text.contains("target/"));
        assert_eq!(gitignore_text(Some(&text)), text, "nothing missing, nothing added");
        assert_eq!(size_words(1536), "2 KB");
        assert_eq!(size_words(FILE_CAP), "10.0 MB");
    }
}

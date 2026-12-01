//! docs/90 5.15 (F-133): what a Codex session in a linked git worktree
//! needs writable, beyond its folder, to commit on its own branch.
//!
//! A linked worktree's git metadata lives in the main repository's `.git`
//! (`.git/worktrees/<name>`, and the shared `objects` and `refs`), outside
//! the session's folder, so Codex's `workspace-write` sandbox refused even
//! `git add` there (`index.lock`: Operation not permitted) and every git
//! write asked. Probed with `codex sandbox` (codex-cli 0.172.0, git 2.55,
//! a throwaway `CODEX_HOME`, no model): `git add` + `git commit` in a
//! linked worktree succeed with exactly these roots, and fail with any one
//! of them left out —
//!
//! - the worktree's own git dir (`<common>/worktrees/<name>`: `index`,
//!   `HEAD`, its reflog, `COMMIT_EDITMSG`);
//! - `<common>/objects` (the new blobs, trees and commit);
//! - the folder holding the branch's ref (`<common>/refs/heads/baaz` for
//!   `baaz/s-…`: the ref and its `.lock`);
//! - the folder holding the branch's reflog (`<common>/logs/refs/heads/baaz`).
//!
//! Nothing else of the main repository: its `HEAD`, `index`, `config`,
//! `packed-refs` and the main branch's ref stay read-only, so a merge into
//! the main branch (`ORIG_HEAD.lock`), `git branch -f main`, a push and a
//! worktree removal still ask. (git prints "Unable to create
//! '…/packed-refs.lock'" once after such a commit; the commit itself lands,
//! exit 0.)

use std::path::{Path, PathBuf};

/// The extra writable roots a Codex session whose folder is `workspace`
/// needs to commit on its own branch, when `workspace` is a linked git
/// worktree (its `.git` is a file naming a git dir that has a `commondir`).
/// Empty for a plain folder, a main checkout, a submodule, or anything
/// unreadable. Only folders that exist are named. Reads files; runs no git.
pub fn linked_worktree_git_roots(workspace: &Path) -> Vec<String> {
    let Some(git_dir) = linked_git_dir(workspace) else { return Vec::new() };
    let Ok(common) = std::fs::read_to_string(git_dir.join("commondir")) else { return Vec::new() };
    let common = git_dir.join(common.trim());
    let Ok(common) = common.canonicalize() else { return Vec::new() };
    let mut roots = vec![git_dir.clone(), common.join("objects")];
    // The branch's ref folder and its reflog's: `refs/heads/baaz` for
    // `refs/heads/baaz/s-abc`. A detached HEAD names no branch.
    if let Some(branch) = std::fs::read_to_string(git_dir.join("HEAD"))
        .ok()
        .and_then(|head| head.trim().strip_prefix("ref: ").map(str::to_owned))
        .filter(|branch| branch.starts_with("refs/heads/") && !branch.contains(".."))
    {
        if let Some(parent) = Path::new(&branch).parent() {
            roots.push(common.join(parent));
            roots.push(common.join("logs").join(parent));
        }
    }
    roots.into_iter().filter(|root| root.is_dir()).map(|root| root.to_string_lossy().into_owned()).collect()
}

/// The git dir a linked worktree's `.git` file names, canonical.
fn linked_git_dir(workspace: &Path) -> Option<PathBuf> {
    let dot_git = workspace.join(".git");
    if !dot_git.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let text = std::fs::read_to_string(&dot_git).ok()?;
    let named = text.lines().find_map(|line| line.strip_prefix("gitdir:"))?.trim();
    workspace.join(named).canonicalize().ok()
}

/// `-c sandbox_workspace_write.writable_roots=[…]` for the app-server
/// argv (rule 26: never the home's `config.toml`): a thread opened or
/// resumed in `workspace-write` takes its roots from there. `None` when
/// there are none.
pub fn writable_roots_override(roots: &[String]) -> Option<[String; 2]> {
    if roots.is_empty() {
        return None;
    }
    let list = roots.iter().map(|root| serde_json::Value::String(root.clone()).to_string()).collect::<Vec<_>>().join(",");
    Some(["-c".to_owned(), format!("sandbox_workspace_write.writable_roots=[{list}]")])
}

/// Put `roots` on a `turn/start` or `thread/settings/update` frame whose
/// `sandboxPolicy` is `workspaceWrite`: that policy replaces the thread's
/// whole sandbox "for this turn and subsequent turns", so without them a
/// mode pick would drop the roots the argv gave. Any other frame or
/// policy is left as it is.
pub fn with_writable_roots(frame: &mut serde_json::Value, roots: &[String]) {
    if roots.is_empty() {
        return;
    }
    let Some(policy) = frame.get_mut("params").and_then(|params| params.get_mut("sandboxPolicy")) else { return };
    if policy.get("type").and_then(serde_json::Value::as_str) == Some("workspaceWrite") {
        policy["writableRoots"] = serde_json::json!(roots);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn git(dir: &Path, args: &[&str]) {
        let out = std::process::Command::new("git").current_dir(dir).args(args).output().expect("git runs");
        assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    }

    /// A main checkout with one commit and a linked worktree on
    /// `baaz/s-abc`, in a temp dir.
    fn repo_with_worktree(tag: &str) -> (PathBuf, PathBuf, PathBuf) {
        let base = std::env::temp_dir().join(format!("codex-wt-roots-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(base.join("main")).expect("dir");
        let base = base.canonicalize().expect("canonical");
        let main = base.join("main");
        git(&main, &["init", "-q", "-b", "main"]);
        git(&main, &["-c", "user.email=t@example.com", "-c", "user.name=T", "commit", "-q", "--allow-empty", "-m", "first"]);
        let wt = base.join("wt");
        git(&main, &["worktree", "add", "-q", "-b", "baaz/s-abc", wt.to_str().expect("utf8")]);
        (base, main, wt)
    }

    #[test]
    fn a_linked_worktree_names_its_git_dir_objects_and_its_branchs_ref_folders() {
        let (base, main, wt) = repo_with_worktree("linked");
        let common = main.join(".git");
        let roots = linked_worktree_git_roots(&wt);
        let want: Vec<String> = [
            common.join("worktrees").join("wt"),
            common.join("objects"),
            common.join("refs/heads/baaz"),
            common.join("logs/refs/heads/baaz"),
        ]
        .iter()
        .map(|path| path.to_string_lossy().into_owned())
        .collect();
        assert_eq!(roots, want, "the worktree's git dir, the objects and the branch's ref + reflog folders — nothing else");
        assert!(!roots.iter().any(|root| root == &common.to_string_lossy()), "never the whole .git");
        assert!(!roots.iter().any(|root| root.ends_with("refs/heads")), "never every branch's refs");
        assert!(linked_worktree_git_roots(&main).is_empty(), "a main checkout needs none");
        assert!(linked_worktree_git_roots(&base).is_empty(), "a plain folder needs none");
        // The session's spawn carries them; one in the main checkout none.
        let adapter = crate::CodexAdapter::new("codex-must-never-spawn");
        adapter.set_state_dir(base.join("state"));
        adapter.set_workspace(Some(wt.to_str().expect("utf8")));
        let args = adapter.spawn_args_for("s-1");
        let [flag, value] = writable_roots_override(&want).expect("roots");
        assert!(args.windows(2).any(|pair| pair[0] == flag && pair[1] == value), "the worktree session's argv names its roots: {args:?}");
        adapter.set_workspace(Some(main.to_str().expect("utf8")));
        assert!(!adapter.spawn_args_for("s-1").iter().any(|arg| arg.contains("writable_roots")), "a main-checkout session adds none");
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn the_roots_ride_the_argv_and_a_workspace_write_policy_only() {
        let roots = vec!["/r/.git/worktrees/wt".to_owned(), "/r/.git/objects".to_owned()];
        assert_eq!(
            writable_roots_override(&roots),
            Some(["-c".to_owned(), r#"sandbox_workspace_write.writable_roots=["/r/.git/worktrees/wt","/r/.git/objects"]"#.to_owned()])
        );
        assert_eq!(writable_roots_override(&[]), None);
        let mut turn = crate::child::turn_start_request(3, "t", "m", "hi", None, Some(aui_protocol::PermissionMode::OnRequest));
        with_writable_roots(&mut turn, &roots);
        assert_eq!(turn["params"]["sandboxPolicy"], serde_json::json!({"type": "workspaceWrite", "writableRoots": roots}));
        let mut settings = crate::child::thread_settings_update_request(4, "t", aui_protocol::PermissionMode::PromptUnmatched);
        with_writable_roots(&mut settings, &roots);
        assert_eq!(settings["params"]["sandboxPolicy"]["writableRoots"], serde_json::json!(roots));
        let mut read_only = crate::child::turn_start_request(3, "t", "m", "hi", None, Some(aui_protocol::PermissionMode::DenyUnmatched));
        with_writable_roots(&mut read_only, &roots);
        assert_eq!(read_only["params"]["sandboxPolicy"], serde_json::json!({"type": "readOnly"}), "read-only stays read-only");
        let mut plain = crate::child::turn_start_request(3, "t", "m", "hi", None, None);
        with_writable_roots(&mut plain, &roots);
        assert!(plain["params"].get("sandboxPolicy").is_none(), "no override, nothing added");
    }
}

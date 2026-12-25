//! Worktrees in temp repos: git only, a local bare repository as `origin`
//! (a file path, never the network), each test its own state dir and
//! `baaz.db`.

use super::*;
use std::process::{Command, Stdio};

/// A temp directory removed on drop, its database closed first.
struct Scratch(PathBuf);

impl Scratch {
    fn new(tag: &str) -> Self {
        static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("baaz-worktrees-{tag}-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("temp dir");
        // Canonical, so paths git prints (`/private/var/...`) compare equal.
        Scratch(dir.canonicalize().expect("canonical temp dir"))
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn state(&self) -> PathBuf {
        self.0.join("state")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        crate::db::close(crate::db::path_in(&self.state()));
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn run(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn identity(dir: &Path) {
    run(dir, &["config", "user.email", "t@example.com"]);
    run(dir, &["config", "user.name", "T"]);
}

/// A project repo with one commit and no remote.
fn project(scratch: &Scratch) -> PathBuf {
    let root = scratch.path().join("project");
    std::fs::create_dir_all(&root).expect("root");
    run(&root, &["init", "-q", "-b", "main"]);
    identity(&root);
    std::fs::write(root.join("a.txt"), "one\n").expect("a.txt");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "first"]);
    root
}

/// A project cloned from a local bare `origin`, then `origin` moved on by
/// another clone: the project's cached `origin/main` is one commit behind.
/// Returns the project root and the commit `origin/main` now names.
fn project_with_origin(scratch: &Scratch) -> (PathBuf, String) {
    let seed = project(scratch);
    let bare = scratch.path().join("origin.git");
    run(scratch.path(), &["clone", "-q", "--bare", &seed.to_string_lossy(), &bare.to_string_lossy()]);
    let root = scratch.path().join("clone");
    run(scratch.path(), &["clone", "-q", &bare.to_string_lossy(), &root.to_string_lossy()]);
    identity(&root);
    let other = scratch.path().join("other");
    run(scratch.path(), &["clone", "-q", &bare.to_string_lossy(), &other.to_string_lossy()]);
    identity(&other);
    std::fs::write(other.join("b.txt"), "two\n").expect("b.txt");
    run(&other, &["add", "-A"]);
    run(&other, &["commit", "-q", "-m", "second"]);
    run(&other, &["push", "-q", "origin", "main"]);
    let moved = run(&other, &["rev-parse", "HEAD"]);
    (root, moved)
}

fn spec<'a>(scratch_state: &'a Path, root: &'a Path, name: Option<&'a str>) -> CreateSpec<'a> {
    CreateSpec { state_dir: scratch_state, project_root: root, project_id: Some("p-1"), branch_prefix: DEFAULT_BRANCH_PREFIX, name, base: None }
}

fn rows(state: &Path) -> Vec<Worktree> {
    crate::db::call(crate::db::path_in(state), |db| crate::db::worktrees::list(&db.conn).expect("list")).expect("db opens")
}

/// 21 Dec 2026: a new worktree is cut from the branch the project folder is
/// on, as it stands locally: not the remote's default branch, and nothing is
/// fetched (the owner's `tenx` folder got `main`'s code and `tenx`'s
/// packages, and setup failed).
#[test]
fn a_worktree_is_cut_from_the_folders_branch_and_locked() {
    let scratch = Scratch::new("current-branch");
    let (root, moved) = project_with_origin(&scratch);
    run(&root, &["checkout", "-q", "-b", "tenx"]);
    std::fs::write(root.join("t.txt"), "tenx\n").expect("t.txt");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "on tenx"]);
    let head = run(&root, &["rev-parse", "HEAD"]);
    let cached = run(&root, &["rev-parse", "origin/main"]);
    let state = scratch.state();
    let (worktree, base) = create_from(&spec(&state, &root, None)).expect("created");
    assert_eq!(base, Base { commit: head.clone(), label: "tenx".into() });
    assert_eq!(base_line(&base), format!("From tenx · {}", &head[..7]));
    assert_eq!(worktree.base, head);
    assert_eq!(run(&worktree.path, &["rev-parse", "HEAD"]), head);
    assert_eq!(run(&root, &["rev-parse", "origin/main"]), cached, "nothing was fetched");
    assert_ne!(worktree.base, moved, "not the remote's default branch");
    assert!(worktree.path.starts_with(state.join("worktrees").join("p-1")), "{}", worktree.path.display());
    assert!(worktree.name.starts_with("s-") && worktree.name.len() == 8, "{}", worktree.name);
    assert_eq!(worktree.branch, format!("baaz/{}", worktree.name));
    assert_eq!(run(&worktree.path, &["branch", "--show-current"]), worktree.branch);
    assert!(is_worktree_folder(&state, &worktree.path));
    assert!(!is_worktree_folder(&state, &root));
    assert_eq!(lock_reason(&worktree).as_deref(), Some("baaz session pending"), "locked as soon as it exists");
    assert_eq!(rows(&state), vec![worktree.clone()], "the row holds what was made");
}

/// With no remote the rule is the same: the folder's branch, committed work
/// only. A folder on no branch is cut from its `HEAD`, and says so.
#[test]
fn with_no_remote_it_is_cut_from_the_branch_and_a_detached_head_from_head() {
    let scratch = Scratch::new("head");
    let root = project(&scratch);
    std::fs::write(root.join("a.txt"), "local\n").expect("edit");
    run(&root, &["commit", "-q", "-am", "local"]);
    let head = run(&root, &["rev-parse", "HEAD"]);
    let base = resolve_base(&root).expect("base");
    assert_eq!(base, Base { commit: head.clone(), label: "main".into() });
    let worktree = create(&spec(&scratch.state(), &root, None)).expect("created");
    assert_eq!(worktree.base, head);
    assert_eq!(std::fs::read_to_string(worktree.path.join("a.txt")).expect("checked out"), "local\n");

    run(&root, &["checkout", "-q", "--detach"]);
    assert_eq!(resolve_base(&root).expect("base"), Base { commit: head, label: "HEAD".into() });
}

#[test]
fn an_existing_branch_is_refused_not_reset() {
    let scratch = Scratch::new("branch");
    let root = project(&scratch);
    run(&root, &["branch", "baaz/s-fixed"]);
    let before = run(&root, &["rev-parse", "baaz/s-fixed"]);
    let state = scratch.state();
    let refused = create(&spec(&state, &root, Some("s-fixed")));
    assert!(refused.is_err(), "-b refuses a branch that exists");
    assert_eq!(run(&root, &["rev-parse", "baaz/s-fixed"]), before, "the branch is untouched");
    assert!(rows(&state).is_empty(), "a failed add leaves no row");
    assert!(!state.join("worktrees/p-1/s-fixed").exists(), "nor a folder");
}

#[test]
fn worktreeinclude_copies_only_the_ignored_files_it_names() {
    let scratch = Scratch::new("include");
    let root = project(&scratch);
    std::fs::write(root.join(".gitignore"), ".env\nsecret.txt\nbuild/\n").expect("ignore");
    std::fs::write(root.join(".worktreeinclude"), ".env\n*.local\n").expect("include");
    run(&root, &["add", ".gitignore", ".worktreeinclude"]);
    run(&root, &["commit", "-q", "-m", "ignore"]);
    std::fs::write(root.join(".env"), "KEY=1\n").expect(".env");
    std::fs::create_dir_all(root.join("app")).expect("app");
    std::fs::write(root.join("app/.env"), "KEY=2\n").expect("app/.env");
    std::fs::write(root.join("secret.txt"), "no\n").expect("secret");
    std::fs::create_dir_all(root.join("build")).expect("build");
    std::fs::write(root.join("build/out.bin"), "x").expect("build out");
    // Matches the include, but git does not ignore it: work, not a secret.
    std::fs::write(root.join("todo.local"), "mine\n").expect("todo");
    let worktree = create(&spec(&scratch.state(), &root, None)).expect("created");
    assert_eq!(std::fs::read_to_string(worktree.path.join(".env")).expect(".env copied"), "KEY=1\n");
    assert_eq!(std::fs::read_to_string(worktree.path.join("app/.env")).expect("nested .env copied"), "KEY=2\n");
    assert!(!worktree.path.join("secret.txt").exists(), "an ignored file the include does not name stays");
    assert!(!worktree.path.join("build").exists());
    assert!(!worktree.path.join("todo.local").exists(), "an untracked, unignored match stays");
    assert_eq!(run(&worktree.path, &["status", "--porcelain"]), "", "the copies are ignored there too");
}

#[test]
fn no_include_file_copies_nothing() {
    let scratch = Scratch::new("no-include");
    let root = project(&scratch);
    std::fs::write(root.join(".env"), "KEY=1\n").expect(".env");
    let dest = scratch.path().join("dest");
    std::fs::create_dir_all(&dest).expect("dest");
    give_declared(&root, &dest);
    assert_eq!(std::fs::read_dir(&dest).expect("dest").count(), 0);
}

/// Plan 101 F11: M3.5's phases needed ignored media and data the worktrees
/// never had. `copy` and `link` give them to every worktree, which stays
/// clean; a path git tracks or does not ignore, and one outside the project,
/// are left alone.
#[test]
fn a_baaz_link_reaches_the_worktree() {
    let scratch = Scratch::new("declared");
    let root = project(&scratch);
    std::fs::write(root.join(".gitignore"), "storage/media\nuploads/\ndata/*.json\n").expect("ignore");
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    std::fs::write(root.join(".baaz/project.toml"), "copy = [\"data/*.json\"]\nlink = [\"storage/media\", \"uploads/\", \"notes\", \"../outside\", \"gone\"]\n").expect("declared");
    run(&root, &["add", ".gitignore", ".baaz"]);
    run(&root, &["commit", "-q", "-m", "declare"]);
    for (dir, file) in [("storage/media", "a.jpg"), ("uploads", "b.jpg"), ("data", "trip.json"), ("notes", "mine.md")] {
        std::fs::create_dir_all(root.join(dir)).expect("dir");
        std::fs::write(root.join(dir).join(file), file).expect("file");
    }
    std::fs::create_dir_all(scratch.path().join("outside")).expect("outside");
    let worktree = create(&spec(&scratch.state(), &root, None)).expect("created");
    let at = |path: &str| worktree.path.join(path);
    assert!(at("storage/media").symlink_metadata().expect("linked").is_symlink());
    assert_eq!(std::fs::read_to_string(at("storage/media/a.jpg")).expect("read through"), "a.jpg");
    assert_eq!(std::fs::read_to_string(at("uploads/b.jpg")).expect("read through"), "b.jpg", "ignored as a folder only: a folder of links");
    assert!(!at("uploads").symlink_metadata().expect("there").is_symlink());
    assert!(at("data/trip.json").symlink_metadata().expect("copied").is_file());
    assert!(!at("notes").exists(), "git does not ignore it, so it would be the worker's change");
    assert_eq!(run(&worktree.path, &["status", "--porcelain"]), "", "nothing shows as the worker's");
    std::fs::remove_dir_all(&worktree.path).expect("the worktree goes");
    assert!(root.join("storage/media/a.jpg").exists() && root.join("uploads/b.jpg").exists(), "and leaves the project's own");
}

#[test]
fn setup_runs_once_in_the_worktree_with_its_env() {
    let scratch = Scratch::new("setup");
    let root = project(&scratch);
    let out = scratch.path().join("setup-out.txt");
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    std::fs::write(
        root.join(".baaz/project.toml"),
        format!(
            "# the project's declarations\nsetup = \"echo \\\"$BAAZ_WORKTREE_PATH|$BAAZ_PROJECT_ROOT|$BAAZ_PORT|$BAAZ_PORT_COUNT|$(pwd -P)\\\" >> {}; echo ran\"\nrun = 'npm start'\npreview_url = \"http://localhost:$BAAZ_PORT\"\n",
            out.display()
        ),
    )
    .expect("project.toml");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "declare"]);
    let state = scratch.state();
    let worktree = create(&spec(&state, &root, None)).expect("created");
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    let declared = crate::project::read(&worktree.path, &root).setup.expect("declared");
    // Only the command the person agreed to runs, and asking is not
    // running: the stamp stays unset.
    for agreed in [None, Some("echo something else")] {
        assert_eq!(run_setup_once(&state, &worktree, agreed, &env, SETUP_TIMEOUT), SetupOutcome::NotAgreed(declared.clone()));
    }
    assert!(!out.exists(), "nothing ran unasked");
    assert_eq!(run_setup_once(&state, &worktree, Some(&declared), &env, SETUP_TIMEOUT), SetupOutcome::Ran);
    assert_eq!(
        run_setup_once(&state, &worktree, Some(&declared), &env, SETUP_TIMEOUT),
        SetupOutcome::AlreadyRan,
        "a second open never runs it again"
    );
    let lines: Vec<String> = std::fs::read_to_string(&out).expect("setup wrote").lines().map(str::to_owned).collect();
    assert_eq!(
        lines,
        vec![format!(
            "{}|{}|{}|10|{}",
            worktree.path.display(),
            root.display(),
            worktree.port,
            worktree.path.display()
        )],
        "ran once, in the worktree, with the three variables"
    );
    assert!(std::fs::read_to_string(worktree.setup_log()).expect("log").contains("ran"), "output goes to the log");
    assert!(!worktree.setup_log().starts_with(&worktree.path), "the log is beside the worktree, not in it");
}

#[test]
fn a_failing_setup_keeps_the_worktree_and_says_why() {
    let scratch = Scratch::new("setup-fail");
    let root = project(&scratch);
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    std::fs::write(root.join(".baaz/project.toml"), "setup = \"echo broken >&2; exit 3\"\n").expect("toml");
    let state = scratch.state();
    let worktree = create(&spec(&state, &root, None)).expect("created");
    let outcome = run_setup_once(&state, &worktree, Some("echo broken >&2; exit 3"), &[], SETUP_TIMEOUT);
    assert_eq!(outcome, SetupOutcome::Failed("exit 3".into()));
    assert!(worktree.path.join("a.txt").exists(), "the worktree stays");
    assert!(std::fs::read_to_string(worktree.setup_log()).expect("log").contains("broken"), "stderr is logged");
    // A setup that outlives its timeout is killed with its group.
    let slow = Worktree { id: "slow".into(), ..worktree.clone() };
    std::fs::write(root.join(".baaz/project.toml"), "setup = \"sleep 30\"\n").expect("toml");
    let id = slow.id.clone();
    let row = Worktree { path: scratch.path().join("elsewhere"), ..slow.clone() };
    crate::db::call(crate::db::path_in(&state), move |db| {
        crate::db::worktrees::reserve(&db.conn, &Worktree { id, ..row }).expect("row")
    });
    let started = Instant::now();
    let timed = run_setup_once(&state, &slow, Some("sleep 30"), &[], Duration::from_millis(300));
    assert!(matches!(timed, SetupOutcome::Failed(ref why) if why.contains("ran past")), "{timed:?}");
    assert!(started.elapsed() < Duration::from_secs(10));
}

#[test]
fn port_blocks_are_distinct_persisted_and_reused_once_freed() {
    let scratch = Scratch::new("ports");
    let root = project(&scratch);
    let state = scratch.state();
    let first = create(&spec(&state, &root, None)).expect("first");
    let second = create(&spec(&state, &root, None)).expect("second");
    assert_eq!(first.port, PORT_BASE);
    assert_eq!(second.port, PORT_BASE + PORT_BLOCK, "the next block of ten");
    assert_ne!(first.path, second.path);
    let stored: Vec<u16> = rows(&state).iter().map(|row| row.port).collect();
    assert_eq!(stored, vec![first.port, second.port], "persisted in the rows");
    assert_eq!(discard_unused(&state, &first), Ok(true));
    let third = create(&spec(&state, &root, None)).expect("third");
    assert_eq!(third.port, PORT_BASE, "a freed block is handed out again");
    assert!(first.env().contains(&("BAAZ_PORT".into(), PORT_BASE.to_string())));
}

#[test]
fn the_row_ties_to_its_session() {
    let scratch = Scratch::new("link");
    let root = project(&scratch);
    let state = scratch.state();
    let worktree = create(&spec(&state, &root, None)).expect("created");
    crate::db::call(crate::db::path_in(&state), |db| {
        crate::db::sessions::ensure_session(&db.conn, "codex", "s-1", crate::db::sessions::ORIGIN_BAAZ).expect("row")
    });
    assert!(link_session(&state, "codex", "s-1", &worktree.path), "linked");
    assert!(!link_session(&state, "codex", "s-1", &root), "the project root is no worktree");
    let (linked, column) = crate::db::call(crate::db::path_in(&state), |db| {
        let linked = crate::db::worktrees::by_session(&db.conn, "codex", "s-1").expect("read");
        let column: Option<String> = db
            .conn
            .query_row("SELECT worktree_id FROM session WHERE provider_session_id = 's-1'", [], |row| row.get(0))
            .expect("column");
        (linked, column)
    })
    .expect("db");
    let linked = linked.expect("the session's worktree");
    assert_eq!(column.as_deref(), Some(worktree.id.as_str()), "session.worktree_id");
    assert_eq!(linked.created_by_session.as_deref(), Some("s-1"));
    assert_eq!(linked.path, worktree.path);
    assert_eq!(lock_reason(&worktree).as_deref(), Some("baaz session s-1"), "relocked in the session's name");
    assert_eq!(by_path(&state, &worktree.path).map(|row| row.id), Some(worktree.id.clone()));
    assert_eq!(env_for_folder(&state, &worktree.path), worktree.env(), "a session there starts with them");
    assert_eq!(cached_env_for_folder(&worktree.path), worktree.env(), "and the UI thread reads them without the database");
    assert!(env_for_folder(&state, &root).is_empty(), "the project root has none");
    // The row goes with the worktree, and the session row lets go of it.
    assert_eq!(discard_unused(&state, &linked), Ok(true));
    assert!(cached_env_for_folder(&worktree.path).is_empty());
    let column: Option<String> = crate::db::call(crate::db::path_in(&state), |db| {
        db.conn.query_row("SELECT worktree_id FROM session WHERE provider_session_id = 's-1'", [], |row| row.get(0)).expect("column")
    })
    .expect("db");
    assert_eq!(column, None);
}

#[test]
fn an_unused_worktree_is_removed_only_when_clean() {
    let scratch = Scratch::new("discard");
    let root = project(&scratch);
    let state = scratch.state();
    let clean = create(&spec(&state, &root, None)).expect("clean");
    let dirty = create(&spec(&state, &root, None)).expect("dirty");
    std::fs::write(dirty.path.join("work.txt"), "mine\n").expect("work");
    assert_eq!(discard_unused(&state, &clean), Ok(true));
    assert!(!clean.path.exists(), "removed");
    assert!(run(&root, &["branch", "--list", &clean.branch]).is_empty(), "its untouched branch goes too");
    assert_eq!(discard_unused(&state, &dirty), Ok(false), "never --force");
    assert!(dirty.path.join("work.txt").exists(), "the work stays");
    assert!(lock_reason(&dirty).is_some(), "still locked");
    assert_eq!(rows(&state), vec![dirty]);
}

#[test]
fn the_branch_prefix_and_the_project_default_read_back() {
    use crate::layout::{normalize_branch_prefix, Layout};
    assert_eq!(Layout::default().worktree_branch_prefix(), "baaz/");
    assert_eq!(normalize_branch_prefix(" my team/ "), Some("my-team/".into()));
    assert_eq!(normalize_branch_prefix("/..~^:"), None, "nothing usable: the default stands");
    let layout = Layout { worktree_branch_prefix: Some("lk/".into()), ..Layout::default() };
    assert_eq!(layout.worktree_branch_prefix(), "lk/");
    let on: crate::projects::ProjectDefaults = serde_json::from_str(r#"{"worktree":true}"#).expect("reads");
    assert!(on.worktree);
    assert_eq!(serde_json::to_value(&on).expect("writes")["worktree"], true);
    let off = crate::projects::ProjectDefaults::default();
    assert!(serde_json::to_value(&off).expect("writes").get("worktree").is_none(), "off is not written");
}

// ------------------------------------------------- lifecycle

/// A project with files to delete and rename, an ignored `.env` that
/// `.worktreeinclude` names, and a worktree of it.
fn lifecycle_project(scratch: &Scratch) -> (PathBuf, Worktree) {
    let root = project(scratch);
    std::fs::write(root.join("b.txt"), "bee\n").expect("b.txt");
    std::fs::write(root.join("c.txt"), "sea\n").expect("c.txt");
    std::fs::write(root.join(".gitignore"), ".env\n").expect("ignore");
    std::fs::write(root.join(".worktreeinclude"), ".env\n").expect("include");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "more"]);
    std::fs::write(root.join(".env"), "SECRET=1\n").expect(".env");
    let worktree = create(&spec(&scratch.state(), &root, None)).expect("created");
    assert!(worktree.path.join(".env").is_file(), "the include copied it at create");
    (root, worktree)
}

/// Every kind of change a session leaves: a commit on its branch, a
/// tracked edit (unstaged), a staged edit, a deleted file, a renamed file
/// (`git mv`, staged), a staged new file and an untracked one.
fn dirty(worktree: &Worktree) {
    let dir = &worktree.path;
    std::fs::write(dir.join("committed.txt"), "on the branch\n").expect("committed");
    run(dir, &["add", "committed.txt"]);
    run(dir, &["-c", "user.email=t@example.com", "-c", "user.name=T", "commit", "-q", "-m", "work"]);
    std::fs::write(dir.join("a.txt"), "one\nedited\n").expect("edit");
    std::fs::write(dir.join("b.txt"), "bee\nstaged edit\n").expect("staged edit");
    run(dir, &["add", "b.txt"]);
    std::fs::remove_file(dir.join("c.txt")).expect("delete");
    run(dir, &["mv", "a.txt", "a-renamed.txt"]);
    std::fs::write(dir.join("staged-new.txt"), "staged\n").expect("staged new");
    run(dir, &["add", "staged-new.txt"]);
    std::fs::write(dir.join("untracked.txt"), "loose\n").expect("untracked");
}

fn status(dir: &Path) -> Vec<String> {
    // Not `run`: its trim would eat the first line's leading space.
    let out = Command::new("git").current_dir(dir).args(["status", "--porcelain", "--untracked-files=all"]).output().expect("git runs");
    let mut lines: Vec<String> =
        String::from_utf8_lossy(&out.stdout).lines().filter(|line| !line.is_empty()).map(str::to_owned).collect();
    lines.sort();
    lines
}

fn row(state: &Path, id: &str) -> Worktree {
    rows(state).into_iter().find(|row| row.id == id).expect("the row")
}

fn listed(root: &Path, folder: &Path) -> bool {
    run(root, &["worktree", "list", "--porcelain"]).lines().any(|line| line == format!("worktree {}", folder.display()))
}

/// THE ROUND TRIP. Archive preserves the dirty tree to its hidden ref
/// (recorded on the row before anything goes), removes the folder and its
/// lock, keeps the branch, and touches neither the project's index nor its
/// stash; unarchive brings the folder back on the branch at the same head
/// with every file as it was — edits unstaged, new files untracked, the
/// deletion and the rename as files — the `.env` copied again, re-locked.
#[test]
fn archive_then_unarchive_round_trips_a_dirty_tree() {
    let scratch = Scratch::new("round-trip");
    let state = scratch.state();
    let (root, worktree) = lifecycle_project(&scratch);
    // As the window holds it once its session landed (`link_session`).
    let worktree = Worktree { created_by_session: Some("sess-1".to_owned()), ..worktree };
    claim(&worktree, "sess-1").expect("claimed");
    dirty(&worktree);
    let head = run(&worktree.path, &["rev-parse", "HEAD"]);
    let before: Vec<(String, String)> = ["a-renamed.txt", "b.txt", "committed.txt", "staged-new.txt", "untracked.txt"]
        .iter()
        .map(|name| (name.to_string(), std::fs::read_to_string(worktree.path.join(name)).expect(name)))
        .collect();
    let root_index = std::fs::read(root.join(".git/index")).expect("the project's index");

    let archived = archive(&state, &worktree, "uuid-1").expect("archived");
    let snapshot = archived.snapshot.clone().expect("a snapshot");
    assert_eq!(snapshot.reference.as_deref(), Some("refs/baaz/preserved/uuid-1"));
    assert_eq!(snapshot.head, head, "the branch head is recorded");
    assert_eq!(row(&state, &worktree.id).snapshot, Some(snapshot.clone()), "the row holds the ref and the head");
    assert!(!worktree.path.exists(), "the folder is gone");
    assert!(!listed(&root, &worktree.path), "git no longer lists it (and so holds no lock on it)");
    assert_eq!(run(&root, &["rev-parse", &format!("refs/heads/{}", worktree.branch)]), head, "the branch is kept");
    let preserved = run(&root, &["rev-parse", "refs/baaz/preserved/uuid-1^1"]);
    assert_eq!(preserved, head, "the preserved commit sits on the branch head");
    assert_eq!(run(&root, &["stash", "list"]), "", "the stash is untouched");
    assert_eq!(std::fs::read(root.join(".git/index")).expect("index"), root_index, "the project's index is untouched");
    assert_eq!(status(&root), Vec::<String>::new(), "the project root is clean");
    assert_eq!(cached_branch_for_folder(&worktree.path), None, "the cache forgot it");
    assert_eq!(archive(&state, &archived, "uuid-1").expect("again"), archived, "archiving twice changes nothing");

    let restored = restore(&state, &archived).expect("restored");
    assert_eq!(restored.note, None);
    let back = restored.worktree;
    assert_eq!(back.path, worktree.path, "at its old folder");
    assert_eq!(back.snapshot, None);
    let live = row(&state, &worktree.id);
    assert_eq!((live.snapshot, live.path), (None, back.path.clone()), "the row is live again");
    assert_eq!(run(&back.path, &["branch", "--show-current"]), worktree.branch);
    assert_eq!(run(&back.path, &["rev-parse", "HEAD"]), head, "at the same head");
    assert_eq!(
        status(&back.path),
        vec![" D a.txt", " D c.txt", " M b.txt", "?? a-renamed.txt", "?? staged-new.txt", "?? untracked.txt"],
        "edits unstaged, new files untracked, the deletion and the rename as files"
    );
    for (name, text) in &before {
        assert_eq!(&std::fs::read_to_string(back.path.join(name)).expect(name), text, "{name} as it was");
    }
    assert!(!back.path.join("c.txt").exists(), "the deleted file stays deleted");
    assert_eq!(std::fs::read_to_string(back.path.join(".env")).expect(".env"), "SECRET=1\n", "the include's file is copied again");
    assert_eq!(lock_reason(&back).as_deref(), Some("baaz session sess-1"), "locked again in its session's name");
    assert_eq!(cached_branch_for_folder(&back.path), Some(worktree.branch.clone()));
    let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", "--force"]).arg(&back.path).output();
}

/// Something now sits at the old folder: the worktree comes back beside
/// it under a fresh name, and the row follows.
#[test]
fn unarchive_into_a_taken_folder_takes_a_fresh_name() {
    let scratch = Scratch::new("taken");
    let state = scratch.state();
    let (root, worktree) = lifecycle_project(&scratch);
    std::fs::write(worktree.path.join("untracked.txt"), "loose\n").expect("untracked");
    let archived = archive(&state, &worktree, "uuid-2").expect("archived");
    std::fs::create_dir_all(&worktree.path).expect("someone else's folder");
    let back = restore(&state, &archived).expect("restored").worktree;
    assert_ne!(back.path, worktree.path);
    assert_eq!(back.path.parent(), worktree.path.parent(), "beside the old one");
    assert_eq!(row(&state, &worktree.id).path, back.path, "the row names the new folder");
    assert_eq!(status(&back.path), vec!["?? untracked.txt"]);
    let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", "--force"]).arg(&back.path).output();
}

/// The branch was deleted while archived: it is made again at the
/// snapshot's head, and the work still comes back.
#[test]
fn unarchive_after_the_branch_was_deleted_recreates_it() {
    let scratch = Scratch::new("branch-gone");
    let state = scratch.state();
    let (root, worktree) = lifecycle_project(&scratch);
    dirty(&worktree);
    let head = run(&worktree.path, &["rev-parse", "HEAD"]);
    let archived = archive(&state, &worktree, "uuid-3").expect("archived");
    run(&root, &["branch", "-D", &worktree.branch]);
    let back = restore(&state, &archived).expect("restored").worktree;
    assert_eq!(run(&back.path, &["branch", "--show-current"]), worktree.branch, "the old branch name");
    assert_eq!(run(&back.path, &["rev-parse", "HEAD"]), head, "at the preserved head");
    assert!(status(&back.path).contains(&"?? untracked.txt".to_owned()));
    assert_eq!(std::fs::read_to_string(back.path.join("b.txt")).expect("b"), "bee\nstaged edit\n");
    let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", "--force"]).arg(&back.path).output();
}

/// A folder deleted by hand before the archive: nothing to preserve, so
/// the row records the branch's tip alone, and git's list is pruned.
#[test]
fn archiving_a_missing_folder_records_the_branch_alone() {
    let scratch = Scratch::new("missing");
    let state = scratch.state();
    let (root, worktree) = lifecycle_project(&scratch);
    let head = run(&worktree.path, &["rev-parse", "HEAD"]);
    unlock(&worktree);
    std::fs::remove_dir_all(&worktree.path).expect("deleted by hand");
    let archived = archive(&state, &worktree, "uuid-4").expect("archived");
    assert_eq!(archived.snapshot, Some(Snapshot { reference: None, head: head.clone() }));
    assert!(!listed(&root, &worktree.path), "pruned");
    let back = restore(&state, &archived).expect("restored").worktree;
    assert_eq!(run(&back.path, &["rev-parse", "HEAD"]), head);
    assert_eq!(status(&back.path), Vec::<String>::new());
    let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", "--force"]).arg(&back.path).output();
}

/// MOVE BACK. The worktree's branch commits and its uncommitted work land
/// in a clean project root as uncommitted changes — the root's changes are
/// the worktree's — and the worktree goes (preserved, branch kept, row
/// gone).
#[test]
fn move_back_hands_the_changes_to_a_clean_root() {
    let scratch = Scratch::new("move-back");
    let state = scratch.state();
    let (root, worktree) = lifecycle_project(&scratch);
    dirty(&worktree);
    let files = ["a-renamed.txt", "b.txt", "committed.txt", "staged-new.txt", "untracked.txt"];
    let expected: Vec<(String, String)> =
        files.iter().map(|name| (name.to_string(), std::fs::read_to_string(worktree.path.join(name)).expect(name))).collect();
    move_back(&state, &worktree, "uuid-5").expect("moved back");
    assert_eq!(
        status(&root),
        vec![" D a.txt", " D c.txt", " M b.txt", "?? a-renamed.txt", "?? committed.txt", "?? staged-new.txt", "?? untracked.txt"],
        "the worktree's changes, uncommitted, in the root"
    );
    for (name, text) in &expected {
        assert_eq!(&std::fs::read_to_string(root.join(name)).expect(name), text, "{name}");
    }
    assert_eq!(run(&root, &["branch", "--show-current"]), "main", "the root stays on its branch");
    assert!(!worktree.path.exists(), "the worktree is removed");
    assert!(run(&root, &["rev-parse", "--verify", &format!("refs/heads/{}", worktree.branch)]).len() == 40, "its branch is kept");
    assert!(run(&root, &["rev-parse", "--verify", "refs/baaz/preserved/uuid-5"]).len() == 40, "its work is preserved");
    assert!(rows(&state).iter().all(|row| row.id != worktree.id), "its row is gone");
}

/// A root whose own changes collide with the worktree's: refused, and
/// neither folder changes.
#[test]
fn move_back_refuses_when_the_root_conflicts_and_changes_nothing() {
    let scratch = Scratch::new("move-back-conflict");
    let state = scratch.state();
    let (root, worktree) = lifecycle_project(&scratch);
    std::fs::write(worktree.path.join("b.txt"), "bee\nworktree\n").expect("worktree edit");
    std::fs::write(worktree.path.join("untracked.txt"), "loose\n").expect("untracked");
    std::fs::write(root.join("b.txt"), "root's own\n").expect("root edit");
    let (root_before, tree_before) = (status(&root), status(&worktree.path));
    let error = move_back(&state, &worktree, "uuid-6").expect_err("refused");
    assert!(error.contains("don't apply cleanly"), "{error}");
    assert_eq!(status(&root), root_before, "the root is untouched");
    assert_eq!(std::fs::read_to_string(root.join("b.txt")).expect("b"), "root's own\n");
    assert!(!root.join("untracked.txt").exists(), "nothing half-applied");
    assert_eq!(status(&worktree.path), tree_before, "the worktree is untouched");
    assert_eq!(row(&state, &worktree.id).snapshot, None, "and still live");
    assert!(lock_reason(&worktree).is_some(), "and still locked");
    let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", "--force"]).arg(&worktree.path).output();
}

/// A launch reads every live row into the cache; an archived one is not.
#[test]
fn remember_all_caches_live_rows_only() {
    let scratch = Scratch::new("remember");
    let state = scratch.state();
    let (root, live) = lifecycle_project(&scratch);
    let gone = create(&spec(&state, &root, None)).expect("second");
    archive(&state, &gone, "uuid-7").expect("archived");
    forget(&live.path);
    assert_eq!(remember_all(&state), 1);
    assert_eq!(cached_branch_for_folder(&live.path), Some(live.branch.clone()));
    assert_eq!(cached_branch_for_folder(&gone.path), None);
    assert!(env_for_folder(&state, &gone.path).is_empty(), "an archived worktree gives no variables");
    let _ = std::process::Command::new("git").current_dir(&root).args(["worktree", "remove", "--force", "--force"]).arg(&live.path).output();
}

/// The new-session row's check: a repository, a folder inside
/// one and a worktree (whose `.git` is a file) are in one; a plain folder
/// is not.
#[test]
fn in_git_repository_sees_repos_subfolders_and_worktrees() {
    let scratch = Scratch::new("in-repo");
    let plain = scratch.path().join("plain");
    std::fs::create_dir_all(&plain).expect("plain");
    assert!(!in_git_repository(&plain), "a folder outside any repository");
    let root = project(&scratch);
    assert!(in_git_repository(&root));
    let sub = root.join("src/deep");
    std::fs::create_dir_all(&sub).expect("sub");
    assert!(in_git_repository(&sub), "a folder inside the repository");
    let worktree = create(&spec(&scratch.state(), &root, None)).expect("created");
    assert!(worktree.path.join(".git").is_file());
    assert!(in_git_repository(&worktree.path), "a worktree");
}

/// a plain session's Run block comes from the top of the
/// range down, past blocks other Runs hold and blocks something listens
/// on, and its env carries the port.
#[test]
fn a_plain_run_takes_the_highest_free_block_and_its_env_names_it() {
    let top = PORT_BASE + (PORT_BLOCKS - 1) * PORT_BLOCK;
    assert_eq!(run_port_block(&[], |_| true), Some(top));
    assert_eq!(run_port_block(&[top], |_| true), Some(top - PORT_BLOCK), "a block another Run holds is skipped");
    assert_eq!(run_port_block(&[], |port| port != top), Some(top - PORT_BLOCK), "a listening block is skipped");
    assert_eq!(run_port_block(&[], |_| false), None);
    let env = plain_env(Path::new("/acme"), 60990);
    assert!(env.contains(&("BAAZ_PORT".to_owned(), "60990".to_owned())), "{env:?}");
    assert!(env.contains(&("BAAZ_PORT_COUNT".to_owned(), PORT_BLOCK.to_string())), "{env:?}");
    assert!(env.contains(&("BAAZ_PROJECT_ROOT".to_owned(), "/acme".to_owned())), "{env:?}");
    assert!(!env.iter().any(|(key, _)| key == "BAAZ_WORKTREE_PATH"), "no worktree: {env:?}");
}

/// `port_free` is a bind: a port a listener holds is not free.
#[test]
fn a_held_port_is_not_free() {
    let listener = match std::net::TcpListener::bind("127.0.0.1:0") {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("skipped: this sandbox forbids listening ({error})");
            return;
        }
    };
    let port = listener.local_addr().expect("bound").port();
    assert!(!port_free(port));
    drop(listener);
}

/// docs/90 5.1: a writer's worktree starts from the lead's
/// own state — its tracked edit, its untracked file and its unpushed commit,
/// never the remote's newer commit — and an ignored or oversize file is not
/// carried but listed. The snapshot is the worktree's base; the lead's
/// files, index and status are untouched.
#[test]
fn a_writer_starts_from_the_dirty_lead_not_the_remote() {
    let scratch = Scratch::new("lead");
    let (root, remote_ahead) = project_with_origin(&scratch);
    std::fs::write(root.join(".gitignore"), "secret.env\n").expect(".gitignore");
    std::fs::write(root.join("c.txt"), "unpushed\n").expect("c.txt");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "unpushed"]);
    let head = run(&root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("a.txt"), "lead edit\n").expect("tracked edit");
    std::fs::write(root.join("u.txt"), "untracked\n").expect("untracked");
    std::fs::write(root.join("secret.env"), "KEY=1\n").expect("ignored");
    std::fs::write(root.join("big.bin"), vec![b'x'; (CARRY_FILE_LIMIT + 1) as usize]).expect("oversize");
    let status_before = run(&root, &["status", "--porcelain"]);

    let lead = lead_state(&root).expect("lead state");
    assert_eq!(lead.head, head);
    assert_ne!(lead.commit, head, "uncommitted work makes a snapshot");
    assert_eq!(run(&root, &["rev-parse", &format!("{}^", lead.commit)]), head, "the snapshot sits on the lead's HEAD");
    assert_eq!(lead.carried, vec!["a.txt".to_owned(), "u.txt".to_owned()]);
    assert!(lead.skipped.contains(&("big.bin".to_owned(), "over 1 MB".to_owned())), "{:?}", lead.skipped);
    assert!(lead.skipped.contains(&("secret.env".to_owned(), "ignored".to_owned())), "{:?}", lead.skipped);
    assert_eq!(run(&root, &["status", "--porcelain"]), status_before, "the lead's index and files are untouched");

    let worktree = create(&CreateSpec { base: Some(&lead.commit), ..spec(&scratch.state(), &root, Some("task-1")) }).expect("created");
    assert_eq!(worktree.base, lead.commit, "the snapshot is the base");
    let read = |rel: &str| std::fs::read_to_string(worktree.path.join(rel)).ok();
    assert_eq!(read("a.txt").as_deref(), Some("lead edit\n"), "the tracked edit");
    assert_eq!(read("u.txt").as_deref(), Some("untracked\n"), "the untracked file");
    assert_eq!(read("c.txt").as_deref(), Some("unpushed\n"), "the unpushed commit");
    assert!(read("b.txt").is_none(), "never the remote's newer commit ({remote_ahead})");
    assert!(read("secret.env").is_none() && read("big.bin").is_none(), "ignored and oversize files stay out");
    assert_eq!(run(&worktree.path, &["status", "--porcelain"]), "", "the worker starts clean on its base");

    // A clean lead takes no snapshot: the base is its HEAD.
    let scratch = Scratch::new("lead-clean");
    let root = project(&scratch);
    let clean = lead_state(&root).expect("lead state");
    assert_eq!((clean.commit.as_str(), clean.carried.len()), (clean.head.as_str(), 0));
}

/// docs/90 (found live 4 Dec): a session branch's first commit was
/// Baaz's own checkpoint, which landing it would have put on `main`. It is
/// cut from the person's commit, with the checkpoint's work uncommitted.
#[test]
fn a_branch_at_a_checkpoint_holds_no_commit_of_baazs() {
    let scratch = Scratch::new("branch-checkpoint");
    let root = project(&scratch);
    let head = run(&root, &["rev-parse", "HEAD"]);
    std::fs::write(root.join("a.txt"), "edited\n").expect("tracked edit");
    std::fs::write(root.join("new.txt"), "new\n").expect("untracked");
    let checkpoint = lead_state(&root).expect("a snapshot commit").commit;
    run(&root, &["checkout", "-q", "--", "a.txt"]);
    std::fs::remove_file(root.join("new.txt")).expect("gone");

    let worktree = create_at_checkpoint(&spec(&scratch.state(), &root, Some("branch")), &checkpoint).expect("created");
    assert_eq!(worktree.base, head);
    assert_eq!(run(&worktree.path, &["rev-parse", "HEAD"]), head, "no commit of Baaz's on the branch");
    assert_eq!(run(&worktree.path, &["status", "--porcelain"]), "M a.txt\n?? new.txt", "its work is uncommitted, unstaged");
    assert_eq!(std::fs::read_to_string(worktree.path.join("a.txt")).ok().as_deref(), Some("edited\n"));

    let clean = create_at_checkpoint(&spec(&scratch.state(), &root, Some("clean")), &crate::checkpoints::commit_tree(&root, &format!("{head}^{{tree}}"), Some(&head), "baaz: checkpoint").expect("empty checkpoint")).expect("created");
    assert_eq!((run(&clean.path, &["rev-parse", "HEAD"]), run(&clean.path, &["status", "--porcelain"])), (head, String::new()));
}

/// The worktrees git lists for `root`, beside the main one, and whether
/// any is locked.
fn listed_worktrees(root: &Path) -> (usize, bool) {
    let list = run(root, &["worktree", "list", "--porcelain"]);
    (list.lines().filter(|l| l.starts_with("worktree ")).count(), list.lines().any(|l| l.starts_with("locked")))
}

/// docs/90 5.6: an ended task's worktree with no commit beyond its
/// base goes at once, unlocked (clean: branch and row too; with uncommitted
/// work: saved to a ref, branch kept); one with commits is kept, locked,
/// until its lead is archived, which removes it and keeps its branch.
#[test]
fn an_ended_tasks_worktree_goes_unless_it_holds_commits() {
    let scratch = Scratch::new("ended");
    let root = project(&scratch);
    let state = scratch.state();
    let make = |name: &str| create(&spec(&state, &root, Some(name))).expect("created");

    let clean = make("task-clean");
    assert_eq!(release_ended_task(&state, &clean, "task-clean").expect("released"), Released::Removed);
    assert!(!clean.path.exists());
    assert!(run(&root, &["branch", "--list", &clean.branch]).is_empty(), "nothing on it, so its branch goes");

    let dirty = make("task-dirty");
    std::fs::write(dirty.path.join("half.txt"), "half done\n").expect("uncommitted work");
    assert_eq!(release_ended_task(&state, &dirty, "task-dirty").expect("released"), Released::Removed);
    assert!(!dirty.path.exists());
    assert!(run(&root, &["show", &format!("{PRESERVED_PREFIX}task-dirty:half.txt")]).contains("half done"), "its uncommitted work is kept in a ref");
    assert_eq!(listed_worktrees(&root), (1, false), "only main, nothing locked");

    let worked = make("task-worked");
    std::fs::write(worked.path.join("done.txt"), "done\n").expect("work");
    run(&worked.path, &["add", "-A"]);
    run(&worked.path, &["commit", "-q", "-m", "work"]);
    assert_eq!(release_ended_task(&state, &worked, "task-worked").expect("released"), Released::Kept);
    assert!(worked.path.exists());
    assert_eq!(listed_worktrees(&root), (2, true), "kept, still locked");
    // Its lead is archived: the worktree goes, its branch stays.
    archive(&state, &worked, "task-worked").expect("archived");
    assert!(!worked.path.exists());
    assert!(!run(&root, &["branch", "--list", &worked.branch]).is_empty(), "the branch stays");
    assert_eq!(listed_worktrees(&root), (1, false), "only main afterwards");
}

/// docs/90 5.8: a worktree removed after its branch merged
/// (or was deleted) reads Landed, and its row goes; one removed with its
/// branch unmerged, or any other folder gone, reads Missing; a folder that
/// is there reads Present.
#[test]
fn a_removed_folder_reads_landed_or_missing() {
    let scratch = Scratch::new("folder-state");
    let root = project(&scratch);
    let state = scratch.state();
    assert_eq!(folder_state(&state, &root), FolderState::Present);

    let merged = create(&spec(&state, &root, Some("merged"))).expect("created");
    assert_eq!(folder_state(&state, &merged.path), FolderState::Present);
    std::fs::write(merged.path.join("m.txt"), "m\n").expect("work");
    run(&merged.path, &["add", "-A"]);
    run(&merged.path, &["commit", "-q", "-m", "work"]);
    run(&root, &["merge", "-q", "--no-edit", &merged.branch]);
    run(&root, &["worktree", "unlock", &merged.path.to_string_lossy()]);
    run(&root, &["worktree", "remove", &merged.path.to_string_lossy()]);
    assert_eq!(folder_state(&state, &merged.path), FolderState::Landed { root: root.clone() });
    assert!(rows(&state).iter().all(|row| row.id != merged.id), "the landed worktree's row goes");

    let deleted = create(&spec(&state, &root, Some("deleted"))).expect("created");
    run(&root, &["worktree", "unlock", &deleted.path.to_string_lossy()]);
    run(&root, &["worktree", "remove", &deleted.path.to_string_lossy()]);
    run(&root, &["branch", "-D", &deleted.branch]);
    assert_eq!(folder_state(&state, &deleted.path), FolderState::Landed { root: root.clone() }, "a deleted branch landed too");

    let unmerged = create(&spec(&state, &root, Some("unmerged"))).expect("created");
    std::fs::write(unmerged.path.join("u.txt"), "u\n").expect("work");
    run(&unmerged.path, &["add", "-A"]);
    run(&unmerged.path, &["commit", "-q", "-m", "work"]);
    std::fs::remove_dir_all(&unmerged.path).expect("folder deleted by hand");
    assert_eq!(folder_state(&state, &unmerged.path), FolderState::Missing);
    assert!(rows(&state).iter().any(|row| row.id == unmerged.id), "a missing worktree keeps its row");

    let plain = scratch.path().join("plain");
    std::fs::create_dir_all(&plain).expect("plain");
    std::fs::remove_dir_all(&plain).expect("gone");
    assert_eq!(folder_state(&state, &plain), FolderState::Missing);
}

/// 21 Dec 2026: a dependency folder is lent only when its lockfile is the
/// same in the lead and the worktree. The owner's worktree held other code
/// than the lead folder, got the lead's `node_modules`, and setup failed on
/// a package only the worktree's code needs.
#[test]
fn a_dependency_folder_whose_lockfile_differs_is_left_out() {
    let scratch = Scratch::new("lend-lockfile");
    let state = scratch.state();
    let root = project(&scratch);
    std::fs::write(root.join(".gitignore"), "node_modules/\nvendor/\n").expect("ignore");
    std::fs::write(root.join("package-lock.json"), "{\"react\": true}\n").expect("lock");
    std::fs::write(root.join("composer.lock"), "{}\n").expect("composer");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "locks"]);
    let worktree = create(&spec(&state, &root, None)).expect("created");
    // The lead moves on: its packages are reinstalled for the new lockfile.
    std::fs::write(root.join("package-lock.json"), "{\"react\": false}\n").expect("lock moves");
    for folder in ["node_modules/left-pad", "vendor/laravel"] {
        std::fs::create_dir_all(root.join(folder)).expect(folder);
    }
    let lent = lend_dependencies(&root, &worktree.path);
    assert_eq!(lent.skipped, vec![("node_modules".to_owned(), "package-lock.json".to_owned())]);
    assert_eq!(lent.cloned, vec!["vendor".to_owned()], "the folder whose lockfile agrees is still lent");
    assert!(!worktree.path.join("node_modules").exists(), "the worktree installs its own");
}

/// docs/90 5.10, 5.11: a task's worktree gets the lead's
/// git-ignored dependency folders (at any depth), never its build output,
/// as clones of its own: real folders, not links, so a write in one (vite's
/// `node_modules/.vite-temp`) stays in the worktree and the lead's folder
/// is never written; the tool a check calls is found there; the worktree
/// stays clean (`node_modules/` ignores the folder), so a land carries
/// nothing of it and archiving it leaves no preserved ref, and the clone
/// goes with the folder; one the worker made itself is left alone.
#[test]
fn a_worktree_gets_its_own_clone_of_the_leads_dependencies_and_leaves_no_ref_for_them() {
    let scratch = Scratch::new("lend");
    let state = scratch.state();
    let root = project(&scratch);
    std::fs::write(root.join(".gitignore"), "node_modules/\n.venv/\ntarget/\n").expect("ignore");
    std::fs::create_dir_all(root.join("web")).expect("web");
    std::fs::write(root.join("web/app.js"), "x\n").expect("app");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "ignore"]);
    for folder in ["node_modules/.bin", "node_modules/left-pad", "web/node_modules/left-pad", ".venv/bin", "target/debug"] {
        std::fs::create_dir_all(root.join(folder)).expect(folder);
    }
    std::fs::write(root.join("node_modules/left-pad/index.js"), "lead\n").expect("module");
    let tool = root.join("node_modules/.bin/faketest");
    std::fs::write(&tool, "#!/bin/sh\necho tests pass\n").expect("tool");
    std::fs::set_permissions(&tool, std::os::unix::fs::PermissionsExt::from_mode(0o755)).expect("chmod");
    let worktree = create(&spec(&state, &root, None)).expect("created");
    let check = "PATH=node_modules/.bin:$PATH faketest";

    let before = crate::checks::run(&worktree.path, check, Duration::from_secs(10), &[]);
    assert_eq!(before.code, Some(127), "no dependencies in a fresh worktree: {before:?}");
    assert!(crate::checks::environment_cause(&before).is_some(), "a missing tool is the environment's");

    let mut lent = lend_dependencies(&root, &worktree.path);
    lent.cloned.sort();
    assert_eq!(lent.cloned, vec![".venv", "node_modules", "web/node_modules"], "dependencies at any depth, cloned; never target/");
    assert_eq!(lent.linked, Vec::<String>::new(), "the scratch dir is on APFS: nothing falls back to a link");
    assert!(!worktree.path.join("target").exists(), "build output is not lent");
    for inner in ["node_modules", "node_modules/.bin", "node_modules/left-pad", "node_modules/left-pad/index.js", "node_modules/.bin/faketest"] {
        let kind = worktree.path.join(inner).symlink_metadata().expect(inner).file_type();
        assert!(!kind.is_symlink(), "{inner} is the worktree's own, not a link");
    }
    let after = crate::checks::run(&worktree.path, check, Duration::from_secs(10), &[]);
    assert!(after.passed && after.tail.contains("tests pass"), "the check finds the lead's tool: {after:?}");

    // The worker writes into its own: vite's temp folder, a changed module.
    std::fs::create_dir_all(worktree.path.join("node_modules/.vite-temp")).expect("the worker can write its clone");
    std::fs::write(worktree.path.join("node_modules/.vite-temp/vitest.config.mjs"), "bundled\n").expect("temp");
    std::fs::write(worktree.path.join("node_modules/left-pad/index.js"), "worker\n").expect("module");
    assert!(!root.join("node_modules/.vite-temp").exists(), "the worker's write never reaches the lead's folder");
    assert_eq!(std::fs::read_to_string(root.join("node_modules/left-pad/index.js")).expect("lead"), "lead\n", "the lead's module is untouched");
    assert_eq!(status(&worktree.path), Vec::<String>::new(), "the cloned folders are ignored: the worktree is clean");
    assert_eq!(lend_dependencies(&root, &worktree.path), Lent::default(), "lent once");

    // The worker's own node_modules is its own.
    let other = create(&spec(&state, &root, None)).expect("created");
    std::fs::create_dir_all(other.path.join("node_modules/own")).expect("own");
    let lent = lend_dependencies(&root, &other.path);
    assert!(!lent.cloned.contains(&"node_modules".to_owned()) && other.path.join("node_modules/own").is_dir());

    // The worker commits its change (`add -A` passes the ignored clone by)
    // and it lands: only its change, the worktree archived — clean, ignored
    // files aside, so no ref — and the clone goes with the folder.
    std::fs::write(worktree.path.join("web/app.js"), "y\n").expect("work");
    run(&worktree.path, &["add", "-A"]);
    run(&worktree.path, &["-c", "user.name=T", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "work"]);
    let item = crate::land::Item { task_id: "task-lent".into(), branch: worktree.branch.clone(), base: Some(worktree.base.clone()), worktree: Some(worktree.clone()), accepted: None };
    let steps = crate::land::land(&state, &root, &[item], &crate::checks::Check::Command("true".into()), Duration::from_secs(10));
    assert_eq!(steps, vec![crate::land::Step::Landed { task_id: "task-lent".into(), branch: worktree.branch.clone(), saved: None, left_modified: vec![] }], "landed, nothing preserved");
    assert_eq!(run(&root, &["show", "--name-only", "--format=", "HEAD"]).trim(), "web/app.js", "the land carries nothing of the clone");
    assert_eq!(run(&root, &["for-each-ref", "refs/baaz/preserved/"]), "");
    assert!(!worktree.path.exists(), "the clone went with the worktree");
    assert!(root.join("node_modules/.bin/faketest").is_file(), "the lead's own dependencies are untouched");
    assert!(!root.join("node_modules/.vite-temp").exists());
    // An untracked file of the worker's is still kept.
    std::fs::write(other.path.join("notes.txt"), "mine\n").expect("notes");
    let archived = archive(&state, &other, "task-own").expect("archived");
    assert_eq!(archived.snapshot.expect("archived").reference.as_deref(), Some("refs/baaz/preserved/task-own"));
}

/// The default worktree location avoids spaces.
#[test]
fn the_apps_worktrees_live_where_no_path_has_a_space() {
    let state = Path::new("/Users/ada/Library/Application Support/baaz");
    let root = worktrees_root(state);
    assert_eq!(root, Path::new("/Users/ada/Library/Baaz/baaz/worktrees"));
    assert!(is_worktree_folder(state, &root.join("p/s-1")));
    assert!(!is_worktree_folder(state, &state.join("worktrees/p/s-1")));
    assert!(!is_worktree_folder(state, &root) && !is_worktree_folder(state, Path::new("/Users/ada/Projects/x")));
    assert_eq!(worktrees_root(Path::new("/tmp/state")), Path::new("/tmp/state/worktrees"));
}

#[test]
fn a_failed_cleanup_names_the_step_the_worktree_and_the_error() {
    let path = Path::new("/projects/app-wt/quiet-otter");
    let line = cleanup_failed("git worktree unlock", path, &"fatal: not a working tree");
    assert_eq!(line, "worktree: git worktree unlock for /projects/app-wt/quiet-otter failed: fatal: not a working tree");
}

/// N-04: these steps' results were dropped with `let _`. Git does refuse
/// them (here: unlocking a folder it never listed), so the refusal is real
/// and is now logged through `logged` rather than lost.
#[test]
fn unlocking_a_folder_git_does_not_list_is_refused() {
    let scratch = Scratch::new("cleanup-log");
    let root = project(&scratch);
    let ghost = scratch.path().join("not-a-worktree");
    let result = git_ok(&root, &["worktree", "unlock", &ghost.to_string_lossy()]);
    let error = result.expect_err("git refuses to unlock what it does not list");
    assert!(cleanup_failed("git worktree unlock", &ghost, &error).contains("not-a-worktree"));
}

/// 21 Dec 2026: the toast for a failed setup leads with the line that says
/// what went wrong, read from the log vite wrote for the owner's worktree
/// (colour codes, a heading ending in a colon, a stack and a closing brace
/// around it).
#[test]
fn a_failed_setup_is_summed_up_by_its_error_line() {
    let scratch = Scratch::new("setup-line");
    let log = scratch.path().join("s-1.setup.log");
    std::fs::write(
        &log,
        "\u{1b}[33m[UNRESOLVED_IMPORT] \u{1b}[0mCould not resolve '@vitejs/plugin-react' in vite.config.ts\n\
         failed to load config from /w/vite.config.ts\n\
         error during build:\n\
         Error [ERR_MODULE_NOT_FOUND]: Cannot find package '@vitejs/plugin-react' imported from /w/node_modules/.vite-temp/x.mjs\n\
         \x20   at Object.getPackageJSONURL (node:internal/modules/package_json_reader:331:9)\n\
         \x20 code: 'ERR_MODULE_NOT_FOUND'\n\
         }\n",
    )
    .expect("log");
    assert_eq!(
        setup_error_line(&log).as_deref(),
        Some("Cannot find package '@vitejs/plugin-react' imported from /w/node_modules/.vite-temp/x.mjs")
    );
    std::fs::write(&log, "worktree ready\nsomething odd happened\n").expect("log");
    assert_eq!(setup_error_line(&log).as_deref(), Some("something odd happened"), "no error line: the last line");
    std::fs::write(&log, format!("error: {}\n", "x".repeat(200))).expect("log");
    let long = setup_error_line(&log).expect("line");
    assert!(long.ends_with('…') && long.chars().count() == SETUP_LINE_MAX + 1, "{long}");
    std::fs::write(&log, "").expect("empty");
    assert_eq!(setup_error_line(&log), None);
    assert_eq!(setup_error_line(&scratch.path().join("absent.log")), None);
}

#[test]
fn worktree_id_is_stable_unique_and_name_safe_and_slot_follows_the_port() {
    let scratch = Scratch::new("ids");
    let root = project(&scratch);
    let state = scratch.state();
    let one = create(&spec(&state, &root, None)).expect("one");
    let two = create(&spec(&state, &root, None)).expect("two");
    for worktree in [&one, &two] {
        let id = worktree.worktree_id();
        assert_eq!(id.len(), 11, "{id}");
        assert!(id.starts_with('w') && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()), "{id}");
        assert_eq!(worktree.worktree_id(), id, "the same row gives the same id");
        let env = worktree.env();
        assert!(env.contains(&("BAAZ_WORKTREE_ID".to_owned(), id.clone())));
        let slot = ((worktree.port - PORT_BASE) / PORT_BLOCK).to_string();
        assert!(env.contains(&("BAAZ_SLOT".to_owned(), slot)), "{env:?}");
    }
    assert_ne!(one.worktree_id(), two.worktree_id());
    assert!(!plain_env(&root, PORT_BASE).iter().any(|(key, _)| key == "BAAZ_WORKTREE_ID"), "the project folder has none");
}

#[test]
fn env_table_and_path_reach_setup_and_the_sessions_variables() {
    let scratch = Scratch::new("envtable");
    let root = project(&scratch);
    let out = scratch.path().join("setup-env.txt");
    let bin = scratch.path().join("toolchain-bin");
    std::fs::create_dir_all(&bin).expect("bin");
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    // Kept out of git, as a person keeps it: the worktree has no copy.
    std::fs::write(root.join(".git/info/exclude"), "/.baaz/\n").expect("exclude");
    std::fs::write(
        root.join(".baaz/project.toml"),
        format!("setup = 'echo \"$DB_DATABASE|$PATH\" > {}'\n[env]\nDB_DATABASE = \"app_test_${{BAAZ_WORKTREE_ID}}\"\n", out.display()),
    )
    .expect("project.toml");
    std::fs::write(root.join(".baaz/local.toml"), format!("path = [\"{}\"]\n", bin.display())).expect("local.toml");
    let state = scratch.state();
    let worktree = create(&spec(&state, &root, None)).expect("created");
    assert!(!worktree.path.join(".baaz/project.toml").exists(), "the file is in no worktree");
    let declared = crate::project::read(&worktree.path, &root).setup.expect("declared from the project folder");
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    assert_eq!(run_setup_once(&state, &worktree, Some(&declared), &env, SETUP_TIMEOUT), SetupOutcome::Ran);
    let line = std::fs::read_to_string(&out).expect("setup wrote");
    let (database, path) = line.trim().split_once('|').expect("two parts");
    assert_eq!(database, format!("app_test_{}", worktree.worktree_id()));
    assert!(path.starts_with(&format!("{}:", bin.display())), "the declared folder is in front: {path}");
    let session = env_for_folder(&state, &worktree.path);
    assert!(session.contains(&("DB_DATABASE".to_owned(), format!("app_test_{}", worktree.worktree_id()))), "{session:?}");
    assert!(cached_env_for_folder(&worktree.path).iter().any(|(key, _)| key == "DB_DATABASE"));
    assert!(env_for_folder(&state, &root).is_empty(), "the project folder gets no [env]");
}

#[test]
fn a_worktree_finds_the_check_its_project_folder_keeps_out_of_git() {
    let scratch = Scratch::new("declared");
    let root = project(&scratch);
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    std::fs::write(root.join(".git/info/exclude"), "/.baaz/\n").expect("exclude");
    std::fs::write(root.join(".baaz/project.toml"), "check = \"make fast-test\"\n").expect("project.toml");
    let worktree = create(&spec(&scratch.state(), &root, None)).expect("created");
    assert_eq!(crate::checks::declared(&worktree.path).as_deref(), Some("make fast-test"));
    assert_eq!(crate::checks::detect(&worktree.path), crate::checks::Check::Command("make fast-test".to_owned()));
}

/// A project whose setup touches `made` and whose teardown appends the
/// worktree's id to `torn` (or fails, with `fail`), both agreed to.
fn teardown_project(scratch: &Scratch, fail: bool) -> (PathBuf, PathBuf) {
    let root = project(scratch);
    let torn = scratch.path().join("torn.txt");
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    std::fs::write(root.join(".git/info/exclude"), "/.baaz/\n").expect("exclude");
    let teardown = if fail { "exit 3".to_owned() } else { format!("echo \"$BAAZ_WORKTREE_ID\" >> {}", torn.display()) };
    std::fs::write(root.join(".baaz/project.toml"), format!("setup = \"true\"\nteardown = '{teardown}'\n")).expect("project.toml");
    let config = crate::project::read(&root, &root);
    let agreement = setup_agreement(&config).expect("agreement");
    assert!(agreement.contains(&teardown), "the person agrees to the teardown with the setup: {agreement}");
    let state = scratch.state();
    std::fs::create_dir_all(&state).expect("state");
    let map = std::collections::BTreeMap::from([(root.to_string_lossy().into_owned(), agreement)]);
    std::fs::write(state.join(SETUP_AGREED_FILE), serde_json::to_vec(&map).unwrap()).expect("agreed");
    (root, torn)
}

fn set_up(state: &Path, worktree: &Worktree) {
    let config = crate::project::read(&worktree.path, &worktree.project_root);
    let agreement = setup_agreement(&config);
    let env: Vec<(OsString, OsString)> = std::env::vars_os().collect();
    assert_eq!(run_setup_once(state, worktree, agreement.as_deref(), &env, SETUP_TIMEOUT), SetupOutcome::Ran);
}

#[test]
fn teardown_runs_on_each_removal_path() {
    let scratch = Scratch::new("teardown");
    let (root, torn) = teardown_project(&scratch, false);
    let state = scratch.state();
    let discarded = create(&spec(&state, &root, None)).expect("one");
    set_up(&state, &discarded);
    assert_eq!(discard_unused(&state, &discarded), Ok(true));
    let archived = create(&spec(&state, &root, None)).expect("two");
    set_up(&state, &archived);
    archive(&state, &archived, "key-archive").expect("archived");
    let moved = create(&spec(&state, &root, None)).expect("three");
    set_up(&state, &moved);
    std::fs::write(moved.path.join("b.txt"), "new\n").expect("a change");
    move_back(&state, &moved, "key-move").expect("moved back");
    let never = create(&spec(&state, &root, None)).expect("four");
    assert_eq!(run_teardown(&state, &never), TeardownOutcome::NotSetUp, "nothing to undo when setup never ran");
    let lines: Vec<String> = std::fs::read_to_string(&torn).expect("teardown wrote").lines().map(str::to_owned).collect();
    assert_eq!(lines, vec![discarded.worktree_id(), archived.worktree_id(), moved.worktree_id()]);
}

#[test]
fn teardown_failure_still_removes_and_an_unagreed_one_never_runs() {
    let scratch = Scratch::new("teardown-fail");
    let (root, _) = teardown_project(&scratch, true);
    let state = scratch.state();
    let worktree = create(&spec(&state, &root, None)).expect("created");
    set_up(&state, &worktree);
    let name = worktree.path.file_name().unwrap().to_string_lossy().into_owned();
    assert_eq!(discard_unused(&state, &worktree), Ok(true), "a failing teardown does not keep the worktree");
    assert!(!worktree.path.exists());
    assert!(take_teardown_notes().iter().any(|note| note.contains(&name) && note.contains("failed")));

    // A teardown changed since the yes: not run, and said.
    let other = create(&spec(&state, &root, None)).expect("other");
    set_up(&state, &other);
    std::fs::write(root.join(".baaz/project.toml"), "setup = \"true\"\nteardown = 'touch should-not-exist'\n").expect("changed");
    assert_eq!(run_teardown(&state, &other), TeardownOutcome::NotAgreed);
    assert!(!other.path.join("should-not-exist").exists());
    let other_name = other.path.file_name().unwrap().to_string_lossy().into_owned();
    assert!(take_teardown_notes().iter().any(|note| note.contains(&other_name) && note.contains("changed")));
}

#[test]
fn restore_after_teardown_runs_setup_again() {
    let scratch = Scratch::new("teardown-restore");
    let (root, torn) = teardown_project(&scratch, false);
    let state = scratch.state();
    let worktree = create(&spec(&state, &root, None)).expect("created");
    set_up(&state, &worktree);
    let archived = archive(&state, &worktree, "key").expect("archived");
    assert!(torn.exists(), "the archive tore it down");
    let restored = restore(&state, &archived).expect("restored").worktree;
    set_up(&state, &restored);
}

/// Plan 100 §6: a declared `base_branch` wins over the folder's branch, its
/// upstream fetched and taken when the local branch is behind it, the local
/// branch when it is ahead.
#[test]
fn base_branch_wins_and_is_fetched_when_tracked() {
    let scratch = Scratch::new("base-branch");
    let (root, moved) = project_with_origin(&scratch);
    run(&root, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(root.join("f.txt"), "feature\n").expect("f.txt");
    run(&root, &["add", "-A"]);
    run(&root, &["commit", "-q", "-m", "feature"]);
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    std::fs::write(root.join(".git/info/exclude"), "/.baaz/\n").expect("exclude");
    std::fs::write(root.join(".baaz/local.toml"), "base_branch = \"main\"\n").expect("local.toml");
    assert_eq!(resolve_base(&root).expect("base"), Base { commit: moved.clone(), label: "origin/main".into() }, "behind: the fetched upstream");
    run(&root, &["checkout", "-q", "main"]);
    run(&root, &["merge", "-q", "--ff-only", "origin/main"]);
    std::fs::write(root.join("a.txt"), "unpushed\n").expect("edit");
    run(&root, &["commit", "-q", "-am", "unpushed"]);
    let ahead = run(&root, &["rev-parse", "HEAD"]);
    run(&root, &["checkout", "-q", "feature"]);
    assert_eq!(resolve_base(&root).expect("base"), Base { commit: ahead, label: "main".into() }, "ahead: the local branch");
}

#[test]
fn base_branch_missing_falls_back_to_the_folders_branch() {
    let scratch = Scratch::new("base-missing");
    let root = project(&scratch);
    std::fs::create_dir_all(root.join(".baaz")).expect(".baaz");
    std::fs::write(root.join(".baaz/local.toml"), "base_branch = \"trunk\"\n").expect("local.toml");
    let head = run(&root, &["rev-parse", "HEAD"]);
    assert_eq!(resolve_base(&root).expect("base"), Base { commit: head.clone(), label: "main".into() });
    run(&root, &["branch", "trunk"]);
    assert_eq!(resolve_base(&root).expect("base"), Base { commit: head, label: "trunk".into() }, "untracked: the local branch");
}

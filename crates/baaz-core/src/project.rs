//! What a project declares for Baaz: one reader for two files (plan 100
//! §2.7).
//!
//! * **`.baaz/project.toml`** ([`PROJECT_FILE`]) is what the project is, and
//!   can be committed: `check` (`test` is its old name), `setup`,
//!   `teardown`, `run`, `preview_url`, `base_branch`, `path`, `copy`,
//!   `link`, `[env]` and the screens of `[[walk.screen]]`
//!   ([`crate::walks`]).
//! * **`.baaz/local.toml`** ([`LOCAL_FILE`]) is what this Mac needs, beside
//!   it and never committed: the same keys, read on top, key by key (an
//!   `[env]` variable at a time).
//!
//! [`read`] takes the worktree's own `project.toml` when it has one (a
//! committed file), else the project folder's, then the project folder's
//! `local.toml` over it. A worktree never has the folder's ignored files, so
//! a `project.toml` the person keeps out of git is still found from every
//! worktree of the project ([`read_for`] finds the project folder from the
//! worktree's `.git` file).
//!
//! Real TOML (the `toml` crate). A key of the wrong type is skipped, not the
//! whole file; a file that does not parse reads as nothing declared, as a
//! missing one does. An empty or blank string is not a declaration.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// The project's own declarations, relative to its folder.
pub const PROJECT_FILE: &str = ".baaz/project.toml";
/// This Mac's declarations for the project, relative to its folder.
pub const LOCAL_FILE: &str = ".baaz/local.toml";

/// What the two files declare, read together.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProjectConfig {
    /// The project's check: what Baaz runs on finished work.
    pub check: Option<String>,
    /// Runs once in each new worktree, before its session starts work.
    pub setup: Option<String>,
    /// Runs before a worktree's folder goes: undoes what `setup` made
    /// outside the folder (a database of its own).
    pub teardown: Option<String>,
    /// Starts the project: the session's Run types it into a terminal tab
    /// of the session's own, with the session's port block in its env.
    pub run: Option<String>,
    /// Where the running project answers: `${BAAZ_PORT}` or `$BAAZ_PORT`
    /// in it is the session's first port.
    pub preview_url: Option<String>,
    /// The branch a new session's worktree starts from.
    pub base_branch: Option<String>,
    /// Folders put in front of `PATH` for the commands Baaz runs itself
    /// (check, setup, teardown): a toolchain no login `PATH` has.
    pub path: Vec<String>,
    /// Git-ignored files every worktree gets a copy of, as gitignore
    /// patterns (`.env`, `public/data/**`), beside what `.worktreeinclude`
    /// names.
    pub copy: Vec<String>,
    /// Git-ignored paths every worktree has a link to in the project's
    /// folder (large media): a write there lands in that folder.
    pub link: Vec<String>,
    /// Variables set for everything started in a worktree, values expanded
    /// with its `BAAZ_*` variables ([`expand_env`]). Sorted by name.
    pub env: Vec<(String, String)>,
    /// The screens Baaz captures of a writer's work when the lead names none
    /// (`[[walk.screen]]`).
    pub walk: Vec<crate::walks::Screen>,
}

/// One file's keys: `None` is not declared there.
#[derive(Default)]
struct Layer {
    check: Option<String>,
    setup: Option<String>,
    teardown: Option<String>,
    run: Option<String>,
    preview_url: Option<String>,
    base_branch: Option<String>,
    path: Option<Vec<String>>,
    copy: Option<Vec<String>>,
    link: Option<Vec<String>>,
    env: BTreeMap<String, String>,
    walk: Option<Vec<crate::walks::Screen>>,
}

fn layer(text: &str) -> Layer {
    let Ok(table) = text.parse::<toml::Table>() else { return Layer::default() };
    let string = |key: &str| table.get(key).and_then(toml::Value::as_str).map(str::to_owned).filter(|text| !text.trim().is_empty());
    let list = |key: &str| {
        let items = table.get(key).and_then(toml::Value::as_array)?;
        Some(items.iter().filter_map(toml::Value::as_str).map(str::to_owned).filter(|item| !item.trim().is_empty()).collect())
    };
    let env = table
        .get("env")
        .and_then(toml::Value::as_table)
        .map(|vars| vars.iter().filter_map(|(key, value)| Some((key.clone(), value.as_str()?.to_owned()))).collect())
        .unwrap_or_default();
    // One Baaz cannot read is kept by its name, to be told of.
    let walk = table.get("walk").and_then(|walk| walk.get("screen")).and_then(toml::Value::as_array).map(|screens| {
        let read = |(at, screen): (usize, &toml::Value)| screen.clone().try_into().unwrap_or_else(|_| crate::walks::Screen::unread(screen.get("name").and_then(toml::Value::as_str), at + 1));
        screens.iter().enumerate().map(read).collect()
    });
    Layer {
        check: string("check").or_else(|| string("test")),
        setup: string("setup"),
        teardown: string("teardown"),
        run: string("run"),
        preview_url: string("preview_url"),
        base_branch: string("base_branch"),
        path: list("path"),
        copy: list("copy"),
        link: list("link"),
        env,
        walk,
    }
}

/// `project.toml`'s text with `local.toml`'s on top (either may be absent).
pub fn parse(project: Option<&str>, local: Option<&str>) -> ProjectConfig {
    let base = project.map(layer).unwrap_or_default();
    let over = local.map(layer).unwrap_or_default();
    let mut env = base.env;
    env.extend(over.env);
    ProjectConfig {
        check: over.check.or(base.check),
        setup: over.setup.or(base.setup),
        teardown: over.teardown.or(base.teardown),
        run: over.run.or(base.run),
        preview_url: over.preview_url.or(base.preview_url),
        base_branch: over.base_branch.or(base.base_branch),
        path: over.path.or(base.path).unwrap_or_default(),
        copy: over.copy.or(base.copy).unwrap_or_default(),
        link: over.link.or(base.link).unwrap_or_default(),
        env: env.into_iter().collect(),
        walk: over.walk.or(base.walk).unwrap_or_default(),
    }
}

/// The declarations for work in `folder` of the project in `project_root`
/// (the same folder when it is no worktree). Blocks on two small reads.
pub fn read(folder: &Path, project_root: &Path) -> ProjectConfig {
    let text = |dir: &Path, file: &str| std::fs::read_to_string(dir.join(file)).ok();
    let project = text(folder, PROJECT_FILE).or_else(|| text(project_root, PROJECT_FILE));
    parse(project.as_deref(), text(project_root, LOCAL_FILE).as_deref())
}

/// [`read`] for `folder`, its project folder found by [`project_root_of`].
pub fn read_for(folder: &Path) -> ProjectConfig {
    read(folder, &project_root_of(folder))
}

/// The project folder of a git worktree in `folder`: a linked worktree's
/// `.git` is a file, `gitdir: <project>/.git/worktrees/<name>`. Any other
/// folder is its own project folder.
pub fn project_root_of(folder: &Path) -> PathBuf {
    let Ok(text) = std::fs::read_to_string(folder.join(".git")) else { return folder.to_path_buf() };
    let Some(gitdir) = text.lines().find_map(|line| line.strip_prefix("gitdir:")).map(|dir| PathBuf::from(dir.trim())) else {
        return folder.to_path_buf();
    };
    let gitdir = if gitdir.is_relative() { folder.join(gitdir) } else { gitdir };
    gitdir
        .ancestors()
        .find(|dir| dir.file_name().is_some_and(|name| name == ".git"))
        .and_then(Path::parent)
        .map_or_else(|| folder.to_path_buf(), Path::to_path_buf)
}

/// `[env]` as it is set in a worktree whose variables are `vars`: each
/// value with `${NAME}` and `$NAME` of `vars` put in (a name `vars` lacks
/// reads as empty). A value that comes out empty is not set, and `[env]`
/// never replaces a `BAAZ_` variable.
pub fn expand_env(declared: &[(String, String)], vars: &[(String, String)]) -> Vec<(String, String)> {
    declared
        .iter()
        .filter(|(key, _)| !key.starts_with("BAAZ_"))
        .map(|(key, value)| (key.clone(), expand(value, vars)))
        .filter(|(_, value)| !value.is_empty())
        .collect()
}

/// `text` with `${NAME}` and `$NAME` replaced from `vars`.
pub fn expand(text: &str, vars: &[(String, String)]) -> String {
    let lookup = |name: &str| vars.iter().find(|(key, _)| key == name).map(|(_, value)| value.as_str()).unwrap_or("");
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(at) = rest.find('$') {
        out.push_str(&rest[..at]);
        let after = &rest[at + 1..];
        if let Some(inner) = after.strip_prefix('{') {
            if let Some(end) = inner.find('}') {
                out.push_str(lookup(&inner[..end]));
                rest = &inner[end + 1..];
                continue;
            }
        }
        let name_len = after.find(|c: char| !(c.is_ascii_alphanumeric() || c == '_')).unwrap_or(after.len());
        if name_len == 0 {
            out.push('$');
        } else {
            out.push_str(lookup(&after[..name_len]));
        }
        rest = &after[name_len..];
    }
    out.push_str(rest);
    out
}

/// `PATH` with the declared folders in front of `login` (folders that do
/// not exist are dropped). `None` when nothing is declared.
pub fn path_with(declared: &[String], login: &str) -> Option<String> {
    let mut folders: Vec<&str> = declared.iter().map(String::as_str).filter(|dir| Path::new(dir).is_dir()).collect();
    if folders.is_empty() {
        return None;
    }
    if !login.is_empty() {
        folders.push(login);
    }
    Some(folders.join(":"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("baaz-project-{name}-{}", uuid::Uuid::new_v4().simple()));
        std::fs::create_dir_all(dir.join(".baaz")).unwrap();
        dir
    }

    #[test]
    fn project_toml_reads_every_key_and_test_is_check() {
        let config = parse(
            Some(
                "# comment\nsetup = \"npm ci && cp \\\"a\\\" b\"\nrun = 'npm run dev'\npreview_url = \"\"\"\nhttp://localhost:3000\"\"\"\n\
                 test = \"npm test\"\nteardown = \"dropdb x\"\nbase_branch = \"trunk\"\npath = [\"/opt/a\", \"\"]\nother = 1\n\
                 [env]\nDB_DATABASE = \"app_${BAAZ_WORKTREE_ID}\"\nNOT_A_STRING = 3\n",
            ),
            None,
        );
        assert_eq!(config.setup.as_deref(), Some("npm ci && cp \"a\" b"));
        assert_eq!(config.run.as_deref(), Some("npm run dev"));
        assert_eq!(config.preview_url.as_deref(), Some("http://localhost:3000"));
        assert_eq!(config.check.as_deref(), Some("npm test"), "`test` is check's old name");
        assert_eq!(config.teardown.as_deref(), Some("dropdb x"));
        assert_eq!(config.base_branch.as_deref(), Some("trunk"));
        assert_eq!(config.path, vec!["/opt/a".to_owned()]);
        assert_eq!(config.env, vec![("DB_DATABASE".to_owned(), "app_${BAAZ_WORKTREE_ID}".to_owned())]);
        assert_eq!(parse(Some("check = \"a\"\ntest = \"b\"\n"), None).check.as_deref(), Some("a"), "check wins over test");
    }

    #[test]
    fn blank_wrong_type_and_broken_files_declare_nothing() {
        assert_eq!(parse(Some("setup = \"\"\n"), None), ProjectConfig::default(), "an empty setup is none");
        assert_eq!(parse(Some("setup = \"unterminated\n"), None), ProjectConfig::default());
        assert_eq!(parse(Some("setup = 3\nrun = \"go\"\n"), None).run.as_deref(), Some("go"), "a wrong type skips that key only");
    }

    /// Plan 101 V4: a project's own screens, and one it got wrong is still
    /// named.
    #[test]
    fn a_projects_walk_is_read_screen_by_screen() {
        use crate::walks::Step;
        let walk = parse(
            Some("[[walk.screen]]\nname = \"Trip\"\npath = \"/trip\"\nwidths = [390]\nsteps = [{ click = \"Open menu\" }, { wait = \"Saved\" }]\n[[walk.screen]]\nname = \"Home\"\npath = 3\n"),
            None,
        )
        .walk;
        assert_eq!((walk[0].path.as_str(), walk[0].widths.as_slice()), ("/trip", &[390][..]));
        assert_eq!(walk[0].steps, [Step::Click("Open menu".into()), Step::Wait("Saved".into())]);
        assert!(walk[1].name == "Home" && walk[1].unfit().is_some(), "{walk:?}");
    }

    #[test]
    fn local_toml_overrides_key_by_key() {
        let config = parse(
            Some("setup = \"a\"\nrun = \"r\"\npath = [\"/x\"]\n[env]\nA = \"1\"\nB = \"2\"\n"),
            Some("setup = \"local\"\nlink = [\"media\"]\n[env]\nB = \"two\"\nC = \"3\"\n"),
        );
        assert_eq!((config.copy.len(), config.link.as_slice()), (0, ["media".to_owned()].as_slice()), "what this Mac's worktrees need");
        assert_eq!(config.setup.as_deref(), Some("local"));
        assert_eq!(config.run.as_deref(), Some("r"), "a key local.toml lacks is the project's");
        assert_eq!(config.path, vec!["/x".to_owned()]);
        let env: Vec<(&str, &str)> = config.env.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        assert_eq!(env, vec![("A", "1"), ("B", "two"), ("C", "3")]);
    }

    #[test]
    fn a_worktree_finds_its_projects_ignored_file() {
        let root = temp("root");
        std::fs::write(root.join(PROJECT_FILE), "check = \"from the root\"\nsetup = \"s\"\n").unwrap();
        std::fs::write(root.join(LOCAL_FILE), "setup = \"local\"\n").unwrap();
        let worktree = temp("wt");
        std::fs::remove_dir_all(worktree.join(".baaz")).unwrap();
        std::fs::create_dir_all(root.join(".git/worktrees/wt")).unwrap();
        std::fs::write(worktree.join(".git"), format!("gitdir: {}\n", root.join(".git/worktrees/wt").display())).unwrap();
        assert_eq!(project_root_of(&worktree), root);
        assert_eq!(project_root_of(&root), root, "a project folder is its own");
        let config = read_for(&worktree);
        assert_eq!(config.check.as_deref(), Some("from the root"));
        assert_eq!(config.setup.as_deref(), Some("local"));
        // A committed file in the worktree is the worktree's own.
        std::fs::create_dir_all(worktree.join(".baaz")).unwrap();
        std::fs::write(worktree.join(PROJECT_FILE), "check = \"committed\"\n").unwrap();
        assert_eq!(read_for(&worktree).check.as_deref(), Some("committed"));
        assert_eq!(read_for(&worktree).setup.as_deref(), Some("local"), "local.toml is read from the project folder");
        let _ = std::fs::remove_dir_all(root);
        let _ = std::fs::remove_dir_all(worktree);
    }

    #[test]
    fn env_values_expand_and_empty_or_baaz_ones_are_not_set() {
        let vars = vec![("BAAZ_WORKTREE_ID".to_owned(), "w0123456789".to_owned()), ("BAAZ_PORT".to_owned(), "4100".to_owned())];
        let declared = vec![
            ("DB".to_owned(), "app_${BAAZ_WORKTREE_ID}".to_owned()),
            ("URL".to_owned(), "http://127.0.0.1:$BAAZ_PORT/x".to_owned()),
            ("EMPTY".to_owned(), "${BAAZ_MISSING}".to_owned()),
            ("BAAZ_PORT".to_owned(), "1".to_owned()),
            ("PRICE".to_owned(), "$5 and $".to_owned()),
        ];
        let got = expand_env(&declared, &vars);
        assert_eq!(
            got,
            vec![
                ("DB".to_owned(), "app_w0123456789".to_owned()),
                ("URL".to_owned(), "http://127.0.0.1:4100/x".to_owned()),
                ("PRICE".to_owned(), " and $".to_owned()),
            ]
        );
    }

    #[test]
    fn declared_folders_go_in_front_of_path() {
        let dir = temp("bin");
        let declared = vec![dir.to_string_lossy().into_owned(), "/no/such/folder".to_owned()];
        assert_eq!(path_with(&declared, "/usr/bin"), Some(format!("{}:/usr/bin", dir.display())));
        assert_eq!(path_with(&["/no/such/folder".to_owned()], "/usr/bin"), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}

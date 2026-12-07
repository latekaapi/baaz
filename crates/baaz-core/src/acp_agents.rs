//! The configured ACP agents in the state database, in the person's order.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use provider::registry::ConfiguredAgentState;

use serde::{Deserialize, Serialize};

use crate::mcp_servers::{secret_store, SecretStore};

#[derive(Clone, PartialEq, Eq)]
pub struct Agent {
    id: String,
    pub name: String,
    pub program: String,
    pub args: Vec<String>,
    pub env: Vec<(String, String)>,
}

impl Agent {
    pub fn new(name: String, program: String, args: Vec<String>, env: Vec<(String, String)>) -> Self {
        Self { id: uuid::Uuid::new_v4().to_string(), name, program, args, env }
    }

    pub fn id(&self) -> &str {
        &self.id
    }

    fn same_command(&self, other: &Self) -> bool {
        self.program == other.program && self.args == other.args && self.env == other.env
    }

    /// Resolve at open as an executable may be installed or removed after editing.
    pub fn resolve(&self) -> Result<PathBuf, String> {
        let dirs: Vec<_> = std::env::split_paths(provider::env_path::login_path()).collect();
        provider::env_path::command_path(Path::new(&self.program), &dirs)
            .ok_or_else(|| format!("The command `{}` for {} could not be found.", self.program, self.name))
    }
}

type AgentState = Arc<Mutex<ConfiguredAgentState>>;

#[derive(Clone)]
pub struct Catalog {
    path: PathBuf,
    agents: Arc<RwLock<Vec<Agent>>>,
    states: Arc<Mutex<HashMap<String, (Agent, AgentState)>>>,
}

impl std::fmt::Debug for Catalog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Catalog").field("path", &self.path).finish_non_exhaustive()
    }
}

impl Catalog {
    pub(crate) fn new(path: PathBuf) -> Self {
        Self { path, agents: Default::default(), states: Default::default() }
    }

    #[cfg(feature = "test-support")]
    pub(crate) fn with_test_agent(path: PathBuf, agent: Agent) -> Self {
        Self { path, agents: Arc::new(RwLock::new(vec![agent])), states: Default::default() }
    }

    #[cfg(feature = "test-support")]
    pub fn for_test(state: &Path) -> Self {
        Self::new(crate::db::path_in(state))
    }

    /// Load after state preparation and before the first provider list is drawn.
    pub(crate) fn load(&self) -> Result<(), String> {
        if !self.path.exists() {
            return Ok(());
        }
        let agents = self.agents.clone();
        let secrets = secret_store();
        let path = self.path.clone();
        crate::db::read(self.path.clone(), move |db| {
            let rows = read(&db.conn)?;
            let saved = rows.iter().map(|row| row.agent(secrets)).collect::<Vec<_>>();
            if rows.iter().any(|row| matches!(row.env, SavedEnv::Legacy(_))) {
                // The plain values are overwritten where they lay, not only
                // unlinked, and the WAL that still holds them is emptied.
                db.conn.pragma_update(None, "secure_delete", "ON").map_err(|error| error.to_string())?;
                let migrated = persist(&mut db.conn, &rows, &saved, &saved, secrets);
                let _ = db.conn.pragma_update(None, "secure_delete", "OFF");
                migrated?;
                let _ = db.conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()));
                let configs = read_configs(&db.conn)?;
                scrub_backups(&path, &configs);
            }
            *agents.write().unwrap_or_else(|error| error.into_inner()) = saved;
            Ok::<_, String>(())
        }).unwrap_or_else(|| Err("Could not open the agent configuration database.".into()))
    }

    /// A memory snapshot for provider lists and lane selection.
    pub fn list(&self) -> Vec<Agent> {
        self.agents.read().unwrap_or_else(|error| error.into_inner()).clone()
    }

    pub fn select(&self, id: Option<&str>) -> Option<Agent> {
        let agents = self.agents.read().unwrap_or_else(|error| error.into_inner());
        match id {
            Some(id) => agents.iter().find(|agent| agent.id() == id),
            None => agents.first(),
        }.cloned()
    }

    pub(crate) fn state_for(&self, agent: &Agent) -> AgentState {
        let agents = self.agents.read().unwrap_or_else(|error| error.into_inner());
        if !agents.iter().any(|current| current.id == agent.id && current.same_command(agent)) {
            return AgentState::default();
        }
        let mut states = self.states.lock().unwrap_or_else(|error| error.into_inner());
        let entry = states.entry(agent.id.clone()).or_insert_with(|| (agent.clone(), AgentState::default()));
        if !entry.0.same_command(agent) {
            *entry = (agent.clone(), AgentState::default());
        }
        entry.1.clone()
    }

    /// Resolve an executable and retain the availability for its card.
    pub fn resolve(&self, agent: &Agent) -> Result<PathBuf, String> {
        let result = agent.resolve();
        self.state_for(agent).lock().unwrap_or_else(|error| error.into_inner()).command_missing = result.is_err();
        result
    }

    /// The agent used when a new session chooses the provider without a specific row.
    pub fn default_agent(&self) -> Option<(Agent, ConfiguredAgentState)> {
        let statuses = self.statuses();
        use provider::registry::ConfiguredAgentAuth;
        let index = statuses.iter().position(|(_, state)| !state.command_missing && state.auth == ConfiguredAgentAuth::Ready)
            .or_else(|| statuses.iter().position(|(_, state)| !state.command_missing && state.auth == ConfiguredAgentAuth::Unknown))
            .unwrap_or(0);
        statuses.into_iter().nth(index)
    }

    /// The current row state for each configured agent, in Settings order.
    pub fn statuses(&self) -> Vec<(Agent, ConfiguredAgentState)> {
        self.list().into_iter().map(|agent| {
            let state = self.state_for(&agent).lock().unwrap_or_else(|error| error.into_inner()).clone();
            (agent, state)
        }).collect()
    }

    #[cfg(feature = "probe")]
    pub(crate) fn seed_screen_fixture(&self, screen: &str) -> Result<(), String> {
        use provider::registry::ConfiguredAgentAuth;
        let first = Agent::new("Example Agent".into(), "example-agent".into(), vec!["--stdio".into()], Vec::new());
        let (version, auth) = match screen {
            "ready" | "multiple" => (Some("1.2.0".into()), ConfiguredAgentAuth::Ready),
            "signin" => (Some("1.2.0".into()), ConfiguredAgentAuth::SignInNeeded { command: first.program.clone() }),
            "unknown" => (None, ConfiguredAgentAuth::Unknown),
            _ => return Ok(()),
        };
        let mut agents = vec![first.clone()];
        if screen == "multiple" {
            agents.push(Agent::new("Review Agent".into(), "review-agent".into(), Vec::new(), Vec::new()));
        }
        // Edits read SQLite before applying changes, so the fixture
        // must start there too.
        self.edit(move |saved| *saved = agents).wait()
            .ok_or("Could not open the agent configuration database.")??;
        let state = self.state_for(&first);
        let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
        state.version = version;
        state.auth = auth;
        Ok(())
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.agents.read().unwrap_or_else(|error| error.into_inner()).is_empty()
    }

    /// Queue an edit against the latest saved list. Edits are validated and saved
    /// together, so a rejected edit leaves both the database and the UI unchanged.
    pub fn edit(
        &self, change: impl FnOnce(&mut Vec<Agent>) + Send + 'static,
    ) -> crate::db::Reply<Result<(), String>> {
        let agents = self.agents.clone();
        let states = self.states.clone();
        let secrets = secret_store();
        crate::db::queued_call(self.path.clone(), move |db| {
            let rows = read(&db.conn)?;
            let original = rows.iter().map(|row| row.agent(secrets)).collect::<Vec<_>>();
            let mut saved = original.clone();
            change(&mut saved);
            validate(&mut saved)?;
            refuse_unread_environment(&rows, &original, &saved, secrets)?;
            persist(&mut db.conn, &rows, &original, &saved, secrets)?;
            let mut agents = agents.write().unwrap_or_else(|error| error.into_inner());
            states.lock().unwrap_or_else(|error| error.into_inner())
                .retain(|id, (old, _)| saved.iter().any(|agent| &agent.id == id && agent.same_command(old)));
            *agents = saved;
            Ok(())
        })
    }
}

/// An agent whose saved values could not all be read back (a locked
/// Keychain reads as missing, and the read is remembered for the run) holds
/// empty strings in their place. Changing its environment would save those
/// empty strings under a new revision and delete the real values, so the
/// edit is refused until a read succeeds. Unchanged agents keep their
/// references as they are; removing the agent is not refused.
fn refuse_unread_environment(rows: &[SavedAgent], original: &[Agent], saved: &[Agent], secrets: &dyn SecretStore) -> Result<(), String> {
    for (row, old) in rows.iter().zip(original) {
        let Some(new) = saved.iter().find(|agent| agent.id == old.id) else { continue };
        if new.env != old.env && row.unread(secrets) {
            return Err(format!(
                "Baaz could not read {}'s saved environment values from the Keychain. Unlock the Keychain, then quit and reopen Baaz before changing them.",
                new.name,
            ));
        }
    }
    Ok(())
}

fn validate(agents: &mut [Agent]) -> Result<(), String> {
    let mut names = HashSet::new();
    let mut ids = HashSet::new();
    for agent in agents {
        agent.name = agent.name.trim().to_owned();
        if agent.name.is_empty() {
            return Err("Give the agent a name.".into());
        }
        if !names.insert(agent.name.to_lowercase()) {
            return Err(format!("An agent named {} already exists.", agent.name));
        }
        if !ids.insert(agent.id.clone()) {
            return Err("An agent can only appear once in the list.".into());
        }
        if agent.program.trim().is_empty() {
            return Err(format!("Give {} a command.", agent.name));
        }
        let mut keys = HashSet::new();
        for (name, value) in &agent.env {
            if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') || !keys.insert(name) {
                return Err(format!("{} has an invalid or repeated environment variable name.", agent.name));
            }
        }
    }
    Ok(())
}

#[derive(Serialize, Deserialize)]
struct SavedAgent {
    id: String,
    name: String,
    program: String,
    args: Vec<String>,
    env: SavedEnv,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(untagged)]
enum SavedEnv {
    References { names: Vec<String>, revision: String },
    Legacy(Vec<(String, String)>),
}

impl SavedAgent {
    fn with_env(agent: &Agent, env: SavedEnv) -> Self {
        Self { id: agent.id.clone(), name: agent.name.clone(), program: agent.program.clone(), args: agent.args.clone(), env }
    }

    fn agent(&self, secrets: &dyn SecretStore) -> Agent {
        let env = match &self.env {
            SavedEnv::Legacy(env) => env.clone(),
            SavedEnv::References { names, revision } => names.iter().map(|name| {
                let account = env_account(&self.id, revision, name);
                let value = secrets.get(&account).and_then(|value| serde_json::from_str(&value).ok()).unwrap_or_default();
                (name.clone(), value)
            }).collect(),
        };
        Agent { id: self.id.clone(), name: self.name.clone(), program: self.program.clone(), args: self.args.clone(), env }
    }

    /// Whether a referenced value could not be read back.
    fn unread(&self, secrets: &dyn SecretStore) -> bool {
        self.accounts().any(|account| secrets.get(&account).is_none())
    }

    fn accounts(&self) -> impl Iterator<Item = String> + '_ {
        let refs = match &self.env {
            SavedEnv::References { names, revision } => Some((names, revision)),
            SavedEnv::Legacy(_) => None,
        };
        refs.into_iter().flat_map(|(names, revision)| names.iter().map(|name| env_account(&self.id, revision, name)))
    }
}

fn env_account(agent: &str, revision: &str, name: &str) -> String {
    format!("acp/{agent}/{revision}/env/{name}")
}

/// Give changed values new accounts before publishing their references in
/// SQLite. Until the transaction commits, the previous row's values are
/// still usable. The DB writer serializes migration and catalog edits.
fn persist(
    conn: &mut crate::db::Connection,
    rows: &[SavedAgent],
    original: &[Agent],
    agents: &[Agent],
    secrets: &dyn SecretStore,
) -> Result<(), String> {
    let previous: HashMap<_, _> = original.iter().zip(rows).map(|(agent, row)| (agent.id(), (agent, row))).collect();
    let mut staged = Vec::new();
    let result = (|| {
        let mut updated = Vec::with_capacity(agents.len());
        for agent in agents {
            if let Some((old, row)) = previous.get(agent.id()) {
                if old.env == agent.env && matches!(row.env, SavedEnv::References { .. }) {
                    updated.push(SavedAgent::with_env(agent, row.env.clone()));
                    continue;
                }
            }
            let revision = uuid::Uuid::new_v4().to_string();
            let mut names = Vec::with_capacity(agent.env.len());
            for (name, value) in &agent.env {
                let account = env_account(agent.id(), &revision, name);
                // Encode line breaks and trailing newlines for the shared Keychain store.
                let encoded = serde_json::to_string(value).map_err(|error| error.to_string())?;
                let stored = secrets.set(&account, &encoded);
                staged.push(account);
                stored?;
                names.push(name.clone());
            }
            updated.push(SavedAgent::with_env(agent, SavedEnv::References { names, revision }));
        }
        write(conn, &updated).map_err(|error| error.to_string())?;
        Ok::<_, String>(updated)
    })();
    match result {
        Ok(updated) => {
            let retained: HashSet<_> = updated.iter().flat_map(SavedAgent::accounts).collect();
            for account in rows.iter().flat_map(SavedAgent::accounts).filter(|account| !retained.contains(account)) {
                let _ = secrets.delete(&account);
            }
            Ok(())
        }
        Err(error) => {
            for account in staged {
                let _ = secrets.delete(&account);
            }
            Err(error)
        }
    }
}

/// Each saved row's config as stored, by agent id.
fn read_configs(conn: &crate::db::Connection) -> Result<HashMap<String, String>, String> {
    let mut stmt = conn.prepare("SELECT id, config FROM acp_agent").map_err(|error| error.to_string())?;
    let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).map_err(|error| error.to_string())?;
    rows.collect::<Result<_, _>>().map_err(|error| error.to_string())
}

/// After the values moved to the Keychain: every database backup that
/// still holds them in plain text (the rolling one, refreshed as the
/// database opened just before the move, and each pre-migration copy)
/// gets the migrated row in place of its plain one, so a restore still
/// finds the values; a row for an agent no longer saved loses its values.
/// The file is vacuumed so no freed page keeps them, and keeps its
/// modification time, which decides which backup is newest.
fn scrub_backups(path: &std::path::Path, configs: &HashMap<String, String>) {
    for (modified, backup) in crate::db::integrity::backups(path) {
        if let Err(error) = scrub_backup(&backup, configs) {
            eprintln!("baaz: could not clear agent environment values from {}: {error}", backup.display());
        }
        if let Ok(file) = std::fs::File::options().write(true).open(&backup) {
            let _ = file.set_modified(modified);
        }
    }
}

fn scrub_backup(backup: &std::path::Path, configs: &HashMap<String, String>) -> Result<(), String> {
    let conn = rusqlite::Connection::open(backup).map_err(|error| error.to_string())?;
    let has_table = conn.query_row("SELECT count(*) FROM sqlite_master WHERE type = 'table' AND name = 'acp_agent'", [], |row| row.get::<_, i64>(0))
        .map_err(|error| error.to_string())? > 0;
    if !has_table {
        return Ok(());
    }
    let mut legacy = Vec::new();
    {
        let mut stmt = conn.prepare("SELECT id, config FROM acp_agent").map_err(|error| error.to_string())?;
        let rows = stmt.query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))).map_err(|error| error.to_string())?;
        for row in rows {
            let (id, config) = row.map_err(|error| error.to_string())?;
            let saved: Option<SavedAgent> = serde_json::from_str(&config).ok();
            if saved.as_ref().is_some_and(|saved| matches!(saved.env, SavedEnv::Legacy(_))) {
                let replacement = match configs.get(&id) {
                    Some(current) => current.clone(),
                    None => {
                        let saved = saved.expect("checked above");
                        serde_json::to_string(&SavedAgent { env: SavedEnv::Legacy(Vec::new()), ..saved }).map_err(|error| error.to_string())?
                    }
                };
                legacy.push((id, replacement));
            }
        }
    }
    if legacy.is_empty() {
        return Ok(());
    }
    for (id, config) in &legacy {
        conn.execute("UPDATE acp_agent SET config = ?1 WHERE id = ?2", rusqlite::params![config, id]).map_err(|error| error.to_string())?;
    }
    conn.execute_batch("VACUUM").map_err(|error| error.to_string())
}

fn read(conn: &crate::db::Connection) -> Result<Vec<SavedAgent>, String> {
    let mut stmt = conn.prepare("SELECT config FROM acp_agent ORDER BY position").map_err(|error| error.to_string())?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(|error| error.to_string())?;
    rows.map(|row| {
        let config = row.map_err(|error| error.to_string())?;
        serde_json::from_str(&config).map_err(|error| error.to_string())
    }).collect()
}

fn write(conn: &mut crate::db::Connection, agents: &[SavedAgent]) -> rusqlite::Result<()> {
    let tx = conn.transaction()?;
    crate::db::exec(&tx, "DELETE FROM acp_agent", [])?;
    for (position, agent) in agents.iter().enumerate() {
        let config = serde_json::to_string(agent).map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        crate::db::exec(&tx, "INSERT INTO acp_agent(id, position, config) VALUES (?1, ?2, ?3)", rusqlite::params![agent.id, position, config])?;
    }
    tx.commit()
}

#[cfg(test)]
mod tests {
    use super::*;

    struct State(PathBuf);

    impl State {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("baaz-acp-catalog-{}", uuid::Uuid::new_v4())))
        }

        fn reopen(&self) -> Catalog {
            let path = crate::db::path_in(&self.0);
            crate::db::close(path.clone());
            let catalog = Catalog::new(path);
            catalog.load().unwrap();
            catalog
        }
    }

    impl Drop for State {
        fn drop(&mut self) {
            crate::db::close(crate::db::path_in(&self.0));
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn agent(name: &str) -> Agent {
        Agent::new(name.into(), "/missing/test-agent".into(), vec!["two words".into()], vec![("LANG".into(), "en_US.UTF-8".into())])
    }

    #[cfg(feature = "probe")]
    #[test]
    fn a_seeded_acp_screen_agent_survives_a_noop_edit() {
        let state = State::new();
        let catalog = state.reopen();
        catalog.seed_screen_fixture(false, false).unwrap();
        let id = catalog.list().first().expect("the capture has an agent").id().to_owned();
        catalog.edit(|_| {}).wait().unwrap().unwrap();
        assert!(catalog.select(Some(&id)).is_some(), "an edit reloads the capture's persisted agent");
    }

    #[test]
    fn adding_an_acp_agent_survives_restart_with_args_and_environment() {
        let state = State::new();
        let catalog = state.reopen();
        let agent = agent("First");
        let expected = agent.clone();
        catalog.edit(move |agents| agents.push(agent)).wait().unwrap().unwrap();
        assert!(state.reopen().list() == [expected]);
        assert!(state.reopen().list()[0].resolve().unwrap_err().contains("/missing/test-agent"));
    }

    fn saved_config(state: &State) -> String {
        crate::db::read(crate::db::path_in(&state.0), |db| {
            db.conn.query_row("SELECT config FROM acp_agent", [], |row| row.get(0)).unwrap()
        }).unwrap()
    }

    #[test]
    fn acp_environment_values_are_saved_outside_the_database() {
        let state = State::new();
        let catalog = state.reopen();
        let expected = agent("First");
        let first = expected.clone();
        catalog.edit(move |agents| agents.push(first)).wait().unwrap().unwrap();
        let config = saved_config(&state);
        assert!(config.contains("LANG"));
        assert!(!config.contains("en_US.UTF-8"), "the database exposed an environment value");
        assert!(state.reopen().list() == [expected]);
    }

    #[test]
    fn acp_environment_values_migrate_on_first_load() {
        let state = State::new();
        let mut expected = agent("Legacy");
        expected.env.push(("MULTILINE".into(), "first line\nsecond line\n".into()));
        let config = serde_json::to_string(&SavedAgent::with_env(&expected, SavedEnv::Legacy(expected.env.clone()))).unwrap();
        let id = expected.id().to_owned();
        crate::db::call(crate::db::path_in(&state.0), move |db| {
            crate::db::exec(&db.conn, "INSERT INTO acp_agent(id, position, config) VALUES (?1, 0, ?2)",
                rusqlite::params![id, config]).unwrap()
        }).unwrap();
        assert!(state.reopen().list() == [expected.clone()]);
        let migrated = saved_config(&state);
        assert!(migrated.contains("LANG"));
        assert!(!migrated.contains("en_US.UTF-8"), "the legacy environment value survived load");
        assert!(!migrated.contains("second line"));
        assert!(state.reopen().list() == [expected]);
        assert_eq!(saved_config(&state), migrated, "a second load keeps the references");
    }

    #[test]
    fn an_unreadable_environment_value_is_not_overwritten_by_an_edit() {
        let state = State::new();
        let catalog = state.reopen();
        let first = agent("Locked");
        catalog.edit(move |agents| agents.push(first)).wait().unwrap().unwrap();
        let saved: SavedAgent = serde_json::from_str(&saved_config(&state)).unwrap();
        let account = saved.accounts().next().unwrap();
        let value = secret_store().get(&account).unwrap();
        // The Keychain cannot answer (locked): the value reads as missing.
        secret_store().delete(&account).unwrap();
        let catalog = state.reopen();
        assert_eq!(catalog.list()[0].env[0].1, "", "an unread value loads empty");
        let refused = catalog.edit(|agents| agents[0].env.push(("OTHER".into(), "x".into()))).wait().unwrap();
        assert!(refused.unwrap_err().contains("Keychain"), "an edit over an unread value was saved");
        let after: SavedAgent = serde_json::from_str(&saved_config(&state)).unwrap();
        assert_eq!(after.accounts().collect::<Vec<_>>(), std::slice::from_ref(&account), "the row moved off the unread reference");
        // Renaming leaves the environment alone and is still allowed.
        catalog.edit(|agents| agents[0].name = "Renamed".into()).wait().unwrap().unwrap();
        secret_store().set(&account, &value).unwrap();
        assert_eq!(state.reopen().list()[0].env[0].1, "en_US.UTF-8", "the original value survived");
    }

    #[test]
    fn migrating_environment_values_clears_them_from_the_database_files_and_backups() {
        let state = State::new();
        let mut expected = agent("Legacy");
        expected.env = vec![("TOKEN".into(), "plain-secret-value-4417".into())];
        let gone = Agent::new("Gone".into(), "/missing/gone".into(), Vec::new(), vec![("OLD".into(), "removed-secret-value-9021".into())]);
        let config = serde_json::to_string(&SavedAgent::with_env(&expected, SavedEnv::Legacy(expected.env.clone()))).unwrap();
        let gone_config = serde_json::to_string(&SavedAgent::with_env(&gone, SavedEnv::Legacy(gone.env.clone()))).unwrap();
        let id = expected.id().to_owned();
        let path = crate::db::path_in(&state.0);
        let pre = crate::db::integrity::pre_migration_backup(&path, 3);
        let bak = crate::db::integrity::rolling_backup(&path);
        crate::db::call(path.clone(), {
            let (pre, bak, gone_id) = (pre.clone(), bak.clone(), gone.id().to_owned());
            move |db| {
                crate::db::exec(&db.conn, "INSERT INTO acp_agent(id, position, config) VALUES (?1, 0, ?2)", rusqlite::params![id, config]).unwrap();
                crate::db::exec(&db.conn, "INSERT INTO acp_agent(id, position, config) VALUES (?1, 1, ?2)", rusqlite::params![gone_id, gone_config]).unwrap();
                for target in [&pre, &bak] {
                    let _ = std::fs::remove_file(target);
                    db.conn.execute("VACUUM INTO ?1", [target.to_str().unwrap()]).unwrap();
                }
                crate::db::exec(&db.conn, "DELETE FROM acp_agent WHERE id = ?1", rusqlite::params![gone_id]).unwrap();
            }
        }).unwrap();
        let bak_time = std::fs::metadata(&bak).unwrap().modified().unwrap();
        assert!(state.reopen().list() == [expected.clone()]);
        let holds = |file: &std::path::Path, needle: &str| std::fs::read(file).is_ok_and(|bytes| bytes.windows(needle.len()).any(|w| w == needle.as_bytes()));
        let wal = path.with_extension("db-wal");
        for file in [&path, &wal, &pre, &bak] {
            assert!(!holds(file, "plain-secret-value-4417"), "{} still holds a migrated value", file.display());
            assert!(!holds(file, "removed-secret-value-9021"), "{} still holds a removed agent's value", file.display());
        }
        let live = saved_config(&state);
        let in_backup: String = rusqlite::Connection::open(&bak).unwrap()
            .query_row("SELECT config FROM acp_agent WHERE id = ?1", [expected.id()], |row| row.get(0)).unwrap();
        assert_eq!(in_backup, live, "a restored backup names the same Keychain values");
        assert_eq!(std::fs::metadata(&bak).unwrap().modified().unwrap(), bak_time, "the backup kept its time");
    }

    #[test]
    fn renaming_an_acp_agent_survives_restart_with_the_same_id() {
        let state = State::new();
        let catalog = state.reopen();
        let agent = agent("First");
        let id = agent.id.clone();
        catalog.edit(move |agents| agents.push(agent)).wait().unwrap().unwrap();
        catalog.edit(|agents| agents[0].name = " Renamed ".into()).wait().unwrap().unwrap();
        let reopened = state.reopen().list();
        assert_eq!(reopened[0].name, "Renamed");
        assert_eq!(reopened[0].id(), id);
    }

    #[test]
    fn reordered_acp_agents_keep_their_order_after_restart() {
        let state = State::new();
        let catalog = state.reopen();
        let add = catalog.edit(|agents| agents.extend([agent("First"), agent("Second")]));
        let reorder = catalog.edit(|agents| agents.swap(0, 1));
        add.wait().unwrap().unwrap();
        reorder.wait().unwrap().unwrap();
        let names: Vec<_> = state.reopen().list().into_iter().map(|agent| agent.name).collect();
        assert_eq!(names, ["Second", "First"]);
    }

    #[test]
    fn default_agent_uses_a_ready_configuration_even_when_the_first_needs_sign_in() {
        use provider::registry::ConfiguredAgentAuth;

        let store = State::new();
        let catalog = store.reopen();
        let first = agent("First");
        let second = agent("Second");
        let id = second.id().to_owned();
        catalog.edit({
            let first = first.clone();
            let second = second.clone();
            move |agents| agents.extend([first, second])
        }).wait().unwrap().unwrap();
        catalog.state_for(&first).lock().unwrap().auth = ConfiguredAgentAuth::SignInNeeded { command: first.program.clone() };
        let state = catalog.state_for(&second);
        {
            let mut state = state.lock().unwrap();
            state.auth = ConfiguredAgentAuth::Ready;
            state.version = Some("1.2.0".into());
        }
        catalog.edit(move |agents| agents[1].name = "Renamed".into()).wait().unwrap().unwrap();
        let (agent, status) = catalog.default_agent().unwrap();
        assert_eq!(agent.id(), id);
        assert_eq!(agent.name, "Renamed");
        assert_eq!(status.version.as_deref(), Some("1.2.0"));
    }

    #[test]
    fn rejecting_blank_and_duplicate_acp_names_preserves_the_saved_list() {
        let state = State::new();
        let catalog = state.reopen();
        catalog.edit(|agents| agents.push(agent("First"))).wait().unwrap().unwrap();
        for name in [" ", " first "] {
            assert!(catalog.edit(move |agents| agents.push(agent(name))).wait().unwrap().is_err());
        }
        let reopened = state.reopen().list();
        assert_eq!(reopened.len(), 1);
        assert_eq!(reopened[0].name, "First");
    }
}

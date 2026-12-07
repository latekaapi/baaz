//! The configured ACP agents in the state database, in the person's order.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, RwLock};

use provider::registry::ConfiguredAgentState;

use serde::{Deserialize, Serialize};

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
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

    /// Load after state preparation and before the first provider list is drawn.
    pub(crate) fn load(&self) -> Result<(), String> {
        if !self.path.exists() {
            return Ok(());
        }
        let agents = self.agents.clone();
        crate::db::read(self.path.clone(), move |db| {
            let saved = read(&db.conn)?;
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
    pub(crate) fn seed_screen_fixture(&self, sign_in: bool, multiple: bool) {
        let first = Agent::new("Example Agent".into(), "example-agent".into(), vec!["--stdio".into()], Vec::new());
        let mut agents = vec![first.clone()];
        if multiple {
            agents.push(Agent::new("Review Agent".into(), "review-agent".into(), Vec::new(), Vec::new()));
        }
        *self.agents.write().unwrap_or_else(|error| error.into_inner()) = agents;
        let state = self.state_for(&first);
        let mut state = state.lock().unwrap_or_else(|error| error.into_inner());
        state.version = Some("1.2.0".into());
        state.auth = if sign_in {
            provider::registry::ConfiguredAgentAuth::SignInNeeded { command: first.program }
        } else {
            provider::registry::ConfiguredAgentAuth::Ready
        };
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
        crate::db::queued_call(self.path.clone(), move |db| {
            let mut saved = read(&db.conn)?;
            change(&mut saved);
            validate(&mut saved)?;
            write(&mut db.conn, &saved).map_err(|error| error.to_string())?;
            let mut agents = agents.write().unwrap_or_else(|error| error.into_inner());
            states.lock().unwrap_or_else(|error| error.into_inner())
                .retain(|id, (old, _)| saved.iter().any(|agent| &agent.id == id && agent.same_command(old)));
            *agents = saved;
            Ok(())
        })
    }
}

fn validate(agents: &mut [Agent]) -> Result<(), String> {
    let mut names = std::collections::HashSet::new();
    let mut ids = std::collections::HashSet::new();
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
        let mut keys = std::collections::HashSet::new();
        for (name, value) in &agent.env {
            if name.is_empty() || name.contains(['=', '\0']) || value.contains('\0') || !keys.insert(name) {
                return Err(format!("{} has an invalid or repeated environment variable name.", agent.name));
            }
        }
    }
    Ok(())
}

fn read(conn: &crate::db::Connection) -> Result<Vec<Agent>, String> {
    let mut stmt = conn.prepare("SELECT config FROM acp_agent ORDER BY position").map_err(|error| error.to_string())?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0)).map_err(|error| error.to_string())?;
    rows.map(|row| {
        let config = row.map_err(|error| error.to_string())?;
        serde_json::from_str(&config).map_err(|error| error.to_string())
    }).collect()
}

fn write(conn: &mut crate::db::Connection, agents: &[Agent]) -> rusqlite::Result<()> {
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

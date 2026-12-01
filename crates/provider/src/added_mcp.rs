//! The MCP servers a person added in Baaz, as one launch carries them
//! (docs/90 4.6, plan rule 32).
//!
//! Baaz owns the list (`<state>/mcp-servers.json`, the values in the
//! Keychain); each adapter hands it to its CLI the CLI's own way, per
//! launch, and writes nothing into the person's own config. Every value of
//! a server's environment or headers is treated as a secret: it reaches a
//! CLI only as an environment variable of the provider child that the
//! server entry names ([`AddedValue::var`], `BAAZ_MCP_<server>_<E|H><n>`),
//! or over the CLI's own pipe where it takes no such reference — never on
//! an argv and never in a file Baaz writes. Probed per CLI in
//! `docs/90-evidence/4.6/probe.md`: Claude Code expands `${VAR}` in a
//! `--mcp-config` file's `env` and `headers`; Codex forwards a named
//! variable (`env_vars`, `env_http_headers`); Muse takes literal values in
//! `session/start` and does not write them to its journal.

/// The prefix of every variable that carries an added server's value.
pub const VAR_PREFIX: &str = "BAAZ_MCP_";

/// The name Baaz's own bridge registers under: no added server may take it.
pub const RESERVED_NAME: &str = "baaz";

/// One added server, ready for a launch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddedServer {
    /// Its name, as the CLI lists it ([`valid_server_name`]).
    pub name: String,
    /// How it runs.
    pub transport: AddedTransport,
}

/// How an added server runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AddedTransport {
    /// A local command speaking MCP on stdio.
    Stdio {
        /// The program.
        command: String,
        /// Its arguments (never a secret: they ride every CLI's argv).
        args: Vec<String>,
        /// Its environment, each value a secret.
        env: Vec<AddedValue>,
    },
    /// A streamable-HTTP endpoint.
    Http {
        /// The endpoint.
        url: String,
        /// Request headers, each value a secret.
        headers: Vec<AddedValue>,
    },
}

/// One secret value: the name the server reads it by (an environment
/// variable or a header) and the child variable that carries it.
#[derive(Clone, PartialEq, Eq)]
pub struct AddedValue {
    /// The environment variable or header name the server wants.
    pub key: String,
    /// The provider child's variable holding the value
    /// (`BAAZ_MCP_<server index>_<E|H><value index>`).
    pub var: String,
    /// The value itself. Never printed: [`std::fmt::Debug`] hides it.
    pub value: String,
}

impl std::fmt::Debug for AddedValue {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AddedValue").field("key", &self.key).field("var", &self.var).field("value", &"<hidden>").finish()
    }
}

/// The servers one launch carries, in the order the person added them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AddedMcp {
    /// The servers.
    pub servers: Vec<AddedServer>,
}

impl AddedMcp {
    /// Whether there is nothing to pass.
    pub fn is_empty(&self) -> bool {
        self.servers.is_empty()
    }

    /// The variables the provider child gets: one per secret value, as
    /// `(var, value)`. A CLI that references them ([`AddedValue::var`])
    /// reads them from its own environment.
    pub fn child_env(&self) -> Vec<(String, String)> {
        self.values().map(|value| (value.var.clone(), value.value.clone())).collect()
    }

    /// Every secret value of every server.
    pub fn values(&self) -> impl Iterator<Item = &AddedValue> {
        self.servers.iter().flat_map(|server| match &server.transport {
            AddedTransport::Stdio { env, .. } => env.iter(),
            AddedTransport::Http { headers, .. } => headers.iter(),
        })
    }
}

/// Build the launch form of one server from its stored fields and its
/// values, `index` being its place in the list (the variables' names
/// follow it). `env` is `(name, value)` pairs for a stdio server, headers
/// for an HTTP one.
pub fn server(index: usize, name: &str, transport: StoredTransport<'_>, values: Vec<(String, String)>) -> AddedServer {
    let (tag, transport) = match transport {
        StoredTransport::Stdio { command, args } => ('E', AddedTransport::Stdio { command: command.to_owned(), args: args.to_vec(), env: Vec::new() }),
        StoredTransport::Http { url } => ('H', AddedTransport::Http { url: url.to_owned(), headers: Vec::new() }),
    };
    let values: Vec<AddedValue> = values
        .into_iter()
        .enumerate()
        .map(|(n, (key, value))| AddedValue { key, var: format!("{VAR_PREFIX}{index}_{tag}{n}"), value })
        .collect();
    let transport = match transport {
        AddedTransport::Stdio { command, args, .. } => AddedTransport::Stdio { command, args, env: values },
        AddedTransport::Http { url, .. } => AddedTransport::Http { url, headers: values },
    };
    AddedServer { name: name.to_owned(), transport }
}

/// A stored server's non-secret fields, borrowed for [`server`].
#[derive(Clone, Copy, Debug)]
pub enum StoredTransport<'a> {
    /// A command and its arguments.
    Stdio {
        /// The program.
        command: &'a str,
        /// Its arguments.
        args: &'a [String],
    },
    /// An endpoint.
    Http {
        /// The URL.
        url: &'a str,
    },
}

/// Whether `name` can name an added server on every CLI: 1–64 of
/// `A-Z a-z 0-9 _ -` (one segment of Codex's dotted config path), and not
/// Baaz's own `baaz`.
pub fn valid_server_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.eq_ignore_ascii_case(RESERVED_NAME)
        && name.chars().all(|char| char.is_ascii_alphanumeric() || char == '_' || char == '-')
}

/// Whether `key` can name an environment variable (a shell identifier:
/// Codex's server gets it through `export`).
pub fn valid_env_key(key: &str) -> bool {
    let mut chars = key.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|char| char.is_ascii_alphanumeric() || char == '_')
}

/// Whether `name` can name an HTTP header (an RFC 9110 token).
pub fn valid_header_name(name: &str) -> bool {
    !name.is_empty() && name.chars().all(|char| char.is_ascii_alphanumeric() || "!#$%&'*+-.^_`|~".contains(char))
}

/// Whether `value` can be a value (no line break or NUL: a header could not
/// carry one, and an environment variable's would be cut).
pub fn valid_value(value: &str) -> bool {
    !value.contains(['\n', '\r', '\0'])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_value_gets_its_own_variable_and_debug_hides_it() {
        let args = vec!["-y".to_owned(), "pkg".to_owned()];
        let stdio = server(0, "docs", StoredTransport::Stdio { command: "npx", args: &args }, vec![("TOKEN".into(), "s3cret".into()), ("USER".into(), "me".into())]);
        let http = server(1, "web", StoredTransport::Http { url: "https://example.test/mcp" }, vec![("Authorization".into(), "Bearer t0k".into())]);
        let added = AddedMcp { servers: vec![stdio, http] };
        assert_eq!(
            added.child_env(),
            [("BAAZ_MCP_0_E0".to_owned(), "s3cret".to_owned()), ("BAAZ_MCP_0_E1".into(), "me".into()), ("BAAZ_MCP_1_H0".into(), "Bearer t0k".into())]
        );
        let printed = format!("{added:?}");
        assert!(!printed.contains("s3cret") && !printed.contains("t0k"), "{printed}");
    }

    #[test]
    fn names_keys_and_values_are_checked() {
        assert!(valid_server_name("data-for_seo2"));
        assert!(!valid_server_name("baaz") && !valid_server_name("Baaz") && !valid_server_name("a.b") && !valid_server_name(""));
        assert!(valid_env_key("API_KEY") && valid_env_key("_x") && !valid_env_key("1A") && !valid_env_key("A-B"));
        assert!(valid_header_name("X-Api-Key") && !valid_header_name("X Api"));
        assert!(valid_value("a b \"c\"") && !valid_value("a\nb"));
    }
}

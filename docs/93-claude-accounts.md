# Several Claude accounts in one Baaz

Status: **proposal**, 10 Dec 2026. Nothing is built. Written while another session refactors the code, so the
file and line references below are from main at 3cb0e1b9 and may move.

## 1. The ask

The owner has more than one Claude subscription. They want to use all of them from Baaz, give the second and
third their own names, and always know which one a session is running on.

**Answer:** an extra subscription is a named **account of the Claude Code provider**, not a new provider. The
composer offers `Claude Code · Work` and `Claude Code · Personal`, each session is bound to one, and each
account has its own sign-in and its own usage meter. Under the hood each account is the same `claude` binary
run with its own `CLAUDE_CONFIG_DIR`. The same shape later covers Codex through `CODEX_HOME`.

## 2. What was checked

| Fact | How | Result |
| --- | --- | --- |
| Claude Code keeps everything for a login under one config folder | community tools, Claude Code 2.1.276 strings | `CLAUDE_CONFIG_DIR` picks it; the CLI insists on an absolute path and warns if it changes after start |
| On macOS the token is in the Keychain, not the folder | Baaz's own [home.rs:1-7](../crates/provider-claude-code/src/home.rs), third-party sources | the shared item is `Claude Code-credentials`; a non-default folder gets a suffixed item |
| Baaz can choose between the shared item and a per-folder one | live, 10 Dec, 2.1.276: `claude auth status --json` with a fresh folder | `CLAUDE_SECURESTORAGE_CONFIG_DIR=""` → signed in (shared item, Max). Set to the folder, or unset → signed out (looks for a per-folder item that does not exist yet) |
| A login made in a second folder lands in its own item and leaves the first alone | **not checked** | needs the owner to sign in once (§8, step 0) |

## 3. How Baaz runs Claude today

- Every Baaz-owned Claude child runs with `CLAUDE_CONFIG_DIR=<state>/claude-home` and an **empty**
  `CLAUDE_SECURESTORAGE_CONFIG_DIR`, so all of them share the owner's one Keychain login
  ([home.rs:363-372](../crates/provider-claude-code/src/home.rs)). The home links the owner's `CLAUDE.md`,
  `agents/`, `commands/` and skills, copies `settings.json` each spawn, and keeps `projects/` and `sessions/`
  private.
- Imported sessions respawn in the home they came from (`IMPORT_HOMES`, home.rs:375-398).
- The sign-in check runs `claude auth status --json` against the owner's **default** home
  ([provider_status.rs:1148-1175](../crates/baaz-core/src/provider_status.rs)); sign-in types
  `claude auth login` into a terminal and deliberately strips the config folder
  ([settings_providers.rs:390-400](../crates/baaz/src/settings_providers.rs)).
- Usage comes from the running child: `get_usage` after `initialize` and every `rate_limit_event`
  ([lib.rs:490-501](../crates/provider-claude-code/src/lib.rs), account.rs). The account menu has one row per
  provider ([account_usage.rs:61](../crates/baaz/src/account_usage.rs)).
- Providers are static registrations keyed by a `&'static str`. Nothing supports two instances of one provider.
  `SessionSpawn` has no account field.
- **The precedent to copy is ACP agents.** They are stored rows (`acp_agent` table, env values in the Keychain),
  the composer swaps the one ACP row for one row per agent (`acp:<id>`,
  [composer.rs:672-723](../crates/baaz/src/session/composer.rs)), and `session.acp_agent_id` records which
  one a session uses (schema migration 14).
- Twice deferred: [23-providers-connect.md:95](history/23-providers-connect.md),
  [65-provider-onboarding.md:153](history/65-provider-onboarding.md).

Adding an ACP agent with `CLAUDE_CONFIG_DIR` in its env works today as a stopgap, but it runs on the generic ACP
lane and loses the stream-json lane, plan mode, host approvals, the usage meter and the sign-in check.

## 4. Design

### 4.1 Concept

One new concept: **Claude account**. Fields: id (uuid), name (the owner's word: "Work"), colour (a token, not
a hex), folder, created. The owner's existing login is the **default account**: it keeps today's
`<state>/claude-home` and the shared Keychain item, so nothing changes for anyone with one account, and no
migration touches existing sessions.

### 4.2 Folder and Keychain

Each added account gets `<state>/claude-accounts/<id>/`, prepared exactly like `claude-home` (same links, same
`settings.json` copy, own `plugins/`, own `projects/` and `sessions/`).

Children for an added account run with `CLAUDE_CONFIG_DIR=<folder>` and `CLAUDE_SECURESTORAGE_CONFIG_DIR` set to
the same folder, so the token lives in that folder's own Keychain item. The default account keeps the empty
value. Each folder also holds its own `.claude.json`, so the token and the subscription identity stay paired
(a swapped token with a stale identity is reported to fall back to API billing).

### 4.3 Adding and signing in

Settings › Providers › Claude Code › **Add account**:

1. Baaz makes the folder and opens a terminal with `claude auth login` typed, the two variables set, not run.
   This is today's sign-in flow with the folder kept instead of stripped.
2. When the terminal ends, Baaz runs `claude auth status --json` in that folder and reads email and plan.
3. The name field suggests one from the email (`work@…` → "Work"). The owner can rename it and pick a colour.

The Claude Code card lists the accounts: name, dot, email, plan, signed-in state, and Sign in again, Rename,
Make default, Remove. Remove signs out in that folder, deletes the folder, and asks first if sessions use it
(they stay readable but cannot continue).

### 4.4 Choosing an account

- **Composer:** the Claude Code row becomes one row per signed-in account (`claude-code:<accountId>`), the
  same swap ACP does. With one account the row stays plain "Claude Code"; the account word appears only when
  there are two or more.
- **Per project default:** a project can pin an account; a new session takes the project pin, else the global
  default.
- **Fixed per session:** a session keeps its account like it keeps its provider. Its transcript lives in that
  account's `projects/`, and `--resume` only finds it there. Moving to another account mid-session is the
  existing "Continue in…" hand-off.
- **Seen everywhere it matters:** the account dot and name on the session header, the sidebar row (dot only),
  and the composer provider chip. Rule 14 holds: the name sits on the Claude Code row or badge only.

### 4.5 Usage

The account menu shows one Claude row per account (5-hour and 7-day windows, reset time, plan). Values for an
account come from its last running child, as today, stamped "as of". An account with no session yet shows its
plan and "no usage read yet".

### 4.6 Not in scope

- **Automatic switching when a limit runs out.** At most a manual offer on the limit card: "Limit reached ·
  Continue on Personal?", which is the hand-off. See §5.
- **A relay or proxy holding several tokens.** Never.
- **Sharing one `projects/` across accounts** so a session can resume under another account with full context.
  Possible (AgentsRoom says it carries context over), but it needs a probe of `--resume` across folders and
  it blurs §4.4. Later, if the hand-off proves too lossy.
- **Codex accounts.** Same design with `CODEX_HOME` once this one is proven.

## 5. Terms of use

The consumer terms (effective 8 Oct 2025) forbid bypassing Anthropic's "systems or protective measures" and make
the account holder responsible for everything under the account. Nothing found says whether one person may hold
several Pro or Max plans.

- A work Team or Enterprise account plus a personal one: clear case.
- Several personal Max plans used to get more usage: grey, and riskier with automatic rotation.
- One server relaying many tokens: reportedly hit by bans in April 2026.

Baaz runs the official binary once per folder, switches only when the owner picks, and says in the Add account
sheet that whether several plans fit is up to Anthropic's terms for the account type.

## 6. Competitors

| Product | Multiple Claude accounts | How |
| --- | --- | --- |
| AgentsRoom | yes, the fullest | named accounts with colour dots; bound per agent, project or folder (agent override wins); usage per account; optional quota rules that move work between accounts; `CLAUDE_CONFIG_DIR` per account, Keychain item per folder; sign-in in an embedded terminal |
| T3 Code | yes | a separate `CLAUDE_CONFIG_DIR` or `CODEX_HOME` per provider instance ([E-competitors.md:35](81-audit/E-competitors.md)) |
| Orca | yes | usage per provider and switching accounts without logging out ([E-competitors.md:335](81-audit/E-competitors.md)) |
| Conductor | no | one OAuth account for every workspace; a request for per-workspace binding was closed in April 2026 |
| CLI tools (claude-swap, ccswap, ccsw, claude-switch, mcc, Cloak, ditto) | yes | a folder per profile through aliases or wrappers; claude-swap also auto-switches at 90% |
| Claude Code itself | no | profile requests open (anthropics/claude-code#20131) |

## 7. Holders and rules

- `session.account_id` (nullable = default account) is a new holder keyed by session id. List every reader and
  enumerator in the commit (rule 10): spawn config, resume, import, delete, hand-off, sidebar row, search.
- Accounts are owned by an accounts store in baaz-core next to `acp_agents.rs`, not by `Harness` or
  `SessionView` (rule 9).
- Every new control gets a role and label (rule 15). Colours come from tokens (rule 16).
- Tests use fixture folders and the scripted adapter, never a real `claude` (rule 4).

## 8. Plan

0. **Owner-run check (before any code).** Sign in a second account in a scratch folder with both variables set,
   then confirm with `security dump-keychain` that a second `Claude Code-credentials-…` item exists and that the
   default login still works in a fresh terminal. Repeat after a token refresh (run a turn in each).
1. Accounts store and schema: table, `session.account_id`, default account implicit.
2. Spawn: `SessionSpawn` carries the account folder; the Claude factory prepares and pins it; `prepare_home`
   works for any folder.
3. Sign-in and status: Add account sheet, sign-in terminal that keeps the folder, `auth status` per account,
   sign out, remove.
4. Composer rows, project pin, session header and sidebar marks.
5. Usage rows per account.
6. Probe entries (offline, scripted statuses): `settings-claude-accounts`, `settings-claude-account-add`,
   `composer-menu-accounts`, `account-usage-accounts`, `session-account-mark`. Add to
   `fixtures/uiprobe-entries.txt` and the CLAUDE.md groups.
7. Live check with two real accounts: one turn each, usage rows differ, both still signed in the next day.

Open questions for the owner: default name source (email local part, or ask), whether the sidebar shows the
dot for single-account owners (proposed: no), and whether a project pin should be offered when a project is
created.

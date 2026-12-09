-- baaz.db as a pre-91 build wrote it (user_version 13): the schema only, no rows.
-- Read by baaz-core's restore tests (A-069). Taken from sqlite3 .schema of a 4 Dec 2026 state.
CREATE TABLE meta(key TEXT PRIMARY KEY, value TEXT);
CREATE TABLE provider(
    key TEXT PRIMARY KEY,
    label TEXT NOT NULL
);
CREATE TABLE account(
    id TEXT PRIMARY KEY,
    provider_key TEXT NOT NULL REFERENCES provider(key),
    lane TEXT,
    label TEXT,
    plan TEXT,
    observed_at INTEGER
);
CREATE TABLE worktree(
    id TEXT PRIMARY KEY,
    project_id TEXT,
    path TEXT NOT NULL UNIQUE,
    branch TEXT,
    created_by_session TEXT
, project_root TEXT, base TEXT, port INTEGER, created_at INTEGER, setup_at INTEGER, archived_at INTEGER, preserved_ref TEXT, preserved_head TEXT);
CREATE TABLE session(
    provider_key TEXT NOT NULL,
    provider_session_id TEXT NOT NULL,
    id TEXT NOT NULL UNIQUE,
    project_id TEXT,
    worktree_id TEXT REFERENCES worktree(id),
    workspace_path TEXT,
    origin TEXT NOT NULL DEFAULT 'baaz',
    name TEXT,
    handoff_title TEXT,
    generated_title TEXT,
    provider_title TEXT,
    first_prompt TEXT,
    derived_title TEXT,
    title_attempted INTEGER NOT NULL DEFAULT 0,
    pinned INTEGER NOT NULL DEFAULT 0,
    archived INTEGER NOT NULL DEFAULT 0,
    hidden INTEGER NOT NULL DEFAULT 0,
    side_session INTEGER NOT NULL DEFAULT 0,
    browser_chat INTEGER NOT NULL DEFAULT 0,
    unread INTEGER NOT NULL DEFAULT 0,
    handoff_to TEXT,
    handoff_from TEXT,
    handoff_from_provider TEXT,
    last_summary TEXT,
    last_ask TEXT,
    last_error TEXT,
    right_state TEXT,
    transcript_locator TEXT,
    has_meta INTEGER NOT NULL DEFAULT 0,
    has_record INTEGER NOT NULL DEFAULT 0,
    created_at INTEGER,
    updated_at INTEGER,
    turns INTEGER NOT NULL DEFAULT 0, listing TEXT, listing_order INTEGER, index_facts TEXT, created_by TEXT, draft TEXT, mode TEXT, effort TEXT,
    PRIMARY KEY(provider_key, provider_session_id)
);
CREATE INDEX session_by_bare_id ON session(provider_session_id);
CREATE TABLE turn(
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    turn_id TEXT NOT NULL,
    role TEXT NOT NULL DEFAULT 'assistant',
    view_cursor TEXT,
    finished_at INTEGER,
    model TEXT,
    account_id TEXT REFERENCES account(id),
    duration_ms INTEGER,
    tokens_in INTEGER,
    tokens_out INTEGER,
    reasoning INTEGER,
    cache_read INTEGER,
    cache_write INTEGER,
    cached_tokens INTEGER,
    cost_usd REAL,
    cost_source TEXT NOT NULL DEFAULT 'unknown',
    provider TEXT NOT NULL DEFAULT '',
    input_text TEXT,
    display_text TEXT, billing TEXT,
    PRIMARY KEY(session_id, turn_id)
);
CREATE TABLE attachment(
    id TEXT PRIMARY KEY,
    session_id TEXT NOT NULL REFERENCES session(id) ON DELETE CASCADE,
    turn_id TEXT,
    ordinal INTEGER NOT NULL,
    position INTEGER NOT NULL,
    sent_text TEXT NOT NULL,
    kind TEXT NOT NULL,
    file_rel_path TEXT,
    body TEXT NOT NULL
);
CREATE INDEX attachment_by_session ON attachment(session_id, ordinal, position);
CREATE TABLE prompt_history(
    workspace_path TEXT NOT NULL,
    ordinal INTEGER NOT NULL,
    text TEXT NOT NULL,
    PRIMARY KEY(workspace_path, ordinal)
);
CREATE TABLE import_job(
    id TEXT PRIMARY KEY,
    started_at INTEGER NOT NULL,
    source TEXT NOT NULL DEFAULT 'homes'
);
CREATE TABLE import_item(
    job_id TEXT NOT NULL REFERENCES import_job(id) ON DELETE CASCADE,
    ordinal INTEGER NOT NULL,
    provider_key TEXT NOT NULL,
    provider_session_id TEXT NOT NULL,
    PRIMARY KEY(job_id, ordinal)
);
CREATE TABLE migration_journal(
    key TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    at INTEGER NOT NULL,
    outcome TEXT
);
CREATE UNIQUE INDEX worktree_by_port ON worktree(port);
CREATE INDEX turn_finished ON turn(finished_at);
CREATE INDEX turn_provider_finished ON turn(provider, finished_at);
CREATE TABLE task(
    id TEXT PRIMARY KEY,
    lead_session TEXT NOT NULL,
    worker_session TEXT,
    status TEXT NOT NULL,
    generation INTEGER NOT NULL DEFAULT 0,
    record TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE INDEX task_lead ON task(lead_session);
CREATE INDEX task_worker ON task(worker_session);
CREATE TABLE task_outbox(
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    task_id TEXT NOT NULL REFERENCES task(id) ON DELETE CASCADE,
    effect TEXT NOT NULL,
    created_at INTEGER NOT NULL,
    done_at INTEGER
);
CREATE INDEX task_outbox_pending ON task_outbox(done_at) WHERE done_at IS NULL;
CREATE TABLE goal(
    session TEXT PRIMARY KEY,
    state TEXT NOT NULL,
    record TEXT NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE TABLE usage_daily(
    day TEXT NOT NULL,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    project TEXT NOT NULL,
    turns INTEGER NOT NULL,
    tokens_in INTEGER NOT NULL,
    tokens_out INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cost_usd REAL NOT NULL, estimate_usd REAL NOT NULL DEFAULT 0,
    PRIMARY KEY(day, provider, model, project)
);
CREATE TABLE branch(
    session TEXT PRIMARY KEY,
    source TEXT NOT NULL,
    message TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX branch_source ON branch(source);
CREATE TABLE opened(
    session TEXT PRIMARY KEY,
    opener TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
PRAGMA user_version = 13;

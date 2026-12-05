CREATE TABLE session(
    provider TEXT NOT NULL,
    session_id TEXT NOT NULL,
    source TEXT NOT NULL,
    turns INTEGER NOT NULL,
    PRIMARY KEY(provider, session_id)) WITHOUT ROWID;

CREATE TABLE turn(
    provider TEXT NOT NULL,
    session_id TEXT NOT NULL,
    seq INTEGER NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(provider, session_id, seq)) WITHOUT ROWID;

CREATE TABLE stopped(
    provider TEXT NOT NULL,
    session_id TEXT NOT NULL,
    turn_id TEXT NOT NULL,
    body TEXT NOT NULL,
    PRIMARY KEY(provider, session_id, turn_id)) WITHOUT ROWID;

CREATE VIRTUAL TABLE sessions_fts USING fts5(
    session_id UNINDEXED, label, title, first_prompt, body, project, workspace UNINDEXED,
    tokenize='porter unicode61'
);

CREATE VIRTUAL TABLE sessions_tri USING fts5(session_id UNINDEXED, words, tokenize='trigram');

CREATE VIRTUAL TABLE files_fts USING fts5(path, session_id UNINDEXED, kind, project, workspace UNINDEXED);

CREATE TABLE files_seen(
    path TEXT NOT NULL,
    session_id TEXT NOT NULL,
    PRIMARY KEY(path, session_id)
) WITHOUT ROWID;

CREATE TABLE sessions_state(
    session_id TEXT PRIMARY KEY,
    fts_rowid INTEGER NOT NULL,
    fingerprint INTEGER NOT NULL
) WITHOUT ROWID;

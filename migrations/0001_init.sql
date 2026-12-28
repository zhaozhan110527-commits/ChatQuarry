-- ChatQuarry Schema v1 (FRAMEWORK_V2 §4)
-- Executed inside an immediate SQLite transaction with foreign_keys=ON and secure_delete=ON.

CREATE TABLE vault_meta (
    key TEXT PRIMARY KEY NOT NULL,
    value TEXT NOT NULL
);

CREATE TABLE schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at INTEGER NOT NULL,
    checksum TEXT NOT NULL
);

CREATE TABLE account_scopes (
    id TEXT PRIMARY KEY NOT NULL,
    platform TEXT NOT NULL,
    display_name TEXT NOT NULL,
    account_tag BLOB,
    created_at INTEGER NOT NULL,
    updated_at INTEGER NOT NULL
);
CREATE UNIQUE INDEX scope_identity
    ON account_scopes(platform, account_tag)
    WHERE account_tag IS NOT NULL;

CREATE TABLE import_runs (
    id TEXT PRIMARY KEY NOT NULL,
    scope TEXT NOT NULL REFERENCES account_scopes,
    source_kind TEXT NOT NULL,
    adapter_version TEXT NOT NULL,
    file_tag BLOB,
    options_tag BLOB,
    status TEXT NOT NULL CHECK(status IN (
        'queued', 'running', 'committed', 'partial',
        'failed', 'cancelled', 'interrupted', 'undone'
    )),
    checkpoint INTEGER NOT NULL DEFAULT 0,
    started_at INTEGER NOT NULL,
    completed_at INTEGER
);

CREATE TABLE conversations (
    id TEXT PRIMARY KEY NOT NULL,
    scope TEXT NOT NULL REFERENCES account_scopes,
    kind TEXT NOT NULL CHECK(kind IN ('thread', 'activity_stream', 'fragment', 'document')),
    native_id TEXT,
    title TEXT NOT NULL,
    source_url TEXT,
    created_at INTEGER,
    updated_at INTEGER,
    time_precision TEXT NOT NULL CHECK(time_precision IN ('ms', 's', 'day', 'unknown')),
    source_date TEXT,
    first_seen_at INTEGER NOT NULL,
    last_seen_at INTEGER NOT NULL,
    completeness TEXT NOT NULL CHECK(completeness IN ('full', 'partial', 'unknown')),
    active_node TEXT,
    FOREIGN KEY(id, active_node) REFERENCES messages(conv, id) DEFERRABLE INITIALLY DEFERRED
);
CREATE UNIQUE INDEX native_conv
    ON conversations(scope, native_id)
    WHERE native_id IS NOT NULL;

CREATE TABLE conversation_user_state (
    conv TEXT PRIMARY KEY NOT NULL REFERENCES conversations ON DELETE CASCADE,
    favorite INTEGER NOT NULL DEFAULT 0 CHECK(favorite IN (0, 1)),
    archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0, 1)),
    local_title TEXT,
    deleted_at INTEGER,
    changed_at INTEGER NOT NULL
);

CREATE TABLE messages (
    id TEXT PRIMARY KEY NOT NULL,
    conv TEXT NOT NULL REFERENCES conversations ON DELETE CASCADE,
    native_id TEXT,
    parent_id TEXT,
    position INTEGER NOT NULL,
    role TEXT NOT NULL,
    structural INTEGER NOT NULL DEFAULT 0 CHECK(structural IN (0, 1)),
    active INTEGER CHECK(active IS NULL OR active IN (0, 1)),
    model TEXT,
    created_at INTEGER,
    time_precision TEXT NOT NULL CHECK(time_precision IN ('ms', 's', 'day', 'unknown')),
    source_date TEXT,
    first_seen_at INTEGER NOT NULL,
    UNIQUE(conv, id),
    CHECK(parent_id IS NULL OR id <> parent_id),
    FOREIGN KEY(conv, parent_id) REFERENCES messages(conv, id) DEFERRABLE INITIALLY DEFERRED
);
CREATE UNIQUE INDEX native_msg
    ON messages(conv, native_id)
    WHERE native_id IS NOT NULL;
CREATE INDEX tree_order
    ON messages(conv, parent_id, position, id);

CREATE TABLE message_revisions (
    id TEXT PRIMARY KEY NOT NULL,
    msg TEXT NOT NULL REFERENCES messages ON DELETE CASCADE,
    seq INTEGER NOT NULL CHECK(seq >= 1),
    content_hash BLOB NOT NULL,
    observed_at INTEGER NOT NULL,
    source_updated_at INTEGER,
    time_precision TEXT NOT NULL CHECK(time_precision IN ('ms', 's', 'day', 'unknown')),
    state TEXT NOT NULL CHECK(state IN ('current', 'history', 'conflict')),
    status TEXT NOT NULL,
    UNIQUE(msg, seq)
);
CREATE UNIQUE INDEX one_current
    ON message_revisions(msg)
    WHERE state = 'current';

CREATE TABLE content_blocks (
    rev TEXT NOT NULL REFERENCES message_revisions ON DELETE CASCADE,
    ord INTEGER NOT NULL CHECK(ord >= 0),
    kind TEXT NOT NULL,
    body TEXT,
    language TEXT,
    mime_type TEXT,
    source_type TEXT,
    visibility TEXT NOT NULL CHECK(visibility IN ('normal', 'collapsed', 'restricted')),
    searchable INTEGER NOT NULL CHECK(searchable IN (0, 1)),
    availability TEXT NOT NULL CHECK(availability IN ('full', 'partial', 'missing', 'reference')),
    schema_version INTEGER NOT NULL DEFAULT 1,
    metadata_json TEXT NOT NULL DEFAULT '{}' CHECK(json_valid(metadata_json)),
    PRIMARY KEY(rev, ord)
);

CREATE TABLE source_refs (
    id TEXT PRIMARY KEY NOT NULL,
    conv TEXT NOT NULL REFERENCES conversations ON DELETE CASCADE,
    msg TEXT,
    namespace TEXT NOT NULL,
    source_id TEXT NOT NULL,
    identity_quality TEXT NOT NULL CHECK(identity_quality IN ('native', 'derived', 'unknown')),
    FOREIGN KEY(conv, msg) REFERENCES messages(conv, id) ON DELETE CASCADE
);
CREATE UNIQUE INDEX ref_per_conv
    ON source_refs(conv, namespace, source_id)
    WHERE msg IS NULL;
CREATE UNIQUE INDEX ref_per_msg
    ON source_refs(conv, namespace, source_id)
    WHERE msg IS NOT NULL;
CREATE INDEX ref_lookup
    ON source_refs(namespace, source_id);

CREATE TABLE source_provenance (
    id INTEGER PRIMARY KEY,
    run TEXT NOT NULL REFERENCES import_runs,
    conv TEXT NOT NULL REFERENCES conversations ON DELETE CASCADE,
    msg TEXT,
    rev TEXT REFERENCES message_revisions ON DELETE CASCADE,
    observed_at INTEGER NOT NULL,
    completeness TEXT NOT NULL CHECK(completeness IN ('full', 'partial', 'unknown')),
    time_quality TEXT NOT NULL CHECK(time_quality IN ('exact', 'approximate', 'unknown')),
    warning_code TEXT,
    FOREIGN KEY(conv, msg) REFERENCES messages(conv, id) ON DELETE CASCADE
);

CREATE TABLE import_items (
    run TEXT NOT NULL REFERENCES import_runs,
    ordinal INTEGER NOT NULL,
    conv TEXT REFERENCES conversations ON DELETE SET NULL,
    msg TEXT REFERENCES messages ON DELETE SET NULL,
    rev TEXT REFERENCES message_revisions ON DELETE SET NULL,
    action TEXT NOT NULL,
    error_code TEXT,
    PRIMARY KEY(run, ordinal)
);

CREATE TABLE deletion_markers (
    scope TEXT NOT NULL REFERENCES account_scopes ON DELETE CASCADE,
    tag BLOB NOT NULL,
    key_version INTEGER NOT NULL,
    created_at INTEGER NOT NULL,
    PRIMARY KEY(scope, tag)
);

CREATE TABLE index_metadata (
    id INTEGER PRIMARY KEY CHECK(id = 1),
    index_version INTEGER NOT NULL,
    tokenizer_version TEXT NOT NULL,
    normalization_version TEXT NOT NULL,
    last_indexed_at INTEGER,
    status TEXT NOT NULL
);

CREATE TABLE search_docs (
    rowid INTEGER PRIMARY KEY AUTOINCREMENT,
    conv TEXT NOT NULL REFERENCES conversations ON DELETE CASCADE,
    rev TEXT UNIQUE REFERENCES message_revisions ON DELETE CASCADE
);
CREATE UNIQUE INDEX title_doc
    ON search_docs(conv)
    WHERE rev IS NULL;

CREATE VIRTUAL TABLE search_fts USING fts5(tokens, content='', detail=full);
INSERT INTO search_fts(search_fts, rank) VALUES('secure-delete', 1);

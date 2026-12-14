-- Globus is a fifth kind of connection. An installation has at most one, shared,
-- set up by an administrator with the client id and secret of an app registered
-- with Globus; the secret is sealed in token, like other connection tokens. Each
-- person connects their own Globus account to it: their tokens are sealed in
-- connection_credentials, as a person's token for a shared cluster is.
ALTER TABLE connections DROP CONSTRAINT connections_kind_check;
ALTER TABLE connections ADD CONSTRAINT connections_kind_check
    CHECK (kind IN ('mcp', 'slurm', 'kubernetes', 'device', 'globus'));
-- At most one Globus connection.
CREATE UNIQUE INDEX connections_kind_idx ON connections (kind) WHERE kind = 'globus';

-- A person on their way to Globus and back: the state they carry, hashed, bound to
-- the sign-in that started it, with the PKCE verifier and the scopes asked for.
-- The callback takes the row, so each one is used once; it lasts ten minutes.
CREATE TABLE globus_sign_ins (
    state_hash BYTEA PRIMARY KEY CHECK (OCTET_LENGTH(state_hash) = 32),
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    session_id UUID NOT NULL REFERENCES auth_sessions(id) ON DELETE CASCADE,
    connection_id UUID NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    pkce_verifier TEXT NOT NULL CHECK (CHAR_LENGTH(pkce_verifier) BETWEEN 43 AND 128),
    scopes TEXT NOT NULL CHECK (CHAR_LENGTH(scopes) BETWEEN 1 AND 8192),
    return_to TEXT CHECK (CHAR_LENGTH(return_to) <= 512),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);
CREATE INDEX globus_sign_ins_expires_at_idx ON globus_sign_ins (expires_at);

-- A transfer started from a chat: the Globus task, the reply that started it and
-- what it moves, so the reply's card can follow it. progress is the task as Chat
-- last read it from Globus, checked_at when.
CREATE TABLE globus_transfers (
    id UUID PRIMARY KEY,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    connection_id UUID NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    conversation_id UUID NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    message_id UUID REFERENCES messages(id) ON DELETE SET NULL,
    call_id TEXT NOT NULL CHECK (CHAR_LENGTH(call_id) BETWEEN 1 AND 128),
    task_id UUID NOT NULL,
    submission_id UUID NOT NULL,
    label TEXT CHECK (CHAR_LENGTH(label) <= 128),
    source_id UUID NOT NULL,
    source_name TEXT NOT NULL CHECK (CHAR_LENGTH(source_name) BETWEEN 1 AND 512),
    destination_id UUID NOT NULL,
    destination_name TEXT NOT NULL CHECK (CHAR_LENGTH(destination_name) BETWEEN 1 AND 512),
    items JSONB NOT NULL CHECK (OCTET_LENGTH(items::text) <= 524288),
    options JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (OCTET_LENGTH(options::text) <= 1024),
    status TEXT NOT NULL DEFAULT 'ACTIVE' CHECK (status IN ('ACTIVE', 'INACTIVE', 'SUCCEEDED', 'FAILED')),
    progress JSONB NOT NULL DEFAULT '{}'::jsonb CHECK (OCTET_LENGTH(progress::text) <= 16384),
    checked_at TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (owner_id, task_id)
);
CREATE INDEX globus_transfers_conversation_id_idx ON globus_transfers (conversation_id);
CREATE INDEX globus_transfers_connection_id_idx ON globus_transfers (connection_id);
CREATE INDEX globus_transfers_message_id_idx ON globus_transfers (message_id);

-- Source check: a person selects a statement in a reply and asks Chat to check it
-- against the sources the chat already has: its attachments, its knowledge
-- collections (or a notebook chat's ticked sources) and its research runs. Code looks
-- up quotations and compares numbers with runs; a model may read the passages found,
-- and its reading counts only when the words it quotes are found in the source.
--
-- On as installed, since it costs nothing until someone presses Check this. model is
-- the one that reads passages; NULL uses the chat's own. daily_limit is how many
-- checks one person may start in a day.
CREATE TABLE source_check_settings (
    id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    model TEXT CHECK (CHAR_LENGTH(model) BETWEEN 1 AND 160),
    daily_limit INTEGER NOT NULL DEFAULT 200 CHECK (daily_limit BETWEEN 1 AND 10000),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
INSERT INTO source_check_settings (id) VALUES (TRUE);

-- One check of the words selected in a reply. The words are kept with what comes just
-- before and after them in the reply as drawn, and how far into it they start, so the
-- result goes back on the same words when the same words appear more than once.
-- result holds what was found (see api/src/check). run_id names the run in progress:
-- a check started again gets a new one, and an older run's late answer is dropped.
-- A run still marked running after claimed_until stopped with its replica.
CREATE TABLE source_checks (
    id UUID PRIMARY KEY,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    conversation_id UUID NOT NULL REFERENCES conversations(id) ON DELETE CASCADE,
    message_id UUID NOT NULL REFERENCES messages(id) ON DELETE CASCADE,
    statement TEXT NOT NULL CHECK (CHAR_LENGTH(statement) BETWEEN 3 AND 2000),
    prefix TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(prefix) <= 64),
    suffix TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(suffix) <= 64),
    position INTEGER NOT NULL DEFAULT 0 CHECK (position BETWEEN 0 AND 10000000),
    status TEXT NOT NULL CHECK (status IN ('running', 'done', 'failed')),
    outcome TEXT CHECK (outcome IN ('quote_found', 'quote_missing', 'run_matches', 'run_differs',
                                    'found', 'contradicted', 'not_found', 'no_sources')),
    result JSONB NOT NULL DEFAULT '{}'::jsonb,
    error TEXT CHECK (CHAR_LENGTH(error) <= 500),
    model TEXT CHECK (CHAR_LENGTH(model) <= 160),
    run_id UUID NOT NULL,
    claimed_until TIMESTAMPTZ,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    finished_at TIMESTAMPTZ,
    CHECK (status <> 'done' OR outcome IS NOT NULL)
);
CREATE INDEX source_checks_conversation_id_created_at_idx ON source_checks (conversation_id, created_at);
CREATE INDEX source_checks_message_id_idx ON source_checks (message_id);
CREATE INDEX source_checks_owner_id_idx ON source_checks (owner_id);
-- One check runs in a chat at a time.
CREATE UNIQUE INDEX source_checks_conversation_id_running_idx ON source_checks (conversation_id)
    WHERE status = 'running';

-- Checks a person started in a day, kept apart from the checks themselves so that
-- removing one does not give its place back. Only today's row is kept.
CREATE TABLE source_check_days (
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    day DATE NOT NULL,
    checks INTEGER NOT NULL CHECK (checks >= 0),
    PRIMARY KEY (owner_id, day)
);

-- A check's reading of passages is a request of its own in the usage ledger, inside a
-- lease. The list keeps every purpose of migration 094.
ALTER TABLE generation_usage DROP CONSTRAINT generation_usage_purpose_check;
ALTER TABLE generation_usage ADD CONSTRAINT generation_usage_purpose_check
    CHECK (purpose IN ('chat', 'follow_up', 'agent', 'compare', 'notebook', 'log', 'check')) NOT VALID;
ALTER TABLE generation_usage VALIDATE CONSTRAINT generation_usage_purpose_check;

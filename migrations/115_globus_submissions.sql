-- A transfer as it was allowed, saved with its submission id before it is sent to
-- Globus, and its task id as soon as Globus gives it. When Globus's answer is lost,
-- asking for the same transfer again sends this document again under the same
-- submission id, which Globus answers with the task it already has instead of
-- starting a second one.
CREATE TABLE globus_submissions (
    submission_id UUID PRIMARY KEY,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    connection_id UUID NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    document JSONB NOT NULL CHECK (OCTET_LENGTH(document::text) <= 1048576),
    task_id UUID,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX globus_submissions_owner_id_idx ON globus_submissions (owner_id, created_at);
CREATE INDEX globus_submissions_connection_id_idx ON globus_submissions (connection_id);

-- A folder on the person's own computer, opened in their browser, is a connection of
-- its own kind. Chat never touches the folder and never learns where it is, only its
-- name: its calls are rows in device_calls, which one browser tab of the session that
-- sent the message claims and carries out.
ALTER TABLE connections DROP CONSTRAINT connections_kind_check;
ALTER TABLE connections ADD CONSTRAINT connections_kind_check
    CHECK (kind IN ('mcp', 'slurm', 'kubernetes', 'device', 'globus', 'folder')) NOT VALID;
ALTER TABLE connections VALIDATE CONSTRAINT connections_kind_check;

-- Folder calls: the browser session that sent the message (a call ends with it), and
-- the tab that claimed the call (a random id each tab makes for itself). Device calls
-- keep all three empty.
ALTER TABLE device_calls
    ADD COLUMN session_id UUID REFERENCES auth_sessions(id) ON DELETE CASCADE,
    ADD COLUMN claimed_by TEXT CHECK (claimed_by ~ '^[A-Za-z0-9_-]{16,64}$'),
    ADD COLUMN claimed_at TIMESTAMPTZ;
ALTER TABLE device_calls ADD CONSTRAINT device_calls_claim_check
    CHECK ((claimed_by IS NULL) = (claimed_at IS NULL)) NOT VALID;
ALTER TABLE device_calls VALIDATE CONSTRAINT device_calls_claim_check;
CREATE INDEX device_calls_session_id_idx ON device_calls (session_id);

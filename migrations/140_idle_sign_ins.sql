-- After how many days without use a sign-in ends by itself, for the whole server, set by
-- an administrator. NULL: only when it expires or is signed out.
CREATE TABLE sign_in_settings (
    id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    idle_days INT DEFAULT 30 CHECK (idle_days BETWEEN 1 AND 365),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
INSERT INTO sign_in_settings (id) VALUES (TRUE);

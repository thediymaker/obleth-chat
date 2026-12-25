-- When a sign-in last asked Chat for something, to within ten minutes, so a person can
-- tell the sign-ins they use from the ones a private window or a cleared cookie left
-- behind. NULL for one made before this that was not used since.
ALTER TABLE auth_sessions ADD COLUMN last_used_at TIMESTAMPTZ;

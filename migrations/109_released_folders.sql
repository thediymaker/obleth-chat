-- A chat's workspace folder is removed from its owner's volume only where Chat
-- recorded that the workspace's record went: with the chat, or deleted on its own.
-- Chat used to remove every folder on a volume that had no record, when the pod
-- started and on each clean-up pass, so a database restored from an older backup
-- lost people the folders of every chat made since. A folder Chat has no record of
-- is now left alone.
CREATE TABLE sandbox_folders_released (
    slug TEXT PRIMARY KEY CHECK (slug ~ '^[a-z0-9]{16}$'),
    pod_id UUID NOT NULL,
    released_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
CREATE INDEX sandbox_folders_released_pod_idx ON sandbox_folders_released(pod_id);

CREATE FUNCTION release_sandbox_folder() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO sandbox_folders_released(slug, pod_id) VALUES (OLD.slug, OLD.pod_id)
        ON CONFLICT DO NOTHING;
    RETURN OLD;
END $$;
CREATE TRIGGER sandboxes_release_folder AFTER DELETE ON sandboxes
    FOR EACH ROW EXECUTE FUNCTION release_sandbox_folder();

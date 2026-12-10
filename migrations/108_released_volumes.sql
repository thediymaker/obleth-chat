-- A person's workspace volume is deleted only where Chat recorded that its record
-- went: with the account, or by the retention an administrator set. The reconciler
-- used to delete every volume without a record, so a database restored from an older
-- backup, or a new database in a namespace already in use, lost people their files
-- within a minute. A volume Chat has no record of is now left alone.
CREATE TABLE sandbox_volumes_released (
    slug TEXT PRIMARY KEY CHECK (slug ~ '^[a-z0-9]{16}$'),
    released_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE FUNCTION release_sandbox_volume() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO sandbox_volumes_released(slug) VALUES (OLD.slug) ON CONFLICT DO NOTHING;
    RETURN OLD;
END $$;
CREATE TRIGGER sandbox_pods_release_volume AFTER DELETE ON sandbox_pods
    FOR EACH ROW EXECUTE FUNCTION release_sandbox_volume();

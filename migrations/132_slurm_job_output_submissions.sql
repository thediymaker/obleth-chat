-- A Slurm job number can come round again (the counter wraps, or the cluster's state
-- is reset), so each submission keeps its own row, and a job's output is read from the
-- newest submission with that number. Rows are kept until their cluster or person
-- goes, not for 30 days as migration 050's comment says; 050 is left as it is, since
-- changing an applied migration stops existing installations from starting.
ALTER TABLE slurm_job_outputs DROP CONSTRAINT slurm_job_outputs_pkey;
ALTER TABLE slurm_job_outputs ADD PRIMARY KEY (object_key);
ALTER TABLE slurm_job_outputs DROP CONSTRAINT slurm_job_outputs_object_key_key;
CREATE INDEX slurm_job_outputs_job_idx ON slurm_job_outputs (connection_id, user_id, job_id, created_at);

-- A job may still upload its output after its row has gone, for as long as its upload
-- link works (seven days from submission). Its object is trashed as pending until
-- then, so the trash is emptied after the link has expired and a late upload is not
-- left behind.
CREATE FUNCTION trash_job_output() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO object_trash (object_key, pending, created_at)
        VALUES (OLD.object_key, TRUE, GREATEST(NOW(), OLD.created_at + INTERVAL '7 days'))
        ON CONFLICT (object_key) DO NOTHING;
    RETURN OLD;
END $$;
DROP TRIGGER slurm_job_outputs_trash ON slurm_job_outputs;
CREATE TRIGGER slurm_job_outputs_trash AFTER DELETE ON slurm_job_outputs
    FOR EACH ROW EXECUTE FUNCTION trash_job_output();

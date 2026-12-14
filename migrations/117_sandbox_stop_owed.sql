-- Deleting a person's last chat with a workspace marks their pod stopped and then asks
-- the cluster to delete it. When that request failed, the pod kept running with its
-- record saying stopped, and nothing tried again. The stop is now noted as owed until
-- the delete went through, and the reconciler retries it.
ALTER TABLE sandbox_pods ADD COLUMN stop_owed BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX sandbox_pods_stop_owed_idx ON sandbox_pods(id) WHERE stop_owed;

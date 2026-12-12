-- A start the cluster turned away for want of storage now counts as refused, like one
-- turned away because every slot was in use, not as a start that failed. Chat used to
-- report both with the slots message; a storage refusal now says there is no storage
-- left. The function is otherwise as before.
CREATE OR REPLACE FUNCTION workspace_sessions_track() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    pod_kind TEXT := CASE TG_TABLE_NAME WHEN 'browsers' THEN 'browser' ELSE 'workspace' END;
BEGIN
    IF TG_OP = 'DELETE' THEN
        UPDATE workspace_sessions SET stopped_at = NOW(), outcome = 'stopped'
        WHERE kind = pod_kind AND owner_id = OLD.owner_id AND stopped_at IS NULL;
        RETURN OLD;
    END IF;
    IF TG_OP = 'UPDATE' AND NEW.status = OLD.status THEN
        RETURN NEW;
    END IF;
    IF NEW.status = 'starting' THEN
        UPDATE workspace_sessions SET stopped_at = NOW(), outcome = 'stopped'
        WHERE kind = pod_kind AND owner_id = NEW.owner_id AND stopped_at IS NULL;
        INSERT INTO workspace_sessions (kind, owner_id) VALUES (pod_kind, NEW.owner_id);
    ELSIF NEW.status = 'running' THEN
        UPDATE workspace_sessions SET ready_at = NOW()
        WHERE kind = pod_kind AND owner_id = NEW.owner_id AND stopped_at IS NULL AND ready_at IS NULL;
        IF NOT FOUND AND NOT EXISTS (SELECT 1 FROM workspace_sessions
                WHERE kind = pod_kind AND owner_id = NEW.owner_id AND stopped_at IS NULL) THEN
            INSERT INTO workspace_sessions (kind, owner_id, ready_at) VALUES (pod_kind, NEW.owner_id, NOW());
        END IF;
    ELSIF NEW.status IN ('stopped', 'error') THEN
        UPDATE workspace_sessions SET stopped_at = NOW(), outcome = CASE
            WHEN NEW.status = 'stopped' THEN 'stopped'
            WHEN NEW.error_message LIKE 'All % slots are in use%'
                OR NEW.error_message LIKE 'There is no storage left%' THEN 'full'
            ELSE 'error' END
        WHERE kind = pod_kind AND owner_id = NEW.owner_id AND stopped_at IS NULL;
    END IF;
    RETURN NEW;
END $$;

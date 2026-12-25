-- Pushing after every Sync is each person's own choice, for one repository: a push goes
-- to GitHub as whoever synced, so nobody else may switch it on for them. A choice made
-- for another repository than the linked one counts for nothing.
CREATE TABLE project_code_push_choices (
    project_id UUID NOT NULL REFERENCES project_code_links(project_id) ON DELETE CASCADE,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id BIGINT NOT NULL,
    chosen_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (project_id, owner_id)
);
CREATE INDEX project_code_push_choices_owner_id_idx ON project_code_push_choices (owner_id);
-- Only the project's owner could switch it on, and only the owner links a repository.
INSERT INTO project_code_push_choices (project_id, owner_id, repo_id)
    SELECT project_id, linked_by, repo_id FROM project_code_links
    WHERE auto_push AND linked_by IS NOT NULL;
ALTER TABLE project_code_links DROP COLUMN auto_push;

-- How many times a server was started for the preview. A start records what it found
-- only while no other start came after it.
ALTER TABLE sandboxes ADD COLUMN server_starts BIGINT NOT NULL DEFAULT 0;

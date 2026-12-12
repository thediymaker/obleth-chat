-- What a build is of, fixed when the person asks for it: main as it was then and the
-- person's drafts then ([{path, content}]), so a build that waits builds what they saw
-- when they pressed Build. A run or a waiting build from before this has none, and
-- builds main and the drafts as they are when it starts.
ALTER TABLE paper_builds
    ADD COLUMN source_main TEXT CHECK (source_main ~ '^[0-9a-f]{40}$'),
    ADD COLUMN source_drafts JSONB NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(source_drafts) = 'array');
ALTER TABLE paper_build_queue
    ADD COLUMN source_main TEXT CHECK (source_main ~ '^[0-9a-f]{40}$'),
    ADD COLUMN source_drafts JSONB NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(source_drafts) = 'array');

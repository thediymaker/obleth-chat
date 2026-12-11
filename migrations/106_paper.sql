-- Papers: LaTeX papers kept as ordinary files in a project's code, on main, in a
-- folder of their own. The files are the paper; these tables keep what the files do
-- not: which folder and main file make a paper, each person's unsaved text, the last
-- build per person with its PDF, and comments in the margin. Whoever may use the
-- project may read, write, build and comment; group members trust each other.

-- A paper of a project. kind is what the folder holds; slides will be a second kind.
-- folder is the paper's folder in the project ('' for the top), main_file the file
-- built, a name in that folder. template is the skeleton it started from, or NULL
-- when it was made from files already in the project. main_pdf_id is the newest
-- build of main as it was, with nobody's unsaved text over it, which everyone in the
-- project may read.
CREATE TABLE project_papers (
    id UUID PRIMARY KEY,
    project_id UUID NOT NULL REFERENCES projects(id) ON DELETE CASCADE,
    kind TEXT NOT NULL DEFAULT 'paper' CHECK (kind IN ('paper')),
    title TEXT NOT NULL CHECK (CHAR_LENGTH(title) BETWEEN 1 AND 200),
    folder TEXT NOT NULL CHECK (CHAR_LENGTH(folder) <= 500),
    main_file TEXT NOT NULL CHECK (CHAR_LENGTH(main_file) BETWEEN 1 AND 255),
    template TEXT CHECK (template IN ('article', 'acm', 'ieee')),
    created_by UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    UNIQUE (project_id, folder, main_file)
);
CREATE INDEX project_papers_created_by_idx ON project_papers (created_by) WHERE created_by IS NOT NULL;

-- A built PDF, kept where files are kept: in data, or in the bucket under object_key.
-- main_sha is the commit of main it was built from; log_tail is the end of the log of
-- the build that made it, shown with the PDF of main to everyone who reads it.
CREATE TABLE paper_pdfs (
    id UUID PRIMARY KEY,
    paper_id UUID NOT NULL REFERENCES project_papers(id) ON DELETE CASCADE,
    data BYTEA,
    object_key TEXT CHECK (CHAR_LENGTH(object_key) <= 300),
    bytes INTEGER NOT NULL CHECK (bytes BETWEEN 0 AND 33554432),
    pages INTEGER CHECK (pages BETWEEN 0 AND 100000),
    main_sha TEXT CHECK (main_sha ~ '^[0-9a-f]{40}$'),
    built_by UUID REFERENCES users(id) ON DELETE SET NULL,
    log_tail TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(log_tail) <= 20000),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CHECK ((data IS NULL) <> (object_key IS NULL))
);
CREATE INDEX paper_pdfs_paper_id_idx ON paper_pdfs (paper_id);
CREATE INDEX paper_pdfs_built_by_idx ON paper_pdfs (built_by) WHERE built_by IS NOT NULL;
CREATE TRIGGER paper_pdfs_trash AFTER DELETE ON paper_pdfs
    FOR EACH ROW EXECUTE FUNCTION trash_object();
CREATE TRIGGER paper_pdfs_claim AFTER INSERT OR UPDATE OF object_key ON paper_pdfs
    FOR EACH ROW EXECUTE FUNCTION claim_object();

ALTER TABLE project_papers ADD COLUMN main_pdf_id UUID REFERENCES paper_pdfs(id) ON DELETE SET NULL;
CREATE INDEX project_papers_main_pdf_id_idx ON project_papers (main_pdf_id) WHERE main_pdf_id IS NOT NULL;

-- A person's unsaved text of one file of a paper, kept as they type so a closed tab
-- loses nothing. path is the file's path in the project; base is main when they began,
-- which Save merges from when main has moved since.
CREATE TABLE paper_drafts (
    paper_id UUID NOT NULL REFERENCES project_papers(id) ON DELETE CASCADE,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    path TEXT NOT NULL CHECK (CHAR_LENGTH(path) BETWEEN 1 AND 1000),
    base TEXT NOT NULL CHECK (base ~ '^[0-9a-f]{40}$'),
    content TEXT NOT NULL CHECK (OCTET_LENGTH(content) <= 500000),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (paper_id, owner_id, path)
);
CREATE INDEX paper_drafts_owner_id_idx ON paper_drafts (owner_id);

-- Each person's last build of a paper, in their own workspace. status is running while
-- it builds (run_id names that run; one that is still running after claimed_until
-- stopped with its replica), then done or failed. The rest describe the last build
-- that finished: from which main, whether the person's unsaved text was over it, the
-- end of its log and the problems read from it ([{file, line, severity, message}]).
CREATE TABLE paper_builds (
    paper_id UUID NOT NULL REFERENCES project_papers(id) ON DELETE CASCADE,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    status TEXT NOT NULL CHECK (status IN ('running', 'done', 'failed')),
    run_id UUID NOT NULL,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    claimed_until TIMESTAMPTZ,
    finished_at TIMESTAMPTZ,
    duration_ms INTEGER CHECK (duration_ms >= 0),
    main_sha TEXT CHECK (main_sha ~ '^[0-9a-f]{40}$'),
    drafts BOOLEAN NOT NULL DEFAULT FALSE,
    pages INTEGER CHECK (pages BETWEEN 0 AND 100000),
    log_tail TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(log_tail) <= 20000),
    problems JSONB NOT NULL DEFAULT '[]' CHECK (jsonb_typeof(problems) = 'array' AND jsonb_array_length(problems) <= 200 AND OCTET_LENGTH(problems::text) <= 131072),
    error TEXT CHECK (CHAR_LENGTH(error) <= 500),
    pdf_id UUID REFERENCES paper_pdfs(id) ON DELETE SET NULL,
    PRIMARY KEY (paper_id, owner_id)
);
CREATE INDEX paper_builds_owner_id_idx ON paper_builds (owner_id);
CREATE INDEX paper_builds_pdf_id_idx ON paper_builds (pdf_id) WHERE pdf_id IS NOT NULL;
-- One build runs at a time for a person.
CREATE UNIQUE INDEX paper_builds_owner_id_running_idx ON paper_builds (owner_id) WHERE status = 'running';

-- The builds a person asked for while another of theirs was running: one waits for
-- each paper, and they run one at a time in the order they were asked for.
CREATE TABLE paper_build_queue (
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    paper_id UUID NOT NULL REFERENCES project_papers(id) ON DELETE CASCADE,
    requested_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (owner_id, paper_id)
);
CREATE INDEX paper_build_queue_paper_id_idx ON paper_build_queue (paper_id);

-- A comment in a paper's margin, on words of one file: the words, a little of the
-- text each side of them without white space, how far into that text they start, and
-- the line they were on, so the comment finds them again after edits. A reply points
-- at the first comment of its thread and has no words of its own. Threads are
-- resolved on their first comment. made_by tells a person's comment from one an
-- assistant writes in a review; only people write them today.
CREATE TABLE paper_comments (
    id UUID PRIMARY KEY,
    paper_id UUID NOT NULL REFERENCES project_papers(id) ON DELETE CASCADE,
    parent_id UUID REFERENCES paper_comments(id) ON DELETE CASCADE,
    path TEXT NOT NULL CHECK (CHAR_LENGTH(path) BETWEEN 1 AND 1000),
    quote TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(quote) <= 1000),
    prefix TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(prefix) <= 64),
    suffix TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(suffix) <= 64),
    position INTEGER NOT NULL DEFAULT 0 CHECK (position BETWEEN 0 AND 10000000),
    line INTEGER NOT NULL DEFAULT 1 CHECK (line BETWEEN 1 AND 1000000),
    body TEXT NOT NULL CHECK (CHAR_LENGTH(body) BETWEEN 1 AND 2000),
    made_by TEXT NOT NULL DEFAULT 'person' CHECK (made_by IN ('person', 'assistant')),
    author_id UUID REFERENCES users(id) ON DELETE SET NULL,
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    edited_at TIMESTAMPTZ,
    resolved_by UUID REFERENCES users(id) ON DELETE SET NULL,
    resolved_at TIMESTAMPTZ
);
CREATE INDEX paper_comments_paper_id_created_at_idx ON paper_comments (paper_id, created_at);
CREATE INDEX paper_comments_parent_id_idx ON paper_comments (parent_id) WHERE parent_id IS NOT NULL;
CREATE INDEX paper_comments_author_id_idx ON paper_comments (author_id) WHERE author_id IS NOT NULL;
CREATE INDEX paper_comments_resolved_by_idx ON paper_comments (resolved_by) WHERE resolved_by IS NOT NULL;

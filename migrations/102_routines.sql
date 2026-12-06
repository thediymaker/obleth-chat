-- Routines: a prompt Chat runs for one person on a schedule, as that person, while
-- they are away. Each run is an ordinary chat turn in a new chat that Chat starts.

-- Set by an administrator; off as installed.
CREATE TABLE routine_settings (
    id BOOLEAN PRIMARY KEY DEFAULT TRUE CHECK (id),
    enabled BOOLEAN NOT NULL DEFAULT FALSE,
    -- The shortest gap of an "every N hours" routine.
    min_hours INT NOT NULL DEFAULT 4 CHECK (min_hours BETWEEN 1 AND 24),
    -- How far out a routine's end date may be set, from when it is made or renewed.
    max_days INT NOT NULL DEFAULT 90 CHECK (max_days BETWEEN 1 AND 365),
    -- Days without using Chat after which a person's routines pause.
    idle_days INT NOT NULL DEFAULT 14 CHECK (idle_days BETWEEN 1 AND 365),
    per_person INT NOT NULL DEFAULT 10 CHECK (per_person BETWEEN 1 AND 100),
    -- The longest time limit a person may give one run.
    max_minutes INT NOT NULL DEFAULT 30 CHECK (max_minutes BETWEEN 1 AND 240),
    -- Runs going at once on one replica.
    at_once INT NOT NULL DEFAULT 4 CHECK (at_once BETWEEN 1 AND 64),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);
INSERT INTO routine_settings (id) VALUES (TRUE);

CREATE TABLE routines (
    id UUID PRIMARY KEY,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL CHECK (CHAR_LENGTH(name) BETWEEN 1 AND 120),
    prompt TEXT NOT NULL CHECK (CHAR_LENGTH(prompt) BETWEEN 1 AND 8000),
    model TEXT NOT NULL CHECK (CHAR_LENGTH(model) BETWEEN 1 AND 200),
    -- What each run's chat starts with, as a new chat's choices are kept.
    project_id UUID REFERENCES projects(id) ON DELETE SET NULL,
    collection_ids UUID[] NOT NULL DEFAULT '{}' CHECK (CARDINALITY(collection_ids) <= 8),
    connections_off UUID[] NOT NULL DEFAULT '{}' CHECK (CARDINALITY(connections_off) <= 200),
    workspace BOOLEAN NOT NULL DEFAULT FALSE,
    browser BOOLEAN NOT NULL DEFAULT FALSE,
    -- daily, weekdays and weekly run at at_time; hours runs every every_hours from it.
    schedule TEXT NOT NULL CHECK (schedule IN ('daily', 'weekdays', 'weekly', 'hours')),
    at_time TIME NOT NULL,
    -- ISO day of the week, 1 for Monday.
    weekday INT CHECK (weekday BETWEEN 1 AND 7),
    every_hours INT CHECK (every_hours IN (1, 2, 3, 4, 6, 8, 12)),
    time_zone TEXT NOT NULL CHECK (CHAR_LENGTH(time_zone) BETWEEN 1 AND 64),
    -- Only tell the person when there is something to report.
    quiet BOOLEAN NOT NULL DEFAULT FALSE,
    -- Each run's time limit.
    minutes INT NOT NULL DEFAULT 10 CHECK (minutes BETWEEN 1 AND 240),
    -- What one run leaves for the next, through the routine_notes tool.
    notes TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(notes) <= 8000),
    notes_at TIMESTAMPTZ,
    status TEXT NOT NULL DEFAULT 'on' CHECK (status IN ('on', 'paused', 'ended')),
    paused_reason TEXT CHECK (paused_reason IN ('person', 'idle', 'failures', 'project')),
    ends_at TIMESTAMPTZ NOT NULL,
    next_run_at TIMESTAMPTZ,
    last_run_at TIMESTAMPTZ,
    -- Failed runs in a row.
    failures INT NOT NULL DEFAULT 0 CHECK (failures >= 0),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    CONSTRAINT routines_weekly_day CHECK ((schedule = 'weekly') = (weekday IS NOT NULL)),
    CONSTRAINT routines_hours_every CHECK ((schedule = 'hours') = (every_hours IS NOT NULL)),
    CONSTRAINT routines_paused_reason CHECK ((status = 'paused') = (paused_reason IS NOT NULL))
);
CREATE INDEX routines_owner_id_idx ON routines (owner_id, created_at);
CREATE INDEX routines_next_run_at_idx ON routines (next_run_at) WHERE status = 'on';

-- "May do without asking": a connection tool that a routine's runs use without the
-- person's answer, as tool_grants does for one chat. A change that destroys or
-- replaces what exists still asks (routines/tools.rs).
CREATE TABLE routine_grants (
    routine_id UUID NOT NULL REFERENCES routines(id) ON DELETE CASCADE,
    connection_id UUID NOT NULL REFERENCES connections(id) ON DELETE CASCADE,
    tool_name TEXT NOT NULL CHECK (CHAR_LENGTH(tool_name) BETWEEN 1 AND 128),
    created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    PRIMARY KEY (routine_id, connection_id, tool_name)
);

CREATE TABLE routine_runs (
    id UUID PRIMARY KEY,
    routine_id UUID NOT NULL REFERENCES routines(id) ON DELETE CASCADE,
    owner_id UUID NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- The run's chat; it stays when the routine is deleted.
    conversation_id UUID REFERENCES conversations(id) ON DELETE SET NULL,
    status TEXT NOT NULL DEFAULT 'running'
        CHECK (status IN ('running', 'reported', 'quiet', 'needs', 'failed', 'stopped', 'skipped')),
    summary TEXT NOT NULL DEFAULT '' CHECK (CHAR_LENGTH(summary) <= 400),
    -- Set by nothing_to_report while the run goes.
    quiet_reason TEXT CHECK (CHAR_LENGTH(quiet_reason) <= 400),
    -- The step that waits for the person's say while the run goes: its tool and label.
    waiting JSONB,
    -- Run now, rather than its schedule.
    by_hand BOOLEAN NOT NULL DEFAULT FALSE,
    started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    deadline_at TIMESTAMPTZ NOT NULL,
    ended_at TIMESTAMPTZ,
    -- When the person opened the run's chat.
    seen_at TIMESTAMPTZ,
    CONSTRAINT routine_runs_ended CHECK ((status = 'running') = (ended_at IS NULL))
);
CREATE INDEX routine_runs_routine_id_idx ON routine_runs (routine_id, started_at DESC);
-- One run of a routine goes at a time.
CREATE UNIQUE INDEX routine_runs_routine_id_running_idx ON routine_runs (routine_id) WHERE status = 'running';
CREATE INDEX routine_runs_conversation_id_idx ON routine_runs (conversation_id) WHERE conversation_id IS NOT NULL;
CREATE INDEX routine_runs_owner_id_unseen_idx ON routine_runs (owner_id)
    WHERE seen_at IS NULL AND status IN ('reported', 'needs');

-- An approval card in a routine's run that may be allowed for the routine from now on.
ALTER TABLE tool_approvals ADD COLUMN routine_id UUID REFERENCES routines(id) ON DELETE CASCADE;

-- When each person last used Chat (opened it or sent a message), at most hourly.
-- Routines pause for someone who has not used Chat for a while.
ALTER TABLE users ADD COLUMN last_active_at TIMESTAMPTZ;
UPDATE users SET last_active_at = last_sign_in_at;

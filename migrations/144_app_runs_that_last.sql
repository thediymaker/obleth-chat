-- Runs of an app that last: started from its form page (or a try), carried on past a
-- restart, for as long as a transfer takes. claim is the replica's hold on the run,
-- renewed while it works; a run whose hold ran out is taken up again from the steps it
-- has finished. crashes counts the holders that went without letting go of the run since
-- it last finished a step; one that lets go sets claim to NULL. definition is the steps
-- as the run started with them, so publishing in the meantime changes nothing. now is the
-- step under way, for the page.
-- A run without a definition is one that ends within its request, as before.
ALTER TABLE app_runs DROP CONSTRAINT app_runs_trigger_check;
ALTER TABLE app_runs ADD CONSTRAINT app_runs_trigger_check CHECK (trigger IN ('api', 'test', 'chat', 'form'));
ALTER TABLE app_runs ADD COLUMN definition JSONB;
ALTER TABLE app_runs ADD COLUMN claim UUID;
ALTER TABLE app_runs ADD COLUMN claimed_until TIMESTAMPTZ;
ALTER TABLE app_runs ADD COLUMN crashes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE app_runs ADD COLUMN now JSONB;
CREATE INDEX app_runs_lasting ON app_runs(claimed_until) WHERE status = 'running' AND definition IS NOT NULL;
CREATE INDEX app_runs_of_person ON app_runs(app_id, actor_id, started_at DESC) WHERE trigger = 'form';

-- What a lasting run has finished, by where the step is in the run, such as
-- "each[3]/read". output is what the steps after it read; entry its line in the trace,
-- for the first ones. An item of a loop that is done has a row of its own, "each[3]",
-- and the steps inside it keep only their lines; places sort by byte for that.
-- The rows go when the run ends: the run keeps its trace.
CREATE TABLE app_run_steps (
    run_id UUID NOT NULL REFERENCES app_runs(id) ON DELETE CASCADE,
    place TEXT COLLATE "C" NOT NULL CHECK (CHAR_LENGTH(place) <= 1000),
    seq BIGINT GENERATED ALWAYS AS IDENTITY,
    output JSONB,
    entry JSONB,
    PRIMARY KEY (run_id, place)
);
CREATE INDEX app_run_steps_run_id_seq_idx ON app_run_steps(run_id, seq) WHERE entry IS NOT NULL;

-- A transfer is started by a chat or by a run of an app.
ALTER TABLE globus_transfers ALTER COLUMN conversation_id DROP NOT NULL;
ALTER TABLE globus_transfers ADD COLUMN app_run_id UUID REFERENCES app_runs(id) ON DELETE CASCADE;
ALTER TABLE globus_transfers ADD CONSTRAINT globus_transfers_started_by CHECK (num_nonnulls(conversation_id, app_run_id) = 1);
CREATE INDEX globus_transfers_app_run_id_idx ON globus_transfers (app_run_id) WHERE app_run_id IS NOT NULL;

-- A transfer a run sent is found again by the run and its step, so two runs that copy
-- the same never take each other's, and stopping a run finds what it only just sent.
ALTER TABLE globus_submissions ADD COLUMN app_run_id UUID REFERENCES app_runs(id) ON DELETE CASCADE;
ALTER TABLE globus_submissions ADD COLUMN call_id TEXT CHECK (CHAR_LENGTH(call_id) BETWEEN 1 AND 128);
ALTER TABLE globus_submissions ADD CONSTRAINT globus_submissions_of_a_run CHECK (num_nulls(app_run_id, call_id) IN (0, 2));
CREATE INDEX globus_submissions_app_run_id_idx ON globus_submissions (app_run_id) WHERE app_run_id IS NOT NULL;

-- The folders on Globus a call with the key may work in, each {"collection", "path",
-- "name"}. With none, the app's Globus steps are refused for it.
ALTER TABLE app_keys ADD COLUMN folders JSONB NOT NULL DEFAULT '[]'::jsonb
    CHECK (jsonb_typeof(folders) = 'array' AND OCTET_LENGTH(folders::text) <= 131072);

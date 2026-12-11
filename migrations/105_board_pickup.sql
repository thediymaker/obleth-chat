-- Board pickup: a second kind of routine, by which the assistant works the cards of
-- one project's board on its own, as the person. A person hands it a card, or it
-- takes the top cards of Up next on its schedule; it works one card at a time.

-- prompt: a message run on a schedule; board: the cards of the project's board. A
-- board routine's prompt is the person's standing instructions for the board's cards,
-- which may be empty.
ALTER TABLE routines ADD COLUMN kind TEXT NOT NULL DEFAULT 'prompt' CHECK (kind IN ('prompt', 'board'));
-- How many cards of Up next a scheduled slot of a board routine takes.
ALTER TABLE routines ADD COLUMN cards_per_slot INT NOT NULL DEFAULT 1 CHECK (cards_per_slot BETWEEN 1 AND 5);
ALTER TABLE routines DROP CONSTRAINT routines_prompt_check;
ALTER TABLE routines ADD CONSTRAINT routines_prompt_check
    CHECK (CHAR_LENGTH(prompt) <= 8000 AND (kind = 'board' OR CHAR_LENGTH(prompt) >= 1));
-- A board routine belongs to a project and always tells the person.
ALTER TABLE routines ADD CONSTRAINT routines_board CHECK (kind = 'prompt' OR (project_id IS NOT NULL AND NOT quiet));
-- One per person and project.
CREATE UNIQUE INDEX routines_owner_id_board_idx ON routines (owner_id, project_id) WHERE kind = 'board';

-- A board routine goes with its project: without the board it has nothing to do.
-- (A prompt routine keeps running without its project, whose id becomes NULL.)
CREATE FUNCTION delete_board_routines() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    DELETE FROM routines WHERE kind = 'board' AND project_id = OLD.id;
    RETURN OLD;
END $$;
CREATE TRIGGER projects_delete_board_routines BEFORE DELETE ON projects
    FOR EACH ROW EXECUTE FUNCTION delete_board_routines();

-- The card a board routine's run works, and where the card was before the run took
-- it ({status, position, worker, workerId, chatId, startedAt, question, options}), to
-- put it back when the run does not start.
ALTER TABLE routine_runs ADD COLUMN card_id UUID REFERENCES project_cards(id) ON DELETE SET NULL;
ALTER TABLE routine_runs ADD COLUMN card_from JSONB;
CREATE INDEX routine_runs_card_id_idx ON routine_runs (card_id, started_at DESC) WHERE card_id IS NOT NULL;

-- A card waiting for the assistant of a board routine, since when, and whether a
-- person handed it over (rather than a scheduled slot taking it from Up next).
-- queued_at and queued_hand mean something only while queued_for is set: deleting
-- the routine clears queued_for alone.
ALTER TABLE project_cards ADD COLUMN queued_for UUID REFERENCES routines(id) ON DELETE SET NULL;
ALTER TABLE project_cards ADD COLUMN queued_at TIMESTAMPTZ;
ALTER TABLE project_cards ADD COLUMN queued_hand BOOLEAN NOT NULL DEFAULT FALSE;
CREATE INDEX project_cards_queued_for_idx ON project_cards (queued_for, queued_at) WHERE queued_for IS NOT NULL;

-- Who put the card in Up next last. A scheduled slot takes only cards a person put
-- there, never one the assistant added on its own.
ALTER TABLE project_cards ADD COLUMN next_by TEXT CHECK (next_by IN ('person', 'assistant'));
UPDATE project_cards c SET next_by = COALESCE(
    (SELECT e.actor FROM project_card_events e WHERE e.card_id = c.id AND e.to_status = 'next'
     ORDER BY e.created_at DESC, e.id DESC LIMIT 1),
    CASE WHEN c.status = 'next' THEN c.made_by END);

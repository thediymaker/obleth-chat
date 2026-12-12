-- A card is worked by one pickup run at a time: from the claim until the run ends, its
-- running run holds the card. Runs that already overlap keep the oldest; the others
-- end as failed.
UPDATE routine_runs SET status = 'failed', summary = 'Another run was already working this card', ended_at = NOW()
WHERE id IN (SELECT id FROM (SELECT id, row_number() OVER (PARTITION BY card_id ORDER BY started_at, id) AS n
                             FROM routine_runs WHERE status = 'running' AND card_id IS NOT NULL) d
             WHERE n > 1);
CREATE UNIQUE INDEX routine_runs_one_per_card ON routine_runs (card_id) WHERE status = 'running';

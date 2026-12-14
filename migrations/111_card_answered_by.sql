-- Who gave a card's answer, so a board pickup that goes on with it says whose answer
-- it is when it is not the pickup owner's.
ALTER TABLE project_cards ADD COLUMN answered_by UUID REFERENCES users(id) ON DELETE SET NULL;

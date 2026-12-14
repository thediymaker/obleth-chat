-- A Globus sign-in whose code is being traded for tokens is marked taken rather than
-- deleted, so a disconnect in the meantime can delete it, and the callback saves the
-- tokens only if its sign-in is still there.
ALTER TABLE globus_sign_ins ADD COLUMN taken_at TIMESTAMPTZ;

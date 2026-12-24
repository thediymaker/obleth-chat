-- Sharing a chat no longer opens its app by itself: the owner turns that on for each
-- share. Off for every chat shared before, since its owner was never asked.
ALTER TABLE conversations ADD COLUMN share_preview BOOLEAN NOT NULL DEFAULT FALSE;
-- The server the preview shows lets whoever opens it run code in the workspace (a
-- Jupyter notebook, a web terminal), so only the workspace's owner may open it.
ALTER TABLE sandboxes ADD COLUMN owner_only BOOLEAN NOT NULL DEFAULT FALSE;

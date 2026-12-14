-- Text pasted into the message box is stored as a file. One pasted into a temporary
-- chat, and attached nowhere else, is deleted with that chat when the chat is deleted.
ALTER TABLE attachments ADD COLUMN pasted BOOLEAN NOT NULL DEFAULT FALSE;

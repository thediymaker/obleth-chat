-- When a chat first read from a folder on the person's computer. From then on Auto mode
-- does not cover a change through another service in that chat: text in a file can steer
-- the model.
ALTER TABLE conversations ADD COLUMN folder_read_at TIMESTAMPTZ;

-- Chats that read from a folder before this was kept.
UPDATE conversations c SET folder_read_at = NOW()
 WHERE EXISTS (SELECT 1 FROM messages m WHERE m.conversation_id = c.id
   AND m.activity @> '[{"service":"folder","readOnly":true,"status":"completed"}]');

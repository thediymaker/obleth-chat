-- The command of a server the model started itself (Flask, Streamlit, a Rust app), so
-- Chat can start it again after the workspace slept. Empty for the dev servers and the
-- file server Chat starts by itself, whose commands it knows.
ALTER TABLE sandboxes
    ADD COLUMN server_command TEXT CHECK (CHAR_LENGTH(server_command) BETWEEN 1 AND 4096),
    ADD COLUMN server_port INTEGER CHECK (server_port BETWEEN 1024 AND 65535);

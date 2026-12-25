-- Whether the person allowed this folder change themselves, on its card or for the
-- whole chat. One they did not is refused to a browser tab once the folder is set to
-- ask before changes.
ALTER TABLE device_calls ADD COLUMN allowed BOOLEAN NOT NULL DEFAULT FALSE;

-- A person's Globus tokens are one sealed value, with two more tokens for each
-- collection whose files they let Chat open: 16 KB held about fifty.
ALTER TABLE connection_credentials DROP CONSTRAINT connection_credentials_token_check;
ALTER TABLE connection_credentials ADD CONSTRAINT connection_credentials_token_check
    CHECK (OCTET_LENGTH(token) <= 262144) NOT VALID;
ALTER TABLE connection_credentials VALIDATE CONSTRAINT connection_credentials_token_check;

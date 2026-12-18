-- What the person's open preview logged to its console, so the model can read it with
-- check_preview. A live view like a terminal's scrollback, one row per workspace: the
-- latest entries only, replaced as new ones come, gone with the workspace. Every
-- replica can serve the person's page and the model's turn, so it lives here.
CREATE TABLE sandbox_consoles (
    sandbox_id UUID PRIMARY KEY REFERENCES sandboxes(id) ON DELETE CASCADE,
    -- The page load the newest entries came from (a random id the preview picks).
    page TEXT NOT NULL DEFAULT '' CHECK (page ~ '^[A-Za-z0-9_-]{0,64}$'),
    -- [{page, level, text, at}], oldest first; Chat keeps the last 200 and 64 KiB of text.
    entries JSONB NOT NULL DEFAULT '[]'::jsonb
        CHECK (jsonb_typeof(entries) = 'array' AND jsonb_array_length(entries) <= 200),
    -- Writes in the minute since window_started_at, to slow a page that floods it.
    writes INTEGER NOT NULL DEFAULT 0 CHECK (writes >= 0),
    window_started_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
    updated_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

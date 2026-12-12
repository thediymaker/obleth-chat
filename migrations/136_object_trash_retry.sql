-- The trash sweep stopped at the first object the bucket would not delete, and took
-- the oldest first, so one object that always failed kept every later one in the
-- bucket. A failed delete now waits until `retry_at` and the sweep goes on.
ALTER TABLE object_trash ADD COLUMN retry_at TIMESTAMPTZ;

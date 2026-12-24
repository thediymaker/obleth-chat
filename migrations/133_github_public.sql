-- When someone agreed to push a project's code to a public repository. Asked once per
-- link, and again when a repository that was private becomes public.
ALTER TABLE project_code_links ADD COLUMN public_confirmed_at TIMESTAMPTZ;
UPDATE project_code_links SET public_confirmed_at = pushed_at WHERE NOT private;

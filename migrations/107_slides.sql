-- Slides beside papers: a project's slide decks are kept like its papers, in the same
-- table with kind 'slides', so drafts, Save, comments and builds work for them as they
-- do for a paper. format is how a deck is written: beamer, LaTeX built to a PDF as a
-- paper is, or marp, Markdown drawn in the person's browser and never built on the
-- server. A paper has no format. template gains the two decks' skeletons.

ALTER TABLE project_papers DROP CONSTRAINT project_papers_kind_check;
ALTER TABLE project_papers ADD CONSTRAINT project_papers_kind_check
    CHECK (kind IN ('paper', 'slides')) NOT VALID;
ALTER TABLE project_papers VALIDATE CONSTRAINT project_papers_kind_check;

ALTER TABLE project_papers DROP CONSTRAINT project_papers_template_check;
ALTER TABLE project_papers ADD CONSTRAINT project_papers_template_check
    CHECK (template IN ('article', 'acm', 'ieee', 'beamer', 'marp')) NOT VALID;
ALTER TABLE project_papers VALIDATE CONSTRAINT project_papers_template_check;

ALTER TABLE project_papers ADD COLUMN format TEXT CHECK (format IN ('beamer', 'marp'));
-- Every row in use is a paper without a format, which fits.
ALTER TABLE project_papers ADD CONSTRAINT project_papers_format_kind_check
    CHECK ((kind = 'slides') = (format IS NOT NULL)) NOT VALID;
ALTER TABLE project_papers VALIDATE CONSTRAINT project_papers_format_kind_check;

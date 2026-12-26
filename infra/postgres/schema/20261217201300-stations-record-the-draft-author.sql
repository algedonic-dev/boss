-- Authored station drafts carry the trusted actor stamped on draft_saved.
-- Leave older drafts nullable. Exact publication requires a known author.
ALTER TABLE stations ADD COLUMN draft_author TEXT;

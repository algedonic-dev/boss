-- ac03ddee D2: a standing station declares the workflow kind it accepts
-- into. Publication checks its owner. Existing stations opt in by version.
ALTER TABLE stations ADD COLUMN IF NOT EXISTS admits_with TEXT;

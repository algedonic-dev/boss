-- Source-only immutable translation command receipts (design 429cf74a).
CREATE TABLE IF NOT EXISTS packet_translation_receipts (
    source_id UUID NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    actor TEXT NOT NULL,
    command_id UUID NOT NULL,
    receipt TEXT NOT NULL,
    PRIMARY KEY (source_id, actor, command_id)
);
INSERT INTO event_kinds (kind_pattern, source, description) VALUES
    ('jobs.job.translation_linked', 'jobs', 'Versioned reciprocal link between unchanged translation state facts and the original receipt'),
    ('jobs.job.translation_recorded', 'jobs', 'Original actor-bound materialized translation command and linked transaction result')
ON CONFLICT (kind_pattern) DO NOTHING;

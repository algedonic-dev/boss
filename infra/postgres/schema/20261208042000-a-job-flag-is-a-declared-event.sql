-- 59728673 car 1 (backlog 274148b2). A decision a job owes a person is a flag on the job.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.flag.raised', 'jobs', 'A flag was raised on a job for a person''s decision. Payload: job_id and the flag (id, question, context_md, proposal, why, flagged_by, at, station). The job''s metadata.flags list is the record; this event tells subscribers.', NULL),
  ('jobs.flag.cleared', 'jobs', 'A flag on a job was answered and cleared. Payload: job_id and the flag with cleared_by, cleared_at and answer. Declared with the flag; written by the answer door (design 59728673 car 3).', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;

-- Design ac03ddee, first partial car for 074cb7c8. A frame is part of
-- its existing packet. The push event ID identifies it for the return.
INSERT INTO event_kinds (kind_pattern, source, description, suffix_domain) VALUES
  ('jobs.job.station_frame_pushed', 'jobs', 'A station admitted a packet. Payload {job_id, station, workflow_kind, workflow_version, step_ids}. The event ID identifies the frame, the event time is its push time, and step IDs refer to steps on this packet. The sibling step state events carry their rows.', NULL),
  ('jobs.job.station_frame_popped', 'jobs', 'A station returned a packet. Payload {job_id, frame_id, terminal_step_id, outcome}. The frame ID is the push event ID. This adds the return to that frame in the packet history.', NULL)
ON CONFLICT (kind_pattern) DO NOTHING;

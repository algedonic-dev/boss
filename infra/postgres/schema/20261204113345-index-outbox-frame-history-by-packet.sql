-- Keep the staged half of the frame replay packet-local. The audit log
-- already indexes job_id. Only frame push/pop events use this index.
CREATE INDEX IF NOT EXISTS event_outbox_station_frame_history
    ON event_outbox ((payload->>'job_id'), id)
    WHERE kind IN ('jobs.job.station_frame_pushed', 'jobs.job.station_frame_popped');

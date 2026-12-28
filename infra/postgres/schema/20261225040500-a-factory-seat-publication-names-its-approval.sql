-- Design 1bd241ef Q1, backlog 37e71bb1. A publication that needed the platform
-- owner's approval says which packet carried it and who signed.
UPDATE event_kinds
   SET description = 'A factory seat revision was published from an exact draft. Payload names its draft event, digest, and complete document. Where an approval was judged, approval names its packet and approved_by.'
 WHERE kind_pattern = 'jobs.factory_seat.published';

WITH input AS (
  SELECT DISTINCT environment_id::uuid AS environment_id, source_class,
    event_id COLLATE "C" AS event_id
  FROM unnest($1::text[],$2::smallint[],$3::text[])
    AS key(environment_id,source_class,event_id)
)
SELECT stored.event_id,stored.fp_tag FROM journal.dedup_event_key AS stored
JOIN input ON stored.environment_id=input.environment_id
  AND stored.source_class=input.source_class AND stored.event_id=input.event_id
WHERE stored.accepted_at>=(timestamptz 'epoch'+($4::bigint/1000000)*interval '1 second'+($4::bigint%1000000)*interval '1 microsecond')-interval '96 hours'
  AND stored.accepted_at<(timestamptz 'epoch'+($4::bigint/1000000)*interval '1 second'+($4::bigint%1000000)*interval '1 microsecond')+interval '1 hour'

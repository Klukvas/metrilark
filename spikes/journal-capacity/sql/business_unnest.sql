WITH input AS (
  SELECT DISTINCT environment_id::uuid AS environment_id,
    name COLLATE "C" AS name,bk_tag
  FROM unnest($1::text[],$2::text[],$3::bytea[])
    AS key(environment_id,name,bk_tag)
)
SELECT stored.bk_tag,stored.original_event_id FROM journal.dedup_business_key AS stored
JOIN input ON stored.environment_id=input.environment_id
  AND stored.name=input.name AND stored.bk_tag=input.bk_tag
WHERE stored.accepted_at>=(timestamptz 'epoch'+($4::bigint/1000000)*interval '1 second'+($4::bigint%1000000)*interval '1 microsecond')-interval '7 days'
  AND stored.accepted_at<(timestamptz 'epoch'+($4::bigint/1000000)*interval '1 second'+($4::bigint%1000000)*interval '1 microsecond')+interval '1 hour'

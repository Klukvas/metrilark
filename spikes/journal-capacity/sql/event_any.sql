SELECT event_id,fp_tag FROM journal.dedup_event_key
WHERE environment_id=md5($1::text)::uuid AND source_class=2 AND event_id=ANY($2)
AND accepted_at>=(timestamptz 'epoch'+($3::bigint/1000000)*interval '1 second'+($3::bigint%1000000)*interval '1 microsecond')-interval '96 hours'
AND accepted_at<(timestamptz 'epoch'+($3::bigint/1000000)*interval '1 second'+($3::bigint%1000000)*interval '1 microsecond')+interval '1 hour'

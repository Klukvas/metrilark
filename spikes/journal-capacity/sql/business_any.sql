SELECT bk_tag,original_event_id FROM journal.dedup_business_key
WHERE environment_id=md5($1::text)::uuid AND name='purchase' AND bk_tag=ANY($2)
AND accepted_at>=(timestamptz 'epoch'+($3::bigint/1000000)*interval '1 second'+($3::bigint%1000000)*interval '1 microsecond')-interval '7 days'
AND accepted_at<(timestamptz 'epoch'+($3::bigint/1000000)*interval '1 second'+($3::bigint%1000000)*interval '1 microsecond')+interval '1 hour'

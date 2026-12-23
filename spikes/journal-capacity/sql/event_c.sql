SELECT event_id,fp_tag FROM journal.dedup_event_key
WHERE environment_id=$1::uuid AND source_class=$2::smallint
  AND event_id=ANY($3::text[])
  AND accepted_at >= $4::timestamptz
  AND accepted_at < $5::timestamptz

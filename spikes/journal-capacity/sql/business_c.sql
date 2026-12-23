SELECT bk_tag,original_event_id FROM journal.dedup_business_key
WHERE environment_id=$1::uuid AND name=$2::text COLLATE "C"
  AND bk_tag=ANY($3::bytea[])
  AND accepted_at >= $4::timestamptz
  AND accepted_at < $5::timestamptz

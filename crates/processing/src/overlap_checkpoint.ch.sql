-- ch-lint: allow-no-project: ingest_checkpoint is the global pipeline watermark, one row set per stream; it has no tenant column
SELECT ?fields
FROM ingest_checkpoint
WHERE stream = {stream:String}
  AND written_at <=
  (
    SELECT max(written_at) - toIntervalSecond({overlap_seconds:Int64})
    FROM ingest_checkpoint
    WHERE stream = {stream:String}
  )
ORDER BY written_at DESC
LIMIT 1

-- ch-lint: allow-no-project: ingest_checkpoint is the global pipeline watermark, one row set per stream; it has no tenant column
SELECT processed_until
FROM ingest_checkpoint
WHERE stream = {stream:String}
ORDER BY written_at DESC
LIMIT 1

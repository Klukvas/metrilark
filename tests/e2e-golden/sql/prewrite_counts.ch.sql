SELECT
  ifNull((SELECT count() FROM events_raw), 0) AS raw,
  ifNull((SELECT count() FROM events_raw_staging), 0) AS staging,
  ifNull((SELECT count() FROM quarantine), 0) AS quarantine,
  ifNull((SELECT count() FROM dirty_days), 0) AS dirty_days,
  ifNull((SELECT count() FROM ingest_checkpoint WHERE stream = {stream:String}), 0) AS checkpoints

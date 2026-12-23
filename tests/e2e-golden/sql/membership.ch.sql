SELECT
  project_id,
  environment_id,
  toString(source_class) AS source_class,
  event_id,
  toUnixTimestamp64Micro(accepted_at) AS accepted_micros,
  journal_txid,
  journal_seq,
  ver
FROM
(
  SELECT project_id, environment_id, source_class, event_id, accepted_at, journal_txid, journal_seq, ver
  FROM events_raw FINAL
  UNION ALL
  SELECT project_id, environment_id, source_class, event_id, accepted_at, journal_txid, journal_seq, ver
  FROM events_raw_staging FINAL
)
WHERE has({projects:Array(UUID)}, project_id)
ORDER BY project_id, environment_id, source_class, event_id, accepted_micros

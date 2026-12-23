SELECT journal_txid, journal_seq, toUnixTimestamp64Micro(accepted_at) AS accepted_micros
FROM
(
  SELECT journal_txid, journal_seq, accepted_at, project_id FROM events_raw FINAL
  UNION ALL
  SELECT journal_txid, journal_seq, accepted_at, project_id FROM events_raw_staging FINAL
)
WHERE has({projects:Array(UUID)}, project_id)
ORDER BY journal_txid DESC, journal_seq DESC
LIMIT 1

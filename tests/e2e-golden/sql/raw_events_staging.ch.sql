SELECT ?fields
FROM events_raw_staging FINAL
WHERE has({projects:Array(UUID)}, project_id)
ORDER BY journal_txid, journal_seq

SELECT
  toUInt8(position_kind) AS position_kind,
  journal_txid,
  journal_seq,
  toUnixTimestamp64Micro(accepted_at) AS accepted_micros,
  toUnixTimestamp64Micro(processed_until) AS processed_micros,
  toUnixTimestamp64Micro(written_at) AS written_micros
FROM ingest_checkpoint
WHERE stream = {stream:String}
ORDER BY written_at, journal_txid, journal_seq

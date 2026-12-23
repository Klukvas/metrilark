SELECT path
FROM system.parts
WHERE database = currentDatabase()
  AND table = {table:String}
  AND active
  AND name IN
  (
    SELECT DISTINCT _part
    FROM events_raw_staging
    WHERE (journal_txid, journal_seq) > ({txid:UInt64}, {seq:Int64})
  )
ORDER BY path

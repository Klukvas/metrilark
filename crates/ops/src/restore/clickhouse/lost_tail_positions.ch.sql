-- ch-lint: allow-no-project: restore drill, admin credentials: reads the lost journal tail of one table over every project
SELECT DISTINCT journal_txid AS txid, journal_seq AS seq
FROM {table:Identifier}
WHERE journal_seq BETWEEN {seq_from:Int64} AND {seq_to:Int64}
  AND (journal_txid, journal_seq) > ({certified_txid:UInt64}, {certified_seq:Int64})
ORDER BY txid, seq

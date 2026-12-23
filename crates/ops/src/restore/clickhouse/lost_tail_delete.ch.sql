ALTER TABLE {table:Identifier}
DELETE WHERE journal_seq BETWEEN {seq_from:Int64} AND {seq_to:Int64}
  AND journal_seq IN {seqs:Array(Int64)}

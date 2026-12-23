-- Schema fingerprint of one ClickHouse database (4-07 S1; ADR-0008 п. 6).
-- The backup records it in .done.json; restore recomputes it after
-- `migrate-clickhouse --to N` and refuses to attach anything on a mismatch.
-- system.columns.type is not masked by query_masking_rules on 26.8.
-- engine_full carries TTL and SETTINGS, which neither the columns nor the
-- sorting key show; its string literals would be masked, so the stand check
-- asserts that no engine_full holds one ('[masked]').
-- Parameter: {db:String}. Output: one lowercase sha256 hex line.
SELECT lower(hex(SHA256(arrayStringConcat(arraySort(groupArray(line)), '\n'))))
FROM
(
    SELECT concat('column', '\t', table, '\t', name, '\t', type, '\t', toString(position)) AS line
    FROM system.columns
    WHERE database = {db:String}
    UNION ALL
    SELECT concat('table', '\t', name, '\t', engine, '\t', sorting_key, '\t', engine_full) AS line
    FROM system.tables
    WHERE database = {db:String}
)

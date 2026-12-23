SELECT table, mutation_id, command, is_done, notEmpty(latest_fail_reason) AS failed
FROM system.mutations
WHERE database = currentDatabase()
  AND table IN {tables:Array(String)}
  AND create_time >= toDateTime({since:Int64})
  AND arrayExists(needle -> position(command, needle) > 0, {needles:Array(String)})
ORDER BY table, mutation_id

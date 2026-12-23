SELECT table, mutation_id, notEmpty(latest_fail_reason) AS failed, toUnixTimestamp(create_time) AS created
FROM system.mutations
WHERE database = currentDatabase()
  AND NOT is_done
  AND table IN {tables:Array(String)}

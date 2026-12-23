SELECT is_done, notEmpty(latest_fail_reason) AS failed, toUnixTimestamp(create_time) AS created
FROM system.mutations
WHERE database = currentDatabase()
  AND table = {table:String}
  AND mutation_id = {id:String}

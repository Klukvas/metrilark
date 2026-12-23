SELECT table, partition_id
FROM system.detached_parts
WHERE database = currentDatabase()
  AND table IN {tables:Array(String)}

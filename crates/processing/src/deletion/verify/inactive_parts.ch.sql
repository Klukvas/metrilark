SELECT table, partition, data_version
FROM system.parts
WHERE database = currentDatabase()
  AND NOT active
  AND table IN {tables:Array(String)}

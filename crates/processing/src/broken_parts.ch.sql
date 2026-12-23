SELECT count() AS n
FROM system.detached_parts
WHERE database = currentDatabase()
  AND has({tables:Array(String)}, table)
  AND startsWith(name, {broken:String})

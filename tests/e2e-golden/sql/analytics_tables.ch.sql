SELECT name
FROM system.tables
WHERE database = currentDatabase()
  AND engine LIKE {engine:String}
  AND name != {ledger:String}
ORDER BY name

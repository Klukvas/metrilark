SELECT mutation_id
FROM system.mutations
WHERE database = currentDatabase()
  AND table = {table:String}

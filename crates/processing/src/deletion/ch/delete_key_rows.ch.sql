ALTER TABLE {table:Identifier}
DELETE IN PARTITION {partition:Date}
WHERE project_id = {project:UUID} AND cityHash64({column:Identifier}) = {key_hash:UInt64}

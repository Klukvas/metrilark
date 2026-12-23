ALTER TABLE {table:Identifier}
DELETE IN PARTITION {partition:Date}
WHERE project_id IN {projects:Array(UUID)}

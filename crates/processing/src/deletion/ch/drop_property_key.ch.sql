ALTER TABLE {table:Identifier}
UPDATE
  properties = mapFilter((k, v) -> cityHash64(k) != {key_hash:UInt64}, properties),
  redacted_keys = mapFilter((k, v) -> cityHash64(k) != {key_hash:UInt64}, redacted_keys),
  removed_keys = arrayFilter(k -> cityHash64(k) != {key_hash:UInt64}, removed_keys)
IN PARTITION {partition:Date}
WHERE project_id = {project:UUID}

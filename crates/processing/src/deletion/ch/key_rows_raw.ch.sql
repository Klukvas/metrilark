SELECT environment_id, analytic_date
FROM {table:Identifier}
WHERE project_id = {project:UUID}
  AND (arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, mapKeys(properties))
    OR arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, mapKeys(redacted_keys))
    OR arrayExists(k -> cityHash64(k) = {key_hash:UInt64}, removed_keys))
GROUP BY environment_id, analytic_date
ORDER BY analytic_date, environment_id

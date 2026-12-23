SELECT environment_id, analytic_date
FROM {table:Identifier}
WHERE project_id = {project:UUID}
  AND cityHash64({column:Identifier}) = {key_hash:UInt64}
GROUP BY environment_id, analytic_date
ORDER BY analytic_date, environment_id

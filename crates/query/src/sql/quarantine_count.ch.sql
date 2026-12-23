SELECT count() AS value
FROM quarantine
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND accepted_at >= toDateTime64({since:String}, 6, {tz:String})

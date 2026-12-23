SELECT *
FROM events_raw_staging FINAL
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND event_id = {event_id:String}
  AND toUnixTimestamp64Micro(accepted_at) = {accepted_micros:Int64}

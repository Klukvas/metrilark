SELECT
  environment_id,
  toString(source_class) AS source_class,
  event_id,
  toUnixTimestamp64Micro(accepted_at) AS accepted_micros,
  count() AS copies
FROM
(
  SELECT project_id, environment_id, source_class, event_id, accepted_at FROM events_raw
  UNION ALL
  SELECT project_id, environment_id, source_class, event_id, accepted_at FROM events_raw_staging
)
WHERE has({projects:Array(UUID)}, project_id)
GROUP BY environment_id, source_class, event_id, accepted_micros
ORDER BY environment_id, source_class, event_id, accepted_micros

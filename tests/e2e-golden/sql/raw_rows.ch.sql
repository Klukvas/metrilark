SELECT
  environment_id,
  toString(source_class) AS source_class,
  event_id,
  toUnixTimestamp64Micro(accepted_at) AS accepted_micros,
  toString(analytic_date) AS analytic_date,
  visitor_id,
  late,
  clock_skew,
  toString(browser) AS browser,
  toString(os) AS os,
  toString(device_type) AS device_type
FROM
(
  SELECT * FROM events_raw FINAL
  UNION ALL
  SELECT * FROM events_raw_staging FINAL
)
WHERE project_id = {project:UUID}
ORDER BY environment_id, source_class, event_id, accepted_micros

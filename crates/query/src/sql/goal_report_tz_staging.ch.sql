SELECT
  toDate(toTimeZone(accepted_at, {report_tz:String})) AS report_date,
  source_class,
  name,
  path,
  visitor_id,
  device_type,
  bill_class,
  count() AS events
FROM events_raw_staging FINAL
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}
  AND accepted_at >= toDateTime64({start:String}, 6, {utc:String})
  AND accepted_at < toDateTime64({end:String}, 6, {utc:String})
GROUP BY report_date, source_class, name, path, visitor_id, device_type, bill_class
SETTINGS
  do_not_merge_across_partitions_select_final = 1,
  optimize_move_to_prewhere_if_final = 1

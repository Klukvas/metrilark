SELECT
  source_class,
  event_id,
  accepted_at,
  analytic_date,
  batch_index,
  visitor_id,
  name,
  t_raw,
  path,
  device_type,
  bill_class
FROM events_raw_staging FINAL
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date = {day:Date}
SETTINGS
  do_not_merge_across_partitions_select_final = 1,
  optimize_move_to_prewhere_if_final = 1

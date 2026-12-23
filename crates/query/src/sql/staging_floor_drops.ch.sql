SELECT
  maxOrNull(partition_id) AS partition_id,
  maxOrNull(event_time) AS observed_at
FROM system.part_log
WHERE database = currentDatabase()
  AND table = {table:String}
  AND toString(event_type) = {event_type:String}
  AND toString(merge_reason) IN {reasons:Array(String)}

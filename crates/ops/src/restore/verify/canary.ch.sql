SELECT
  intDiv(toUnixTimestamp64Milli(occurred_at), 3600000) AS hour_index,
  count() AS total,
  uniqExact(intDiv(toUnixTimestamp64Milli(occurred_at), 60000)) AS minutes_seen,
  countIf(bill_class = {bill_class:String}
    AND source_class = {source_class:String}
    AND name = {name:String}
    AND modulo(toUnixTimestamp64Milli(occurred_at), 60000) = 0
    AND event_id = concat({event_id_prefix:String}, toString(intDiv(toUnixTimestamp64Milli(occurred_at), 60000)))) AS matching
FROM metrilark.events_raw_staging FINAL
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND occurred_at >= fromUnixTimestamp64Milli({start_ms:Int64})
  AND occurred_at < fromUnixTimestamp64Milli({end_ms:Int64})
GROUP BY hour_index
ORDER BY hour_index

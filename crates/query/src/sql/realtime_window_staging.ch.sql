-- 3-10 S6 realtime: the raw_day projection without the property columns
-- (realtime shows path and visit source only; F needs no properties).
-- The window's metric pageviews (metrics.md «Realtime», состав).
SELECT
  organization_id,
  project_id,
  environment_id,
  generation,
  source_class,
  event_id,
  accepted_at,
  analytic_date,
  project_tz,
  batch_index,
  journal_txid,
  journal_seq,
  ver,
  mapping_v,
  schema_version,
  cleaner_version,
  config_version,
  visitor_id,
  name,
  occurred_at,
  t_raw,
  late,
  clock_skew,
  host,
  path,
  referrer_host,
  referrer_source,
  utm_source,
  utm_medium,
  utm_campaign,
  utm_term,
  utm_content,
  ref,
  browser,
  os,
  browser_major,
  os_major,
  device_type,
  CAST(map() AS Map(LowCardinality(String), String)) AS properties,
  CAST(map() AS Map(LowCardinality(String), UInt16)) AS redacted_rules,
  CAST(map() AS Map(LowCardinality(String), UInt16)) AS redacted_keys,
  CAST([] AS Array(LowCardinality(String))) AS removed_keys,
  has_business_key,
  bill_class,
  arrayStringConcat(CAST([] AS Array(String))) AS pageview_id,
  toUInt32(0) AS engaged_ms
FROM events_raw_staging FINAL
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}
  AND accepted_at >= toDateTime64({start:String}, 6, {utc:String})
  AND accepted_at < toDateTime64({end:String}, 6, {utc:String})
  AND source_class = {source_class:String}
  AND name = {name:String}
  AND device_type != {bot:String}
  AND bill_class != {diagnostic:String}
SETTINGS
  do_not_merge_across_partitions_select_final = 1,
  optimize_move_to_prewhere_if_final = 1

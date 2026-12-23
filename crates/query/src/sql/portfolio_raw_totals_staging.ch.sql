-- 3-10 S7 portfolio (review M1, decision S7-11): the four counters of the
-- raw days (today, the paired «today» before `until`, dirty days) summed
-- in ClickHouse, one row per project-day, instead of shipping every event
-- to F. Bit-identical to F's agg_day for these counters: metric events are
-- neither bot nor diagnostic; visitors are the distinct visitor_id of
-- browser metric events, pageviews browser `pageview`, events the other
-- browser events, server_events the server ones. `keys` is one
-- (project, environment, generation, date) per day in a bounded chunk,
-- `cuts` its exclusive `accepted_at` bound at the same position.
-- raw_rows counts every row read, for the portfolio's cumulative budget.
-- The aliases are prefixed `is_`: events_raw has a `browser` column, which
-- shadows a WITH alias of that name inside a subquery.
WITH
  device_type != {bot:String} AND bill_class != {diagnostic:String} AS is_metric_event,
  source_class = {browser:String} AS is_browser_event
SELECT
  project_id,
  analytic_date,
  count() AS raw_rows,
  uniqExactIf(visitor_id, is_metric_event AND is_browser_event) AS visitors,
  countIf(is_metric_event AND is_browser_event AND name = {pageview:String}) AS pageviews,
  countIf(is_metric_event AND is_browser_event AND name != {pageview:String}) AS events,
  countIf(is_metric_event AND source_class = {server:String}) AS server_events
FROM events_raw_staging FINAL
WHERE (project_id, environment_id, generation, analytic_date)
    IN {keys:Array(Tuple(UUID, UUID, UInt64, Date))}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}
  AND accepted_at < toDateTime64(
    {cuts:Array(String)}[indexOf(
      {keys:Array(Tuple(UUID, UUID, UInt64, Date))},
      (project_id, environment_id, generation, analytic_date)
    )],
    6,
    {utc:String}
  )
GROUP BY project_id, analytic_date
SETTINGS
  do_not_merge_across_partitions_select_final = 1,
  optimize_move_to_prewhere_if_final = 1

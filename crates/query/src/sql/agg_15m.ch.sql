SELECT
  analytic_date,
  bucket_utc,
  pageviews,
  events,
  server_events,
  visits,
  visit_pageviews,
  bounces,
  duration_us
FROM agg_15m
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}

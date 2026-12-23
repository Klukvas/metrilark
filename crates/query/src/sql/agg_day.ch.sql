SELECT
  analytic_date,
  visitors,
  visits,
  pageviews,
  events,
  server_events,
  visit_pageviews,
  bounces,
  duration_us
FROM agg_day
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}

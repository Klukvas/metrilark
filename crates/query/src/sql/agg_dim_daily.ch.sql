SELECT
  analytic_date,
  source_class,
  value,
  events,
  pageviews,
  visits,
  visit_pageviews,
  bounces,
  duration_us,
  visitor_days,
  engaged_ms,
  engaged_pageviews
FROM agg_dim_daily
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}
  AND dimension = {dimension:String}

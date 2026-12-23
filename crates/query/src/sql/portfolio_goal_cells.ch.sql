-- 3-10 S7 portfolio: the cell of each project's primary goal per day. `goals`
-- is one (project, environment, generation, dimension, source_class, value)
-- per project with a primary goal.
SELECT
  project_id,
  analytic_date,
  source_class,
  value,
  events,
  pageviews,
  visitor_days,
  pageview_visitor_days
FROM agg_dim_daily
WHERE (project_id, environment_id, generation, dimension, source_class, value)
    IN {goals:Array(Tuple(UUID, UUID, UInt64, String, String, String))}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}

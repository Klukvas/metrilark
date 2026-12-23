-- 3-10 S7 portfolio: the four counters of PortfolioProject.metrics per
-- project and day, nothing else (visits, bounces and duration are not shown).
SELECT
  project_id,
  analytic_date,
  visitors,
  pageviews,
  events,
  server_events
FROM agg_day
WHERE (project_id, environment_id, generation) IN {scopes:Array(Tuple(UUID, UUID, UInt64))}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}

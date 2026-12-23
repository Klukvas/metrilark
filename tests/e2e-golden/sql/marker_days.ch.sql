SELECT DISTINCT
  environment_id,
  toString(analytic_date) AS day,
  metrics_v
FROM agg_day
WHERE project_id = {project:UUID}
ORDER BY environment_id, day, metrics_v

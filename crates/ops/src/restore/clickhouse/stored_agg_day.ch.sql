SELECT metrics_v, visitors, visits, pageviews, events, server_events
FROM agg_day
WHERE project_id = {project:UUID} AND environment_id = {environment:UUID} AND analytic_date = {day:Date}
ORDER BY built_at DESC
LIMIT 1

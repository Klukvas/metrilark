-- ch-lint: allow-no-project: restore drill, admin credentials: the earliest agg_day date of every project
SELECT project_id, min(analytic_date) AS floor
FROM agg_day
GROUP BY project_id
ORDER BY project_id

-- ch-lint: allow-no-project: restore drill, admin credentials: days closed in a time window, every project
SELECT DISTINCT project_id, environment_id, analytic_date
FROM agg_day
WHERE built_at > {from:DateTime} AND built_at <= {to:DateTime}
ORDER BY project_id, environment_id, analytic_date

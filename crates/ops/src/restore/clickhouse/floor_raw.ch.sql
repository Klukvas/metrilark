-- ch-lint: allow-no-project: restore drill, admin credentials: the earliest raw date of every project
SELECT project_id, min(analytic_date) AS floor
FROM events_raw
GROUP BY project_id
ORDER BY project_id

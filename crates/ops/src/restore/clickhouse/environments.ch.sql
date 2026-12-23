-- ch-lint: allow-no-project: restore drill, admin credentials: every (project, environment) pair in the store
SELECT DISTINCT project_id, environment_id
FROM (
  SELECT project_id, environment_id FROM events_raw
  UNION ALL
  SELECT project_id, environment_id FROM agg_day
)
ORDER BY project_id, environment_id

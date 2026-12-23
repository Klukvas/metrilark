SELECT
  kind,
  key,
  sum(value) AS value
FROM diag_daily
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}
GROUP BY kind, key

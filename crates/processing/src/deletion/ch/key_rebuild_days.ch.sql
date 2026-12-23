SELECT environment_id, analytic_date
FROM
(
    SELECT environment_id, analytic_date
    FROM agg_dim_daily
    WHERE project_id = {project:UUID} AND cityHash64(dimension) = {dimension_hash:UInt64}
    UNION ALL
    SELECT environment_id, analytic_date
    FROM diag_daily
    WHERE project_id = {project:UUID} AND cityHash64(key) = {key_hash:UInt64}
)
WHERE (environment_id, analytic_date) IN (
    SELECT environment_id, analytic_date FROM events_raw WHERE project_id = {project:UUID}
)
GROUP BY environment_id, analytic_date
ORDER BY analytic_date, environment_id

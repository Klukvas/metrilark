-- ch-lint: allow-org-scope: deletion job lists the projects of one organization
SELECT DISTINCT toString(project_id) AS project
FROM
(
    SELECT project_id FROM events_raw WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM events_raw_staging WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM visits WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM agg_day WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM agg_15m WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM agg_dim_daily WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM diag_daily WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM diag_purge WHERE organization_id = {organization:UUID}
    UNION ALL
    SELECT project_id FROM quarantine WHERE organization_id = {organization:UUID}
)

SELECT
    toDate(accepted_at) AS partition,
    organization_id,
    environment_id,
    generation,
    analytic_date,
    groupUniqArray(event_id) AS event_ids
FROM quarantine
WHERE project_id = {project:UUID}
  AND position(payload, {needle:String}) > 0
GROUP BY partition, organization_id, environment_id, generation, analytic_date
ORDER BY partition, environment_id, analytic_date

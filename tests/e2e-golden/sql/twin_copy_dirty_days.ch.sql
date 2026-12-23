INSERT INTO dirty_days
SELECT * REPLACE (
  {twin:UUID} AS project_id,
  arrayElement({to:Array(UUID)}, indexOf({from:Array(UUID)}, environment_id)) AS environment_id
)
FROM
(
  -- Filtered before the REPLACE: its aliases shadow the columns in WHERE.
  SELECT *
  FROM dirty_days
  WHERE project_id = {project:UUID}
)

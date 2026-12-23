INSERT INTO events_raw
SELECT * REPLACE (
  {twin:UUID} AS project_id,
  arrayElement({to:Array(UUID)}, indexOf({from:Array(UUID)}, environment_id)) AS environment_id
)
FROM
(
  -- Filtered before the REPLACE: its aliases shadow the columns in WHERE.
  SELECT *
  FROM events_raw FINAL
  WHERE project_id = {project:UUID}
)

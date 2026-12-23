SELECT toUInt8(1) AS source, environment_id, toString(analytic_date) AS day
FROM events_raw FINAL
WHERE project_id = {project:UUID}
GROUP BY environment_id, analytic_date
UNION ALL
SELECT toUInt8(2) AS source, environment_id, toString(analytic_date) AS day
FROM dirty_days
WHERE project_id = {project:UUID}
GROUP BY environment_id, analytic_date
UNION ALL
SELECT toUInt8(3) AS source, environment_id, toString(analytic_date) AS day
FROM agg_day
WHERE project_id = {project:UUID}
GROUP BY environment_id, analytic_date
UNION ALL
SELECT toUInt8(4) AS source, dirty.environment_id AS environment_id, toString(dirty.analytic_date) AS day
FROM
(
  SELECT environment_id, analytic_date, max((journal_epoch, journal_txid, journal_seq)) AS cursor
  FROM dirty_days
  WHERE project_id = {project:UUID}
  GROUP BY environment_id, analytic_date
) AS dirty
LEFT JOIN
(
  SELECT environment_id, analytic_date, max((source_epoch, source_txid, source_seq)) AS cursor,
         toUInt8(1) AS marked
  FROM agg_day
  WHERE project_id = {project:UUID}
    AND metrics_v = {metrics_v:UInt16}
  GROUP BY environment_id, analytic_date
) AS built
  ON built.environment_id = dirty.environment_id
 AND built.analytic_date = dirty.analytic_date
WHERE built.marked = 0 OR built.cursor < dirty.cursor
SETTINGS join_use_nulls = 0

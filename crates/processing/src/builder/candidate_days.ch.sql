-- ch-lint: allow-no-project: worker builder: finds dirty days of every project; the builder then works one project-day at a time
SELECT
  dirty.project_id AS project_id,
  dirty.environment_id AS environment_id,
  dirty.analytic_date AS analytic_date
FROM
(
  SELECT
    project_id,
    environment_id,
    analytic_date,
    max((journal_epoch, journal_txid, journal_seq)) AS cursor
  FROM metrilark.dirty_days
  WHERE analytic_date <= {closed_through:Date}
    AND (analytic_date, project_id, environment_id)
        > ({after_date:Date}, {after_project:UUID}, {after_environment:UUID})
  GROUP BY project_id, environment_id, analytic_date
) AS dirty
LEFT JOIN
(
  SELECT
    project_id,
    environment_id,
    analytic_date,
    max((source_epoch, source_txid, source_seq)) AS cursor,
    toUInt8(1) AS marked
  FROM metrilark.agg_day
  WHERE metrics_v = {metrics_v:UInt16}
    AND (project_id, environment_id, analytic_date) IN
        (SELECT project_id, environment_id, analytic_date FROM metrilark.dirty_days)
  GROUP BY project_id, environment_id, analytic_date
) AS built
  ON built.project_id = dirty.project_id
 AND built.environment_id = dirty.environment_id
 AND built.analytic_date = dirty.analytic_date
WHERE built.marked = 0 OR built.cursor < dirty.cursor
ORDER BY analytic_date, project_id, environment_id
LIMIT {page:UInt64}
SETTINGS join_use_nulls = 0

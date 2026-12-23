-- 3-10 S7 portfolio: the latest dirty cursor per project and day (dirty_days
-- carries no generation; `pairs` is one (project, environment) per project).
SELECT
  project_id,
  analytic_date,
  tupleElement(c, 1) AS journal_epoch,
  tupleElement(c, 2) AS journal_txid,
  tupleElement(c, 3) AS journal_seq
FROM
(
  SELECT
    project_id,
    analytic_date,
    max((journal_epoch, journal_txid, journal_seq)) AS c
  FROM dirty_days
  WHERE (project_id, environment_id) IN {pairs:Array(Tuple(UUID, UUID))}
    AND analytic_date >= {from:Date}
    AND analytic_date <= {to:Date}
  GROUP BY project_id, analytic_date
)
ORDER BY project_id, analytic_date

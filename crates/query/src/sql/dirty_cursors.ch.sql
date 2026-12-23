SELECT
  analytic_date,
  tupleElement(c, 1) AS journal_epoch,
  tupleElement(c, 2) AS journal_txid,
  tupleElement(c, 3) AS journal_seq
FROM
(
  SELECT
    analytic_date,
    max((journal_epoch, journal_txid, journal_seq)) AS c
  FROM dirty_days
  WHERE project_id = {project:UUID}
    AND environment_id = {environment:UUID}
    AND analytic_date >= {from:Date}
    AND analytic_date <= {to:Date}
  GROUP BY analytic_date
)
ORDER BY analytic_date

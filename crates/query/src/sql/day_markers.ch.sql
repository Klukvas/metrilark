SELECT
  analytic_date,
  metrics_v,
  source_epoch,
  source_txid,
  source_seq,
  events
FROM agg_day
WHERE project_id = {project:UUID}
  AND environment_id = {environment:UUID}
  AND generation = {generation:UInt64}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}
ORDER BY analytic_date

-- 3-10 S7 portfolio: the day markers of every active project in one read.
-- `scopes` holds one (project, environment, generation) per project: at
-- most the organization's project limit, never a list from the request.
SELECT
  project_id,
  analytic_date,
  metrics_v,
  source_epoch,
  source_txid,
  source_seq,
  events
FROM agg_day
WHERE (project_id, environment_id, generation) IN {scopes:Array(Tuple(UUID, UUID, UInt64))}
  AND analytic_date >= {from:Date}
  AND analytic_date <= {to:Date}
ORDER BY project_id, analytic_date

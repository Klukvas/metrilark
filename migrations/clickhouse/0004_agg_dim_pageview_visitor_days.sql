-- 3-10 S10d: visitor-days with a pageview in the cell — the conversion of a
-- pageview goal (metrics.md «Цели и конверсия»). `visitor_days` counts any
-- event with the value, so a custom event on a goal's page inflated it.
-- Rows built before this migration read 0 until the builder rebuilds their
-- day: stands built earlier are rebuilt or discarded (4-06), metrics_v stays 1.
ALTER TABLE agg_dim_daily
  ADD COLUMN IF NOT EXISTS pageview_visitor_days UInt64 DEFAULT 0 AFTER visitor_days;

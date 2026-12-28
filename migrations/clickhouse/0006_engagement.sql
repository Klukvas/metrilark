-- ADR-0011: time on page. An engagement signal is a row of its own that names
-- its pageview (`pageview_id`) and carries the cumulative visible time of that
-- pageview (`engaged_ms`); an ordinary event keeps both defaults.
-- `agg_dim_daily` stores, per cell, the longest report of every reported
-- pageview summed (`engaged_ms`) and how many pageviews have one
-- (`engaged_pageviews`). Exact counters, so no metrics_v change.
-- Columns are only added, with defaults: a worker of the previous release
-- names its own columns in every INSERT and keeps writing, and days built
-- before this migration read 0 (no backfill: nobody measured them).
ALTER TABLE events_raw
  ADD COLUMN IF NOT EXISTS pageview_id String DEFAULT '' AFTER bill_class,
  ADD COLUMN IF NOT EXISTS engaged_ms UInt32 DEFAULT 0 AFTER pageview_id;
ALTER TABLE events_raw_staging
  ADD COLUMN IF NOT EXISTS pageview_id String DEFAULT '' AFTER bill_class,
  ADD COLUMN IF NOT EXISTS engaged_ms UInt32 DEFAULT 0 AFTER pageview_id;
ALTER TABLE agg_dim_daily
  ADD COLUMN IF NOT EXISTS engaged_ms UInt64 DEFAULT 0 AFTER pageview_visitor_days,
  ADD COLUMN IF NOT EXISTS engaged_pageviews UInt64 DEFAULT 0 AFTER engaged_ms;

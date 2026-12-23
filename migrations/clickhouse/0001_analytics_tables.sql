-- ClickHouse analytics tables (data-model.md § ClickHouse — аналитика).
-- Unqualified names: the migrate runner sets the database.
-- Ledger table `_metrilark_ch_migrations` is created by the runner, not here.

CREATE TABLE IF NOT EXISTS events_raw (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  source_class Enum8('public_browser' = 1, 'trusted_server' = 2),
  event_id String,
  accepted_at DateTime64(6, 'UTC'),
  analytic_date Date,
  project_tz LowCardinality(String),
  batch_index UInt16,
  journal_txid UInt64,
  journal_seq Int64,
  ver UInt64,
  mapping_v UInt16,
  schema_version UInt8,
  cleaner_version UInt16,
  config_version UInt32,
  visitor_id Nullable(UInt64),
  name LowCardinality(String),
  occurred_at DateTime64(3, 'UTC'),
  t_raw DateTime64(6, 'UTC'),
  late Bool,
  clock_skew Bool,
  host LowCardinality(String),
  path String,
  referrer_host LowCardinality(String),
  referrer_source LowCardinality(String),
  utm_source LowCardinality(String),
  utm_medium LowCardinality(String),
  utm_campaign LowCardinality(String),
  utm_term String,
  utm_content String,
  ref String,
  browser LowCardinality(String),
  os LowCardinality(String),
  browser_major UInt16,
  os_major UInt16,
  device_type Enum8('unknown' = 0, 'desktop' = 1, 'mobile' = 2, 'tablet' = 3, 'bot' = 4),
  properties Map(LowCardinality(String), String),
  redacted_rules Map(LowCardinality(String), UInt16),
  redacted_keys Map(LowCardinality(String), UInt16),
  removed_keys Array(LowCardinality(String)),
  has_business_key Bool,
  bill_class Enum8('billable' = 1, 'bot' = 2, 'diagnostic' = 3)
) ENGINE = ReplacingMergeTree(ver)
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, analytic_date, ifNull(visitor_id, 0), accepted_at, batch_index, event_id, source_class)
TTL analytic_date + INTERVAL 13 MONTH
SETTINGS non_replicated_deduplication_window = 0, ttl_only_drop_parts = 1, fsync_after_insert = 1, fsync_part_directory = 1;

CREATE TABLE IF NOT EXISTS events_raw_staging AS events_raw
ENGINE = ReplacingMergeTree(ver)
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, analytic_date, ifNull(visitor_id, 0), accepted_at, batch_index, event_id, source_class)
TTL analytic_date + INTERVAL 7 DAY
SETTINGS non_replicated_deduplication_window = 0, ttl_only_drop_parts = 1, fsync_after_insert = 1, fsync_part_directory = 1;

CREATE TABLE IF NOT EXISTS visits (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  analytic_date Date,
  metrics_v UInt16,
  visitor_id UInt64,
  visit_no UInt16,
  t_first DateTime64(6, 'UTC'),
  t_last DateTime64(6, 'UTC'),
  events UInt32,
  pageviews UInt32,
  is_bounce Bool,
  duration_us UInt64,
  entry_path String,
  exit_path String,
  referrer_host LowCardinality(String),
  referrer_source LowCardinality(String),
  utm_source LowCardinality(String),
  utm_medium LowCardinality(String),
  utm_campaign LowCardinality(String),
  utm_term String,
  utm_content String,
  ref String,
  browser LowCardinality(String),
  os LowCardinality(String),
  device_type Enum8('unknown' = 0, 'desktop' = 1, 'mobile' = 2, 'tablet' = 3, 'bot' = 4),
  paths Array(String),
  event_names Array(LowCardinality(String))
) ENGINE = MergeTree
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, analytic_date, visitor_id, visit_no)
TTL analytic_date + INTERVAL 13 MONTH
SETTINGS ttl_only_drop_parts = 1;

CREATE TABLE IF NOT EXISTS agg_day (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  analytic_date Date,
  metrics_v UInt16,
  source_epoch UInt32,
  source_txid UInt64,
  source_seq Int64,
  built_at DateTime,
  visitors UInt64,
  visits UInt64,
  pageviews UInt64,
  events UInt64,
  server_events UInt64,
  visit_pageviews UInt64,
  bounces UInt64,
  duration_us UInt64
) ENGINE = MergeTree
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, analytic_date)
TTL analytic_date + INTERVAL 25 MONTH
SETTINGS ttl_only_drop_parts = 1;

CREATE TABLE IF NOT EXISTS agg_15m (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  analytic_date Date,
  metrics_v UInt16,
  bucket_utc DateTime('UTC'),
  pageviews UInt64,
  events UInt64,
  server_events UInt64,
  visits UInt64,
  visit_pageviews UInt64,
  bounces UInt64,
  duration_us UInt64
) ENGINE = MergeTree
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, bucket_utc)
TTL analytic_date + INTERVAL 25 MONTH
SETTINGS ttl_only_drop_parts = 1;

CREATE TABLE IF NOT EXISTS agg_dim_daily (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  analytic_date Date,
  metrics_v UInt16,
  dimension LowCardinality(String),
  source_class Enum8('public_browser' = 1, 'trusted_server' = 2),
  value String,
  events UInt64,
  pageviews UInt64,
  visits UInt64,
  visit_pageviews UInt64,
  bounces UInt64,
  duration_us UInt64,
  visitor_days UInt64
) ENGINE = MergeTree
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, dimension, analytic_date, source_class, value)
TTL analytic_date + INTERVAL 25 MONTH
SETTINGS ttl_only_drop_parts = 1;

CREATE TABLE IF NOT EXISTS diag_daily (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  analytic_date Date,
  kind LowCardinality(String),
  key LowCardinality(String),
  value UInt64
) ENGINE = MergeTree
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, analytic_date, kind, key)
TTL analytic_date + INTERVAL 90 DAY
SETTINGS ttl_only_drop_parts = 1;

CREATE TABLE IF NOT EXISTS diag_purge (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  analytic_date Date,
  kind LowCardinality(String),
  value UInt64,
  at DateTime
) ENGINE = MergeTree
PARTITION BY analytic_date
ORDER BY (project_id, environment_id, analytic_date, kind)
TTL analytic_date + INTERVAL 90 DAY
SETTINGS ttl_only_drop_parts = 1;

CREATE TABLE IF NOT EXISTS dirty_days (
  project_id UUID,
  environment_id UUID,
  analytic_date Date,
  journal_epoch UInt32,
  journal_txid UInt64,
  journal_seq Int64,
  inserted_at DateTime
) ENGINE = MergeTree
PARTITION BY toDate(inserted_at)
ORDER BY (project_id, environment_id, analytic_date)
TTL inserted_at + INTERVAL 7 DAY
SETTINGS ttl_only_drop_parts = 1, fsync_after_insert = 1, fsync_part_directory = 1;

CREATE TABLE IF NOT EXISTS ingest_checkpoint (
  dataset_id UUID,
  activation_id UUID,
  stream LowCardinality(String),
  journal_epoch UInt32,
  position_kind Enum8('bootstrap_bottom' = 0, 'known' = 1, 'restored_missing' = 2),
  journal_txid Nullable(UInt64),
  journal_seq Nullable(Int64),
  accepted_at Nullable(DateTime64(6, 'UTC')),
  processed_until DateTime64(6, 'UTC'),
  written_at DateTime64(6, 'UTC'),
  CONSTRAINT checkpoint_epoch CHECK journal_epoch BETWEEN 1 AND 8388607,
  CONSTRAINT checkpoint_position CHECK
    (position_kind = 'bootstrap_bottom' AND isNull(journal_txid) AND isNull(journal_seq) AND isNull(accepted_at)) OR
    (position_kind = 'known' AND ifNull(journal_txid, 0) > 0 AND ifNull(journal_seq, 0) > 0 AND isNotNull(accepted_at)) OR
    (position_kind = 'restored_missing' AND ifNull(journal_txid, 0) > 0 AND ifNull(journal_seq, 0) > 0 AND isNull(accepted_at))
) ENGINE = MergeTree
PARTITION BY toDate(written_at)
ORDER BY (stream, written_at)
TTL toDateTime(written_at) + INTERVAL 7 DAY
SETTINGS ttl_only_drop_parts = 1, fsync_after_insert = 1, fsync_part_directory = 1;

CREATE TABLE IF NOT EXISTS quarantine (
  organization_id UUID,
  project_id UUID,
  environment_id UUID,
  generation UInt64,
  source_class Enum8('public_browser' = 1, 'trusted_server' = 2),
  event_id String,
  accepted_at DateTime64(6, 'UTC'),
  analytic_date Date,
  journal_epoch UInt32,
  journal_txid UInt64,
  journal_seq Int64,
  ver UInt64,
  mapping_v UInt16,
  error_code LowCardinality(String),
  bill_class Enum8('billable' = 1, 'bot' = 2, 'diagnostic' = 3),
  field_path String,
  payload String
) ENGINE = ReplacingMergeTree(ver)
PARTITION BY toDate(accepted_at)
ORDER BY (project_id, environment_id, source_class, event_id, accepted_at)
TTL toDate(accepted_at) + INTERVAL 14 DAY
SETTINGS ttl_only_drop_parts = 1, non_replicated_deduplication_window = 0, fsync_after_insert = 1, fsync_part_directory = 1;

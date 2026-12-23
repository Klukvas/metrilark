-- 4-07 S20: the kept staging raw floor (ADR-0006, «Дополнение 3-10 S10c»,
-- finding B2-8). system.part_log lives 30 days; once a staging environment is
-- quiet longer, its TTL drops leave the log and the floor would fall back.
-- Once a day `maint` appends the newest floor it saw there with the drop's
-- time; restore step 13 appends an `unknown_since` row under `metrilark`.
-- Rows are only appended, reports take maxima. A row a day: no TTL.
CREATE TABLE IF NOT EXISTS staging_raw_floor (
  floor_date Date,
  observed_at DateTime('UTC'),
  unknown_since Nullable(DateTime('UTC'))
) ENGINE = MergeTree
ORDER BY (floor_date, observed_at);

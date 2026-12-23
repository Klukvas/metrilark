-- ch-lint: allow-no-project: staging_raw_floor is a global table without a tenant column
-- Aliases differ from the column names: ClickHouse resolves an alias before
-- a column, so naming max(unknown_since) after its column would turn the
-- isNull(unknown_since) above into an aggregate inside an aggregate (184).
SELECT
  max(if(isNull(unknown_since), floor_date, NULL)) AS kept_floor_date,
  max(if(isNull(unknown_since), observed_at, NULL)) AS kept_observed_at,
  max(unknown_since) AS last_unknown_since
FROM staging_raw_floor

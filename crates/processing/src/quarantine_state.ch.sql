-- ch-lint: allow-no-project: worker health gauge: count and age of the whole quarantine, no rows leave the worker
SELECT
  count() AS n,
  toInt64(toUnixTimestamp(min(accepted_at))) AS oldest_unix
FROM quarantine

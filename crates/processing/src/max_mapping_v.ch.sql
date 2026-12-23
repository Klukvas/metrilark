-- ch-lint: allow-no-project: worker start-up: one maximum mapping version over every tenant, no rows leave the worker
SELECT greatest(
  coalesce((SELECT max(mapping_v) FROM events_raw), 0),
  coalesce((SELECT max(mapping_v) FROM events_raw_staging), 0),
  coalesce((SELECT max(mapping_v) FROM quarantine), 0)
) AS v

-- ch-lint: allow-org-scope: billing ledger, one organization per call; run by the worker reconcile and the restore ledger check
SELECT
  organization_id,
  project_id,
  environment_id,
  toStartOfHour(accepted_at) AS hour_utc,
  count() AS units
FROM
(
  SELECT
    organization_id,
    project_id,
    environment_id,
    accepted_at
  FROM events_raw FINAL
  WHERE organization_id = {organization:UUID}
    AND accepted_at >= toDateTime64({from_hour:String}, 6, {tz:String})
    AND accepted_at < toDateTime64({to_hour:String}, 6, {tz:String})
    AND bill_class = {billable:String}

  UNION ALL

  SELECT
    organization_id,
    project_id,
    environment_id,
    accepted_at
  FROM quarantine FINAL
  WHERE organization_id = {organization:UUID}
    AND accepted_at >= toDateTime64({from_hour:String}, 6, {tz:String})
    AND accepted_at < toDateTime64({to_hour:String}, 6, {tz:String})
    AND bill_class = {billable:String}
    AND env_kind = {production:String}
)
GROUP BY
  organization_id,
  project_id,
  environment_id,
  hour_utc
ORDER BY
  hour_utc,
  project_id,
  environment_id
SETTINGS
  do_not_merge_across_partitions_select_final = 1,
  optimize_move_to_prewhere_if_final = 1

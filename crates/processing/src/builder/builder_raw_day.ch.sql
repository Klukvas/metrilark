SELECT
  organization_id, project_id, environment_id, generation, source_class, event_id,
  accepted_at, analytic_date, project_tz, batch_index, journal_txid, journal_seq,
  ver, mapping_v, schema_version, cleaner_version, config_version, visitor_id, name,
  occurred_at, t_raw, late, clock_skew, host, path, referrer_host, referrer_source,
  utm_source, utm_medium, utm_campaign, utm_term, utm_content, ref, browser, os,
  browser_major, os_major, device_type, properties, redacted_rules, redacted_keys,
  removed_keys, has_business_key, bill_class, pageview_id, engaged_ms
FROM metrilark.events_raw FINAL
WHERE analytic_date = toDate({day:String})
  AND project_id = {project:UUID}
  AND environment_id = {environment:UUID}
SETTINGS do_not_merge_across_partitions_select_final = 1,
         optimize_move_to_prewhere_if_final = 1

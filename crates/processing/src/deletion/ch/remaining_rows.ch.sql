SELECT
    ifNull((SELECT count() FROM events_raw WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM events_raw_staging WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM visits WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM agg_day WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM agg_15m WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM agg_dim_daily WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM diag_daily WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM diag_purge WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM dirty_days WHERE project_id IN {projects:Array(UUID)}), 0)
  + ifNull((SELECT count() FROM quarantine WHERE project_id IN {projects:Array(UUID)}), 0) AS rows

-- 3-10 S7 portfolio (review M1, decision S7-11): the primary goal's cell
-- of each raw day, counted in ClickHouse the way F builds agg_dim for the
-- goal's dimension (`path` or `name`), one row per project-day:
-- * value_events — metric events with the goal's value (any source), and
--   ranked_before — values F ranks ahead of it (more metric events; on a
--   tie a non-empty value smaller by bytes). F keeps the value by name only
--   when ranked_before is under the dimension's cap; the caller decides.
-- * browser_pageviews / browser_events / server_events — the goal value's
--   metric events by source, as the event pass of F counts its cells.
-- * visitor_days — distinct visitor_id of browser metric events with the
--   value: F's visits hold exactly those events, one visitor each.
-- * pageview_visitor_days — those of them with a browser pageview of the
--   value: a pageview goal's conversion counts only pageviews (3-10 S10d).
-- Per-visitor groups exist for the goal value only, so no uniq state per
-- value. `keys`, `cuts`, `dimensions` and `goal_values` are parallel
-- arrays, one entry per day of a bounded chunk.
-- The aliases are prefixed `is_`: events_raw has a `browser` column, which
-- shadows a WITH alias of that name inside a subquery.
WITH
  device_type != {bot:String} AND bill_class != {diagnostic:String} AS is_metric_event,
  source_class = {browser:String} AS is_browser_event
SELECT
  any(project_id) AS project_id,
  any(analytic_date) AS analytic_date,
  any(goal_count) AS value_events,
  countIf(
    value_metric_events > 0
    AND (
      value_metric_events > goal_count
      OR (
        value_metric_events = goal_count
        AND notEmpty(dim_value)
        AND (empty(goal_value) OR dim_value < goal_value)
      )
    )
  ) AS ranked_before,
  sumIf(value_browser_pageviews, dim_value = goal_value) AS browser_pageviews,
  sumIf(value_browser_events, dim_value = goal_value) AS browser_events,
  sumIf(value_server_events, dim_value = goal_value) AS server_events,
  sumIf(value_visitors, dim_value = goal_value) AS visitor_days,
  sumIf(value_pageview_visitors, dim_value = goal_value) AS pageview_visitor_days
FROM (
  SELECT
    slot,
    project_id,
    analytic_date,
    dim_value,
    goal_value,
    value_metric_events,
    value_browser_pageviews,
    value_browser_events,
    value_server_events,
    value_visitors,
    value_pageview_visitors,
    sum(if(dim_value = goal_value, value_metric_events, 0))
      OVER (PARTITION BY slot) AS goal_count
  FROM (
    SELECT
      slot,
      any(project_id) AS project_id,
      any(analytic_date) AS analytic_date,
      dim_value,
      any(goal_value) AS goal_value,
      sum(metric_events) AS value_metric_events,
      sum(browser_pageviews) AS value_browser_pageviews,
      sum(browser_events) AS value_browser_events,
      sum(server_events) AS value_server_events,
      countIf(isNotNull(goal_visitor)) AS value_visitors,
      countIf(isNotNull(goal_visitor) AND browser_pageviews > 0) AS value_pageview_visitors
    FROM (
      SELECT
        slot,
        any(project_id) AS project_id,
        any(analytic_date) AS analytic_date,
        dim_value,
        any(goal_value) AS goal_value,
        goal_visitor,
        countIf(is_metric_event) AS metric_events,
        countIf(is_metric_event AND is_browser_event AND name = {pageview:String}) AS browser_pageviews,
        countIf(is_metric_event AND is_browser_event AND name != {pageview:String}) AS browser_events,
        countIf(is_metric_event AND source_class = {server:String}) AS server_events
      FROM (
        SELECT
          project_id,
          analytic_date,
          visitor_id,
          name,
          source_class,
          device_type,
          bill_class,
          indexOf(
            {keys:Array(Tuple(UUID, UUID, UInt64, Date))},
            (project_id, environment_id, generation, analytic_date)
          ) AS slot,
          {goal_values:Array(String)}[slot] AS goal_value,
          if(
            {dimensions:Array(String)}[slot] = {path_dimension:String},
            path,
            CAST(name AS String)
          ) AS dim_value,
          if(
            dim_value = goal_value AND is_metric_event AND is_browser_event,
            visitor_id,
            NULL
          ) AS goal_visitor
        FROM events_raw_staging FINAL
        WHERE (project_id, environment_id, generation, analytic_date)
            IN {keys:Array(Tuple(UUID, UUID, UInt64, Date))}
          AND analytic_date >= {from:Date}
          AND analytic_date <= {to:Date}
          AND accepted_at < toDateTime64({cuts:Array(String)}[slot], 6, {utc:String})
      )
      GROUP BY slot, dim_value, goal_visitor
    )
    GROUP BY slot, dim_value
  )
)
GROUP BY slot
SETTINGS
  do_not_merge_across_partitions_select_final = 1,
  optimize_move_to_prewhere_if_final = 1

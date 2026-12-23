INSERT INTO agg_day
SELECT * REPLACE ({metrics_v:UInt16} AS metrics_v)
FROM agg_day_e2e_saved

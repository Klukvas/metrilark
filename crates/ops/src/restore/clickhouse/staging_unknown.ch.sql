INSERT INTO staging_raw_floor (floor_date, observed_at, unknown_since)
SELECT toDate(now()), now(), now()

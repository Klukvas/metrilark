INSERT INTO staging_raw_floor (floor_date, observed_at)
SELECT {floor:Date}, toDateTime({observed_at:UInt32})

-- A 400 ms adapter deadline does not stop the backend holding its connection.
-- Future quota_seed (2-03) must use SET LOCAL for its own statement timeout.
ALTER ROLE cp_ingest SET statement_timeout = '1s';

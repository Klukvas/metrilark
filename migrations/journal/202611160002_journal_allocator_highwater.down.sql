-- Removes only the S2 routines; S1 data and objects are left to the S1 down step.
DROP FUNCTION journal.install_generation_bounds(integer);
DROP FUNCTION journal.quota_usage_hourly(timestamptz, timestamptz, uuid);
DROP FUNCTION journal.commit_processing(uuid, uuid, integer, xid8, bigint, xid8, bigint, timestamptz, timestamptz, bigint, xid8, uuid, jsonb);
DROP FUNCTION journal.publish_generation(integer, uuid);
DROP FUNCTION journal.reserve_generation(integer, uuid, uuid, uuid, jsonb);
DROP FUNCTION journal.register_candidate(integer, uuid, uuid, text, uuid, uuid);

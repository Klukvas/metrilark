-- Removes only the 4-06 S7 purge routines. Leaves, rows and roles stay.
DROP FUNCTION IF EXISTS journal.purge_batch(text, timestamptz, uuid, uuid, uuid[], integer);
DROP FUNCTION IF EXISTS journal.purge_count(text, timestamptz, uuid, uuid, uuid[]);

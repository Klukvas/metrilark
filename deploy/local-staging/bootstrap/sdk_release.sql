-- Local staging stand (4-14 S2, decision D-12): the released SDK versions the
-- stand's ingest announces (INGEST__SDK_RELEASES). sdk_seen_report records
-- only versions present here; no API writes this table, its owner cp_owner
-- does (data-model.md, sdk_release). Run by scripts/dev/staging-up.sh after
-- the control-plane migrations; repeatable. The single host's deploy runs it
-- too, and its preflight wants exactly one browser row, the version it ships:
-- a new release replaces the row here, and rows already in a database stay.
\set ON_ERROR_STOP on
BEGIN;
SET LOCAL ROLE cp_owner;
INSERT INTO public.sdk_release (sdk_name, major, minor, patch, released_at)
VALUES ('browser', 0, 2, 1, now()), ('node', 0, 1, 0, now())
ON CONFLICT DO NOTHING;
COMMIT;

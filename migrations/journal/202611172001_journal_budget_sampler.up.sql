-- 2-01 S6: key/volume size helpers and the actual budget_sampler allowlist
-- (ADR-0001 §9, §12; model «Функции journal-pg», «Курсоры и служебные таблицы»).
-- budget_sampler gets LOGIN without a password: credentials are deployment
-- state (S8 compose, runbooks), never part of a migration. Nothing beyond §12
-- plus the 5-column journal_cursor read of the S6 start-up recount: no payload,
-- no key tables, no DELETE of budget_snapshot, no write to durability_log or
-- guard_disk, no TRUNCATE/TRIGGER/REFERENCES.

-- journal.key_stats() reads only accepted_at and organization_id of the two
-- key parents (never a key value). Querying the parent checks the parent ACL
-- only, so no leaf grant is needed now or when journal_maint adds leaves.
GRANT SELECT (accepted_at, organization_id) ON journal.dedup_event_key, journal.dedup_business_key TO journal_owner;

SET LOCAL ROLE journal_owner;

-- One row per existing leaf of both key parents (kind 1 dedup_event_key,
-- kind 2 dedup_business_key) with pg_total_relation_size (heap, indexes,
-- TOAST); hour_utc is the leaf's lower partition bound, NULL when the bound is
-- not FROM (timestamptz) TO (timestamptz). With an hour-aligned interval of at
-- most 2 hours, also (kind, hour, organization, count) rows of that interval.
-- Leaves come from the catalog (pg_partition_tree over pg_inherits), never
-- from names; there is no dynamic SQL.
CREATE FUNCTION journal.key_stats(from_hour timestamptz DEFAULT NULL, to_hour timestamptz DEFAULT NULL)
RETURNS TABLE(kind smallint, hour_utc timestamptz, organization_id uuid, keys bigint, total_bytes bigint)
LANGUAGE plpgsql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp SET timezone = 'UTC' SET datestyle = 'iso, mdy' AS $function$
BEGIN
  IF (from_hour IS NULL) <> (to_hour IS NULL) THEN
    RAISE EXCEPTION 'key_stats: from_hour and to_hour are given together or not at all' USING ERRCODE = '22023';
  END IF;
  -- Bounded work per call (statement_timeout 10 s of budget_sampler): an
  -- hour-aligned UTC interval, non-empty, at most the open and previous hour.
  IF from_hour IS NOT NULL AND NOT (pg_catalog.isfinite(from_hour) AND pg_catalog.isfinite(to_hour)
      AND pg_catalog.date_trunc('hour', from_hour AT TIME ZONE 'UTC') = from_hour AT TIME ZONE 'UTC'
      AND pg_catalog.date_trunc('hour', to_hour AT TIME ZONE 'UTC') = to_hour AT TIME ZONE 'UTC'
      AND to_hour > from_hour AND to_hour - from_hour <= interval '2 hours') THEN
    RAISE EXCEPTION 'key_stats: interval must be hour-aligned UTC, non-empty and at most 2 hours' USING ERRCODE = '22023';
  END IF;
  RETURN QUERY
    WITH parents(key_kind, parent) AS (
      VALUES (1::smallint, 'journal.dedup_event_key'::regclass), (2::smallint, 'journal.dedup_business_key'::regclass)
    ), leaves AS (
      SELECT p.key_kind, t.relid,
             pg_catalog.regexp_match(pg_catalog.pg_get_expr(c.relpartbound, c.oid),
               '^FOR VALUES FROM \(''([^'']+)''\) TO \(''([^'']+)''\)$') AS bound
      FROM parents p
      CROSS JOIN LATERAL pg_catalog.pg_partition_tree(p.parent) t
      JOIN pg_catalog.pg_class c ON c.oid = t.relid
      WHERE t.isleaf
    )
    SELECT l.key_kind, l.bound[1]::timestamptz, NULL::uuid, NULL::bigint, pg_catalog.pg_total_relation_size(l.relid)
    FROM leaves l
    ORDER BY 1, 2, 5;
  IF from_hour IS NULL THEN
    RETURN;
  END IF;
  -- Partition pruning on accepted_at reads only the leaves of the interval.
  RETURN QUERY
    SELECT 1::smallint, pg_catalog.date_trunc('hour', e.accepted_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC',
           e.organization_id, pg_catalog.count(*), NULL::bigint
    FROM journal.dedup_event_key e
    WHERE e.accepted_at >= from_hour AND e.accepted_at < to_hour
    GROUP BY 2, 3
    UNION ALL
    SELECT 2::smallint, pg_catalog.date_trunc('hour', b.accepted_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC',
           b.organization_id, pg_catalog.count(*), NULL::bigint
    FROM journal.dedup_business_key b
    WHERE b.accepted_at >= from_hour AND b.accepted_at < to_hour
    GROUP BY 2, 3
    ORDER BY 1, 2, 3;
END
$function$;

-- Volume estimate when the guard heartbeat is silent (ADR-0001 §9): database
-- size plus the size of pg_wal. pg_database_size and pg_ls_waldir() come
-- from the pg_monitor membership of journal_owner (S3, INHERIT TRUE).
CREATE FUNCTION journal.db_size() RETURNS TABLE(database_bytes bigint, wal_bytes bigint)
LANGUAGE sql VOLATILE SECURITY DEFINER SET search_path = pg_catalog, journal, pg_temp AS $function$
  SELECT pg_catalog.pg_database_size(pg_catalog.current_database()),
         (SELECT COALESCE(pg_catalog.sum(w.size), 0)::bigint FROM pg_catalog.pg_ls_waldir() AS w)
$function$;
RESET ROLE;

REVOKE ALL ON FUNCTION journal.key_stats(timestamptz, timestamptz), journal.db_size() FROM PUBLIC;
GRANT EXECUTE ON FUNCTION journal.key_stats(timestamptz, timestamptz), journal.db_size() TO budget_sampler;

-- budget_sampler: the exact §12 allowlist (+ journal_cursor read) and nothing else.
ALTER ROLE budget_sampler LOGIN;
DO $database_acl$
BEGIN
  EXECUTE pg_catalog.format('GRANT CONNECT ON DATABASE %I TO budget_sampler', pg_catalog.current_database());
END
$database_acl$;
GRANT USAGE ON SCHEMA journal TO budget_sampler;
-- Horizon read of new rows (§8): accounting columns only, never payload,
-- event_id, environment_id or has_business_key.
GRANT SELECT (txid, seq, accepted_at, organization_id, project_id, env_kind, source_class, bill_class, record_bytes)
  ON journal.event TO budget_sampler;
-- Start-up recount between journal_cursor J and sampler_cursor (S6 decision).
GRANT SELECT (dataset_id, activation_id, epoch, txid, seq) ON journal.journal_cursor TO budget_sampler;
-- Snapshot, sampler cursor and accepted bytes: overwritten rows, no DELETE.
GRANT SELECT, INSERT, UPDATE ON journal.budget_snapshot, journal.sampler_cursor, journal.org_accepted_bytes TO budget_sampler;
-- Tables with a retention (К-13, К-37): DELETE only here.
GRANT SELECT, INSERT, UPDATE, DELETE ON journal.key_usage, journal.quota_usage, journal.ingest_heartbeat TO budget_sampler;
-- Read-only inputs: guard mode and free space, epoch/state, ledger, processed bytes.
GRANT SELECT ON journal.durability_log, journal.guard_disk, journal.journal_meta, journal.ledger_position,
  journal.org_processed_bytes TO budget_sampler;

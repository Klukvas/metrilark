-- Only an unused baseline may be rolled back. Any established dataset/evidence is retained.
DO $validate$
DECLARE saved jsonb; rel record; nonempty boolean;
BEGIN
  SELECT shobj_description(oid,'pg_authid')::jsonb INTO saved FROM pg_roles WHERE rolname='journal_owner';
  IF saved->>'marker' IS DISTINCT FROM 'metrilark-journal-s1-v1'
    OR (saved->>'database_oid')::oid IS DISTINCT FROM (SELECT oid FROM pg_database WHERE datname=current_database())
    OR (saved->>'journal_schema_oid')::oid IS DISTINCT FROM 'journal'::regnamespace::oid
    OR (saved->>'public_schema_oid')::oid IS DISTINCT FROM 'public'::regnamespace::oid THEN
    RAISE EXCEPTION 'journal baseline prestate mismatch';
  END IF;
  IF EXISTS (SELECT FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
    JOIN pg_roles r ON r.oid=c.relowner WHERE n.nspname='journal' AND c.relkind IN ('r','p','S')
      AND r.rolname <> CASE WHEN c.relname IN ('event','event_seq','dedup_event_key','dedup_business_key')
        THEN 'journal_maint' ELSE 'journal_owner' END) THEN
    RAISE EXCEPTION 'journal baseline object owner changed';
  END IF;
  IF EXISTS (SELECT FROM pg_inherits WHERE inhparent IN ('journal.event'::regclass,'journal.dedup_event_key'::regclass,'journal.dedup_business_key'::regclass)) THEN
    RAISE EXCEPTION 'journal baseline already has partitions';
  END IF;
  IF (SELECT is_called FROM journal.event_seq) THEN
    RAISE EXCEPTION 'journal identity was used';
  END IF;
  FOR rel IN SELECT c.relname FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
    WHERE n.nspname='journal' AND c.relkind IN ('r','p')
  LOOP
    EXECUTE format('LOCK TABLE journal.%I IN ACCESS EXCLUSIVE MODE',rel.relname);
    EXECUTE format('SELECT EXISTS (SELECT FROM journal.%I LIMIT 1)',rel.relname) INTO nonempty;
    IF nonempty THEN RAISE EXCEPTION 'journal baseline contains durable data'; END IF;
  END LOOP;
END
$validate$;
DROP TABLE journal.readback_phase;
DROP TABLE journal.readback_inventory;
DROP TABLE journal.readback_manifest;
DROP TABLE journal.ingest_heartbeat;
DROP TABLE journal.quota_usage;
DROP TABLE journal.key_usage;
DROP TABLE journal.org_accepted_bytes;
DROP TABLE journal.budget_snapshot;
DROP TABLE journal.guard_disk;
DROP TABLE journal.durability_log;
DROP TABLE journal.sampler_cursor;
DROP TABLE journal.ledger_position_history;
DROP TABLE journal.ledger_position;
DROP TABLE journal.org_processed_bytes;
DROP TABLE journal.worker_restart;
DROP TABLE journal.processing_highwater;
DROP TABLE journal.journal_cursor;
DROP TABLE journal.generation_lineage;
DROP TABLE journal.journal_meta;
DROP TABLE journal.dedup_business_key;
DROP TABLE journal.dedup_event_key;
DROP TABLE journal.event;
DROP SCHEMA journal;
DO $restore$
DECLARE saved jsonb; privilege text;
BEGIN
  SELECT shobj_description(oid,'pg_authid')::jsonb INTO saved FROM pg_roles WHERE rolname='journal_owner';
  FOR privilege IN SELECT jsonb_array_elements_text(saved->'public_database_privileges') LOOP
    EXECUTE format('GRANT %s ON DATABASE %I TO PUBLIC', privilege, current_database());
  END LOOP;
  FOR privilege IN SELECT jsonb_array_elements_text(saved->'public_schema_privileges') LOOP
    EXECUTE format('GRANT %s ON SCHEMA public TO PUBLIC', privilege);
  END LOOP;
  IF saved->>'idle_timeout' IS NULL THEN
    EXECUTE format('ALTER DATABASE %I RESET idle_in_transaction_session_timeout',current_database());
  ELSE
    EXECUTE format('ALTER DATABASE %I SET idle_in_transaction_session_timeout = %L',current_database(),saved->>'idle_timeout');
  END IF;
END
$restore$;
ALTER DEFAULT PRIVILEGES FOR ROLE journal_owner GRANT EXECUTE ON FUNCTIONS TO PUBLIC;
ALTER DEFAULT PRIVILEGES FOR ROLE journal_maint GRANT EXECUTE ON FUNCTIONS TO PUBLIC;
DROP ROLE journal_operator;
DROP ROLE failover;
DROP ROLE replicator;
DROP ROLE monitor;
DROP ROLE journal_guard;
DROP ROLE budget_sampler;
DROP ROLE ledger_journal;
DROP ROLE worker_reader;
DROP ROLE ingest_writer;
DROP ROLE journal_maint;
DROP ROLE journal_owner;

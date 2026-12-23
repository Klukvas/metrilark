#!/bin/bash
# First start of the stand's light journal primary (deploy/local-staging.yml),
# run once by the postgres image inside its init server. Settings of the E3
# fixture (closed logging, ADR-0001 §12) through ALTER SYSTEM, so the standby
# copies them with pg_basebackup; a physical slot and the synchronous
# standby, both effective after the image restarts the server.
set -euo pipefail

echo 'host replication postgres all trust' >> "$PGDATA/pg_hba.conf"
psql -X -v ON_ERROR_STOP=1 -U postgres -d postgres <<'SQL'
ALTER SYSTEM SET log_parameter_max_length = 0;
ALTER SYSTEM SET log_parameter_max_length_on_error = 0;
ALTER SYSTEM SET log_error_verbosity = terse;
ALTER SYSTEM SET log_statement = none;
ALTER SYSTEM SET log_min_duration_statement = -1;
ALTER SYSTEM SET shared_buffers = '256MB';
ALTER SYSTEM SET max_connections = 60;
ALTER SYSTEM SET max_locks_per_transaction = 1024;
ALTER SYSTEM SET max_prepared_transactions = 0;
ALTER SYSTEM SET hot_standby_feedback = off;
ALTER SYSTEM SET wal_level = replica;
ALTER SYSTEM SET max_wal_senders = 4;
ALTER SYSTEM SET max_replication_slots = 4;
ALTER SYSTEM SET max_slot_wal_keep_size = '4GB';
ALTER SYSTEM SET synchronous_standby_names = 'journal_standby';
-- Stand-only observability for the load harness (tests/load/README.md):
-- autovacuum lines name the table and its counts, never a statement; the
-- timing switches only fill pg_stat_io / pg_stat_wal and log nothing.
-- log_lock_waits stays off: its LOG line carries the waiting statement as
-- STATEMENT, which log_error_verbosity = terse does not remove.
ALTER SYSTEM SET log_autovacuum_min_duration = 0;
ALTER SYSTEM SET track_io_timing = on;
ALTER SYSTEM SET track_wal_io_timing = on;
SELECT pg_create_physical_replication_slot('journal_standby');
SQL

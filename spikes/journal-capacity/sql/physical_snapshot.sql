-- Read-only raw snapshot. Capture primary and physical standby separately.
SELECT clock_timestamp() AS observed_utc,pg_backend_pid(),pg_is_in_recovery(),
 pg_current_snapshot()::text,current_setting('server_version_num') AS version;
SELECT c.oid,c.relname,c.relkind,c.reltablespace,c.relfilenode,
 pg_relation_filepath(c.oid) AS path,i.inhparent,i.inhdetachpending,
 x.indrelid AS index_heap_oid,pg_relation_size(c.oid) AS bytes
FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
LEFT JOIN pg_inherits i ON i.inhrelid=c.oid
LEFT JOIN pg_index x ON x.indexrelid=c.oid
WHERE n.nspname='journal' ORDER BY c.oid;
SELECT pid,backend_start,xact_start,query_start,state,wait_event_type,wait_event,
 backend_xid,backend_xmin,application_name,query
FROM pg_stat_activity WHERE datname=current_database() ORDER BY pid;
SELECT locktype,database,relation,pid,mode,granted,classid,objid,objsubid
FROM pg_locks ORDER BY pid,locktype,relation;
SELECT pg_last_wal_replay_lsn()::text,pg_last_xact_replay_timestamp();
SELECT application_name,state,sent_lsn::text,write_lsn::text,flush_lsn::text,
 replay_lsn::text,sync_state FROM pg_stat_replication ORDER BY application_name;

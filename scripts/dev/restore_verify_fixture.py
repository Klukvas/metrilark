"""Controller-only changes in the disposable ordered restore scenario."""
from __future__ import annotations

from datetime import date
import subprocess
from uuid import UUID


def verification(client: list[str], day: str, case: str) -> None:
    # Only the parent knows the server command. The operator supplies no SQL.
    day = date.fromisoformat(day).isoformat()
    first = f"toDateTime64('{day} 00:00:00', 6, 'UTC')"
    target = f"analytic_date=toDate('{day}')-1 AND project_id=toUUID('{UUID(int=8)}')"
    probe = f"environment_id=toUUID('{UUID(int=56)}') AND occurred_at={first}"
    latest = "stream='main' AND journal_seq=202 AND written_at>now()-INTERVAL 1 HOUR"
    dimension = f"{target} AND dimension='name' AND value='signup'"
    if case == "verify":
        # The CLI pins the builder login. Retire its writes after the rebuild
        # and before allowing the verifier to connect.
        sql = "REVOKE CREATE TABLE, DROP TABLE, SELECT, INSERT ON build_tmp.* FROM builder;\n"
        for table in ("visits", "agg_day", "agg_15m", "agg_dim_daily", "diag_daily"):
            sql += f"REVOKE INSERT, ALTER DELETE ON metrilark.{table} FROM builder;\n"
        sql += f"""
INSERT INTO metrilark.events_raw_staging
(organization_id,project_id,environment_id,generation,source_class,event_id,
 accepted_at,analytic_date,project_tz,journal_txid,journal_seq,ver,
 name,occurred_at,t_raw,bill_class)
SELECT toUUID('{UUID(int=7)}'),toUUID('{UUID(int=8)}'),toUUID('{UUID(int=56)}'),1,
 'trusted_server',concat('mlk_restore_',toString(intDiv(toUnixTimestamp64Milli(stamp),60000))),
 stamp,toDate(stamp),'UTC',number+1,number+1,1,'restore_canary',stamp,stamp,'diagnostic'
FROM (SELECT {first} + toIntervalMinute(number) AS stamp, number
      FROM numbers(toUInt64(dateDiff('minute',{first},toStartOfMinute(now())))));
CREATE TABLE default.saved_probe ENGINE=Memory AS
 SELECT * FROM metrilark.events_raw_staging WHERE {probe};
"""
    elif case == "damage":
        sql = f"""
INSERT INTO metrilark.quarantine
 (organization_id,project_id,environment_id,source_class,event_id,accepted_at,analytic_date,ver,bill_class,env_kind)
 SELECT toUUID('{UUID(int=97)}'),toUUID('{UUID(int=98)}'),toUUID('{UUID(int=99)}'),
 'public_browser','deleted-row',{first},toDate('{day}'),1,'billable','production';
ALTER TABLE metrilark.agg_day UPDATE pageviews=99 WHERE {target} SETTINGS mutations_sync=1;
ALTER TABLE metrilark.events_raw_staging DELETE WHERE {probe} SETTINGS mutations_sync=1;
"""
    elif case == "dimensions":
        sql = f"""
ALTER TABLE metrilark.quarantine DELETE WHERE project_id=toUUID('{UUID(int=98)}') SETTINGS mutations_sync=1;
ALTER TABLE metrilark.agg_day UPDATE pageviews=2 WHERE {target} SETTINGS mutations_sync=1;
INSERT INTO metrilark.events_raw_staging SELECT * FROM default.saved_probe;
ALTER TABLE metrilark.agg_dim_daily UPDATE events=99 WHERE {dimension} SETTINGS mutations_sync=1;
ALTER TABLE metrilark.ingest_checkpoint UPDATE journal_epoch=2 WHERE {latest} SETTINGS mutations_sync=1;
"""
    elif case == "ledger-drift":
        # The recovery reader sees only the two source tables. Put one
        # extra billable record in the restored database alone.
        sql = f"""
INSERT INTO metrilark.quarantine
 (organization_id,project_id,environment_id,source_class,event_id,accepted_at,analytic_date,ver,bill_class,env_kind)
 SELECT toUUID('{UUID(int=7)}'),toUUID('{UUID(int=18)}'),toUUID('{UUID(int=19)}'),
 'public_browser','late-ledger-probe',{first}+INTERVAL 12 HOUR,toDate('{day}'),1,'billable','production';
"""
    elif case == "ledger-repair":
        sql = """
ALTER TABLE metrilark.quarantine DELETE WHERE event_id='late-ledger-probe' SETTINGS mutations_sync=1;
"""
    elif case == "repair":
        sql = f"""
GRANT SELECT ON metrilark.events_raw TO worker;
GRANT SELECT ON metrilark.quarantine TO worker;
ALTER TABLE metrilark.agg_dim_daily UPDATE events=1 WHERE {dimension} SETTINGS mutations_sync=1;
ALTER TABLE metrilark.ingest_checkpoint UPDATE journal_epoch=1 WHERE {latest} SETTINGS mutations_sync=1;
"""
    else:
        raise ValueError("unexpected verification fixture")
    subprocess.run(client, input=sql, text=True, timeout=15, check=True)
    if case == "verify":
        query = """
SELECT count() FROM system.grants
 WHERE user_name='builder' AND access_type!='SELECT' AND NOT is_partial_revoke;
SELECT count() FROM default.saved_probe;
"""
        facts = subprocess.check_output(client, input=query, text=True, timeout=5).split()
        if facts != ["0", "1"]:
            raise RuntimeError("expected a read-only verifier and one initial probe")
    if case == "repair":
        query = f"""
SELECT count(), sum(events) FROM metrilark.agg_dim_daily WHERE {dimension};
SELECT count(), max(journal_epoch) FROM metrilark.ingest_checkpoint WHERE {latest};
SELECT count() FROM metrilark.events_raw_staging FINAL WHERE {probe};
SELECT count(), uniqExact((project_id, environment_id))
 FROM metrilark.agg_day WHERE analytic_date=toDate('{day}');
"""
        facts = subprocess.check_output(client, input=query, text=True, timeout=5).split()
        if facts != ["1", "1", "1", "1", "1", "3", "3"]:
            raise RuntimeError(f"unexpected restored dimension, epoch, probe or totals: {facts}")

def journal_fixture(events, day: str, case: str) -> str:
    if case == "damage":
        insert = events(204, 204).replace("2026-01-01", day)
        for old, new in ((7, 97), (8, 98), (9, 99)):
            insert = insert.replace(str(UUID(int=old)), str(UUID(int=new)))
        # Keep the epoch unchanged. Check 6 should still pass while the
        # independent ledger comparison sees a one-row mirror lag.
        return "UPDATE journal.ledger_position SET seq=201 WHERE singleton AND seq=202;\n" + insert
    if case == "dimensions":
        return (
            "UPDATE journal.ledger_position SET seq=202 WHERE singleton AND seq=201;\n"
            f"DELETE FROM journal.event WHERE seq=204 AND project_id='{UUID(int=98)}';"
        )
    return ""

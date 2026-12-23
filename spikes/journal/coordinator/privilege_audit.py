"""Independent LOGIN checks isolate EXECUTE denial from schema-USAGE denial."""

from __future__ import annotations

from typing import Any
from partitions import execute
from runtime import save, sync_ready
from wire import Pg


def run() -> dict[str, Any]:
    sync_ready()
    with Pg() as admin:
        execute(admin, "GRANT USAGE ON SCHEMA journal TO unauthorized")
        system_identifier = admin.scalar(
            "SELECT system_identifier::text FROM pg_control_system()"
        )
        hba = admin.query(
            "SELECT type,database::text,user_name::text,address,auth_method,error FROM pg_hba_file_rules WHERE user_name @> ARRAY['replicator']"
        )["rows"]
        assert hba == [
            ["host", "{replication}", "{replicator}", "samenet", "trust", None]
        ], hba
        definition = admin.query(
            "SELECT p.prosecdef,r.rolname,r.rolcanlogin,p.proconfig::text,p.proacl::text FROM pg_proc p JOIN pg_roles r ON r.oid=p.proowner WHERE p.oid='journal.standby_flush_lsn()'::regprocedure"
        )["rows"][0]
        memberships = admin.query(
            "SELECT rolname,pg_has_role(rolname,'pg_monitor','MEMBER'),pg_has_role(rolname,'pg_read_all_stats','MEMBER') FROM pg_roles WHERE rolname IN('ingest_writer','worker_reader','journal_owner') ORDER BY rolname"
        )["rows"]
    callers = []
    for role in ("ingest_writer", "worker_reader"):
        with Pg(role) as caller:
            helper = caller.scalar("SELECT journal.standby_flush_lsn()::text")
            direct = caller.query(
                "SELECT flush_lsn::text FROM pg_stat_replication WHERE application_name='journal_standby'"
            )["rows"]
            temporary = caller.query("CREATE TEMPORARY TABLE forbidden_temp(id int)")
            assert (
                helper is not None
                and direct == [[None]]
                and temporary["errors"][0]["C"] == "42501"
            )
            callers.append(
                {
                    "login": role,
                    "helper_flush_lsn": helper,
                    "direct_stats": direct,
                    "temporary_create": temporary,
                }
            )
    with Pg("unauthorized") as negative:
        schema = negative.scalar(
            "SELECT has_schema_privilege(current_user,'journal','USAGE')"
        )
        denied = negative.query("SELECT journal.standby_flush_lsn()")
        assert (
            schema == "t"
            and denied["errors"][0]["C"] == "42501"
            and "function" in denied["errors"][0]["M"]
        )
    grantees = {entry.split("=")[0] for entry in definition[4].strip("{}").split(",")}
    assert grantees == {"journal_owner", "ingest_writer", "worker_reader"}
    assert (
        definition[:3] == ["t", "journal_owner", "f"]
        and definition[3] == '{"search_path=pg_catalog, journal, pg_temp"}'
    )
    assert all(
        row[1:] == ["f", "f"] for row in memberships if row[0] != "journal_owner"
    )
    return {
        "version": "180006",
        "system_identifier": system_identifier,
        "parsed_replication_hba": hba,
        "fixture_provenance": "small fresh cluster after correctedbootstrap; originalbenchmarkcluster identifiers remain in originalfacts",
        "definition": definition,
        "memberships": memberships,
        "callers": callers,
        "negative_schema_usage": schema,
        "negative_function": denied,
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("privilege-audit", result)
    print("isolated helper EXECUTE/stats/TEMP audit PASS", flush=True)

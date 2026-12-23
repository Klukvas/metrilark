#!/usr/bin/env python3
"""Owned PG18 R1 fixture: defects first, then the same assertions after fixes."""
from __future__ import annotations

import argparse
from pathlib import Path
import runpy
import sys
import uuid
from unittest.mock import patch

SCHEMA = runpy.run_path(str(Path(__file__).with_name("cp_schema.py")))
ROOT = SCHEMA["ROOT"]


def compatibility_entry() -> None:
    """Use the normal isolated build; every run includes its /me ACL negative control."""
    compat = runpy.run_path(str(ROOT / "scripts/ci/cp_compat.py"))
    with patch.object(sys, "argv", ["cp_compat.py"]):
        compat["main"]()


def snapshot(pg) -> str:
    return pg.run(
        "SELECT 'default',defaclnamespace::regnamespace::text,defaclobjtype::text,defaclacl::text FROM pg_default_acl WHERE defaclrole='r1_migrator'::regrole UNION ALL SELECT 'relation',relname,relkind::text,relacl::text FROM pg_class WHERE relname IN ('r1_foreign_table','r1_foreign_sequence') UNION ALL SELECT 'function',proname,'f',proacl::text FROM pg_proc WHERE proname='r1_foreign_function' ORDER BY 1,2,3"
    )


def setup(pg) -> str:
    pg.run(
        "CREATE ROLE r1_migrator LOGIN SUPERUSER NOINHERIT; CREATE ROLE r1_reader LOGIN NOINHERIT; GRANT USAGE ON SCHEMA public TO r1_reader;"
    )
    for scope in ("", "IN SCHEMA public"):
        for objects, privilege in (
            ("TABLES", "SELECT"),
            ("SEQUENCES", "USAGE"),
            ("FUNCTIONS", "EXECUTE"),
        ):
            pg.run(
                f"ALTER DEFAULT PRIVILEGES FOR ROLE r1_migrator {scope} GRANT {privilege} ON {objects} TO r1_reader,PUBLIC"
            )
    pg.run(
        "CREATE TABLE public.r1_foreign_table(value text); CREATE SEQUENCE public.r1_foreign_sequence; CREATE FUNCTION public.r1_foreign_function() RETURNS integer LANGUAGE sql AS 'SELECT 1';",
        "r1_migrator",
    )
    return snapshot(pg)


def apply(pg) -> None:
    for path in sorted((ROOT / "migrations/postgres").glob("*.up.sql")):
        pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;", "r1_migrator")


def cases(pg) -> dict[str, bool]:
    user, first, second, org, project = [str(uuid.uuid4()) for _ in range(5)]
    pg.run(f"INSERT INTO public.\"user\"(id) VALUES('{user}')", "r1_migrator")
    try:
        pg.run(
            f"BEGIN; INSERT INTO organization(id,name,created_by) VALUES('{first}','Fixture','{user}'); UPDATE organization SET id='{second}' WHERE id='{first}'; COMMIT;",
            "cp_api",
        )
        ownerless = True
    except AssertionError as error:
        assert "must retain an owner" in str(error), error
        ownerless = False
    pg.run(
        f"BEGIN; INSERT INTO organization(id,name,created_by) VALUES('{org}','Fixture','{user}'); INSERT INTO membership(organization_id,user_id,role) VALUES('{org}','{user}','owner'); COMMIT; INSERT INTO project(id,organization_id,name) VALUES('{project}','{org}','Fixture');",
        "r1_migrator",
    )
    try:
        pg.run(
            f"INSERT INTO deletion_job(kind,organization_id,project_id,property_keys,state,lifecycle_seq,purge_after) VALUES('property_keys','{org}','{project}',NULL,'deleting.fenced',1,now())",
            "r1_migrator",
        )
        null_keys = True
    except AssertionError as error:
        assert "check constraint" in str(error), error
        null_keys = False
    pg.run(
        f"INSERT INTO notification_outbox(kind,user_id,recipient_limit_hmac) SELECT 'canary-account-secret-kind','{user}',decode(repeat('ab',32),'hex') FROM generate_series(1,100); ANALYZE notification_outbox;",
        "r1_migrator",
    )
    stats_leak = (
        pg.run(
            "SELECT count(*) FROM pg_stats WHERE schemaname='public' AND tablename='notification_outbox' AND attname='kind'"
        )
        != "0"
    )
    table_leak = (
        pg.run(
            "SELECT has_column_privilege('r1_reader','public.authenticator','secret','SELECT')"
        )
        == "t"
    )
    sequence_leak = (
        pg.run(
            "SELECT has_sequence_privilege('r1_reader','public.deletion_registry_seq','USAGE')"
        )
        == "t"
    )
    routine_leak = (
        pg.run(
            "SELECT has_function_privilege('r1_reader','public.export_open(uuid,uuid)','EXECUTE')"
        )
        == "t"
    )
    if table_leak:
        pg.run("SELECT secret FROM public.authenticator LIMIT 0", "r1_reader")
    return {
        "ownerless_id_update": ownerless,
        "null_property_keys": null_keys,
        "open_kind_stats": stats_leak,
        "migration_default_table_acl": table_leak,
        "migration_default_sequence_acl": sequence_leak,
        "migration_default_function_acl": routine_leak,
        "quota_default_table_acl": pg.run("SELECT has_column_privilege('r1_reader','public.subscription','state','SELECT')") == "t",
        "quota_default_proof_acl": pg.run("SELECT has_column_privilege('r1_reader','public.ledger_restore_gap_operation','input_sha256','SELECT')") == "t",
        "quota_default_function_acl": pg.run("SELECT has_function_privilege('r1_reader','public.quota_seed()','EXECUTE')") == "t",
        "quota_default_restore_acl": pg.run("SELECT has_function_privilege('r1_reader','public.ledger_restore_gap(uuid,uuid,text,text,timestamptz,bigint,jsonb)','EXECUTE')") == "t",
    }


def default_execute_regressions(pg) -> None:
    check = SCHEMA["catalog"].default_execute_closed
    check(pg)
    for scope in ("", "IN SCHEMA public"):
        pg.run(
            f"ALTER DEFAULT PRIVILEGES FOR ROLE cp_owner {scope} GRANT EXECUTE ON FUNCTIONS TO PUBLIC"
        )
        try:
            if not scope:
                old_count = pg.run(
                    "SELECT count(*) FROM pg_default_acl d CROSS JOIN LATERAL aclexplode(d.defaclacl) a WHERE d.defaclrole='cp_owner'::regrole AND a.grantee=0 AND a.privilege_type='EXECUTE'"
                )
                assert (
                    old_count == "0"
                ), "implicit-default negative fixture must remove the explicit ACL row"
            try:
                check(pg)
            except AssertionError:
                pass
            else:
                raise AssertionError("effective PUBLIC default EXECUTE was missed")
            pg.run(
                "GRANT CREATE ON SCHEMA public TO cp_owner; SET ROLE cp_owner; CREATE FUNCTION public.r1_default_probe() RETURNS integer LANGUAGE sql AS 'SELECT 1'; RESET ROLE; REVOKE CREATE ON SCHEMA public FROM cp_owner;"
            )
            assert (
                pg.run(
                    "SELECT count(*) FROM pg_proc p CROSS JOIN LATERAL aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a WHERE p.oid='public.r1_default_probe()'::regprocedure AND a.grantee=0 AND a.privilege_type='EXECUTE'"
                )
                == "1"
            )
            pg.run("DROP FUNCTION public.r1_default_probe()")
        finally:
            pg.run(
                f"ALTER DEFAULT PRIVILEGES FOR ROLE cp_owner {scope} REVOKE EXECUTE ON FUNCTIONS FROM PUBLIC"
            )
        check(pg)
    print(
        "cp-r1-native: implicit global + explicit schema default EXECUTE negative controls PASS",
        flush=True,
    )


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--expect-red", action="store_true")
    parser.add_argument("--compat-red", action="store_true")
    parser.add_argument("--compat-green", action="store_true")
    args = parser.parse_args()
    if args.compat_red or args.compat_green:
        compatibility_entry()
        return
    with SCHEMA["transport"].Postgres() as pg:
        before = setup(pg)
        apply(pg)
        results = cases(pg)
        for name, exposed in results.items():
            print(
                f"cp-r1-native: {name} {'RED exposed' if exposed else 'GREEN rejected/absent'}",
                flush=True,
            )
        assert (
            all(results.values()) if args.expect_red else not any(results.values())
        ), results
        if not args.expect_red:
            default_execute_regressions(pg)
        assert snapshot(pg) == before, "migration changed foreign ACL/defaults"
        for path in sorted(
            (ROOT / "migrations/postgres").glob("*.down.sql"), reverse=True
        ):
            pg.run("BEGIN;\n" + path.read_text() + "\nCOMMIT;", "r1_migrator")
        assert snapshot(pg) == before, "DOWN changed foreign ACL/defaults"
        print(
            "cp-r1-native: foreign global/schema named/PUBLIC r/S/f defaults and ACLs preserved; down PASS",
            flush=True,
        )


if __name__ == "__main__":
    main()

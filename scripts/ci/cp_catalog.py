"""Exact catalog/effective ACL checks for the ticket-owned product objects.

PostgreSQL builtins/pgcrypto retain their pre-existing generic EXECUTE policy,
except advisory functions closed by 2-40 (same PUBLIC revoke as journal 2-31);
the product routine inventory deliberately excludes extension members.
"""

from __future__ import annotations

import hashlib
import importlib.util
import json
import re
from pathlib import Path

_access_spec = importlib.util.spec_from_file_location(
    "cp_ready_access", Path(__file__).with_name("cp_ready_access.py")
)
assert _access_spec is not None and _access_spec.loader is not None
ready_access = importlib.util.module_from_spec(_access_spec)
_access_spec.loader.exec_module(ready_access)


def default_execute_closed(pg) -> None:
    public = pg.run(
        "SELECT count(*) FROM (SELECT COALESCE((SELECT defaclacl FROM pg_default_acl WHERE defaclrole='cp_owner'::regrole AND defaclnamespace=0 AND defaclobjtype='f'),acldefault('f','cp_owner'::regrole)) AS acl UNION ALL SELECT defaclacl FROM pg_default_acl WHERE defaclrole='cp_owner'::regrole AND defaclnamespace='public'::regnamespace AND defaclobjtype='f') d CROSS JOIN LATERAL aclexplode(d.acl) a WHERE a.grantee=0 AND a.privilege_type='EXECUTE'"
    )
    assert public == "0", "effective global/schema PUBLIC default EXECUTE"


def rows(pg, sql: str) -> list[list[str]]:
    output = pg.run(sql)
    return [line.split("\t") for line in output.splitlines()] if output else []


# Every product role carries the 1-03 defaults. salt_rotator has server
# timeouts (2-29): its cycle must end on the server before the 30 s client limit.
# cp_ingest (2-32): a read cut off by the 400 ms adapter deadline must not keep
# holding its pool connection.
ROLE_DEFAULTS = (
    "search_path=pg_catalog, public, pg_temp",
    "log_parameter_max_length=0",
    "log_parameter_max_length_on_error=0",
)
ROLE_EXTRA_SETTINGS = {
    "cp_ingest": ("statement_timeout=1s",),
    "salt_rotator": ("lock_timeout=5s", "statement_timeout=25s"),
}


def role_settings(pg, role_names: list[str]) -> None:
    quoted = ",".join("'" + name + "'" for name in role_names)
    actual = rows(
        pg,
        f"SELECT r.rolname,s.setting FROM pg_roles r CROSS JOIN LATERAL unnest(COALESCE(r.rolconfig,'{{}}'::text[])) s(setting) WHERE r.rolname IN ({quoted}) ORDER BY 1,2",
    )
    expected = sorted(
        [name, setting]
        for name in role_names
        for setting in ROLE_DEFAULTS + ROLE_EXTRA_SETTINGS.get(name, ())
    )
    assert actual == expected, f"role settings differ: {actual}"


def check(pg, policy: dict, manifest: dict, grants: set, root: Path) -> None:
    actual = rows(
        pg,
        "SELECT c.relname,c.relkind,c.relpersistence,pg_get_userbyid(c.relowner) FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='public' AND c.relkind IN ('r','p','S','v') AND c.relname <> '_sqlx_migrations' ORDER BY c.relname",
    )
    expected = sorted(
        [
            [name, "r", "u" if table["unlogged"] else "p", "cp_owner"]
            for name, table in manifest["tables"].items()
        ]
        + [[name, "S", "p", "cp_owner"] for name in manifest["sequences"]]
        + [[name, "v", "p", "cp_owner"] for name in manifest["views"]]
    )
    assert actual == expected, f"object inventory mismatch: {actual}"
    composites = manifest.get("composite_types", {})
    actual_types = rows(pg, "SELECT t.typname,a.attname,format_type(a.atttypid,a.atttypmod),pg_get_userbyid(t.typowner) FROM pg_type t JOIN pg_class c ON c.oid=t.typrelid JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 AND NOT a.attisdropped WHERE t.typnamespace='public'::regnamespace AND c.relkind='c' ORDER BY t.typname,a.attnum")
    expected_types = [[name, field, datatype, "cp_owner"] for name, fields in sorted(composites.items()) for field, datatype in fields.items()]
    assert actual_types == expected_types, f"quota composite inventory differs: {actual_types}"
    for name in composites:
        for role in policy["login_roles"] + policy["future_roles"]:
            # No role holds USAGE: cp_ingest calls the definer function with typed rows without it.
            assert pg.run(f"SELECT has_type_privilege('{role}','public.{name}','USAGE')") == "f", (role, name)
    constraint = rows(
        pg,
        "SELECT conname,convalidated,pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid='public.audit_event'::regclass AND conname='audit_event_action_check'",
    )
    assert len(constraint) == 1 and constraint[0][:2] == ["audit_event_action_check", "t"], constraint
    assert set(re.findall(r"'([^']+)'::text", constraint[0][2])) == set(
        manifest["audit_actions"]
    ), constraint
    operator_constraint = rows(
        pg,
        "SELECT conname,convalidated,pg_get_constraintdef(oid) FROM pg_constraint WHERE conrelid='public.operator_event'::regclass AND conname='operator_event_action_check'",
    )
    assert len(operator_constraint) == 1 and operator_constraint[0][:2] == [
        "operator_event_action_check",
        "t",
    ], operator_constraint
    assert set(re.findall(r"'([^']+)'::text", operator_constraint[0][2])) == set(
        manifest["operator_actions"]
    ), operator_constraint
    actual_columns = rows(
        pg,
        "SELECT c.relname,a.attname,format_type(a.atttypid,a.atttypmod),a.attstattarget FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace WHERE n.nspname='public' AND c.relkind='r' AND c.relname <> '_sqlx_migrations' AND a.attnum>0 AND NOT a.attisdropped ORDER BY c.relname,a.attnum",
    )
    for table, column, datatype, statistics in actual_columns:
        assert manifest["tables"][table]["columns"][column] == datatype, (
            table,
            column,
            datatype,
        )
        if datatype in ("text", "bytea", "jsonb") or datatype.endswith("[]") or (datatype == "uuid" and f"{table}.{column}" in policy["sensitive_reads"]):
            if column not in policy["statistics_exemptions"].get(table, []):
                assert statistics == "0", f"stats leak: {table}.{column}={statistics}"
    assert len(actual_columns) == sum(
        len(t["columns"]) for t in manifest["tables"].values()
    )
    assert (
        pg.run(
            "SELECT count(*) FROM pg_statistic_ext WHERE stxnamespace='public'::regnamespace"
        )
        == "0"
    )
    expression = rows(
        pg,
        "SELECT c.relname,a.attname,format_type(a.atttypid,a.atttypmod),a.attstattarget FROM pg_index i JOIN pg_class c ON c.oid=i.indexrelid JOIN pg_attribute a ON a.attrelid=c.oid AND a.attnum>0 WHERE c.relnamespace='public'::regnamespace AND i.indexprs IS NOT NULL",
    )
    assert all(
        target == "0"
        for _, _, datatype, target in expression
        if datatype in ("text", "bytea", "jsonb") or datatype.endswith("[]")
    ), expression
    role_names = list(manifest["roles"])
    quoted_roles = ",".join("'" + name + "'" for name in role_names)
    actual_roles = rows(
        pg,
        f"SELECT rolname,rolcanlogin,rolsuper,rolcreatedb,rolcreaterole,rolinherit,rolreplication,rolbypassrls FROM pg_roles WHERE rolname IN ({quoted_roles}) ORDER BY rolname",
    )
    assert actual_roles == sorted(
        [
            [name, "t" if value["login"] else "f"] + ["f"] * 6
            for name, value in manifest["roles"].items()
        ]
    ), actual_roles
    role_settings(pg, role_names)
    assert (
        pg.run(
            f"SELECT count(*) FROM pg_auth_members WHERE roleid IN (SELECT oid FROM pg_roles WHERE rolname IN ({quoted_roles})) OR member IN (SELECT oid FROM pg_roles WHERE rolname IN ({quoted_roles}))"
        )
        == "0"
    )
    app_roles = policy["login_roles"] + policy["future_roles"]
    app_list = ",".join("'" + role + "'" for role in app_roles)
    capabilities = rows(
        pg,
        f"SELECT rolname,has_database_privilege(rolname,current_database(),'TEMP'),has_database_privilege(rolname,current_database(),'CREATE'),EXISTS(SELECT 1 FROM pg_namespace WHERE has_schema_privilege(rolname,oid,'CREATE')),has_schema_privilege(rolname,'public','USAGE'),EXISTS(SELECT 1 FROM pg_class WHERE relnamespace='public'::regnamespace AND CASE WHEN relkind='S' THEN has_sequence_privilege(rolname,oid,'USAGE,SELECT,UPDATE') ELSE false END) FROM pg_roles WHERE rolname IN ({app_list})",
    )
    for role, temp, dbcreate, create, usage, sequence in capabilities:
        assert [temp, dbcreate, create, sequence] == ["f"] * 4, (
            role,
            temp,
            dbcreate,
            create,
            sequence,
        )
        assert usage == ("t" if role in policy["login_roles"] else "f"), (role, usage)
    # The information_schema listing includes column grants implied by table
    # grants. Compare its complete effective projection, plus raw table ACLs.
    actual_grants = set(
        tuple(row)
        for row in rows(
            pg,
            f"SELECT grantee,table_name,privilege_type,column_name FROM information_schema.role_column_grants WHERE table_schema='public' AND grantee IN ({quoted_roles}) AND grantee <> 'cp_owner'",
        )
    )
    expected_columns = {row for row in grants if row[2] != "DELETE"}
    assert (
        actual_grants == expected_columns
    ), f"column grants missing={expected_columns-actual_grants} extra={actual_grants-expected_columns}"
    table_grants = set(
        tuple(row)
        for row in rows(
            pg,
            f"SELECT grantee,table_name,privilege_type,'*' FROM information_schema.role_table_grants WHERE table_schema='public' AND grantee IN ({quoted_roles}) AND grantee <> 'cp_owner'",
        )
    )
    delete_rows = {row for row in grants if row[2] == "DELETE"}
    assert table_grants - delete_rows <= {
        ("salt_rotator", "visitor_salt", "MAINTAIN", "*")
    }, table_grants - delete_rows
    sensitive_values = ",".join(
        "('" + key.split(".")[0] + "','" + key.split(".")[1] + "')"
        for key in policy["sensitive_reads"]
    )
    sensitive = rows(
        pg,
        f"SELECT r.rolname,s.t,s.c,has_column_privilege(r.rolname,format('public.%I',s.t),s.c,'SELECT') FROM pg_roles r CROSS JOIN (VALUES {sensitive_values}) s(t,c) WHERE r.rolname IN ({app_list})",
    )
    for role, table, column, actual_read in sensitive:
        permitted = (
            role in policy["sensitive_reads"][f"{table}.{column}"]
            and role in policy["login_roles"]
        )
        assert actual_read == ("t" if permitted else "f"), (role, table, column)
    for key, allow in policy["sensitive_reads"].items():
        table, column = key.split(".")
        for role in app_roles:
            permitted = role in allow and role in policy["login_roles"]
            if not permitted and role in policy["login_roles"]:
                error = pg.run(
                    f'SELECT "{column}" FROM public."{table}" LIMIT 0', role, fail=True
                )
                assert "permission denied" in error, error
    product_predicate = "p.pronamespace='public'::regnamespace AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid='pg_proc'::regclass AND d.objid=p.oid AND d.deptype='e')"
    product = rows(
        pg,
        "SELECT p.proname,oidvectortypes(p.proargtypes),pg_get_userbyid(p.proowner),p.prosecdef,COALESCE(array_to_string(p.proconfig,','),''),p.oid,encode(convert_to(prosrc,'UTF8'),'hex'),EXISTS(SELECT 1 FROM aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a WHERE a.grantee=0 AND a.privilege_type='EXECUTE') FROM pg_proc p WHERE "
        + product_predicate
        + " ORDER BY p.proname",
    )
    assert len(product) == len(
        manifest["functions"]
    ), "unexpected product routine or overload"
    functions = {f["name"]: f for f in manifest["functions"]}
    inventory = json.loads((root / "scripts/ci/cp_ready_inventory.json").read_text())
    assert set(inventory["functions"]) == {
        f["name"] for f in functions.values() if f["ready"]
    }
    execute = rows(
        pg,
        f"SELECT r.rolname,p.proname,has_function_privilege(r.rolname,p.oid,'EXECUTE') FROM pg_roles r CROSS JOIN pg_proc p WHERE r.rolname IN ({app_list}) AND {product_predicate}",
    )
    for role, name, actual_execute in execute:
        assert actual_execute == (
            "t" if name in policy["execute"].get(role, []) else "f"
        ), (role, name)
    for name, arguments, owner, definer, config, oid, source_hex, public in product:
        function = functions[name]
        canonical = function["identity_arguments"].replace(
            "timestamptz", "timestamp with time zone"
        )
        assert arguments == canonical, (name, arguments, canonical)
        if name in {"quota_seed", "quota_state_upsert", "quota_anomaly_report", "ledger_record_ordinary_seal", "ledger_restore_gap"}:
            result = pg.run(f"SELECT pg_get_function_result({oid})")
            normalize = lambda value: re.sub(r"\s+", " ", value.replace("timestamptz", "timestamp with time zone").replace("TABLE (", "TABLE(")).strip().lower()
            assert normalize(result) == normalize(function["returns"]), (name, result, function["returns"])
            assert pg.run(f"SELECT pronargdefaults FROM pg_proc WHERE oid={oid}") == "0", name
            if name == "quota_seed":
                assert pg.run(f"SELECT provolatile FROM pg_proc WHERE oid={oid}") == "s"
        assert owner == "cp_owner" and (definer == "t") == (
            function["security"] == "DEFINER"
        )
        assert "search_path=pg_catalog, public, pg_temp" in config, (name, config)
        if name == "quota_state_upsert":
            assert config == "search_path=pg_catalog, public, pg_temp,plan_cache_mode=force_custom_plan", (name, config)
        assert public == "f", name
        source = bytes.fromhex(source_hex).decode()
        if function["ready"]:
            fixed = inventory["functions"][name]
            ready_access.check(name, source, fixed, policy)
            assert (
                hashlib.sha256(source.encode()).hexdigest() == fixed["source_sha256"]
            ), f"ready source inventory changed: {name}"
            assert (
                sorted(set(re.findall(r"public\.(\w+)", source))) == fixed["relations"]
            ), name
        elif name in inventory.get("fail_closed_functions", {}):
            fixed = inventory["fail_closed_functions"][name]
            assert hashlib.sha256(source.encode()).hexdigest() == fixed["source_sha256"], name
            assert "0A000" in source and "function implementation is not available in this stage" in source and "RAISE EXCEPTION" in source, name
            assert not re.search(r"\b(?:SELECT|INSERT|UPDATE|DELETE|PERFORM|EXECUTE|nextval|public\.)\b", source, re.I), name
        else:
            assert "session_user" in source and "0A000" in source and "42501" in source
            assert not re.search(
                r"\b(?:SELECT|INSERT|UPDATE|DELETE|PERFORM|EXECUTE|nextval|public\.)\b",
                source,
                re.I,
            ), f"stub relation/side effect: {name}"
    for view, fixed in inventory["views"].items():
        dependencies = pg.run(
            f"SELECT DISTINCT c.relname FROM pg_rewrite r JOIN pg_depend d ON d.classid='pg_rewrite'::regclass AND d.objid=r.oid JOIN pg_class c ON d.refclassid='pg_class'::regclass AND c.oid=d.refobjid WHERE r.ev_class='public.{view}'::regclass AND c.relkind='r' ORDER BY c.relname"
        ).splitlines()
        assert dependencies == fixed["relations"], (view, dependencies)
    default_execute_closed(pg)
    check_advisory_functions(pg, policy)
    for role in policy["login_roles"]:
        assert (
            pg.run("SELECT session_user=current_user,session_user", role)
            == f"t\t{role}"
        )
        assert pg.run("SHOW log_parameter_max_length", role) == "0"
        assert pg.run("SHOW log_parameter_max_length_on_error", role) == "0"
    for role in policy["future_roles"] + ["cp_owner"]:
        assert "not permitted to log in" in pg.run("SELECT 1", role, fail=True)
    check_infra_roles(pg, manifest)
    print(
        "cp-catalog: exact "
        f"{len(manifest['tables'])} tables/{len(manifest['views'])} views/"
        f"{len(manifest['sequences'])} sequences/{len(manifest['roles'])} roles/"
        f"{len(manifest['functions'])} routines; ACL, stats, login negatives, advisory PASS"
    )


# 4-08 P4 (W-1, R-15): the infrastructure logins of control-pg live outside
# manifest["roles"], whose zero-membership/NOREPLICATION rule stays exact for
# the application roles. Each one is either a replication login or a
# monitoring login, never both, never unlimited. A monitoring login gets
# pg_read_all_stats plus EXECUTE on pg_ls_waldir() only: pg_monitor would add
# pg_read_all_settings, which shows superuser-only settings (primary_conninfo,
# hba_file, data_directory), and pg_stat_scan_tables, which adds nothing.
INFRA_ROLE_KEYS = ("login", "replication", "connlimit", "member_of", "execute", "settings")
INFRA_BUILTINS = ("pg_read_all_stats",)
INFRA_FUNCTIONS = ("pg_ls_waldir()",)
INFRA_SETTING_REFUSAL = ('ERROR:  permission denied to examine "primary_conninfo"\nDETAIL:  Only roles with privileges '
                         'of the "pg_read_all_settings" role may examine this parameter.')
# max_wal_senders of control.conf; no infrastructure login may exceed it.
INFRA_CONNLIMIT_MAX = 5
TABLE_RIGHTS = "SELECT,INSERT,UPDATE,DELETE,TRUNCATE,REFERENCES,TRIGGER,MAINTAIN"


def infra_roles(manifest: dict) -> dict[str, dict]:
    """Shape of schema_manifest `infra_roles`; raises on anything looser."""
    roles = manifest.get("infra_roles")
    if not isinstance(roles, dict) or not roles:
        raise ValueError("schema_manifest infra_roles must be a non-empty object")
    for name, spec in roles.items():
        if not re.fullmatch(r"cp_[a-z_]+", name) or name in manifest["roles"]:
            raise ValueError(f"infra role {name!r} must be a cp_ name outside manifest roles")
        if not isinstance(spec, dict) or tuple(spec) != INFRA_ROLE_KEYS:
            raise ValueError(f"infra role {name}: keys must be exactly {INFRA_ROLE_KEYS}")
        replication, connlimit, member_of, execute, settings = (spec[key] for key in INFRA_ROLE_KEYS[1:])
        if spec["login"] is not True or not isinstance(replication, bool):
            raise ValueError(f"infra role {name}: login must be true and replication a boolean")
        if type(connlimit) is not int or not 1 <= connlimit <= INFRA_CONNLIMIT_MAX:
            raise ValueError(f"infra role {name}: connlimit must be 1..{INFRA_CONNLIMIT_MAX}")
        if not isinstance(member_of, list) or member_of != sorted(set(member_of)) or not set(member_of) <= set(INFRA_BUILTINS):
            raise ValueError(f"infra role {name}: member_of may name only {INFRA_BUILTINS}")
        if not isinstance(execute, list) or execute != sorted(set(execute)) or not set(execute) <= set(INFRA_FUNCTIONS):
            raise ValueError(f"infra role {name}: execute may name only {INFRA_FUNCTIONS}")
        if replication == bool(member_of) or bool(member_of) != bool(execute):
            raise ValueError(f"infra role {name}: either replication or monitoring (membership and execute), exactly one")
        if not (isinstance(settings, list) and settings == sorted(set(settings))
                and all(isinstance(item, str) and re.fullmatch(r"[a-z_]+=[^,]+", item) for item in settings)):
            raise ValueError(f"infra role {name}: settings must be sorted unique name=value")
    return roles


def check_infra_roles(pg, manifest: dict) -> None:
    """Exact attributes, memberships and settings; no object privilege at all."""
    roles = infra_roles(manifest)
    names = sorted(roles)
    quoted = ",".join("'" + name + "'" for name in names)
    attributes = rows(pg, f"SELECT rolname,rolcanlogin,rolsuper,rolcreatedb,rolcreaterole,rolinherit,rolreplication,rolbypassrls,rolconnlimit FROM pg_roles WHERE rolname IN ({quoted}) ORDER BY rolname")
    expected = [[name, "t", "f", "f", "f", "f", "t" if roles[name]["replication"] else "f", "f", str(roles[name]["connlimit"])] for name in names]
    assert attributes == expected, f"infra role attributes: {attributes}"
    memberships = rows(pg, f"SELECT pg_get_userbyid(roleid),pg_get_userbyid(member),pg_get_userbyid(grantor),inherit_option,set_option,admin_option FROM pg_auth_members WHERE roleid IN (SELECT oid FROM pg_roles WHERE rolname IN ({quoted})) OR member IN (SELECT oid FROM pg_roles WHERE rolname IN ({quoted})) ORDER BY 1,2")
    expected = sorted([builtin, name, "postgres", "t", "f", "f"] for name in names for builtin in roles[name]["member_of"])
    assert memberships == expected, f"infra role memberships: {memberships}"
    settings = rows(pg, f"SELECT r.rolname,s.setting FROM pg_roles r CROSS JOIN LATERAL unnest(COALESCE(r.rolconfig,'{{}}'::text[])) s(setting) WHERE r.rolname IN ({quoted}) ORDER BY 1,2")
    expected = sorted([name, setting] for name in names for setting in roles[name]["settings"])
    assert settings == expected, f"infra role settings: {settings}"
    # Settings live in rolconfig only: an ALTER ROLE … IN DATABASE … SET drift is red.
    per_database = rows(pg, f"SELECT pg_get_userbyid(setrole),setdatabase,setconfig FROM pg_db_role_setting WHERE setdatabase<>0 AND setrole IN (SELECT oid FROM pg_roles WHERE rolname IN ({quoted})) ORDER BY 1,2")
    assert per_database == [], f"infra role per-database settings: {per_database}"
    # The only ACL entries naming an infra role anywhere in the catalog: EXECUTE
    # (no grant option, granted by the bootstrap owner) on its `execute` functions.
    function_acl = rows(pg, f"SELECT r.rolname,p.oid::regprocedure::text,a.privilege_type,a.is_grantable,pg_get_userbyid(a.grantor) FROM pg_proc p CROSS JOIN LATERAL aclexplode(p.proacl) a JOIN pg_roles r ON r.oid=a.grantee WHERE r.rolname IN ({quoted}) ORDER BY 1,2,3")
    expected = sorted([name, function, "EXECUTE", "f", "postgres"] for name in names for function in roles[name]["execute"])
    assert function_acl == expected, f"infra role function ACL: {function_acl}"
    dependencies = rows(pg, f"SELECT r.rolname,d.classid::regclass::text,CASE WHEN d.classid='pg_proc'::regclass THEN d.objid::regprocedure::text ELSE d.objid::text END,d.deptype FROM pg_shdepend d JOIN pg_roles r ON r.oid=d.refobjid WHERE d.refclassid='pg_authid'::regclass AND r.rolname IN ({quoted}) AND d.deptype IN ('o','a','i','r') ORDER BY 1,2,3,4")
    expected = sorted([name, "pg_proc", function, "a"] for name in names for function in roles[name]["execute"])
    assert dependencies == expected, f"infra role ownership/ACL dependencies: {dependencies}"
    # Nothing beyond PUBLIC's CONNECT: no schema, relation, column, sequence,
    # product routine or temp/create right.
    granted = rows(pg, f"""SELECT r.rolname,'schema',n.nspname FROM pg_roles r CROSS JOIN pg_namespace n WHERE r.rolname IN ({quoted}) AND n.nspname !~ '^pg_' AND n.nspname<>'information_schema' AND (has_schema_privilege(r.oid,n.oid,'USAGE') OR has_schema_privilege(r.oid,n.oid,'CREATE'))
UNION ALL SELECT r.rolname,'database',p FROM pg_roles r CROSS JOIN unnest(ARRAY['CREATE','TEMP']) p WHERE r.rolname IN ({quoted}) AND has_database_privilege(r.oid,current_database(),p)
UNION ALL SELECT r.rolname,'relation',c.oid::regclass::text FROM pg_roles r CROSS JOIN pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace WHERE r.rolname IN ({quoted}) AND n.nspname !~ '^pg_' AND n.nspname<>'information_schema' AND ((c.relkind IN ('r','p','v','m','f') AND (has_table_privilege(r.oid,c.oid,'{TABLE_RIGHTS}') OR has_any_column_privilege(r.oid,c.oid,'SELECT,INSERT,UPDATE,REFERENCES'))) OR (c.relkind='S' AND has_sequence_privilege(r.oid,c.oid,'USAGE,SELECT,UPDATE')))
UNION ALL SELECT r.rolname,'routine',p.oid::regprocedure::text FROM pg_roles r CROSS JOIN pg_proc p WHERE r.rolname IN ({quoted}) AND p.pronamespace='public'::regnamespace AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid='pg_proc'::regclass AND d.objid=p.oid AND d.deptype='e') AND has_function_privilege(r.oid,p.oid,'EXECUTE')
ORDER BY 1,2,3""")
    assert granted == [], f"infra role privileges: {granted}"
    for name in names:
        # CONNECT is PUBLIC's (1-03 revoked only TEMPORARY); pg_hba narrows it.
        assert pg.run("SELECT session_user", name) == name, name
        for sql in ("SELECT 1 FROM public.project LIMIT 0", "SET ROLE pg_read_all_stats", "SELECT count(*) FROM pg_ls_logdir()"):
            assert "permission denied" in pg.run(sql, name, fail=True), (name, sql)
        # pg_read_all_settings is not granted: superuser-only settings stay hidden.
        assert pg.run("SHOW primary_conninfo", name, fail=True).strip() == INFRA_SETTING_REFUSAL, name
        if roles[name]["member_of"]:
            assert pg.run("SHOW default_transaction_read_only", name) == "on", name
            # pg_read_all_stats: other sessions' query text is visible.
            assert pg.run("SELECT count(*) FROM pg_stat_activity WHERE query='<insufficient privilege>'", name) == "0", name
            assert pg.run("SELECT count(*) > 0 FROM pg_ls_waldir()", name) == "t", name
        else:
            assert "permission denied for function pg_ls_waldir" in pg.run("SELECT count(*) FROM pg_ls_waldir()", name, fail=True), name


# 2-40: PUBLIC EXECUTE closed on every advisory function; only these product
# holders keep a narrow direct grant (wrappers + variable-key callers).
ADVISORY_EXECUTE = frozenset({
    ("cp_owner", "pg_try_advisory_lock(bigint)"),
    ("cp_owner", "pg_advisory_unlock(bigint)"),
    ("cp_owner", "pg_advisory_xact_lock(bigint)"),
    ("cp_owner", "pg_advisory_xact_lock(integer,integer)"),
    ("cp_api", "pg_try_advisory_lock(bigint)"),
    ("cp_api", "pg_advisory_xact_lock(bigint)"),
    ("cp_api", "pg_advisory_xact_lock(integer,integer)"),
})


def check_advisory_functions(pg, policy: dict) -> None:
    """Every advisory function of pg_catalog: no PUBLIC EXECUTE; effective
    EXECUTE of login/future/cp_owner roles exactly ADVISORY_EXECUTE."""
    roles = policy["login_roles"] + policy["future_roles"] + ["cp_owner"]
    quoted = ",".join("'" + role + "'" for role in roles)
    found = rows(
        pg,
        "SELECT p.oid::regprocedure::text,EXISTS (SELECT 1 FROM aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a WHERE a.grantee=0 AND a.privilege_type='EXECUTE') FROM pg_proc p WHERE p.pronamespace='pg_catalog'::regnamespace AND p.proname ~ 'advisory' ORDER BY 1",
    )
    actual = rows(
        pg,
        f"SELECT r.rolname,p.oid::regprocedure::text FROM pg_roles r CROSS JOIN pg_proc p WHERE r.rolname IN ({quoted}) AND p.pronamespace='pg_catalog'::regnamespace AND p.proname ~ 'advisory' AND has_function_privilege(r.oid,p.oid,'EXECUTE') ORDER BY 1,2",
    )
    public = [signature for signature, executable in found if executable == "t"]
    expected = sorted([list(pair) for pair in ADVISORY_EXECUTE])
    extra = [row for row in actual if row not in expected]
    missing = [row for row in expected if row not in actual]
    assert not public and not extra and not missing, (
        f"pg_catalog advisory functions: public={public[:4]!r} extra={extra[:4]!r} missing={missing[:4]!r}"
    )
    # Salt wrappers: LOGIN may take the key only through the SD functions.
    assert pg.run("SELECT public.salt_leader_try()", "salt_rotator") in {"t", "f"}
    assert pg.run("SELECT public.salt_leader_release()", "salt_rotator") in {"t", "f"}
    denied = pg.run("SELECT pg_catalog.pg_try_advisory_lock(2020511)", "salt_rotator", fail=True)
    assert "permission denied" in denied, denied
    foreign = pg.run("SELECT public.salt_leader_try()", "cp_api", fail=True)
    assert "permission denied" in foreign, foreign
    # Red control: restoring PUBLIC EXECUTE on any advisory function turns the audit red.
    pg.run("GRANT EXECUTE ON FUNCTION pg_catalog.pg_advisory_lock(integer,integer) TO PUBLIC")
    try:
        try:
            check_advisory_functions_audit_only(pg, roles)
        except AssertionError as error:
            assert "public=" in str(error), error
        else:
            raise AssertionError("advisory PUBLIC grant did not turn the audit red")
    finally:
        pg.run("REVOKE EXECUTE ON FUNCTION pg_catalog.pg_advisory_lock(integer,integer) FROM PUBLIC")


def check_advisory_functions_audit_only(pg, roles: list[str]) -> None:
    quoted = ",".join("'" + role + "'" for role in roles)
    found = rows(
        pg,
        "SELECT p.oid::regprocedure::text,EXISTS (SELECT 1 FROM aclexplode(COALESCE(p.proacl,acldefault('f',p.proowner))) a WHERE a.grantee=0 AND a.privilege_type='EXECUTE') FROM pg_proc p WHERE p.pronamespace='pg_catalog'::regnamespace AND p.proname ~ 'advisory' ORDER BY 1",
    )
    public = [signature for signature, executable in found if executable == "t"]
    assert not public, f"pg_catalog advisory functions: public={public[:4]!r}"

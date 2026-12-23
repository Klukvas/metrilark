#!/usr/bin/env python3
"""Discover ACL-bearing catalogs; compare identities, raw ACLs and capabilities.

PG18 catalog/reference contracts:
https://www.postgresql.org/docs/18/catalogs.html
https://www.postgresql.org/docs/18/functions-info.html#FUNCTIONS-INFO-ACCESS-TABLE
NULL is deliberately distinct from an explicit acldefault. Effective privileges
are checked separately; materializing a default ACL still changes stored policy.
"""
from __future__ import annotations

import json
import re
import subprocess
from typing import Any

PATH = "\\set QUIET on\nSET search_path = pg_catalog;\n"
TABLE = ("SELECT", "INSERT", "UPDATE", "DELETE", "TRUNCATE", "REFERENCES", "TRIGGER", "MAINTAIN")
COLUMN = ("SELECT", "INSERT", "UPDATE", "REFERENCES")
# catalog, column, FROM, identity, owner, default kind, inquiry, argument, rights
HANDLERS = (
    ("pg_class", "relacl", "pg_class x JOIN pg_namespace n ON n.oid=x.relnamespace", "json_build_array(n.nspname,x.relname)", "x.relowner", "CASE WHEN x.relkind='S' THEN 's' ELSE 'r' END", "table", "x.oid", TABLE),
    ("pg_attribute", "attacl", "pg_attribute x JOIN pg_class c ON c.oid=x.attrelid JOIN pg_namespace n ON n.oid=c.relnamespace", "json_build_array(n.nspname,c.relname,x.attname)", "c.relowner", "'c'", "column", "c.oid,x.attnum", COLUMN),
    ("pg_proc", "proacl", "pg_proc x", "json_build_array(x.oid::regprocedure::text)", "x.proowner", "'f'", "function", "x.oid", ("EXECUTE",)),
    ("pg_namespace", "nspacl", "pg_namespace x", "json_build_array(x.nspname)", "x.nspowner", "'n'", "schema", "x.oid", ("USAGE", "CREATE")),
    ("pg_database", "datacl", "pg_database x", "json_build_array(x.datname)", "x.datdba", "'d'", "database", "x.oid", ("CONNECT", "CREATE", "TEMPORARY")),
    ("pg_type", "typacl", "pg_type x JOIN pg_namespace n ON n.oid=x.typnamespace", "json_build_array(n.nspname,x.typname)", "x.typowner", "'T'", "type", "x.oid", ("USAGE",)),
    ("pg_language", "lanacl", "pg_language x", "json_build_array(x.lanname)", "x.lanowner", "'l'", "language", "x.oid", ("USAGE",)),
    ("pg_largeobject_metadata", "lomacl", "pg_largeobject_metadata x", "json_build_array('large object')", "x.lomowner", "'L'", "largeobject", "x.oid", ("SELECT", "UPDATE")),
    ("pg_foreign_data_wrapper", "fdwacl", "pg_foreign_data_wrapper x", "json_build_array(x.fdwname)", "x.fdwowner", "'F'", "foreign_data_wrapper", "x.oid", ("USAGE",)),
    ("pg_foreign_server", "srvacl", "pg_foreign_server x", "json_build_array(x.srvname)", "x.srvowner", "'S'", "server", "x.oid", ("USAGE",)),
    ("pg_tablespace", "spcacl", "pg_tablespace x", "json_build_array(x.spcname)", "x.spcowner", "'t'", "tablespace", "x.oid", ("CREATE",)),
    ("pg_parameter_acl", "paracl", "pg_parameter_acl x", "json_build_array(x.parname)", "(SELECT oid FROM pg_roles WHERE rolname='postgres')", "'p'", "parameter", "x.parname", ("SET", "ALTER SYSTEM")),
    ("pg_default_acl", "defaclacl", "pg_default_acl x LEFT JOIN pg_namespace n ON n.oid=x.defaclnamespace", "json_build_array(pg_get_userbyid(x.defaclrole),COALESCE(n.nspname,''),x.defaclobjtype)", "x.defaclrole", None, None, None, ()),
    ("pg_init_privs", "initprivs", "pg_init_privs x CROSS JOIN LATERAL pg_identify_object(x.classoid,x.objoid,x.objsubid) i", "json_build_array(i.type,i.schema,i.identity,x.objsubid,x.privtype)", "0", None, None, None, ()),
)
EXPECTED_COLUMNS = frozenset({
    ("pg_class", "relacl"), ("pg_attribute", "attacl"), ("pg_proc", "proacl"),
    ("pg_namespace", "nspacl"), ("pg_database", "datacl"), ("pg_type", "typacl"),
    ("pg_language", "lanacl"), ("pg_largeobject_metadata", "lomacl"),
    ("pg_foreign_data_wrapper", "fdwacl"), ("pg_foreign_server", "srvacl"),
    ("pg_tablespace", "spcacl"), ("pg_parameter_acl", "paracl"),
    ("pg_default_acl", "defaclacl"), ("pg_init_privs", "initprivs"),
})
# PostgreSQL REL_18_6 src/backend/catalog/system_views.sql has no aclitem[]
# projections, including its SELECT * views. Do not invent forwarding rules.
# https://github.com/postgres/postgres/blob/REL_18_6/src/backend/catalog/system_views.sql
# Every future rule must name one view column and its handled base column.
# 2-01 S2 adds no rule. The textual derived_reference() below is a fixture-only
# control: a product rule must first add pg_depend lineage (classid=pg_rewrite,
# refobjsubid of the base column) plus a data comparison, so a non-empty
# DERIVED_COLUMNS is rejected until that proof exists.
DERIVED_COLUMNS: dict[tuple[str, str], tuple[str, str]] = {}


def literal(value: str) -> str:
    return "'" + value.replace("'", "''") + "'"


def query(pg: Any, sql: str, *, baseline: bool = False) -> Any:
    if not baseline:
        return json.loads(pg.run(PATH + sql))
    result = subprocess.run(pg.cluster.command("postgres", "template1"), input=PATH + sql,
                            text=True, capture_output=True, timeout=35)
    assert result.returncode == 0, f"template1 catalog ACL baseline failed: {result.stderr.strip()}"
    return json.loads(result.stdout)


def discovered_columns(pg: Any, *, schema: str = "pg_catalog",
                       derived: dict[tuple[str, str], tuple[str, str]] | None = None) -> list[dict]:
    data = query(pg, f"""SELECT COALESCE(json_agg(t ORDER BY t.relation,t.column),'[]'::json)
FROM (SELECT c.relname AS relation,a.attname AS column,c.relkind AS kind,c.relisshared AS shared
 FROM pg_attribute a JOIN pg_class c ON c.oid=a.attrelid
 JOIN pg_namespace n ON n.oid=c.relnamespace
 WHERE n.nspname={literal(schema)}
 AND a.atttypid='aclitem[]'::regtype AND a.attnum>0 AND NOT a.attisdropped) t""")
    assert data, "empty ACL column discovery"
    found = {(row["relation"], row["column"]): row["shared"] for row in data}
    assert len(found) == len(data), "duplicate ACL column discovery"
    handled = {(row[0], row[1]) for row in HANDLERS}
    if derived is None and DERIVED_COLUMNS:
        raise AssertionError("derived ACL rules require pg_depend lineage proof; textual view matching is fixture-only")
    rules = DERIVED_COLUMNS if derived is None else derived
    # A fixture schema must not inherit the pg_catalog base-handler namespace.
    direct = handled if schema == "pg_catalog" else set()
    unhandled = sorted(set(found) - direct - set(rules))
    assert not unhandled, "; ".join(f"unhandled ACL column {rel}.{col}" for rel, col in unhandled)
    for row in data:
        key = (row['relation'], row['column'])
        if key in rules:
            base = rules[key]
            assert row['kind'] == 'v' and base in handled, f"invalid derived ACL rule: {key!r}"
            definition = query(pg, f"SELECT to_json(pg_get_viewdef(format('%I.%I',{literal(schema)},{literal(key[0])})::regclass,true))")
            assert derived_reference(definition, *base), f"derived ACL view definition mismatch: {key[0]}.{key[1]}"
        else:
            assert row['kind'] == 'r', f"unhandled ACL column {key[0]}.{key[1]}"
    if schema == "pg_catalog":
        assert EXPECTED_COLUMNS <= set(found), f"missing PG18 ACL columns: {sorted(EXPECTED_COLUMNS-set(found))!r}"
    return [{**row, 'coverage': 'derived view' if (row['relation'], row['column']) in rules else 'shared' if row['shared'] else 'table'} for row in data]


def definition_tokens(definition: str) -> list[tuple[str, str]]:
    """Keep quoted identifiers atomic; data literals cannot become SQL names."""
    pattern = r"(?P<comment>/\*.*?\*/|--[^\n]*)|(?P<literal>[eE]'(?:\\.|''|[^'\\])*'|'(?:''|[^'])*')|(?P<quoted>\"(?:\"\"|[^\"])*\")|(?P<word>[a-zA-Z_][a-zA-Z_0-9$]*)|(?P<symbol>\S)"
    tokens = []
    for match in re.finditer(pattern, definition, re.DOTALL):
        kind, value = match.lastgroup, match.group()
        assert kind is not None
        if kind == 'comment':
            continue
        if kind == 'quoted':
            tokens.append(('name', value[1:-1].replace('""', '"')))
        elif kind == 'word':
            tokens.append(('word', value.lower()))
        else:
            tokens.append((kind, value))
    return tokens


def identifier_path(tokens: list[tuple[str, str]], start: int) -> tuple[list[str], int]:
    path = []
    index = start
    while index < len(tokens) and tokens[index][0] in ('name', 'word'):
        path.append(tokens[index][1])
        index += 1
        if index >= len(tokens) or tokens[index] != ('symbol', '.'):
            break
        index += 1
    return path, index


def relation_source_positions(tokens: list[tuple[str, str]]) -> frozenset[int]:
    positions: frozenset[int] = frozenset()
    from_depths: frozenset[int] = frozenset()
    depth = 0
    clause_ends = {'where', 'group', 'having', 'window', 'order', 'limit', 'offset', 'fetch', 'union', 'except', 'intersect', 'select'}
    for index, token in enumerate(tokens):
        if token == ('symbol', '('):
            depth += 1
        elif token == ('symbol', ')'):
            from_depths = frozenset(level for level in from_depths if level < depth)
            depth -= 1
        elif token[0] == 'word' and token[1] in clause_ends:
            from_depths = from_depths - {depth}
        if token == ('word', 'from'):
            from_depths = from_depths | {depth}
        if token not in (('word', 'from'), ('word', 'join')) and not (token == ('symbol', ',') and depth in from_depths):
            continue
        start = index + 1
        while start < len(tokens) and tokens[start] in (('word', 'only'), ('word', 'lateral')):
            start += 1
        path, end = identifier_path(tokens, start)
        if not path:
            # Unsupported grouped/subquery source syntax needs an explicit
            # review before a derived rule can rely on this textual check.
            return frozenset(range(len(tokens)))
        positions = positions | frozenset(range(start, end))
    return positions


def column_references(tokens: list[tuple[str, str]]) -> list[list[str]]:
    source_positions = relation_source_positions(tokens)
    references = []
    for position, item in enumerate(tokens):
        if item[0] not in ('name', 'word') or position in source_positions:
            continue
        if position and tokens[position - 1] in (('symbol', '.'), ('word', 'as'), ('word', 'collate')):
            continue
        if position >= 2 and tokens[position - 2:position] == [('symbol', ':'), ('symbol', ':')]:
            continue
        reference, end = identifier_path(tokens, position)
        if end < len(tokens) and tokens[end] == ('symbol', '('):
            continue
        references.append(reference)
    return references


def derived_reference(definition: str, relation: str, column: str) -> bool:
    # This checks textual references, not projection lineage. In particular a
    # quoted "pg_class.relacl" is one name, never the path pg_class -> relacl.
    tokens = definition_tokens(definition)
    references = column_references(tokens)
    reserved = {'where', 'join', 'left', 'right', 'full', 'cross', 'on', 'group', 'order', 'inner', 'limit', 'union'}
    for index, token in enumerate(tokens):
        if token not in (('word', 'from'), ('word', 'join')):
            continue
        source, end = identifier_path(tokens, index + 1)
        if source not in ([relation], ['pg_catalog', relation]) or (end < len(tokens) and tokens[end] == ('symbol', '(')):
            continue
        alias = relation
        if end < len(tokens) and tokens[end] == ('word', 'as'):
            end += 1
        if end < len(tokens) and tokens[end][0] in ('name', 'word') and tokens[end] not in {('word', word) for word in reserved}:
            alias = tokens[end][1]
        for reference in references:
            if reference == [alias, column] or (alias == relation and reference == ['pg_catalog', relation, column]):
                return True
    return False


def discover(pg: Any, *, schema: str = "pg_catalog",
             derived: dict[tuple[str, str], tuple[str, str]] | None = None) -> dict[tuple[str, str], bool]:
    return {(row['relation'], row['column']): row['shared']
            for row in discovered_columns(pg, schema=schema, derived=derived)}


def capability_sql(kind: str, argument: str, rights: tuple[str, ...], roles: list[str]) -> str:
    if not roles:
        return "'[]'::json"
    inquiry = f"has_{kind}_privilege(r.oid,{argument},p)"
    if kind == "table":
        inquiry = "CASE WHEN x.relkind='S' THEN has_sequence_privilege(r.oid,x.oid,p) ELSE " + inquiry + " END"
        rights_sql = "CASE WHEN x.relkind='S' THEN ARRAY['SELECT','UPDATE','USAGE'] ELSE ARRAY[" + ",".join(map(literal, rights)) + "] END"
    else:
        rights_sql = "ARRAY[" + ",".join(map(literal, rights)) + "]"
    return f"""(SELECT COALESCE(json_agg(json_build_array(r.rolname,p,{inquiry}) ORDER BY r.rolname,p),'[]'::json)
 FROM pg_roles r CROSS JOIN unnest({rights_sql}) p
 WHERE r.rolname IN ({','.join(map(literal, roles))}))"""


def inventory(pg: Any, roles: list[str], *, baseline: bool = False, shared_only: bool = False) -> dict:
    columns = discover(pg)
    parts = []
    for relation, column, source, key, owner, default, kind, argument, rights in HANDLERS:
        shared = columns[(relation, column)]
        if shared_only and not shared and relation not in ("pg_class", "pg_attribute"):
            continue
        acl = f"x.{column}"
        effective = capability_sql(kind, argument, rights, roles) if kind else "'[]'::json"
        public = "'[]'::json" if not default else f"(SELECT COALESCE(json_agg(a.privilege_type ORDER BY a.privilege_type),'[]'::json) FROM aclexplode(COALESCE({acl},acldefault(({default})::\"char\",{owner}))) a WHERE a.grantee=0)"
        shared_sql = "x.relisshared" if relation == "pg_class" else "c.relisshared" if relation == "pg_attribute" else str(shared).lower()
        where = " WHERE x.attnum<>0 AND NOT x.attisdropped" if relation == "pg_attribute" else ""
        if shared_only and relation in ("pg_class", "pg_attribute"):
            where += (" AND " if where else " WHERE ") + shared_sql
        if relation == "pg_attribute":
            public = "(SELECT COALESCE(json_agg(DISTINCT a.privilege_type),'[]'::json) FROM aclexplode(COALESCE(x.attacl,acldefault('c',c.relowner)) || COALESCE(c.relacl,acldefault('r',c.relowner))) a WHERE a.grantee=0)"
        # Indexes cannot carry SQL privileges; retain their raw ACL inventory.
        if relation == "pg_class":
            effective = f"CASE WHEN x.relkind IN ('r','p','v','m','f','S') THEN {effective} ELSE '[]'::json END"
        if relation == "pg_attribute":
            effective = f"CASE WHEN c.relkind IN ('r','p','v','m','f') THEN {effective} ELSE '[]'::json END"
        rights_sql = "json_build_array(" + ",".join(map(literal, rights)) + ")"
        if relation == "pg_class":
            rights_sql = f"CASE WHEN x.relkind='S' THEN json_build_array('SELECT','UPDATE','USAGE') WHEN x.relkind IN ('r','p','v','m','f') THEN {rights_sql} ELSE '[]'::json END"
        if relation == "pg_attribute":
            rights_sql = f"CASE WHEN c.relkind IN ('r','p','v','m','f') THEN {rights_sql} ELSE '[]'::json END"
        parts.append(f"SELECT {literal(relation+'.'+column)} AS catalog,{key} AS key,{acl}::text AS acl,{shared_sql} AS shared,pg_get_userbyid({owner}) AS owner,{effective} AS effective,{public} AS public,{rights_sql} AS rights FROM {source}{where}")
    data = query(pg, "SELECT COALESCE(json_agg(t),'[]'::json) FROM (" + " UNION ALL ".join(parts) + ") t", baseline=baseline)
    keys = [(row["catalog"], tuple(row["key"])) for row in data]
    assert len([key for key in keys if key[0] != "pg_largeobject_metadata.lomacl"]) == len(set(key for key in keys if key[0] != "pg_largeobject_metadata.lomacl")), "duplicate stable ACL object identity"
    assert all((row['key'][0] is not None and row['key'][2] is not None)
               if row['catalog'] == 'pg_init_privs.initprivs'
               else all(part is not None for part in row['key']) for row in data), "invalid ACL object identity"
    return dict(zip(keys, data))


def parameter_capabilities(pg: Any, roles: list[str]) -> list:
    return query(pg, f"""SELECT COALESCE(json_agg(t ORDER BY t.name,t.role,t.privilege),'[]'::json)
FROM (SELECT p.name,r.rolname AS role,v AS privilege,
 has_parameter_privilege(r.oid,p.name,v) AS allowed,has_parameter_privilege('public',p.name,v) AS public
 FROM (SELECT name FROM pg_settings UNION SELECT parname FROM pg_parameter_acl
 WHERE parname NOT IN (SELECT name FROM pg_settings)) p
 CROSS JOIN pg_roles r CROSS JOIN unnest(ARRAY['SET','ALTER SYSTEM']) v
 WHERE r.rolname IN ({','.join(map(literal,roles))})) t""")


def shared_snapshot(pg: Any) -> dict:
    # Roles do not yet exist; save PUBLIC semantics independent of role OIDs.
    return {"objects": inventory(pg, [], shared_only=True),
            "parameters": query(pg, "SELECT json_agg(t ORDER BY t.name,t.privilege) FROM (SELECT p.name,v AS privilege,has_parameter_privilege('public',p.name,v) AS allowed FROM (SELECT name FROM pg_settings UNION SELECT parname FROM pg_parameter_acl) p CROSS JOIN unnest(ARRAY['SET','ALTER SYSTEM']) v) t")}


def policy_exclusions(pg: Any, policy: dict) -> set:
    """Only exact policy parents and their catalog dependencies are delegated.

    Existing journal checks own tables/columns, exact policy routines, journal+public
    schemas, current database, and exact default rows. SQLx's one bookkeeping table and its
    dependency closure are harness artifacts; every one must keep NULL ACLs.
    """
    names = ','.join(map(literal, [*policy['tables'], 'event_seq', 'privacy_incident_incident_seq_seq']))
    # Exact policy routines are audited by journal_acl.check_functions; any
    # other journal overload stays in the generic inventory and fails here.
    routines = ' OR '.join(f"(p.proname={literal(entry['name'])} AND pg_get_function_identity_arguments(p.oid)={literal(entry['arguments'])})"
                           for entry in policy['functions']) or 'false'
    data = query(pg, f"""WITH RECURSIVE parents AS (
 SELECT c.oid,CASE WHEN n.nspname='public' THEN 'postgres'::regrole::oid ELSE c.relowner END AS owner FROM pg_class c JOIN pg_namespace n ON n.oid=c.relnamespace
 WHERE (n.nspname='journal' AND c.relname IN ({names}))
 OR (n.nspname='public' AND c.relname='_sqlx_migrations' AND c.relkind='r')
), edges AS (
 SELECT oid AS parent,reltoastrelid AS child FROM pg_class WHERE reltoastrelid<>0
 UNION ALL SELECT indrelid,indexrelid FROM pg_index
), relations AS (
 SELECT oid,owner FROM parents UNION
 SELECT e.child,p.owner FROM relations p JOIN edges e ON e.parent=p.oid
), types AS (
 SELECT t.oid,t.typarray,r.owner FROM pg_type t JOIN relations r ON r.oid=t.typrelid
)
SELECT COALESCE(json_agg(t),'[]'::json) FROM (
 SELECT 'pg_class.relacl' AS catalog,json_build_array(n.nspname,c.relname) AS key,
 c.relacl::text AS acl, NOT (n.nspname='journal' AND c.oid IN (SELECT oid FROM parents)) AS strict,c.relowner=r.owner AS owner_matches
 FROM relations r JOIN pg_class c ON c.oid=r.oid JOIN pg_namespace n ON n.oid=c.relnamespace
 UNION ALL SELECT 'pg_attribute.attacl',json_build_array(n.nspname,c.relname,a.attname),a.attacl::text,
 NOT (n.nspname='journal' AND c.oid IN (SELECT oid FROM parents)),c.relowner=r.owner
 FROM relations r JOIN pg_class c ON c.oid=r.oid JOIN pg_namespace n ON n.oid=c.relnamespace
 JOIN pg_attribute a ON a.attrelid=c.oid WHERE a.attnum<>0 AND NOT a.attisdropped
 UNION ALL SELECT 'pg_type.typacl',json_build_array(n.nspname,t.typname),t.typacl::text,true,t.typowner=r.owner
 FROM pg_type t JOIN pg_namespace n ON n.oid=t.typnamespace
 JOIN (SELECT oid,owner FROM types UNION SELECT typarray,owner FROM types) r ON r.oid=t.oid
 UNION ALL SELECT 'pg_proc.proacl',json_build_array(p.oid::regprocedure::text),p.proacl::text,false,true
 FROM pg_proc p WHERE p.pronamespace='journal'::regnamespace AND ({routines})
) t""")
    assert all(not row['strict'] or row['acl'] is None for row in data), "derived policy/harness object ACL must remain NULL"
    assert all(row['owner_matches'] for row in data), "derived policy/harness object owner differs from parent"
    excluded = {(row['catalog'], tuple(row['key'])) for row in data}
    excluded |= {('pg_namespace.nspacl', (name,)) for name in ('journal', 'public')}
    # 2-01 S5 leaf schema: owner and exact ACL audited by journal_acl.check_partition_schema.
    if 'partition_schema' in policy:
        excluded.add(('pg_namespace.nspacl', (policy['partition_schema']['name'],)))
    excluded |= {('pg_default_acl.defaclacl', (role, '', kind)) for role, namespace, kind in policy['default_acl'] if namespace == '0'}
    return excluded


PARAMETER_ACL = "pg_parameter_acl.paracl"


def parameter_baseline(baseline: dict, parameters: dict[str, str]) -> dict:
    """Baseline rows of exact policy parameters: a missing row is the empty default.

    GRANT … ON PARAMETER creates the pg_parameter_acl row; its raw ACL and
    effective rights are then fixed by the policy override, never inferred.
    """
    rows = dict(baseline)
    for name in parameters:
        key = (PARAMETER_ACL, (name,))
        rows.setdefault(key, {"acl": None, "owner": "postgres", "shared": True, "public": [],
                              "rights": ["SET", "ALTER SYSTEM"], "effective": []})
    return rows


def compare(current: dict, baseline: dict, exclusions: set, roles: list[str], *,
            function_policy: tuple[dict[str, str | None], set[tuple[str, str]]] | None = None,
            parameter_policy: tuple[dict[str, str], set[tuple[str, str, str]]] | None = None,
            language_policy: dict[str, str] | None = None,
            closed_policy: dict[str, str] | None = None) -> None:
    overrides, allowances = function_policy if function_policy is not None else ({}, set())
    parameters, parameter_rights = parameter_policy if parameter_policy is not None else ({}, set())
    baseline = parameter_baseline(baseline, parameters)
    failures = []
    for key in sorted(set(current) | set(baseline), key=str):
        if key in exclusions:
            continue
        actual, expected = current.get(key), baseline.get(key)
        label = f"{key[0]} {key[1]!r}"
        if actual is None or expected is None:
            failures.append(f"ACL object inventory differs from baseline: {label}")
            continue
        is_function = key[0] == 'pg_proc.proacl'
        signature = key[1][0] if is_function else ''
        expected_acl = overrides.get(signature, expected['acl']) if is_function else expected['acl']
        if key[0] == PARAMETER_ACL:
            expected_acl = parameters.get(key[1][0], expected['acl'])
        language = (language_policy or {}).get(key[1][0]) if key[0] == 'pg_language.lanacl' else None
        if language is not None:
            expected_acl = language
        # 2-31: a closed pg_catalog function (PUBLIC revoked in the journal
        # database only): the policy fixes its raw ACL and EXECUTE holders.
        closed = (closed_policy or {}).get(signature) if is_function else None
        if closed is not None:
            expected_acl = closed
        if (actual['acl'], actual['owner'], actual['shared']) != (expected_acl, expected['owner'], expected['shared']):
            failures.append(f"catalog ACL differs from baseline: {label}")
        wanted = (sorted([[role, right, right in expected['public']] for role in roles for right in expected['rights']])
                  if expected['shared'] else expected['effective'])
        if is_function:
            wanted = [[role, right, allowed or (right == 'EXECUTE' and (role, signature) in allowances)]
                      for role, right, allowed in wanted]
        if key[0] == PARAMETER_ACL:
            wanted = [[role, right, allowed or (role, key[1][0], right) in parameter_rights]
                      for role, right, allowed in wanted]
        if language is not None:
            holders = {item.split('=', 1)[0] for item in language.strip('{}').split(',')}
            wanted = [[role, right, role in holders] for role, right, _ in wanted]
        if closed is not None:
            holders = {item.split('=', 1)[0] for item in closed.strip('{}').split(',')}
            wanted = [[role, right, role in holders] for role, right, _ in wanted]
        if actual['effective'] != wanted:
            failures.append(f"effective catalog privileges exceed/differ from baseline: {label}")
    assert not failures, '; '.join(failures[:8])


def check(pg: Any, policy: dict, *,
          function_policy: tuple[dict[str, str | None], set[tuple[str, str]]] | None = None,
          parameter_policy: tuple[dict[str, str], set[tuple[str, str, str]]] | None = None) -> None:
    saved = getattr(pg, 'shared_catalog_acl', None)
    assert saved, 'missing trusted pre-migration shared catalog ACL baseline'
    current = inventory(pg, policy['roles'])
    # Any LO row is forbidden, including one with NULL ACL and no public grant.
    assert not any(key[0] == 'pg_largeobject_metadata.lomacl' for key in current), 'large objects must be absent'
    template = inventory(pg, policy['roles'], baseline=True)
    baseline = {**{key: row for key, row in template.items() if not row['shared']}, **saved['objects']}
    excluded = policy_exclusions(pg, policy)
    databases = getattr(pg, 'harness_databases', ())
    for name in databases:
        key = ('pg_database.datacl', (name,))
        row = current.get(key)
        if name == pg.name:
            excluded.add(key)
            continue
        assert row and row['owner'] == 'postgres', f'harness database missing/owner drift: {name}'
        # Existing policy checks handle the active database; other exact registered
        # clone databases mirror its ACL: owner plus CONNECT of the policy roles only.
        # Compare CONNECT holders as a set: a role's own down/up may REVOKE+GRANT
        # CONNECT and reorder pg_database.datacl without changing the grant set
        # (S6 budget_sampler after 3-02 added worker_reader to connect).
        # Effective CONNECT includes a grant inherited from a journal role
        # (journal_installer through journal_maint, 4-07 S4); it is NOLOGIN.
        inherited = policy.get('inherited_roles', {})
        connect = sorted(role for role in policy['roles']
                         if ({role} | set(inherited.get(role, []))) & set(policy.get('connect', [])))
        allowed = all(right[2] == (right[0] in connect and right[1] == 'CONNECT') for right in row['effective'])
        holders = {right[0] for right in row['effective'] if right[1] == 'CONNECT' and right[2]}
        assert holders == set(connect) and allowed, f'harness database ACL drift: {name}'
        excluded.add(key)
    for key in excluded:
        if key[0] == 'pg_type.typacl':
            assert current[key]['effective'] == sorted([[role, 'USAGE', True] for role in policy['roles']]), 'effective implicit row/array type privileges differ from default'
    compare(current, baseline, excluded, policy['roles'], function_policy=function_policy,
            parameter_policy=parameter_policy, language_policy=policy.get('language_acl'),
            closed_policy=dict((signature, raw) for signature, raw in policy.get('catalog_function_closed', [])))
    rights = parameter_policy[1] if parameter_policy is not None else set()
    params = parameter_capabilities(pg, policy['roles'])
    expected = sorted([[row['name'], role, row['privilege'], row['allowed'] or (role, row['name'], row['privilege']) in rights]
                       for row in saved['parameters'] for role in policy['roles']])
    actual = sorted([[row['name'], row['role'], row['privilege'], row['allowed']] for row in params])
    assert actual == expected, 'effective parameter privileges differ from pre-migration baseline'

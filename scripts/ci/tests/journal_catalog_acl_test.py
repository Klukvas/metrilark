#!/usr/bin/env python3
"""DB-free catalog coverage and raw/effective ACL comparator regressions."""
from __future__ import annotations

import importlib.util
import contextlib
import io
import json
import sys
from pathlib import Path
from typing import Any
import unittest
from unittest.mock import patch

SCRIPT = Path(__file__).resolve().parents[1] / "journal_catalog_acl.py"
spec = importlib.util.spec_from_file_location("journal_catalog_acl", SCRIPT)
assert spec and spec.loader
catalog = importlib.util.module_from_spec(spec)
spec.loader.exec_module(catalog)
schema_spec = importlib.util.spec_from_file_location("journal_schema", SCRIPT.with_name("journal_schema.py"))
assert schema_spec and schema_spec.loader
schema = importlib.util.module_from_spec(schema_spec)
sys.modules["journal_schema"] = schema
schema_spec.loader.exec_module(schema)


def discovered() -> list[dict]:
    return [{"relation": relation, "column": column, "kind": "r", "shared": relation in ("pg_database", "pg_tablespace", "pg_parameter_acl")}
            for relation, column in sorted(catalog.EXPECTED_COLUMNS)]


def row(*, acl: str | None = None, shared: bool = False) -> dict:
    return {"acl": acl, "owner": "postgres", "shared": shared,
            "public": ["USAGE"], "rights": ["USAGE"], "effective": [["journal_maint", "USAGE", True]]}


class CatalogAclTests(unittest.TestCase):
    def test_extra_discovered_column_fails_with_exact_identity(self) -> None:
        data = [*discovered(), {"relation": "pg_extra", "column": "extraacl", "shared": True}]
        with patch.object(catalog, "query", return_value=data):
            with self.assertRaisesRegex(AssertionError, "^unhandled ACL column pg_extra.extraacl$"):
                catalog.discover(None)

    def test_removing_real_handler_fails_as_unhandled(self) -> None:
        with patch.object(catalog, "HANDLERS", catalog.HANDLERS[1:]), patch.object(catalog, "query", return_value=discovered()):
            with self.assertRaisesRegex(AssertionError, "^unhandled ACL column pg_class.relacl$"):
                catalog.discover(None)

    def test_shared_effective_inventory_requires_every_role_and_right(self) -> None:
        key = ('pg_tablespace.spcacl', ('pg_default',))
        saved = {key: row(shared=True)}
        actual = {key: {**row(shared=True), 'effective': []}}
        with self.assertRaisesRegex(AssertionError, 'effective catalog privileges'):
            catalog.compare(actual, saved, set(), ['journal_maint'])

    def test_empty_discovery_fails_closed(self) -> None:
        with patch.object(catalog, "query", return_value=[]):
            with self.assertRaisesRegex(AssertionError, "empty ACL column discovery"):
                catalog.discover(None)

    def test_discovery_requires_all_pg18_columns_without_relation_kind_filter(self) -> None:
        with patch.object(catalog, "query", return_value=discovered()) as query:
            self.assertEqual(len(catalog.discover(None)), 14)
        query.assert_called_once()  # pg_get_viewdef must never be called on tables.
        sql = query.call_args.args[1]
        for contract in ("JOIN pg_class", "JOIN pg_namespace", "n.nspname='pg_catalog'", "a.attnum>0", "NOT a.attisdropped", "a.atttypid='aclitem[]'::regtype"):
            self.assertIn(contract, sql)
        self.assertNotIn("c.relkind=", sql)
        with patch.object(catalog, "query", return_value=discovered()[1:]):
            with self.assertRaisesRegex(AssertionError, "missing PG18 ACL columns"):
                catalog.discover(None)

    def test_unknown_view_acl_is_unhandled(self) -> None:
        for kind in ('v', 'm', 'f', 'p'):
            data = [{"relation": "v", "column": "someacl", "kind": kind, "shared": False}]
            with self.subTest(kind=kind), patch.object(catalog, "query", return_value=data):
                with self.assertRaisesRegex(AssertionError, "^unhandled ACL column v.someacl$"):
                    catalog.discover(None, schema="acl_fixture")

    def test_discovery_fixture_controls_are_registered_and_fail_for_exact_reason(self) -> None:
        pg = type('Database', (), {'clone': lambda self, name: self, 'run': lambda self, sql: ''})()
        reasons = ['unhandled ACL column v.someacl', 'derived ACL view definition mismatch: v.someacl']
        with patch.object(pg, 'clone', return_value=pg) as clone, patch.object(pg, 'run') as run, patch.object(schema.acl.catalog, 'discover', side_effect=[AssertionError(reason) for reason in reasons]) as discover, contextlib.redirect_stdout(io.StringIO()):
            schema.catalog_discovery_controls(pg)
        clone.assert_called_once_with('journal_negative_acl_view')
        run.assert_called_once_with("CREATE SCHEMA acl_fixture; CREATE VIEW acl_fixture.v AS SELECT '{}'::aclitem[] AS someacl")
        self.assertEqual([call.kwargs for call in discover.call_args_list], [
            {'schema': 'acl_fixture', 'derived': None},
            {'schema': 'acl_fixture', 'derived': {('v', 'someacl'): ('pg_class', 'relacl')}}])
        with patch.object(schema.acl.catalog, 'discover', side_effect=AssertionError('unrelated')):
            with self.assertRaisesRegex(AssertionError, 'failed for unrelated reason'):
                schema.catalog_discovery_controls(pg)

    def test_json_evidence_uses_factual_discovery_including_derived_and_shared(self) -> None:
        pg = type('Database', (), {'clone': lambda self, name: self, 'run': lambda self, sql: ''})()
        columns = [{'relation': 'pg_database', 'column': 'datacl', 'kind': 'r', 'shared': True, 'coverage': 'shared'},
                   {'relation': 'v', 'column': 'someacl', 'kind': 'v', 'shared': False, 'coverage': 'derived view'}]
        # Stop immediately after the evidence line, before unrelated controls.
        output = io.StringIO()
        with patch.object(schema.acl.catalog, 'discovered_columns', return_value=columns), patch.object(schema.acl, 'check', side_effect=RuntimeError('stop')), contextlib.redirect_stdout(output):
            with self.assertRaisesRegex(RuntimeError, 'stop'):
                schema.catalog_negative_controls(pg)
        line = output.getvalue().strip()
        self.assertTrue(line.startswith('journal-catalog-acl-columns: '))
        self.assertEqual(json.loads(line.split(': ', 1)[1]), columns)

    def test_derived_view_requires_exact_base_column_and_definition(self) -> None:
        data = [*discovered(), {"relation": "v", "column": "someacl", "kind": "v", "shared": False}]
        rules = {("v", "someacl"): ("pg_class", "relacl")}
        for definition, matches in (("SELECT pg_class.relacl AS someacl FROM pg_class", True),
                                    ("SELECT c.relacl AS someacl FROM pg_catalog.pg_class c", True),
                                    ('SELECT "pg_class"."relacl" AS someacl FROM "pg_catalog"."pg_class"', True),
                                    ('SELECT "source"."relacl" AS someacl FROM "pg_class" AS "source"', True),
                                    ('SELECT "source.with.dot"."relacl" AS someacl FROM pg_class AS "source.with.dot"', True),
                                    ('SELECT "source""name"."relacl" AS someacl FROM pg_class AS "source""name"', True),
                                    ("SELECT '{}'::aclitem[] AS someacl", False),
                                    ('SELECT \'{}\'::aclitem[] AS someacl, 1 AS "pg_class.relacl" FROM pg_class;', False),
                                    ('SELECT pg_class.relacl AS someacl FROM pg_class.other pg_class;', False),
                                    ('SELECT pg_class.relacl AS someacl FROM pg_class() AS pg_class;', False),
                                    ('SELECT c.relacl() AS someacl FROM pg_class c', False),
                                    ('SELECT (NULL::c.relacl)::aclitem[] AS someacl FROM pg_catalog.pg_class c;', False),
                                    ('SELECT CAST(NULL AS c.relacl)::aclitem[] AS someacl FROM pg_catalog.pg_class c;', False),
                                    ('SELECT \'{}\'::aclitem[] AS someacl FROM pg_catalog.pg_class c CROSS JOIN c.relacl;', False),
                                    ('SELECT \'{}\'::aclitem[] AS someacl FROM pg_catalog.pg_class c, c.relacl;', False),
                                    ('SELECT \'{}\'::aclitem[] AS someacl, \'x\'::text COLLATE c.relacl AS label FROM pg_catalog.pg_class c;', False),
                                    ('SELECT \'{}\'::aclitem[] AS someacl FROM pg_catalog.pg_class c WHERE c.relacl IS NULL;', True),
                                    ('SELECT \'{}\'::aclitem[] AS someacl, c.relacl FROM pg_catalog.pg_class c;', True),
                                    ('SELECT \'{}\'::aclitem[] AS someacl FROM pg_catalog.pg_class c WHERE coalesce(NULL, c.relacl) IS NULL;', True),
                                    ('SELECT \'{}\'::aclitem[] AS someacl FROM pg_catalog.pg_class c CROSS JOIN LATERAL unnest(coalesce(NULL, c.relacl)) a;', True),
                                    ("SELECT 'pg_class.relacl'::text AS someacl FROM pg_class", False),
                                    ("SELECT pg_class.relname AS someacl FROM pg_class", False),
                                    ("SELECT pg_class.relacl AS someacl FROM other.pg_class", False),
                                    ("SELECT other.relacl AS someacl FROM other", False)):
            # Fixture-only textual control: rules are passed explicitly, never via DERIVED_COLUMNS.
            with self.subTest(definition=definition), patch.object(catalog, "query", side_effect=[data, definition]):
                if matches:
                    self.assertIn(("v", "someacl"), catalog.discover(None, derived=rules))
                else:
                    with self.assertRaisesRegex(AssertionError, "derived ACL view definition mismatch: v.someacl"):
                        catalog.discover(None, derived=rules)

    def test_product_derived_rule_without_lineage_proof_is_impossible(self) -> None:
        # m1: S2 adds no derived rule; a product rule must bring pg_depend lineage.
        self.assertEqual(catalog.DERIVED_COLUMNS, {})
        data = [*discovered(), {"relation": "v", "column": "someacl", "kind": "v", "shared": False}]
        definition = "SELECT pg_class.relacl AS someacl FROM pg_class"
        with patch.object(catalog, "DERIVED_COLUMNS", {("v", "someacl"): ("pg_class", "relacl")}), patch.object(catalog, "query", side_effect=[data, definition]) as query:
            with self.assertRaisesRegex(AssertionError, "require pg_depend lineage proof"):
                catalog.discover(None)
        query.assert_called_once()  # rejected before any textual definition match

    def function_policy_case(self, *, acl: str, grants: set[tuple[str, str]], overrides: dict[str, str | None],
                             allowances: set[tuple[str, str]]) -> None:
        signatures = ("pg_reload_conf()", "pg_rotate_logfile()")
        roles = ["journal_guard", "journal_maint"]
        def entry(signature: str, *, current: bool) -> dict:
            return {"acl": acl if current and signature == "pg_reload_conf()" else "{postgres=X/postgres}",
                    "owner": "postgres", "shared": False, "public": [], "rights": ["EXECUTE"],
                    "effective": sorted([[role, "EXECUTE", current and (role, signature) in grants] for role in roles])}
        current = {("pg_proc.proacl", (signature,)): entry(signature, current=True) for signature in signatures}
        baseline = {("pg_proc.proacl", (signature,)): entry(signature, current=False) for signature in signatures}
        catalog.compare(current, baseline, set(), roles, function_policy=(overrides, allowances))

    def test_function_policy_branch_is_exact_by_role_signature_and_acl(self) -> None:
        # m2: every mismatch in the function_policy branch is RED; exact match is GREEN.
        raw = "{postgres=X/postgres,journal_guard=X/postgres}"
        exact = {"pg_reload_conf()": raw}
        allowed = {("journal_guard", "pg_reload_conf()")}
        self.function_policy_case(acl=raw, grants=allowed, overrides=exact, allowances=allowed)
        red = {
            "allowed role on another signature": dict(acl=raw, grants={("journal_guard", "pg_rotate_logfile()")}, overrides=exact, allowances=allowed),
            "other role on the allowed signature": dict(acl=raw, grants={("journal_maint", "pg_reload_conf()")}, overrides=exact, allowances=allowed),
            "ACL difference without allowance": dict(acl=raw, grants=allowed, overrides={}, allowances=set()),
            "allowance without the actual privilege": dict(acl="{postgres=X/postgres}", grants=set(), overrides=exact, allowances=allowed),
        }
        for label, case in red.items():
            with self.subTest(label), self.assertRaisesRegex(AssertionError, "catalog ACL differs from baseline|effective catalog privileges"):
                self.function_policy_case(**case)

    def closed_case(self, *, acl: str, holders: set[str]) -> None:
        roles = ['ingest_writer', 'journal_maint', 'journal_owner']
        signature = 'pg_try_advisory_lock(integer,integer)'
        closed = {signature: '{postgres=X/postgres,journal_owner=X/postgres}'}
        key = ('pg_proc.proacl', (signature,))
        # template1 keeps PUBLIC EXECUTE: every role may execute there.
        baseline = {key: {'acl': None, 'owner': 'postgres', 'shared': False, 'public': ['EXECUTE'], 'rights': ['EXECUTE'],
                          'effective': [[role, 'EXECUTE', True] for role in roles]}}
        current = {key: {**baseline[key], 'acl': acl, 'effective': [[role, 'EXECUTE', role in holders] for role in roles]}}
        catalog.compare(current, baseline, set(), roles, closed_policy=closed)

    def test_closed_function_branch_fixes_raw_acl_and_holders_exactly(self) -> None:
        # 2-31: PUBLIC revoked in the journal database only; the policy, not template1, is the expectation.
        exact = '{postgres=X/postgres,journal_owner=X/postgres}'
        self.closed_case(acl=exact, holders={'journal_owner'})
        red = {
            'another holder': dict(acl=exact, holders={'journal_owner', 'journal_maint'}),
            'missing holder': dict(acl=exact, holders=set()),
            'template1 ACL kept': dict(acl=None, holders={'ingest_writer', 'journal_maint', 'journal_owner'}),
            'extra raw grantee': dict(acl='{postgres=X/postgres,journal_owner=X/postgres,journal_maint=X/postgres}', holders={'journal_owner'}),
        }
        for label, case in red.items():
            with self.subTest(label), self.assertRaisesRegex(AssertionError, 'catalog ACL differs from baseline|effective catalog privileges'):
                self.closed_case(**case)

    def test_closed_function_policy_allows_exactly_three_advisory_grants(self) -> None:
        acl = schema.acl
        policy = acl.load()
        closed = acl.closed_functions(policy)
        self.assertEqual(len([signature for signature in closed if 'advisory' in signature]), 21)
        granted = {(role, signature) for signature, raw in closed.items() for role in acl.acl_holders(raw) - {'postgres'}}
        self.assertEqual(granted, set(acl.ADVISORY_EXECUTE))
        rows = policy['catalog_function_closed']
        bad = {
            'extra advisory grant': [[s, r.replace('}', ',journal_maint=X/postgres}') if s == 'pg_advisory_lock(bigint)' else r] for s, r in rows],
            'missing advisory grant': [[s, '{postgres=X/postgres}'] for s, _ in rows],
            'PUBLIC item': [[s, r.replace('}', ',=X/postgres}') if s == 'pg_advisory_lock(bigint)' else r] for s, r in rows],
            'unsorted': list(reversed(rows)),
            'duplicate': rows + rows[:1],
        }
        for label, value in bad.items():
            with self.subTest(label), self.assertRaises(ValueError):
                acl.closed_functions({**policy, 'catalog_function_closed': value})

    def test_advisory_invariant_does_not_depend_on_the_policy_list(self) -> None:
        acl = schema.acl
        policy = acl.load()
        closed = acl.closed_functions(policy)

        class Snapshot:
            def __init__(self, functions: dict[str, bool], grants: set[tuple[str, str]]) -> None:
                self.functions, self.grants = functions, grants

            def run(self, sql: str) -> str:
                if 'has_function_privilege' in sql:
                    return '\n'.join(f'{role}\t{signature}' for role, signature in sorted(self.grants))
                return '\n'.join(f'{signature}\t{"t" if public else "f"}' for signature, public in sorted(self.functions.items()))

        clean = {signature: False for signature in closed}
        acl.check_advisory_functions(Snapshot(clean, set(acl.ADVISORY_EXECUTE)), policy)
        red = {
            # A future PostgreSQL adds an advisory function executable by PUBLIC.
            'public=[\'pg_advisory_future(bigint)\'] unlisted=[\'pg_advisory_future(bigint)\']':
                Snapshot({**clean, 'pg_advisory_future(bigint)': True}, set(acl.ADVISORY_EXECUTE)),
            "extra=[['journal_maint', 'pg_advisory_lock(bigint)']]":
                Snapshot(clean, set(acl.ADVISORY_EXECUTE) | {('journal_maint', 'pg_advisory_lock(bigint)')}),
            "missing=[['ingest_writer', 'pg_advisory_xact_lock(bigint)']]":
                Snapshot(clean, set(acl.ADVISORY_EXECUTE) - {('ingest_writer', 'pg_advisory_xact_lock(bigint)')}),
        }
        for reason, snapshot in red.items():
            with self.subTest(reason), self.assertRaises(AssertionError) as raised:
                acl.check_advisory_functions(snapshot, policy)
            self.assertIn(reason, str(raised.exception))

    def test_null_and_explicit_acldefault_are_distinct_despite_equal_effective_rights(self) -> None:
        key = ('pg_type.typacl', ('pg_catalog', 'integer'))
        baseline = {key: row()}
        for raw in ('{}', '{=U/postgres,postgres=U/postgres}'):
            with self.subTest(raw=raw), self.assertRaisesRegex(AssertionError, "catalog ACL differs from baseline"):
                catalog.compare({key: row(acl=raw)}, baseline, set(), ['journal_maint'])
        catalog.compare(baseline, baseline, set(), ['journal_maint'])

    def test_shared_public_baseline_cannot_be_poisoned_by_current_grant(self) -> None:
        key = ('pg_tablespace.spcacl', ('pg_default',))
        saved = {key: {**row(shared=True), 'public': []}}
        with self.assertRaisesRegex(AssertionError, 'effective catalog privileges'):
            catalog.compare({key: row(shared=True)}, saved, set(), ['journal_maint'])

    def test_new_ungranted_object_and_removed_object_fail(self) -> None:
        key = ('pg_foreign_data_wrapper.fdwacl', ('probe',))
        for current, baseline in (({key: row()}, {}), ({}, {key: row()})):
            with self.assertRaisesRegex(AssertionError, 'ACL object inventory differs from baseline'):
                catalog.compare(current, baseline, set(), ['journal_maint'])

    def test_effective_privilege_drift_rejected_without_raw_acl_drift(self) -> None:
        key = ('pg_language.lanacl', ('sql',))
        for role in ('journal_owner', 'journal_maint', 'journal_operator'):
            expected = {**row(), 'effective': [[role, 'USAGE', False]]}
            actual = {**expected, 'effective': [[role, 'USAGE', True]]}
            with self.assertRaisesRegex(AssertionError, 'effective catalog privileges'):
                catalog.compare({key: actual}, {key: expected}, set(), [role])

    def test_initial_privilege_keys_identify_objects_instead_of_oids(self) -> None:
        handler = next(row for row in catalog.HANDLERS if row[0] == 'pg_init_privs')
        self.assertIn('pg_identify_object(x.classoid,x.objoid,x.objsubid)', handler[2])
        self.assertIn('i.identity,x.objsubid,x.privtype', handler[3])
        self.assertNotIn('objoid', handler[3])

    def test_generated_inventory_calls_every_effective_inquiry(self) -> None:
        replies = [discovered(), []]
        with patch.object(catalog, 'query', side_effect=replies) as query:
            catalog.inventory(None, ['journal_operator'])
        sql = query.call_args.args[1]
        for kind in ('table', 'column', 'function', 'schema', 'database', 'type', 'language', 'largeobject', 'foreign_data_wrapper', 'server', 'tablespace', 'parameter', 'sequence'):
            self.assertIn(f'has_{kind}_privilege', sql)
        self.assertIn("acldefault", sql)
        self.assertIn("x.relisshared AS shared", sql)
        self.assertIn("c.relisshared AS shared", sql)

    def test_parameter_inquiry_includes_ungranted_settings_and_public_snapshot(self) -> None:
        with patch.object(catalog, 'query', return_value=[]) as query:
            catalog.parameter_capabilities(None, ['journal_operator'])
        sql = query.call_args.args[1]
        self.assertIn('FROM pg_settings', sql)
        self.assertIn('FROM pg_parameter_acl', sql)
        self.assertIn("has_parameter_privilege('public',p.name,v)", sql)
        self.assertNotIn("context='user'", sql)

    def test_shared_restore_clears_only_control_created_parameter_row(self) -> None:
        pg = type('Database', (), {'run': lambda self, sql: ''})()
        with patch.object(pg, 'run') as run, patch.object(schema.acl.catalog, 'inventory', return_value={}) as verify:
            schema.restore_catalog_control(pg, 'parameter', {})
        self.assertEqual(run.call_args_list[0].args[0], 'REVOKE SET ON PARAMETER log_min_duration_statement FROM journal_maint')
        self.assertEqual(run.call_args_list[1].args[0], "DELETE FROM pg_catalog.pg_parameter_acl WHERE parname='log_min_duration_statement'")
        verify.assert_called_once_with(pg, [], shared_only=True)

    def test_shared_restore_preserves_null_or_exact_acl_even_when_revoke_fails(self) -> None:
        for kind, key, column in (('tablespace', ('pg_tablespace.spcacl', ('pg_default',)), 'spcacl'),
                                  ('parameter', ('pg_parameter_acl.paracl', ('log_min_duration_statement',)), 'paracl')):
            for raw in (None, '{}', '{postgres=C/postgres}'):
                before = {key: {'acl': raw}}
                pg = type('Database', (), {'run': lambda self, sql: ''})()
                with self.subTest(kind=kind, raw=raw), patch.object(pg, 'run', side_effect=[AssertionError('revoke failed'), '']) as run, patch.object(schema.acl.catalog, 'inventory', return_value=before) as verify:
                    with self.assertRaisesRegex(AssertionError, 'revoke failed'):
                        schema.restore_catalog_control(pg, kind, before)
                self.assertIn('FROM journal_maint', run.call_args_list[0].args[0])
                expected = 'NULL' if raw is None else catalog.literal(raw) + '::aclitem[]'
                self.assertIn(f'SET {column}={expected}', run.call_args_list[1].args[0])
                verify.assert_called_once_with(pg, [], shared_only=True)

    def test_shared_restore_mismatch_aborts(self) -> None:
        pg = type('Database', (), {'run': lambda self, sql: ''})()
        with patch.object(schema.acl.catalog, 'inventory', return_value={'unexpected': {}}):
            with self.assertRaisesRegex(AssertionError, 'shared catalog ACL restore verification'):
                schema.restore_catalog_control(pg, 'parameter', {})

    def test_new_controls_are_all_registered_and_reject_unrelated_reasons(self) -> None:
        reasons = {'lo_public': 'large objects must be absent', 'lo_empty': 'large objects must be absent',
                   'fdw': 'ACL object inventory differs from baseline: pg_foreign_data_wrapper.fdwacl',
                   'server': 'pg_foreign_server.srvacl', 'domain': 'pg_type.typacl',
                   'language': 'catalog ACL differs from baseline: pg_language.lanacl',
                   'tablespace': 'catalog ACL differs from baseline: pg_tablespace.spcacl', 'parameter': 'pg_parameter_acl.paracl',
                   # S4: ALTER SYSTEM of another parameter, and the guard's own one revoked.
                   'guard_alter_other': 'pg_parameter_acl.paracl', 'guard_revoke_parameter': 'pg_parameter_acl.paracl'}
        class Database:
            def __init__(self, name: str = '') -> None:
                self.name = name
                self.changed = False
                self.sql = ''
                self.clones: list = []
            def clone(self, name: str) -> Any:
                clone = Database(name.removeprefix('journal_negative_'))
                self.clones.append(clone)
                return clone
            def run(self, sql: str) -> str:
                self.changed = True
                self.sql = sql
                return ''
        def audit(pg: Any) -> None:
            if pg.changed:
                raise AssertionError(reasons[pg.name])
        pg = Database()
        with contextlib.redirect_stdout(io.StringIO()), patch.object(schema.acl.catalog, 'discovered_columns', return_value=discovered()), patch.object(schema.acl.catalog, 'inventory', return_value={}), patch.object(schema.acl, 'check', side_effect=audit), patch.object(schema, 'restore_catalog_control') as restore:
            schema.catalog_negative_controls(pg)
        self.assertEqual({clone.name for clone in pg.clones}, set(reasons))
        mutations = {clone.name: clone.sql for clone in pg.clones}
        self.assertEqual(mutations['lo_public'], "SELECT lo_from_bytea(987654321,decode('6a6f75726e616c2d61636c2d70726f6265','hex')); GRANT SELECT ON LARGE OBJECT 987654321 TO PUBLIC")
        self.assertEqual(mutations['tablespace'], 'GRANT CREATE ON TABLESPACE pg_default TO journal_maint')
        self.assertEqual(mutations['parameter'], 'GRANT SET ON PARAMETER log_min_duration_statement TO journal_maint')
        self.assertEqual(mutations['guard_alter_other'], 'GRANT ALTER SYSTEM ON PARAMETER wal_sender_timeout TO journal_guard')
        self.assertEqual(mutations['guard_revoke_parameter'], 'REVOKE ALTER SYSTEM ON PARAMETER synchronous_standby_names FROM journal_guard')
        self.assertEqual([call.args[1] for call in restore.call_args_list], ['tablespace', 'parameter', 'guard_alter_other', 'guard_revoke_parameter'])
        with contextlib.redirect_stdout(io.StringIO()), patch.object(schema.acl.catalog, 'discovered_columns', return_value=discovered()), patch.object(schema.acl.catalog, 'inventory', return_value={}), patch.object(schema.acl, 'check', side_effect=lambda pg: (_ for _ in ()).throw(AssertionError('unrelated')) if pg.changed else None):
            with self.assertRaisesRegex(AssertionError, 'failed for unrelated reason'):
                schema.catalog_negative_controls(Database())


if __name__ == '__main__':
    suite = unittest.defaultTestLoader.loadTestsFromTestCase(CatalogAclTests)
    assert suite.countTestCases() == 25, 'catalog selftest discovery silently changed'
    result = unittest.TextTestRunner(verbosity=2).run(suite)
    raise SystemExit(0 if result.wasSuccessful() else 1)

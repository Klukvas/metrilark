"""Methodology checks against actual full-path emitted SQL; no ClickHouse required."""
from __future__ import annotations

import sys
import unittest
from datetime import date
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import MagicMock, PropertyMock, patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
import full
import full_scrub
from generator import Day, FULL_ROWS
from harness import Reply
from vm.control import Blocked


class HashSetupTests(unittest.TestCase):
    def test_hash_is_native_uint64_with_query_parameter_provenance(self) -> None:
        client = MagicMock()
        client.query.return_value = Reply(200,str(2**64-1).encode(),'native-hash-id',.002)
        value,provenance = full_scrub.prepare_key_hash(client,'campaign_tag',{'use_query_cache':0})
        self.assertEqual(value,2**64-1)
        self.assertIs(type(value),int)
        self.assertEqual(client.query.call_args.args[0],'SELECT cityHash64({key:String})')
        self.assertEqual(client.query.call_args.kwargs['params'],{'key':'campaign_tag'})
        self.assertEqual(provenance['setup_query_id'],'native-hash-id')
        self.assertEqual(provenance['hash_algorithm'],'ClickHouse cityHash64(String)')
        self.assertEqual(provenance['bound_parameter'],'hash:UInt64')
        self.assertIn('synthetic',provenance['scope'])

    def test_non_uint64_or_failed_setup_is_rejected(self) -> None:
        for status,value in ((200,'-1'),(200,str(2**64)),(200,'1.5'),(500,'123')):
            client = MagicMock()
            client.query.return_value = Reply(status,value.encode(),'bad-setup',.001)
            with self.subTest(value=value,status=status), self.assertRaises(RuntimeError):
                full_scrub.prepare_key_hash(client,'campaign_tag',{})


class ActualFullPathSQLTests(unittest.TestCase):
    def setUp(self) -> None:
        self.before = {'rows':FULL_ROWS,'properties':10,'redacted':5,'removed':2,
                       'safe_properties':7,'safe_redacted':3,'safe_removed':1,'safe_digest':999}
        self.after = {**self.before,'properties':0,'redacted':0,'removed':0}
        self.profile = full.Profile('spike_full_unit',date(2026,11,12),database_uuid='owned')

    def assert_adr_filters(self, sql: str, params: dict) -> None:
        self.assertEqual(sql.count('cityHash64(k)!={hash:UInt64}'),3)
        self.assertNotIn('SHA256',sql)
        self.assertNotIn('{hash:String}',sql)
        self.assertIn('mapFilter((k,v)->cityHash64(k)!={hash:UInt64},properties)',sql)
        self.assertIn('mapFilter((k,v)->cityHash64(k)!={hash:UInt64},redacted_keys)',sql)
        self.assertIn('arrayFilter(k->cityHash64(k)!={hash:UInt64},removed_keys)',sql)
        self.assertIs(type(params['hash']),int)
        self.assertEqual(params['hash'],123456789)

    def test_actual_primary_method_emits_adr_cityhash_predicates(self) -> None:
        client = MagicMock()
        client.query.side_effect = [Reply(200,b'123456789','setup-primary',.001),
                                    Reply(200,b'','primary-id',.002)]
        client.rows.side_effect = [[],[{'mutation_id':'new','is_done':1,'latest_fail_reason':'','parts_to_do':0}]]
        with patch('full.assert_owned'), patch('full.key_coverage',side_effect=[self.before,self.after]), \
                patch('full.control_digest',return_value='controls'),patch('full.footprint',return_value={}):
            result = full.mutation_full(client,self.profile)
        emitted = client.query.call_args_list[1]
        self.assert_adr_filters(emitted.args[0],emitted.kwargs['params'])
        self.assertEqual(result['key_hash_setup']['setup_query_id'],'setup-primary')
        self.assertEqual(result['other_tenant_digest'],'controls')
        self.assertEqual(result['after'],self.after)

    def test_actual_fallback_method_emits_the_same_adr_predicates(self) -> None:
        client = MagicMock()
        client.rows.side_effect = [[],[{'name':column} for column in
                                      ('project_id','properties','redacted_keys','removed_keys')]]
        client.query.side_effect = [Reply(200,b'123456789','setup-fallback',.001),Reply(200,b'','empty-id',.001)]
        client.scalar.side_effect = ['2','5\t999','5\t999','1','0']
        with patch('full.assert_owned'),patch('full.key_coverage',side_effect=[self.before,self.after]), \
                patch('full.control_digest',return_value='controls'),patch('full.footprint',return_value={}), \
                patch('full.generate_day'),patch('full.execute') as execute, \
                patch.object(full.Profile,'days',new_callable=PropertyMock,return_value=(Day(self.profile.today,100,0),)):
            result = full.fallback_full(client,self.profile,False)
        emitted = next(call for call in execute.call_args_list if
                       call.args[1].startswith('INSERT INTO spike_full_unit.fallback_source SELECT'))
        self.assert_adr_filters(emitted.args[1],emitted.args[2])
        self.assertIn('if(project_id={project:UUID}',emitted.args[1])
        self.assertEqual(result['key_hash_setup']['setup_query_id'],'setup-fallback')
        self.assertEqual(result['after'],self.after)
        self.assertTrue(result['fallback_actually_executed'])


class ActualControlInsertTests(unittest.TestCase):
    def test_tiny_emits_control_insert_from_named_owned_raw_columns(self) -> None:
        client = MagicMock()
        database = 'spike_full_scrub_tiny_'+'a'*32

        def scalar(sql: str, **kwargs: object) -> str:
            if 'count() FROM system.databases' in sql:
                return '0'
            return '2026-11-12' if "now('UTC')" in sql else 'owned'

        def query(sql: str, **kwargs: object) -> Reply:
            if sql.startswith(f'CREATE TABLE {database}.tiny_original'):
                raise RuntimeError('captured control SQL; stop before scratch copies')
            return Reply(200,b'','fixture-query',.001)

        client.scalar.side_effect = scalar
        client.query.side_effect = query
        client.rows.return_value = []
        with patch('full_scrub.require_tiny_gate'), self.assertRaisesRegex(RuntimeError,'captured control SQL'):
            full_scrub.tiny_key_rewrite(client,database,100,Path('unused'))
        emitted = next(call for call in client.query.call_args_list if 'SELECT * REPLACE' in call.args[0])
        sql,params = emitted.args[0],emitted.kwargs['params']
        self.assertIn(f'FROM {database}.events_raw AS source FINAL WHERE source.project_id={{source_project:UUID}}',sql)
        self.assertIn('source.environment_id={source_environment:UUID}',sql)
        self.assertNotIn('FROM (',sql)
        self.assertNotIn('numbers(',sql)
        for declaration in ('{control_project:UUID} AS project_id','{control_environment:UUID} AS environment_id',
                            'map({key:String},{control_value:String}) AS properties',
                            'map({key:String},{redaction_count:UInt16}) AS redacted_keys',
                            '[{key:String}] AS removed_keys','LIMIT {control_rows:UInt8}'):
            self.assertIn(declaration,sql)
        self.assertEqual(params['control_rows'],2)
        self.assertNotEqual(params['control_project'],params['source_project'])
        self.assertNotEqual(params['control_environment'],params['source_environment'])


class UTCDateCallSiteTests(unittest.TestCase):
    expected = "SELECT toString(toDate(now('UTC')))"

    def test_full_entry_uses_explicit_utc_now_before_load(self) -> None:
        client = MagicMock()

        def scalar(sql: str, **kwargs: object) -> str:
            self.assertEqual(sql,self.expected)
            return '2026-11-12'

        client.scalar.side_effect = scalar
        manifest = MagicMock()
        manifest.directory = full.ROOT/'results'/'unit-only-not-created'
        manifest.metadata,manifest.results = {},{}
        with patch('full.require_gate'),patch('full.Client',return_value=client),                 patch('full.preflight',side_effect=RuntimeError('stop-before-load')),                 self.assertRaisesRegex(RuntimeError,'stop-before-load'):
            full.run(SimpleNamespace(),manifest)
        client.scalar.assert_called_once_with(self.expected)
        client.query.assert_not_called()

    def test_tiny_entry_uses_explicit_utc_now_before_insert(self) -> None:
        client = MagicMock()

        def scalar(sql: str, **kwargs: object) -> str:
            if 'count() FROM system.databases' in sql:
                return '0'
            if 'toString(uuid)' in sql:
                return 'owned'
            self.assertEqual(sql,self.expected)
            raise RuntimeError('captured-date-query')

        client.scalar.side_effect = scalar
        client.query.return_value = Reply(200,b'','ddl-only',.001)
        client.rows.return_value = []
        with patch('full_scrub.require_tiny_gate'),self.assertRaisesRegex(RuntimeError,'captured-date-query'):
            full_scrub.tiny_key_rewrite(client,'spike_full_scrub_tiny_'+'a'*32,100,Path('unused'))
        self.assertFalse(any('INSERT INTO' in call.args[0] for call in client.query.call_args_list))


class TinyAdmissionTests(unittest.TestCase):
    def test_rows_are_bounded_before_any_sql(self) -> None:
        for rows in (0,11,101,1001,True):
            client = MagicMock()
            with patch('full_scrub.require_tiny_gate'), self.assertRaises(ValueError):
                full_scrub.tiny_key_rewrite(client,'spike_full_scrub_tiny_'+'a'*32,rows,Path('unused'))
            client.scalar.assert_not_called()
            client.query.assert_not_called()

    def test_uuid_namespace_cannot_reuse_existing_database(self) -> None:
        client = MagicMock()
        client.scalar.return_value = '1'
        with patch('full_scrub.require_tiny_gate'), self.assertRaises(RuntimeError):
            full_scrub.tiny_key_rewrite(client,'spike_full_scrub_tiny_'+'a'*32,100,Path('unused'))
        client.query.assert_not_called()

    def test_all_part_row_budget_stops_before_further_writes(self) -> None:
        client = MagicMock()
        client.scalar.side_effect = ['0','owned','owned']
        client.query.return_value = Reply(200,b'','ddl-id',.001)
        client.rows.return_value = [{'table':'unexpected','active':1,'rows':1001}]
        with patch('full_scrub.require_tiny_gate'), self.assertRaisesRegex(RuntimeError,'row budget'):
            full_scrub.tiny_key_rewrite(client,'spike_full_scrub_tiny_'+'a'*32,100,Path('unused'))
        self.assertFalse(any('INSERT INTO' in call.args[0] for call in client.query.call_args_list))

    def test_cli_rejects_gate_before_creating_client(self) -> None:
        args = ['full_scrub.py','--parent-gate','unused','--output','unused']
        with patch.object(sys,'argv',args),patch('full_scrub.require_tiny_gate',side_effect=Blocked('wrong scope')), \
                patch('full_scrub.Client') as client, self.assertRaises(Blocked):
            full_scrub.main()
        client.assert_not_called()

    def test_tiny_wrapper_selects_shared_scoped_gate(self) -> None:
        with patch('full_scrub.require_gate') as gate:
            full_scrub.require_tiny_gate(Path('tiny-gate'))
        self.assertEqual(gate.call_args.args[0].parent_gate,Path('tiny-gate'))
        self.assertEqual(gate.call_args.args[1],'full-scrub-tiny')


if __name__=='__main__':
    unittest.main()

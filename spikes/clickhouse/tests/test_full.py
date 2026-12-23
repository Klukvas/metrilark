"""Small arithmetic/failure regressions; never starts the full workload."""
from __future__ import annotations

import json
import sys
import time
import unittest
from collections import Counter
from datetime import date, datetime, timezone
from pathlib import Path
from typing import Any
from unittest.mock import MagicMock, patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from full import (GIB, Profile, assert_owned, choose_raw_start, create_schema, percentile,
                  sample_report, templates, verify_target, probe_query_log, run)
from generator import (
    Day, FULL_ROWS, MONTH_ROWS, choose_builder_day, current_utc_date, distribution, funnel_cases,
    identifier, normalized_raw, parts_accepted, reference_funnel, shift_month, performance_verdict,
)
from harness import Client, Reply
from vm.control import Blocked


class CalendarTests(unittest.TestCase):
    def test_thirteen_exact_calendar_months_include_partial_today(self) -> None:
        for today in (date(2024,2,29),date(2025,3,1),date(2100,3,31),date(2026,11,12)):
            with self.subTest(today=today):
                days = distribution(today)
                months: Counter[tuple[int,int]] = Counter()
                for day in days:
                    months[(day.value.year,day.value.month)] += day.rows
                self.assertEqual(len(months),13)
                self.assertEqual(set(months.values()),{MONTH_ROWS})
                self.assertEqual(sum(day.rows for day in days),FULL_ROWS)
                self.assertEqual(days[-1].value,today)
                self.assertEqual(days[0].value,shift_month(today.replace(day=1),-12))
                for before,after in zip(days,days[1:]):
                    self.assertEqual((after.value-before.value).days,1)
                    self.assertEqual(after.offset,before.offset+before.rows)

    def test_server_utc_year_boundary_does_not_use_host_date(self) -> None:
        client = MagicMock()
        client.scalar.side_effect = ['2026-12-31','2027-01-01']
        with patch('generator.date') as host_date:
            host_date.fromisoformat.side_effect = date.fromisoformat
            host_date.today.return_value = date(2026,12,30)
            observed = [current_utc_date(client),current_utc_date(client)]
            host_date.today.assert_not_called()
        self.assertEqual(observed,[date(2026,12,31),date(2027,1,1)])
        self.assertEqual([call.args[0] for call in client.scalar.call_args_list],
                         ["SELECT toString(toDate(now('UTC')))"]*2)

    def test_tiny_month_preserves_rows_without_negative_or_duplicate_offsets(self) -> None:
        days = distribution(date(2025,1,1),3)
        nonempty = [day for day in days if day.rows]
        self.assertEqual(sum(day.rows for day in days),39)
        self.assertTrue(all(day.rows>=0 for day in days))
        self.assertEqual(len({day.offset for day in nonempty}),len(nonempty))
        self.assertEqual(days[-1].rows,3)

    def test_month_shift_clamps_leap_and_century(self) -> None:
        self.assertEqual(shift_month(date(2024,3,31),-1),date(2024,2,29))
        self.assertEqual(shift_month(date(2100,3,31),-1),date(2100,2,28))
        self.assertEqual(shift_month(date(2025,1,31),-13),date(2023,12,31))
        with self.assertRaises(ValueError):
            distribution(date.today(),0)


class BudgetTests(unittest.TestCase):
    def test_budget_inclusive_whole_days_and_one_row_over(self) -> None:
        days = (Day(date(2026,1,1),1,0),Day(date(2026,1,2),19_999_999,1))
        self.assertEqual(choose_raw_start(days),date(2026,1,1))
        self.assertEqual(choose_raw_start(days,19_999_999),date(2026,1,2))
        with self.assertRaises(ValueError):
            choose_raw_start(days,19_999_998)

    def test_full_scale_requires_sample_and_volume_evidence(self) -> None:
        p = Profile('spike_full',date.today())
        self.assertTrue(p.full_scale)
        self.assertFalse(Profile('spike_full',date.today(),samples=99).full_scale)
        self.assertFalse(Profile('spike_full',date.today(),warmups=4).full_scale)
        self.assertFalse(Profile('spike_full',date.today(),monthly_rows=100).full_scale)

    def test_tail_percentile_is_nearest_rank(self) -> None:
        self.assertEqual(percentile([float(i) for i in range(100)],.95),94)
        self.assertEqual(percentile([1,100],.95),100)
        with self.assertRaises(ValueError):
            percentile([],.95)

    def test_dynamic_identifiers_fail_closed(self) -> None:
        for bad in ('spike;DROP DATABASE x','SpIkE','../spike','a'*64,'x.y'):
            with self.assertRaises(ValueError):
                identifier(bad)
        self.assertEqual(identifier('spike_full_syntax'),'spike_full_syntax')


class FakeClient(Client):
    def __init__(self, results: tuple[str | Exception | Reply,...], missing_log: bool = False) -> None:
        self.results = iter(results)
        self.identifiers: list[str] = []
        self.codes: dict[str,int] = {}
        self.missing_log = missing_log

    def query(self, sql: str, params: dict[str,Any] | None = None, **kwargs: Any) -> Reply:
        if sql=='SYSTEM FLUSH LOGS':
            return Reply(200,b'', 'flush',0)
        value = next(self.results)
        if isinstance(value,Exception):
            raise value
        identifier = f'test-{len(self.identifiers)}'
        self.identifiers.append(identifier)
        if isinstance(value,Reply):
            self.codes[identifier] = value.code or 0
            return Reply(value.status,value.data,identifier,value.wall_seconds)
        return Reply(200,value.encode(),identifier,.001)

    def rows(self, sql: str, **kwargs: Any) -> list[dict[str,Any]]:
        return [] if self.missing_log else [
            {'query_id':identifier,'query_duration_ms':1,'read_rows':10,'read_bytes':100,
             'memory_usage':1000,'exception_code':self.codes.get(identifier,0)} for identifier in self.identifiers]


class MeasurementFailureTests(unittest.TestCase):
    def test_timeout_remains_in_denominator_and_cannot_pass(self) -> None:
        result = sample_report(FakeClient((json.dumps({'step1':2}),TimeoutError('deadline'))),
                               'SELECT 1',{},2,0)
        self.assertEqual(len(result['samples']),2)
        self.assertFalse(result['successful'])
        self.assertEqual(result['samples'][1]['error'],'deadline')

    def test_empty_and_zero_results_cannot_be_latency_success(self) -> None:
        for value in ('',json.dumps({'visits':0})):
            result = sample_report(FakeClient((value,)),'SELECT 1',{},1,0)
            self.assertFalse(result['successful'])

    def test_missing_server_metrics_and_failed_warmup_cannot_pass(self) -> None:
        result = sample_report(FakeClient((json.dumps({'visits':1}),),True),'SELECT 1',{},1,0)
        self.assertFalse(result['successful'])
        result = sample_report(FakeClient((TimeoutError('warmup'),json.dumps({'visits':1}))),
                               'SELECT 1',{},1,1)
        self.assertFalse(result['successful'])
        self.assertEqual(len(result['samples']),2)

    def test_templates_do_not_leave_unresolved_sql_identifiers(self) -> None:
        queries = templates('spike_full_syntax')
        self.assertEqual(set(queries),{'ordered','visits','agg_day','agg_15m','dimension_values',
                                     'agg_dim_daily','diag_daily','dashboard','paths','multifilter','funnel','funnel_fixture_input'})
        self.assertTrue(all('__DB__' not in query and '__ORDERED_TODAY__' not in query
                            for query in queries.values()))


class EngineFailureClassificationTests(unittest.TestCase):
    def test_confirmed_timeout_and_memory_failures_are_refuted_with_evidence(self) -> None:
        for code in (159,241):
            body = f'Code: {code}. DB::Exception: valid query hit an engine limit'
            result = sample_report(FakeClient((Reply(500,body.encode(),'unused',.02),)),
                                   'SELECT valid_report',{},1,0)
            self.assertEqual(result['verdict'],'REFUTED')
            self.assertFalse(result['successful'])
            sample = result['samples'][0]
            self.assertEqual(sample['engine_code'],code)
            self.assertEqual(sample['response_body'],body)
            self.assertEqual(sample['query_id'],sample['server']['query_id'])
            self.assertEqual(sample['server']['exception_code'],code)

    def test_unknown_code_missing_logs_network_and_invalid_json_are_errors(self) -> None:
        cases = (FakeClient((Reply(500,b'Code: 62. invalid SQL','x',.01),)),
                 FakeClient((Reply(500,b'Code: 159. timeout','x',.01),),True),
                 FakeClient((Reply(500,b'Code: 241. memory limit','x',.01),),True),
                 FakeClient((TimeoutError('network deadline'),)),FakeClient(('invalid JSON',)))
        for client in cases:
            result = sample_report(client,'SELECT report',{},1,0)
            self.assertEqual(result['verdict'],'ERROR')
        invalid = sample_report(FakeClient(('invalid JSON',)),'SELECT report',{},1,0)['samples'][0]
        self.assertEqual(invalid['query_id'],'test-0')
        self.assertEqual(invalid['response_body'],'invalid JSON')

    def test_conclusive_failed_warmup_is_not_erased_by_later_success(self) -> None:
        failed = Reply(500,b'Code: 159. timeout','x',.01)
        result = sample_report(FakeClient((failed,json.dumps({'visits':1}))), 'SELECT report',{},1,1)
        self.assertEqual(result['verdict'],'REFUTED')
        self.assertEqual(len(result['samples']),2)
        self.assertEqual(performance_verdict({'raw':{**result,'passed':False}},True),'REFUTED')
        self.assertEqual(performance_verdict({'raw':{'verdict':'PASS','passed':True}},False),'REFUTED')

    def test_query_log_collection_error_preserves_samples(self) -> None:
        client = FakeClient((Reply(500,b'Code: 241. memory limit','x',.01),))
        with patch.object(client,'rows',side_effect=RuntimeError('query log unavailable')):
            result = sample_report(client,'SELECT report',{},1,0)
        self.assertEqual(result['verdict'],'ERROR')
        self.assertEqual(result['query_log_error'],'query log unavailable')
        self.assertEqual(result['samples'][0]['engine_code'],241)
        self.assertEqual(result['samples'][0]['query_id'],'test-0')

    def test_mismatching_server_exception_cannot_refute_an_assumption(self) -> None:
        client = FakeClient((Reply(500,b'Code: 159. timeout','x',.01),))
        original = client.rows
        with patch.object(client,'rows',side_effect=lambda sql, **kwargs: [
                {**row,'exception_code':241} for row in original(sql,**kwargs)]):
            self.assertEqual(sample_report(client,'SELECT report',{},1,0)['verdict'],'ERROR')


class FunnelContractTests(unittest.TestCase):
    def test_hand_calculated_cases_against_exhaustive_reference(self) -> None:
        for name,events,expected in funnel_cases():
            with self.subTest(case=name):
                self.assertEqual(reference_funnel(events),expected)

    def test_submillisecond_occurred_is_normalized_before_clamp(self) -> None:
        accepted = datetime(2026,11,12,12,0,0,123456,tzinfo=timezone.utc)
        expected = accepted.replace(microsecond=123000)
        self.assertEqual(normalized_raw(accepted,accepted,accepted.replace(hour=0,microsecond=0)),expected)
        self.assertEqual(normalized_raw(accepted,accepted,accepted.replace(hour=0,microsecond=0),True),accepted)


class FullAcceptanceGuardTests(unittest.TestCase):
    def test_parts_short_cycles_duration_and_missing_boundaries_cannot_pass(self) -> None:
        self.assertFalse(parts_accepted(True,30,600,[1.0]*30,4999,True))
        self.assertFalse(parts_accepted(True,300,599,[1.0]*300,4999,True))
        self.assertFalse(parts_accepted(True,300,600,[2.01]*300,4999,True))
        self.assertFalse(parts_accepted(True,300,600,[1.0]*300,4999,False))
        self.assertFalse(parts_accepted(False,300,600,[1.0]*300,4999,True))
        self.assertTrue(parts_accepted(True,300,600,[1.0]*300,4999,True))

    def test_builder_uses_a_closed_day_with_nonempty_all_project_shares(self) -> None:
        for number in range(1,32):
            today = date(2026,1,number)
            chosen = choose_builder_day(distribution(today),today)
            self.assertLess(chosen.value,today)
            self.assertGreaterEqual(1_700_000-chosen.rows,199)

    def test_existing_database_is_rejected_before_any_mutation(self) -> None:
        client = MagicMock()
        client.scalar.return_value = '1'
        with self.assertRaisesRegex(RuntimeError,'pre-existing'):
            create_schema(client,'spike_full_existing')
        client.query.assert_not_called()
        client.scalar.return_value = 'changed-database-uuid'
        with self.assertRaisesRegex(RuntimeError,'UUID changed'):
            assert_owned(client,Profile('spike_full_owned',date.today(),database_uuid='original-database-uuid'))
        client.query.assert_not_called()

    def test_target_resource_provenance_rejects_endpoint_status_and_identity_mismatch(self) -> None:
        now = datetime.now(timezone.utc)
        metadata = {'target_kind':'qemu-hvf','status':'SERVING','full_port':18300,'http_port':18300,
                    'user':'default','run_id':'run-1','boot_id':'boot-1','server_uuid':'server-1',
                    'server_version':'26.8.36.3','refreshed_at':now.isoformat(),'memory_bytes':16*GIB,
                    'cpu_count':4,'data_disk_free_bytes':100*GIB,'cgroup_memory_max':12*GIB,
                    'configured_memory_bytes':16*GIB,'configured_cpu_count':4,
                    'configured_disk_virtual_bytes':128*GIB,'disk_virtual_bytes':128*GIB}
        client = MagicMock()
        client.port,client.user = 18300,'default'
        client.rows.side_effect = lambda sql, **_kwargs: ([{'run_id':'run-1','boot_id':'boot-1'}] if 'binding' in sql else
                                              [{'server_uuid':'server-1','server_version':'26.8.36.3'}])
        path = MagicMock()
        path.resolve.return_value = path
        path.is_relative_to.return_value = True
        path.is_file.return_value = True
        path.stat.return_value.st_mtime = time.time()
        with patch('full.Path',return_value=path):
            path.read_text.return_value = json.dumps(metadata)
            self.assertEqual(verify_target(client,Path('unused'))['run_id'],'run-1')
            bad_cases = ({**metadata,'full_port':18301},{**metadata,'user':'spike_admin'},
                         {**metadata,'status':'STOPPED'},{**metadata,'boot_id':'other-boot'},
                         {**metadata,'run_id':'other-run'},{**metadata,'cgroup_memory_max':2*GIB},
                         {**metadata,'configured_memory_bytes':13*GIB},{**metadata,'memory_bytes':13*GIB},
                         {**metadata,'configured_cpu_count':1},{**metadata,'cpu_count':1},
                         {**metadata,'disk_virtual_bytes':70*GIB},{**metadata,'configured_disk_virtual_bytes':70*GIB},
                         {**metadata,'refreshed_at':'2000-01-01T00:00:00+00:00'},
                         {**metadata,'server_uuid':'other-server'},
                         {key:value for key,value in metadata.items() if key!='cgroup_memory_max'})
            for changed in bad_cases:
                with self.subTest(changed=changed):
                    path.read_text.return_value = json.dumps(changed)
                    with self.assertRaises(RuntimeError):
                        verify_target(client,Path('unused'))


class ExecutionPrerequisiteTests(unittest.TestCase):
    def test_full_entry_requires_gate_before_creating_client(self) -> None:
        with patch('full.require_gate',side_effect=Blocked('missing gate')) as gate, patch('full.Client') as client:
            with self.assertRaises(Blocked):
                run(object(),MagicMock())
            gate.assert_called_once()
            self.assertEqual(gate.call_args.args[1],'full')
            client.assert_not_called()

    def test_exact_query_log_probe_requires_metrics_from_its_own_id(self) -> None:
        client = MagicMock()
        client.query.return_value = Reply(200,b'{"number":0}','probe-id',.001)
        good = {'query_id':'probe-id','query_duration_ms':1,'read_rows':1,'read_bytes':8,
                'memory_usage':1024,'exception_code':0}
        client.rows.return_value = [good]
        self.assertEqual(probe_query_log(client)['metrics'],good)
        for bad in ([],[{**good,'query_id':'unrelated-id'}],[{**good,'memory_usage':0}],
                    [{**good,'read_rows':0}],[{**good,'exception_code':241}]):
            with self.subTest(metrics=bad):
                client.rows.return_value = bad
                with self.assertRaises(RuntimeError):
                    probe_query_log(client)


if __name__=='__main__':
    unittest.main()

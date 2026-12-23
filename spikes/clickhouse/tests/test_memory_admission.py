"""Exact measured admission A, using native settings and existing bootstrap provenance."""
from __future__ import annotations

import json
import sys
import tempfile
import unittest
from datetime import date
from pathlib import Path
from unittest.mock import MagicMock, patch

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from full import GIB, ROOT, Profile, preflight


class ExactMemoryAdmissionTests(unittest.TestCase):
    def test_only_approved_configured_service_ratio_and_effective_tuple_is_admitted(self) -> None:
        (ROOT/'runtime').mkdir(parents=True,exist_ok=True)
        expected = 11596411699
        cases = (
            ('measured-A',12288,12*GIB,12*GIB,'0.9',expected,True),
            ('smaller-effective',12288,12*GIB,12*GIB,'0.9',expected-1,False),
            ('larger-effective',12288,12*GIB,12*GIB,'0.9',12*GIB,False),
            ('unbounded-effective',12288,12*GIB,12*GIB,'0.9',0,False),
            ('other-ratio',12288,12*GIB,12*GIB,'0.8',expected,False),
            ('smaller-cgroup',12288,11*GIB,12*GIB,'0.9',expected,False),
            ('smaller-configured-global',11264,12*GIB,12*GIB,'0.9',expected,False),
            ('smaller-declared-hard-budget',12288,12*GIB,11*GIB,'0.9',expected,False),
        )
        for name,configured_mib,cgroup,hard,ratio,effective,accepted in cases:
            with self.subTest(name=name), tempfile.TemporaryDirectory(dir=ROOT/'runtime',prefix='memory-admission-unit-') as path:
                directory = Path(path)
                bootstrap = directory/'bootstrap.json'
                bootstrap.write_text(json.dumps({'run_id':'unit-run','resources':{'clickhouse_memory_mib':configured_mib}}))
                destination = directory/'manifest'
                destination.mkdir()
                resources = {'run_id':'unit-run','evidence':[str(bootstrap.relative_to(ROOT))],
                             'cgroup_memory_max':cgroup,'clickhouse_hard_budget_bytes':hard,
                             'data_disk_free_bytes':100*GIB,'server_version':'26.8.36.3'}
                client = MagicMock()
                client.scalar.return_value = str(effective)
                client.rows.return_value = [
                    {'name':'max_server_memory_usage','value':str(effective)},
                    {'name':'max_server_memory_usage_to_ram_ratio','value':ratio}]
                manifest = MagicMock()
                manifest.directory,manifest.metadata = destination,{}
                with patch('full.verify_target',return_value=resources),patch('full.probe_query_log',return_value={'metrics':'unit-only'}):
                    if accepted:
                        observed = preflight(client,manifest,Profile('spike_full_unit',date(2026,11,13)),directory/'resource.json')
                        self.assertEqual(observed['server_memory_budget'],expected)
                        self.assertEqual(observed['configured_harness_server_budget'],12*GIB)
                        self.assertEqual(observed['service_memory_ceiling'],12*GIB)
                        self.assertEqual(observed['max_server_memory_usage_to_ram_ratio'],'0.9')
                    else:
                        with self.assertRaises(RuntimeError):
                            preflight(client,manifest,Profile('spike_full_unit',date(2026,11,13)),directory/'resource.json')


if __name__=='__main__':
    unittest.main()

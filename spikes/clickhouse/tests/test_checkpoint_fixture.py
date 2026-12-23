"""Focused checkpoint fixture alignment; native state/codec proof is recorded separately."""
from __future__ import annotations

import sys
import unittest
import uuid
from datetime import date
from pathlib import Path
from unittest.mock import Mock

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from vm.fixture import expressions, prepare_row

CHECKPOINT_COLUMNS = (
    ('dataset_id','UUID'),('activation_id','UUID'),('stream','LowCardinality(String)'),
    ('journal_epoch','UInt32'),('position_kind',"Enum8('bootstrap_bottom' = 0, 'known' = 1, 'restored_missing' = 2)"),
    ('journal_txid','Nullable(UInt64)'),('journal_seq','Nullable(Int64)'),
    ('accepted_at',"Nullable(DateTime64(6, 'UTC'))"),('processed_until',"DateTime64(6, 'UTC')"),
    ('written_at',"DateTime64(6, 'UTC')"),
)


class CheckpointFixtureTests(unittest.TestCase):
    def test_preparation_binds_each_tag_to_dataset_activation_and_epoch(self) -> None:
        namespace = 'f'*32
        for identifier,tag in ((1,'known'),(2,'restored_missing'),(3,'bootstrap_bottom')):
            client = Mock()
            client.query.return_value.data = b'complete-native-checkpoint-row'
            client.scalar.side_effect = ['1','0']
            row = prepare_row(client,{'ingest_checkpoint':CHECKPOINT_COLUMNS},'ingest_checkpoint',
                              identifier,namespace,date(2030,1,1))
            with self.subTest(tag=tag):
                self.assertEqual(row.params['checkpoint_kind'],tag)
                self.assertEqual(row.params['checkpoint_epoch'],2)
                self.assertEqual(row.params['dataset'],str(uuid.uuid5(uuid.UUID(namespace),'dataset')))
                self.assertEqual(row.params['activation'],str(uuid.uuid5(uuid.UUID(namespace),'activation')))
                self.assertIn('dataset_id={dataset:UUID}',row.predicate)
                self.assertIn('activation_id={activation:UUID}',row.predicate)
                self.assertIn('journal_epoch={checkpoint_epoch:UInt32}',row.predicate)
                self.assertNotIn('journal_seq=',row.predicate)
                self.assertEqual(row.columns,tuple(name for name,_ in CHECKPOINT_COLUMNS))
                self.assertEqual(row.payload,b'complete-native-checkpoint-row')
                self.assertEqual(client.query.call_args.kwargs['params'],row.params)
                self.assertIn(' FORMAT RowBinary',client.query.call_args.args[0])

    def test_checkpoint_projection_does_not_override_raw_expressions(self) -> None:
        original = expressions()
        self.assertEqual(expressions('events_raw'),original)
        self.assertEqual(expressions('events_raw_staging'),original)
        self.assertNotIn('dataset_id',original)
        self.assertNotIn('position_kind',original)
        checkpoint = expressions('ingest_checkpoint')
        for unchanged in ('ver','batch_index','event_id','properties','written_at','processed_until'):
            self.assertEqual(checkpoint[unchanged],original[unchanged])
        self.assertNotEqual(checkpoint['journal_seq'],original['journal_seq'])


if __name__=='__main__':
    unittest.main()

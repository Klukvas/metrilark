"""Only the owned-database UUID READ may retry preserved transport failures."""
from __future__ import annotations

import sys
import unittest
from datetime import date
from pathlib import Path
from unittest.mock import MagicMock

sys.path.insert(0,str(Path(__file__).resolve().parents[1]))
from full import Profile, assert_owned, generate_day
from generator import Day
from harness import TransportError


class OwnedReadRetryTests(unittest.TestCase):
    def test_bounded_transport_retry_and_semantic_negative_controls(self) -> None:
        owner='f1a9f352-c17c-46ad-9857-988a3b1f233a'
        profile=Profile('spike_full_unit',date(2026,10,12),database_uuid=owner)
        def transport(index: int,write_error: str | None = None) -> TransportError:
            return TransportError(f'failed-{index}',b'',None,Path(f'failed-{index}.json'),False,write_error)
        cases=(
            ('first-success',[owner],1,None),
            ('one-failure',[transport(1),owner],2,None),
            ('two-failures',[transport(1),transport(2),owner],3,None),
            ('exhaustion',[transport(1),transport(2),transport(3)],3,TransportError),
            ('proof-write-failed',[transport(1,'disk failure'),owner],1,TransportError),
            ('SQL-error',[RuntimeError('Code:60 UNKNOWN_TABLE'),owner],1,RuntimeError),
            ('wrong-UUID',['other-owner',owner],1,RuntimeError),
        )
        for name,effects,calls,error in cases:
            with self.subTest(name=name):
                client=MagicMock()
                client.scalar.side_effect=effects
                if error:
                    with self.assertRaises(error):
                        assert_owned(client,profile)
                else:
                    assert_owned(client,profile)
                self.assertEqual(client.scalar.call_count,calls)
                for call in client.scalar.call_args_list:
                    self.assertEqual(call.args,('SELECT toString(uuid) FROM system.databases WHERE name={db:String}',))
                    self.assertEqual(call.kwargs,{'params':{'db':profile.database}})
                client.query.assert_not_called()
        client=MagicMock()
        client.scalar.return_value=owner
        failure=transport(4)
        client.query.side_effect=failure
        with self.assertRaises(TransportError) as raised:
            generate_day(client,profile,Day(date(2026,1,20),1,54193549))
        self.assertIs(raised.exception,failure)
        self.assertEqual(client.query.call_count,1) # INSERT is never retried
        client=MagicMock()
        client.scalar.return_value=owner
        profile_with_resource=Profile('spike_full_unit',profile.today,resource_path=Path('missing-resource'),database_uuid=owner)
        with self.assertRaises(ValueError):
            assert_owned(client,profile_with_resource)
        self.assertEqual(client.scalar.call_count,1) # provenance errors are never retried


if __name__=='__main__':
    unittest.main()

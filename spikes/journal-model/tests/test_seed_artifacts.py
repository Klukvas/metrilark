from dataclasses import replace
import unittest

from accounting import ALL, Request, Scope
from model_types import Closed, Origin
from seed_artifacts import Invocation, Section, SeedSink, STAGES, artifact


class SeedArtifactTests(unittest.TestCase):
    def setUp(self):
        self.request = Request(
            "00000000-0000-0000-0000-000000000001",
            Origin("dataset", "activation", 1),
            0,
            3600,
            ALL,
            (101, 1),
        )
        self.invocation = Invocation(
            "seed_source", self.request, 1001, 2001, 1002, 2002, 1003
        )
        self.sections = (
            Section("cp_header", 1001, 2001, b'{"certificate":"held-prearchive"}\n'),
            Section("quota_rows", 1002, 2002, b'{"hour":0,"units":3}\n'),
        )
        self.value = artifact("seed_source", self.request, self.sections)
        self.free = 3 * 1024 * 1024 * 1024

    def test_fixed_peer_sections_and_create_once_no_refetch_retry(self):
        sink, stored = SeedSink().capture(
            self.invocation, self.value, free_bytes=self.free
        )
        self.assertEqual(stored.stages, STAGES)
        self.assertEqual(sink.reopen(self.value), stored)
        self.assertEqual(
            sink.capture(self.invocation, self.value, free_bytes=0), (sink, stored)
        )
        self.assertEqual(
            stored.path, f"seed-artifacts/dataset/{self.request.operation}/seed_source"
        )

    def test_wrong_peer_pid_same_uid_other_kind_op_scope_and_authority_reject(self):
        variants = (
            replace(self.sections[0], pid=999),
            replace(self.sections[0], uid=1002),
        )
        for peer in variants:
            with self.assertRaises(Closed):
                SeedSink().capture(
                    self.invocation,
                    artifact("seed_source", self.request, (peer, self.sections[1])),
                    free_bytes=self.free,
                )
        for value in (
            replace(self.value, kind="allocator-authority"),
            replace(
                self.value,
                request=replace(
                    self.request, operation="00000000-0000-0000-0000-000000000002"
                ),
            ),
            replace(self.value, request=replace(self.request, scope=Scope("One", "B"))),
            replace(self.value, sections=self.sections[::-1]),
        ):
            with self.assertRaises(Closed):
                SeedSink().capture(self.invocation, value, free_bytes=self.free)

    def test_conflict_hash_only_partial_cap_crashes_and_derived_path(self):
        sink, _ = SeedSink().capture(self.invocation, self.value, free_bytes=self.free)
        changed = artifact(
            "seed_source",
            self.request,
            (self.sections[0], replace(self.sections[1], content=b'{"units":4}\n')),
        )
        with self.assertRaises(Closed):
            sink.capture(self.invocation, changed, free_bytes=self.free)
        with self.assertRaises(Closed):
            SeedSink().reopen(self.value)
        for stage in STAGES[:-1]:
            self.assertEqual(
                SeedSink().capture(
                    self.invocation, self.value, free_bytes=self.free, crash_after=stage
                ),
                (SeedSink(), None),
            )
        for invocation in (
            replace(self.invocation, file_cap=1),
            replace(self.invocation, buffer_cap=1),
            replace(self.invocation, actor_uid=1001),
            replace(
                self.invocation, request=replace(self.request, operation="../authority")
            ),
        ):
            with self.assertRaises(Closed):
                SeedSink().capture(invocation, self.value, free_bytes=self.free)
        for value in (
            replace(self.value, content_hash="0" * 64),
            replace(self.value, row_count=999),
        ):
            with self.assertRaises(Closed):
                SeedSink().capture(self.invocation, value, free_bytes=self.free)

    def test_verification_one_body_both_fixed_role_streams_same_cut(self):
        invocation = replace(self.invocation, kind="seed_verification")
        sections = (
            replace(self.sections[0], name="cp"),
            replace(self.sections[1], name="source"),
        )
        value = artifact("seed_verification", self.request, sections)
        sink, stored = SeedSink().capture(invocation, value, free_bytes=self.free)
        self.assertEqual(len(sink.entries), 1)
        with self.assertRaises(Closed):
            sink.capture(
                invocation,
                replace(value, request=replace(self.request, cut=(102, 2))),
                free_bytes=self.free,
            )
        self.assertEqual(stored.value.request.cut, (101, 1))


if __name__ == "__main__":
    unittest.main()

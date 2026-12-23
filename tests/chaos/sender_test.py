"""Offline tests of the drill sender: request shape, how a response is judged, and the open-model schedule."""
from __future__ import annotations

import importlib.util
import json
import sys
import threading
import time
import unittest
import uuid
from pathlib import Path

HERE = Path(__file__).resolve().parent


def load(name: str, path: Path):
    if name not in sys.modules:
        spec = importlib.util.spec_from_file_location(name, path)
        module = importlib.util.module_from_spec(spec)
        sys.modules[name] = module
        spec.loader.exec_module(module)
    return sys.modules[name]


sender = load("metrilark_chaos_sender", HERE / "sender.py")
TARGET = sender.Target("pub_x", "chaos.example", 1, 2, "ingest.example.test")


class Shape(unittest.TestCase):
    def test_uuid7_is_version_7_with_the_send_time(self) -> None:
        value = uuid.UUID(sender.uuid7(1_800_000_000.123))
        self.assertEqual((value.version, value.variant), (7, uuid.RFC_4122))
        self.assertEqual(value.int >> 80, 1_800_000_000_123)

    def test_body_is_one_event_as_the_sdk_sends_it(self) -> None:
        event = json.loads(sender.body("e1", "chaos.example", 1_800_000_000.5))["events"][0]
        self.assertEqual(event, {"schema_version": 1, "event_id": "e1", "name": "pageview",
                                 "occurred_at": "2027-01-15T08:00:00.500Z", "url": "https://chaos.example/chaos"})

    def test_forwarded_address_only_on_the_direct_path(self) -> None:
        self.assertTrue(sender.headers("d", 3, False)["X-Forwarded-For"].startswith(sender.CLIENT_PREFIX))
        self.assertNotIn("X-Forwarded-For", sender.headers("d", 3, True))


class BackendKeys(unittest.TestCase):
    KEYED = sender.Target("pub_x", "chaos.example", 1, 2, "ingest.example.test", "warm-secret", "cold-secret")

    def test_server_requests_carry_the_key_and_no_origin(self) -> None:
        url, values = sender.request_for(self.KEYED, "backend", 0)
        self.assertEqual(url, "/v1/events")
        self.assertEqual(values["Authorization"], "Bearer warm-secret")
        self.assertNotIn("Origin", values)
        self.assertEqual(sender.request_for(self.KEYED, "backend_cold", 0)[1]["Authorization"], "Bearer cold-secret")

    def test_browser_requests_carry_no_key(self) -> None:
        url, values = sender.request_for(self.KEYED, "caddy", 0)
        self.assertIn("pid=pub_x", url)
        self.assertNotIn("Authorization", values)

    def test_the_secret_is_not_in_the_target_repr(self) -> None:
        self.assertNotIn("warm-secret", repr(self.KEYED))

    def test_a_missing_key_is_a_harness_error(self) -> None:
        with self.assertRaisesRegex(ValueError, "run setup again"):
            sender.request_for(TARGET, "backend", 0)


class Judge(unittest.TestCase):
    def payload(self, status: str, event_id: str = "e1") -> bytes:
        return json.dumps({"results": [{"index": 0, "event_id": event_id, "status": status}]}).encode()

    def test_accepted_needs_202_and_its_own_accepted_result(self) -> None:
        self.assertTrue(sender.judge(202, self.payload("accepted"), "e1"))
        self.assertFalse(sender.judge(202, self.payload("duplicate"), "e1"))
        self.assertFalse(sender.judge(202, self.payload("accepted", "e2"), "e1"))
        self.assertFalse(sender.judge(202, b"not json", "e1"))
        self.assertFalse(sender.judge(503, self.payload("accepted"), "e1"))


class Schedule(unittest.TestCase):
    def test_a_hanging_request_does_not_delay_the_next_ones(self) -> None:
        release = threading.Event()

        def send(target, path, sequence, timeout):
            if sequence == 0:
                release.wait(2)
            return {"path": path, "sent": time.time(), "sequence": sequence}

        traffic = sender.Sender(TARGET, {"direct": 50, "caddy": 0}, timeout=1, send=send)
        traffic.start()
        time.sleep(0.3)
        finished = len(traffic.snapshot())
        release.set()
        rows = traffic.stop()
        self.assertGreaterEqual(finished, 5)
        self.assertIn(0, [row["sequence"] for row in rows])
        self.assertEqual({row["path"] for row in rows}, {"direct"})

    def test_a_held_path_sends_only_after_release(self) -> None:
        def send(target, path, sequence, timeout):
            return {"path": path, "sent": time.time()}

        traffic = sender.Sender(TARGET, {"direct": 50, "backend_cold": 50}, timeout=1, send=send,
                                held=frozenset({"backend_cold"}))
        traffic.start()
        time.sleep(0.2)
        self.assertEqual({row["path"] for row in traffic.snapshot()}, {"direct"})
        released_at = time.time()
        traffic.release("backend_cold")
        time.sleep(0.2)
        rows = traffic.stop()
        cold = [row["sent"] for row in rows if row["path"] == "backend_cold"]
        self.assertTrue(cold and min(cold) >= released_at)

    def test_the_cold_key_arrives_with_the_release(self) -> None:
        used = []

        def send(target, path, sequence, timeout):
            used.append(sender.request_for(target, path, sequence)[1]["Authorization"])
            return {"path": path, "sent": time.time()}

        warm_only = sender.Target("pub_x", "chaos.example", 1, 2, "ingest.example.test", "warm-secret")
        traffic = sender.Sender(warm_only, {"backend_cold": 50}, timeout=1, send=send, held=frozenset({"backend_cold"}))
        traffic.start()
        traffic.release("backend_cold", "fresh-secret")
        time.sleep(0.1)
        traffic.stop()
        self.assertTrue(used)
        self.assertEqual(set(used), {"Bearer fresh-secret"})

    def test_a_halted_path_sends_nothing_more_while_the_others_go_on(self) -> None:
        def send(target, path, sequence, timeout):
            return {"path": path, "sent": time.time()}

        traffic = sender.Sender(TARGET, {"direct": 50, "backend_cold": 50}, timeout=1, send=send)
        traffic.start()
        time.sleep(0.1)
        traffic.halt("backend_cold")
        halted_at = time.time()
        time.sleep(0.2)
        rows = traffic.stop()
        # A request submitted just before the halt may still start a moment later; none starts after that.
        self.assertFalse([row for row in rows if row["path"] == "backend_cold" and row["sent"] > halted_at + 0.05])
        self.assertTrue([row for row in rows if row["path"] == "direct" and row["sent"] > halted_at])

    def test_a_path_halted_before_its_release_never_sends(self) -> None:
        def send(target, path, sequence, timeout):
            return {"path": path, "sent": time.time()}

        traffic = sender.Sender(TARGET, {"backend_cold": 50}, timeout=1, send=send, held=frozenset({"backend_cold"}))
        traffic.start()
        traffic.halt("backend_cold")
        time.sleep(0.1)
        traffic.release("backend_cold", "late-secret")
        time.sleep(0.1)
        self.assertEqual(traffic.stop(), [])

    def test_a_request_that_cannot_be_built_fails_the_run(self) -> None:
        def send(target, path, sequence, timeout):
            raise ValueError("no key")

        traffic = sender.Sender(TARGET, {"backend": 50}, timeout=1, send=send)
        traffic.start()
        time.sleep(0.1)
        with self.assertRaisesRegex(RuntimeError, "sender failed"):
            traffic.stop()


if __name__ == "__main__":
    unittest.main()

"""Offline tests of the 4-07 S24 restore drill harness and its step wiring (no Docker, no network)."""
from __future__ import annotations

import json
import os
import runpy
import subprocess
import sys
import tempfile
import types
import unittest
import uuid
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SCRIPT = ROOT / "scripts/ci/restore_drill.py"
L = runpy.run_path(str(ROOT / "scripts/ci/restore_drill_logic.py"))
STEPS = (ROOT / "scripts/ci/steps.sh").read_text()
CI = (ROOT / "scripts/ci.sh").read_text()
STEP12 = {"phase": "before_replay", "backup_id": "ch-1", "started_at": "2026-12-19T10:00:00Z", "complete": True,
          "code": None, "attempt": "a1", "sub_steps": [{"name": "copy", "status": "done", "details": {}},
                                                       {"name": "registry", "status": "done", "details": {}}]}
PENDING12 = {**STEP12, "complete": False, "pending": True, "code": "before_replay_pending", "sub_steps": []}
AFTER12 = {**STEP12, "phase": "after_replay", "attempt": "a2"}


def row(minute: str, step: str, result: object, action: str = "restore.run") -> dict:
    return {"at": f"2026-12-19T10:{minute}+00:00", "action": action, "details": {"step": step, "result": result}}


ROWS = [row("00:00", "1", {}), row("01:00", "12", PENDING12), row("02:00", "12", STEP12), row("03:00", "12", AFTER12),
        row("04:00", "13", {"complete": False, "pending": True}),
        row("04:30", "13", {"complete": True, "done": {"projects": 3, "updated": 3, "staging_floor": "unknown"}}),
        row("00:05", "3a", {}, "failover.run"), {**row("05:00", "x", {}), "details": "not an object"}]
IDS = [f"restore-drill-b-{n}" for n in range(30)]
GOOD_REPLAY = {"journal_mode": "full", "export_keys_shred_dry_run": 0, "oldest_pg_copy_days": 3,
               "journal_ids": IDS, "clickhouse_ids": {"events_raw": IDS[:20], "events_raw_staging": IDS[20:]},
               "cursor_before": 40, "cursor_after_rollback": 20, "step12_documents": [STEP12, AFTER12]}
GOOD_PITR = {"journal_mode": "full", "export_keys_shred_dry_run": 0, "oldest_pg_copy_days": 3,
             "target_at": "2026-12-19T10:00:00Z", "last_recovered_commit_at": "2026-12-19T09:59:30Z",
             "archive_lag_seconds": 61.0, "after_row_absent": True}


def problems(scenario: str, measured: dict, with_steps: bool = True) -> list[str]:
    moments = L["step_moments"](ROWS) if with_steps and scenario != "a" else {}
    return L["scenario_problems"](L["SCENARIOS"][scenario], measured, moments, ROWS if with_steps else [])


class SelfTestFlagTest(unittest.TestCase):
    @unittest.skipIf(os.environ.get("RESTORE_DRILL_SELF_TEST"), "this run is the --self-test itself")
    def test_self_test_flag_runs_these_tests(self) -> None:
        result = subprocess.run([sys.executable, "-I", str(SCRIPT), "--self-test"],
                                capture_output=True, text=True, timeout=120, check=False)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn("passed", result.stdout)


class RealShapeTest(unittest.TestCase):
    """Fixtures copy the shapes of the Rust serializers (see the SOURCES block of restore_drill.py)."""

    def test_step12_rows_count_only_finished_phases(self) -> None:
        key = L["step_key"]
        self.assertIsNone(key({"step": "12", "result": PENDING12}))
        self.assertEqual(key({"step": "12", "result": STEP12}), "12/before_replay")
        self.assertEqual(key({"step": "1", "result": {}}), "1")
        self.assertIsNone(key({"step": "13", "result": {"complete": False, "pending": True}}))
        self.assertIsNone(key("not an object"))
        self.assertEqual(set(L["step_moments"](ROWS)), {"1", "12/before_replay", "12/after_replay", "13"})
        self.assertEqual(L["seconds_between"](L["step_moments"](ROWS), "1", "12/after_replay"), 180.0)

    def test_stopped_steps_are_reported(self) -> None:
        stopped = row("06:00", "12", {**STEP12, "complete": False, "code": "restore_cut_unavailable"})
        self.assertEqual(L["stopped_step_problems"]([stopped]), ["step 12 stopped with restore_cut_unavailable"])
        self.assertEqual(L["stopped_step_problems"](ROWS), [])

    def test_a_naive_moment_is_refused(self) -> None:
        with self.assertRaises(ValueError):
            L["parse_moment"]("2026-12-19T10:00:00")

    def test_verify_document_with_the_ledger_check_unavailable_is_not_verified(self) -> None:
        document = {"verified": False, "checks": [
            {"check": "ledger", "outcome": "unavailable", "code": "ledger_hourly_evidence_unavailable"},
            {"check": "salt", "outcome": "passed", "details": {}}]}
        verified, checks = L["verify_summary"](document)
        self.assertFalse(verified)
        self.assertEqual(checks["ledger"], "unavailable/ledger_hourly_evidence_unavailable")
        self.assertEqual(checks["salt"], "passed")

    def test_worker_refusal_is_read_from_nested_and_flat_log_lines(self) -> None:
        nested = json.dumps({"level": "ERROR", "fields": {"code": "processing_startup_refused",
                                                          "reason": "unclean_rollback_helper_unavailable"}})
        self.assertEqual(L["refusal_in_log"]("x\n" + nested),
                         ("processing_startup_refused", "unclean_rollback_helper_unavailable"))
        self.assertEqual(L["refusal_in_log"](json.dumps({"code": "processing_startup_waiting"})), (None, None))
        self.assertEqual(L["log_code"]("not json"), (None, None))

    def test_the_json_document_is_the_last_line_that_has_the_key(self) -> None:
        output = "\n".join(["INFO starting", json.dumps({"phase": "before_replay", "complete": True}),
                            json.dumps({"note": "trailing log object"}), "done"])
        self.assertEqual(L["last_json_with"](output, "phase")["phase"], "before_replay")
        with self.assertRaises(RuntimeError):
            L["last_json_with"]("no json here", "phase")

    def test_allowed_environment_keeps_only_the_allow_list_and_the_extra(self) -> None:
        source = {"PATH": "/bin", "HOME": "/h", "AWS_SECRET_ACCESS_KEY": "x", "METRILARK__ENV": "prod"}
        environment = L["allowed_environment"](source, {"METRILARK__CLICKHOUSE__USER": "u"})
        self.assertEqual(environment, {"PATH": "/bin", "HOME": "/h", "METRILARK__CLICKHOUSE__USER": "u"})


class OverlapCheckpointTest(unittest.TestCase):
    def tsv(self, *written_minutes: int) -> str:
        return "\n".join(f"1\t{minute}\t{minute * 10}\t0\t0\t{minute * 60 * 1_000_000}" for minute in written_minutes)

    def test_rows_parse_with_null_positions(self) -> None:
        rows = L["parse_checkpoints"]("0\t\\N\t\\N\t1\t2\t3\n" + self.tsv(5))
        self.assertIsNone(rows[0].txid)
        self.assertEqual((rows[1].txid, rows[1].seq), (5, 50))
        with self.assertRaises(ValueError):
            L["parse_checkpoints"]("1\t2")

    def test_the_overlap_row_is_ten_minutes_older_than_the_newest_inclusive(self) -> None:
        pick = L["overlap_checkpoint"]
        self.assertIsNone(pick([]))
        self.assertIsNone(pick(L["parse_checkpoints"](self.tsv(1, 5, 10))))
        rows = L["parse_checkpoints"](self.tsv(1, 5, 11, 12))
        self.assertEqual(pick(rows).txid, 1)  # 12 - 10 = 2: the newest row at or before minute 2
        self.assertEqual(pick(L["parse_checkpoints"](self.tsv(1, 11))).txid, 1)  # exactly 10 minutes counts

    def test_the_drill_waits_past_a_bootstrap_overlap_row(self) -> None:
        bootstrap = f"0\t\\N\t\\N\t\\N\t0\t{60 * 1_000_000}\n"  # minute 1, no journal position
        rows = L["parse_checkpoints"](bootstrap + self.tsv(2, 11))
        self.assertIsNone(L["positioned_overlap"](rows), "the overlap row is the bootstrap one: keep waiting")
        self.assertIsNotNone(L["overlap_checkpoint"](rows))
        later = L["parse_checkpoints"](bootstrap + self.tsv(2, 11, 12))
        self.assertEqual(L["positioned_overlap"](later).txid, 2)


class LiveAnswerTest(unittest.TestCase):
    def test_a_malformed_checkpoint_answer_is_a_precondition_error_not_a_failure(self) -> None:
        with self.assertRaises(L["PreconditionError"]):
            L["checkpoints_from_answer"]("1\t2")
        with self.assertRaises(L["PreconditionError"]):
            L["checkpoints_from_answer"]("0\tx\t1\t1\t2\t3")
        self.assertEqual(L["checkpoints_from_answer"](""), [])

    def test_the_session_turns_a_precondition_error_into_exit_3_and_names_the_database(self) -> None:
        source = (ROOT / "scripts/ci/restore_drill_session.py").read_text()
        self.assertIn("LOGIC.checkpoints_from_answer(answer)", source)
        self.assertEqual(source.count("database=self.chmod_.DATABASE"), 2)  # checkpoints and torn parts
        self.assertEqual(L["exit_code"]([{"scenario": "b", "problems": ["precondition: x"], "manual": [],
                                          "precondition": True}]), 3)

    def test_the_clickhouse_request_carries_the_database_only_when_asked(self) -> None:
        module = runpy.run_path(str(ROOT / "scripts/ci/stand_backup_checks.py"))
        client = module["ClickHouse"](8123, "u", "p")
        with_database = client.request("SELECT 1", {"stream": "main"}, "metrilark")
        self.assertIn("database=metrilark", with_database.full_url)
        self.assertIn("param_stream=main", with_database.full_url)
        self.assertEqual(module["DATABASE"], "metrilark")
        self.assertEqual(client.request("SELECT 1", {"stream": "main"}).full_url,
                         "http://127.0.0.1:8123/?param_stream=main")
        self.assertEqual(client.request("SELECT 1").full_url, "http://127.0.0.1:8123/?")


class StandGuardTest(unittest.TestCase):
    STAND = "0123456789ab"

    def services(self, directory: Path) -> dict[str, str]:
        return {"STAND_ID": self.STAND, "STAND_PROJECT": f"metrilark-stand-{self.STAND}",
                "STAND_STATE_DIR": str(directory)}

    def test_the_stand_of_the_drill_passes(self) -> None:
        directory = Path("/work/restore-drill-full-AbCd1234")
        self.assertEqual(L["guard_problems"](directory, self.services(directory), self.STAND), [])
        self.assertEqual(L["guard_problems"](Path("/w/restore-drill-full-d-AbCd1234"),
                                             self.services(Path("/w/restore-drill-full-d-AbCd1234")), self.STAND), [])

    def test_every_refusal_has_its_own_message(self) -> None:
        directory = Path("/work/restore-drill-full-AbCd1234")
        good = self.services(directory)
        cases = {
            "project": ({**good, "STAND_PROJECT": "metrilark-dev"}, directory, self.STAND, "STAND_PROJECT"),
            "name": (good, Path("/work/dev-stand"), self.STAND, "state dir is named"),
            "id mismatch": (good, directory, "ffffffffffff", "does not equal STAND_ID"),
            "id missing": (good, directory, None, "--stand-id must be"),
            "id malformed": (good, directory, "XYZ", "--stand-id must be"),
            "light stand": (good, Path("/work/restore-drill-AbCd1234"), self.STAND, "state dir is named"),
            "foreign project": ({**good, "STAND_PROJECT": "metrilark-stand-ffffffffffff"}, directory, self.STAND,
                                "does not belong to STAND_ID"),
            "recorded dir": ({**good, "STAND_STATE_DIR": "/elsewhere"}, directory, self.STAND, "STAND_STATE_DIR"),
            "empty services": ({}, directory, self.STAND, "STAND_PROJECT"),
        }
        for name, (services, state, stand_id, message) in cases.items():
            with self.subTest(name):
                found = L["guard_problems"](state, services, stand_id)
                self.assertTrue(any(message in item for item in found), found)

    def run_script(self, state: Path, *extra: str) -> subprocess.CompletedProcess[str]:
        return subprocess.run([sys.executable, "-I", str(SCRIPT), "--state-dir", str(state), *extra],
                              capture_output=True, text=True, timeout=60, check=False)

    def test_the_script_refuses_with_exit_3_before_touching_anything(self) -> None:
        with tempfile.TemporaryDirectory() as parent:
            for name, stand_id, services_text, message in (
                    ("dev-stand", self.STAND, None, "services.env"),
                    ("restore-drill-full-x", self.STAND, "STAND_PROJECT=metrilark-dev\nSTAND_ID=" + self.STAND + "\n",
                     "STAND_PROJECT"),
                    ("restore-drill-full-y", "ffffffffffff",
                     f"STAND_PROJECT=metrilark-stand-{self.STAND}\nSTAND_ID={self.STAND}\n", "does not equal")):
                state = Path(parent) / name
                state.mkdir()
                if services_text:
                    (state / "services.env").write_text(services_text)
                before = sorted(path.name for path in state.rglob("*"))
                result = self.run_script(state, "--stand-id", stand_id)
                with self.subTest(name):
                    self.assertEqual(result.returncode, 3, result.stderr)
                    self.assertIn("refused", result.stderr)
                    self.assertIn(message, result.stderr)
                    self.assertEqual(sorted(path.name for path in state.rglob("*")), before)

    def test_b_and_d_together_are_refused_with_exit_3(self) -> None:
        with tempfile.TemporaryDirectory() as parent:
            result = self.run_script(Path(parent), "--stand-id", self.STAND, "--scenario", "b", "--scenario", "d")
            self.assertEqual(result.returncode, 3)
            self.assertIn("stand of their own", result.stderr)

    def test_the_stand_id_argument_is_required(self) -> None:
        with tempfile.TemporaryDirectory() as parent:
            result = self.run_script(Path(parent))
            self.assertEqual(result.returncode, 2)  # argparse: nothing runs
            self.assertIn("--stand-id", result.stderr)


class AssertionsTest(unittest.TestCase):
    def test_events_are_counted_per_scenario_prefix(self) -> None:
        self.assertEqual(L["event_prefix"]("b"), "restore-drill-b-")
        self.assertEqual(L["event_prefix"]("d"), "restore-drill-d-")
        self.assertFalse(L["event_prefix"]("d").startswith(L["event_prefix"]("b")))
        self.assertFalse(L["event_prefix"]("b").startswith(L["event_prefix"]("d")))

    def test_plan_is_a_b_d_on_the_full_journal_with_named_manual_steps(self) -> None:
        plan = L["plan_scenarios"](None)
        self.assertEqual([item.id for item in plan], ["a", "b", "d"])
        self.assertEqual({item.journal_mode for item in plan}, {"full"})
        self.assertTrue(all(item.manual for item in plan))
        self.assertTrue(L["plan_problems"](plan))
        self.assertEqual(L["plan_problems"](L["plan_scenarios"](["a", "b"])), [])
        self.assertEqual(L["plan_problems"](L["plan_scenarios"](["d"])), [])

    def test_rpo_limit_is_two_minutes_inclusive_and_archive_lag_is_measured(self) -> None:
        moment = L["parse_moment"]
        target = moment("2026-12-19T10:00:00Z")
        self.assertEqual(L["rpo_problems"](target, moment("2026-12-19T09:58:00Z")), [])
        self.assertTrue(L["rpo_problems"](target, moment("2026-12-19T09:57:59Z")))
        self.assertTrue(L["rpo_problems"](target, None))
        self.assertTrue(L["rpo_problems"](target, moment("2026-12-19T10:00:01Z")))
        self.assertEqual(L["archive_lag_problems"](120.0), [])
        self.assertTrue(L["archive_lag_problems"](120.5))
        self.assertTrue(L["archive_lag_problems"](None))

    def test_wal_segments_compare_only_when_both_are_segment_names(self) -> None:
        reached = L["wal_reached"]
        self.assertTrue(reached("00000001000000000000000A", "000000010000000000000009"))
        self.assertTrue(reached("000000010000000000000009", "000000010000000000000009"))
        self.assertFalse(reached("000000010000000000000008", "000000010000000000000009"))
        self.assertFalse(reached("", "000000010000000000000009"))
        self.assertFalse(reached("00000002.history", "000000010000000000000009"))

    def test_reconcile_finds_loss_foreign_events_and_duplicates(self) -> None:
        reconcile = L["reconcile_problems"]
        self.assertEqual(reconcile("b", IDS, {"events_raw": IDS[:20], "events_raw_staging": IDS[20:]}), [])
        self.assertEqual(len(reconcile("b", IDS, {"events_raw": IDS[:29], "events_raw_staging": []})), 1)
        foreign = reconcile("b", IDS, {"events_raw": [*IDS, "restore-drill-b-x"], "events_raw_staging": []})
        self.assertEqual(len(foreign), 1)
        duplicate = reconcile("b", IDS, {"events_raw": [*IDS, IDS[0]], "events_raw_staging": []})
        self.assertEqual(len(duplicate), 1)
        self.assertIn("duplicate", duplicate[0])
        self.assertTrue(reconcile("b", [], {"events_raw": [], "events_raw_staging": []}))

    def test_shred_age_cursor_and_mode_fail_closed(self) -> None:
        self.assertTrue(L["shred_problems"]("a", 1))
        self.assertTrue(L["shred_problems"]("a", L["to_int"]("garbage")))
        self.assertTrue(L["copy_age_problems"]("a", 22.5))
        self.assertEqual(L["copy_age_problems"]("a", 22.0), [])
        self.assertTrue(L["copy_age_problems"]("a", None))
        self.assertEqual(L["cursor_rollback_problems"]("b", 40, 20), [])
        self.assertTrue(L["cursor_rollback_problems"]("b", 20, 20))
        self.assertTrue(L["cursor_rollback_problems"]("b", None, 1))
        self.assertTrue(L["journal_mode_problems"](L["SCENARIOS"]["b"], "light"))

    def test_the_refusal_needs_the_unclean_reason_not_only_the_code(self) -> None:
        refusal = L["refusal_problems"]
        self.assertEqual(refusal("processing_startup_refused", "unclean_rollback_helper_unavailable"), [])
        self.assertTrue(refusal("processing_startup_refused", None))  # the "no overlap checkpoint" branch
        self.assertTrue(refusal(None, None))

    def test_step12_documents(self) -> None:
        self.assertEqual(L["step12_summary"](STEP12), (True, None, {"copy": "done", "registry": "done"}))
        refused = {**STEP12, "complete": False, "code": "restore_cut_unavailable",
                   "sub_steps": [{"name": "cursor_rollback", "status": "refused"}]}
        self.assertEqual(len(L["step12_problems"]("b", [refused])), 2)

    def test_scenarios_pass_on_good_measurements_and_fail_one_by_one(self) -> None:
        self.assertEqual(problems("a", GOOD_PITR), [])
        self.assertEqual(problems("b", GOOD_REPLAY), [])
        self.assertEqual(problems("d", {**GOOD_REPLAY, "refusal_code": "processing_startup_refused",
                                        "refusal_reason": "unclean_rollback_helper_unavailable"}), [])
        self.assertEqual(len(problems("a", {**GOOD_PITR, "after_row_absent": False})), 1)
        self.assertEqual(len(problems("a", {**GOOD_PITR, "archive_lag_seconds": None})), 1)
        self.assertEqual(len(problems("b", {**GOOD_REPLAY, "clickhouse_ids": {"events_raw": IDS[:29]}})), 1)
        self.assertEqual(len(problems("d", {**GOOD_REPLAY, "refusal_code": "processing_startup_refused"})), 1)
        self.assertGreaterEqual(len(problems("a", {"journal_mode": "full"})), 3)

    def test_derived_fields_count_from_the_ids(self) -> None:
        fields = L["derived_fields"](L["SCENARIOS"]["b"], GOOD_REPLAY, L["step_moments"](ROWS))
        self.assertEqual((fields["journal_events"], fields["clickhouse_events"], fields["lost_events"],
                          fields["duplicate_events"]), (30, 30, 0, 0))
        self.assertEqual(fields["to_after_replay_seconds"], 180.0)
        self.assertNotIn("journal_ids", fields)
        self.assertEqual(L["derived_fields"](L["SCENARIOS"]["a"], GOOD_PITR, {})["rpo_seconds"], 30.0)


class ExitCodeTest(unittest.TestCase):
    PASSED = {"scenario": "a", "fields": {}, "problems": [], "manual": []}

    def test_exit_codes(self) -> None:
        code = L["exit_code"]
        self.assertEqual(code([self.PASSED]), 0)
        self.assertEqual(code([{**self.PASSED, "manual": ["step"]}]), 2)
        self.assertEqual(code([{**self.PASSED, "manual": ["step"]}, {**self.PASSED, "problems": ["x"]}]), 1)
        self.assertEqual(code([{**self.PASSED, "problems": ["precondition: x"], "precondition": True}]), 3)
        self.assertEqual(code([{**self.PASSED, "problems": ["x"]}, {**self.PASSED, "precondition": True}]), 3)

    def test_a_scenario_with_a_manual_step_is_never_reported_pass(self) -> None:
        manual = {"scenario": "a", "fields": {}, "problems": [], "manual": ["step"]}
        report = L["render_report"]([manual, {"scenario": "d", "fields": {}, "problems": ["(d) loss"], "manual": []},
                                     {"scenario": "b", "fields": {}, "problems": ["precondition: x"], "manual": [],
                                      "precondition": True}])
        for text in ("MANUAL", "FAIL", "REFUSED", "нет данных", "проблема: (d) loss", "не выполнено вручную",
                     "не цель"):
            self.assertIn(text, report)
        self.assertNotIn("PASS", report)


class StepWiringTest(unittest.TestCase):
    def test_existing_checks_keep_their_calls_and_stay_on_the_light_stand(self) -> None:
        body = STEPS.split("restore_drill_checks() {", 1)[1].split("\n}\n", 1)[0]
        self.assertEqual([line.strip() for line in body.strip().splitlines()], [
            'python3 -I scripts/ci/stand_restore_hba.py --state-dir "$1" || return 1',
            'python3 -I scripts/ci/stand_pg_backup_checks.py --state-dir "$1"'])
        self.assertIn("run_on_stand restore-drill restore_drill_checks light || return 1", STEPS)

    def test_the_scenarios_run_on_two_full_stands_with_the_stand_id(self) -> None:
        self.assertIn('restore_drill_scenarios_ab() { restore_drill_run "$1" a b; }', STEPS)
        self.assertIn('restore_drill_scenario_d() { restore_drill_run "$1" d; }', STEPS)
        self.assertIn('--stand-id "$stand_id"', STEPS)
        light = STEPS.index("run_on_stand restore-drill restore_drill_checks light")
        ab = STEPS.index("run_on_drill_full_stand restore-drill-full restore_drill_scenarios_ab || ab=$?")
        d = STEPS.index("run_on_drill_full_stand restore-drill-full-d restore_drill_scenario_d || d=$?")
        self.assertLess(light, ab)
        self.assertLess(ab, d)
        # d has its own stand: a failed a+b does not skip it, and the step fails if either failed.
        step = STEPS.split("step_restore_drill() {", 1)[1].split("\n}\n", 1)[0]
        self.assertIn('echo "restore-drill: full stand a+b exit $ab, full stand d exit $d"', step)
        self.assertEqual(step.strip().splitlines()[-1].strip(), "((ab == 0 && d == 0))")
        # Both full stands, with the declared operator network (stand_services_test checks the pair).
        wrapper = STEPS.split("run_on_drill_full_stand() (", 1)[1].split("\n)\n", 1)[0]
        self.assertEqual([line.strip() for line in wrapper.strip().splitlines()], [
            'export STAND_SUBNET="$RESTORE_DRILL_STAND_SUBNET" '
            'STAND_JOURNAL_OPERATOR_IPV4="$RESTORE_DRILL_OPERATOR_IPV4"',
            'run_on_stand "$1" "$2" full'])

    def test_exit_2_passes_the_step_and_1_and_3_fail_it(self) -> None:
        body = STEPS.split("restore_drill_run() {", 1)[1].split("\n}\n", 1)[0]
        self.assertIn('if [[ "$status" == 2 ]]; then', body)
        self.assertIn("MANUAL STEPS ARE STILL PENDING", body)
        self.assertIn('return "$status"', body)

    def test_state_dir_names_start_with_the_guarded_prefix(self) -> None:
        prefix = L["STATE_DIR_PREFIX"]
        for label in ("restore-drill-full", "restore-drill-full-d"):
            self.assertTrue(f"{label}-AbCd1234".startswith(prefix))
        self.assertFalse("restore-drill-AbCd1234".startswith(prefix))  # the light stand is not the drill's
        self.assertIn('stand_state="$(mktemp -d "$CI_WORK/$stand_label-XXXXXXXX")"', STEPS)

    def test_step_is_listed_in_ci(self) -> None:
        self.assertIn('"restore-drill:', CI)


class SessionCleanupTest(unittest.TestCase):
    """A failed __enter__ ran __exit__ with stack_processes' state path still "." (IsADirectoryError), which hid
    the real error and left the temporary passwords on disk."""

    def session(self, state: Path) -> object:
        (state / "secrets").mkdir()
        (state / "secrets/clickhouse-admin").write_text("x")
        (state / "live").mkdir()
        (state / "live/stack.env").write_text("")
        (state / "services.env").write_text(f"STAND_SECRETS_DIR={state}/secrets\nSTAND_BIN_DIR={state}/bin\n"
                                            "STAND_PROJECT=metrilark-stand-0123456789ab\n")
        module = runpy.run_path(str(ROOT / "scripts/ci/restore_drill_session.py"))
        return module["Session"](state)

    def test_processes_are_configured_before_anything_can_fail(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            session = self.session(Path(directory))
            self.assertEqual(session.processes.STATE, Path(directory).resolve() / "live/stack.env")

    def test_cleanup_runs_every_step_and_never_hides_the_first_error(self) -> None:
        with tempfile.TemporaryDirectory() as directory:
            session = self.session(Path(directory))
            ran: list[str] = []

            def failing() -> None:
                ran.append("clear")
                raise RuntimeError("journal-pg is gone")
            session.pg.clear_logins = failing
            session.pg.sql = lambda *args: ran.append("sql")
            session.pg.unprovision = lambda: ran.append("unprovision")
            session.pg.work.mkdir(exist_ok=True)
            session.__exit__(RuntimeError, RuntimeError("first"), None)  # an error is in flight: nothing raised
            self.assertEqual(ran, ["clear", "sql", "unprovision"])
            self.assertFalse(session.pg.work.exists(), "the temporary passwords are removed")
            with self.assertRaises(RuntimeError):
                session.__exit__()  # no error in flight: the cleanup failure is the result

    def test_the_journal_and_clickhouse_get_the_project_uuid_not_its_typeid(self) -> None:
        # Live 2026-12-20: journal.event.project_id is uuid; the TypeID failed with 22P02 before any wait.
        wanted = uuid.uuid4()
        letters = "0123456789abcdefghjkmnpqrstvwxyz"
        typeid = "prj_" + "".join(letters[(wanted.int >> (5 * shift)) & 31] for shift in reversed(range(26)))
        with tempfile.TemporaryDirectory() as directory:
            session = self.session(Path(directory))
            session.stack = {"METRILARK_LIVE_DEMO_PROJECT_ID": typeid}
            statements: list[str] = []
            session.smoke = types.SimpleNamespace(journal_query=lambda services, module, sql: statements.append(sql)
                                                  or "restore-drill-b-1\n")
            self.assertEqual(session.journal_ids("restore-drill-b-"), ["restore-drill-b-1"])
            self.assertIn(f"project_id = '{wanted}'", statements[0])
            params: list[dict] = []
            clickhouse = types.SimpleNamespace(query=lambda sql, values: params.append(values) or "")
            session.clickhouse_ids(clickhouse, "restore-drill-b-")
            self.assertEqual({item["p"] for item in params}, {str(wanted)})


class ErrorTextTest(unittest.TestCase):
    def test_a_failed_child_shows_its_stderr_and_never_a_password(self) -> None:
        error = subprocess.CalledProcessError(1, ["psql", "-c", "ALTER ROLE failover PASSWORD 'hunter2hunter2'"],
                                              stderr='ERROR:  invalid input syntax for type uuid: "prj_x"\n')
        text = L["describe_error"](error)
        self.assertIn('stderr: ERROR:  invalid input syntax for type uuid: "prj_x"', text)
        self.assertNotIn("hunter2", text)
        self.assertIn("PASSWORD '[redacted]'", text)
        self.assertEqual(L["describe_error"](RuntimeError("plain")), "RuntimeError: plain")
        long = subprocess.CalledProcessError(1, ["x"], stderr=b"y" * 5000)
        self.assertLess(len(L["describe_error"](long)), 700, "the tail is bounded")

    def test_a_literal_cut_by_the_tail_is_masked_before_the_cut(self) -> None:
        secret = "s3cr3t" * 10
        # The 600-character tail starts inside the literal: its `PASSWORD '` is cut away.
        stderr = f"LINE 1: ALTER ROLE failover PASSWORD '{secret}';" + "x" * (600 - len(secret) // 2)
        self.assertIn(secret[-20:], stderr[-600:], "the fixture really straddles the cut")
        text = L["describe_error"](subprocess.CalledProcessError(1, ["psql"], stderr=stderr))
        self.assertNotIn("s3cr3t", text)
        self.assertEqual(L["mask_secrets"]("PASSWORD 'unterminated"), "PASSWORD '[redacted]'")


class SizeTest(unittest.TestCase):
    def test_files_stay_under_500_lines_and_120_columns(self) -> None:
        names = ("restore_drill.py", "restore_drill_logic.py", "restore_drill_session.py", "restore_drill_proxy.py",
                 "tests/restore_drill_test.py", "tests/restore_drill_proxy_test.py")
        for name in names:
            lines = (ROOT / "scripts/ci" / name).read_text().splitlines()
            self.assertLess(len(lines), 500, name)
            too_long = [number for number, line in enumerate(lines, 1) if len(line) > 120]
            self.assertEqual(too_long, [], f"{name}: lines over 120 columns")


if __name__ == "__main__":
    unittest.main()

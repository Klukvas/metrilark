"""Docker-free evidence launcher gates; all live boundaries are explicit fakes."""
from __future__ import annotations

import json
from copy import deepcopy
import io
import errno
import hashlib
import os
import re
import signal
from pathlib import Path
import sys
import tarfile
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import c_attempt3bis as launcher
import c_evidence3bis as evidence
import c_evidence3bis_checks as checks
import c_preflight

ORIGINAL_STOP = evidence.stop
REAL_SUBPROCESS_RUN = launcher.subprocess.run
REAL_SUBPROCESS_POPEN = launcher.subprocess.Popen
ORIGINAL_PRESTART = evidence.prestart_clock_probe
ORIGINAL_WARMUP = evidence.clock_warmup


@pytest.fixture(autouse=True)
def historical_adr(monkeypatch: pytest.MonkeyPatch) -> None:
    # 2-16 revised the live ADR; the closed spike retains its 9dadd538 contract.
    snapshot = Path(__file__).parent / "fixtures/adr-0001-3bis.md"
    assert hashlib.sha256(snapshot.read_bytes()).hexdigest() == (
        "f914c3ac43a37e5b299d811925b55fa1e5234172f05975a7dbb96c35fb7e96f8"
    ), "ADR-0001 snapshot must match the recorded 3-bis content (public-release text scrub; hash re-pinned)"
    monkeypatch.setattr(checks, "ADR", snapshot)
    monkeypatch.setattr(evidence, "ADR", snapshot)


@pytest.fixture(autouse=True)
def no_real_docker(monkeypatch, tmp_path):
    monkeypatch.setenv("METRILARK_CI_LOCK", str(tmp_path / "ci.lock"))
    monkeypatch.setattr(launcher.subprocess, "run", lambda *a, **k: pytest.fail("real subprocess forbidden"))
    monkeypatch.setattr(launcher.subprocess, "Popen", lambda *a, **k: pytest.fail("real subprocess forbidden"))


@pytest.fixture
def isolated(monkeypatch, tmp_path):
    folder = tmp_path / "results/2-10-3bis"
    folder.mkdir(parents=True)
    monkeypatch.setattr(evidence, "OUTPUT", folder)
    monkeypatch.setattr(evidence, "FREEZE", folder / "freeze.json")
    monkeypatch.setattr(evidence, "ROOT", tmp_path)
    monkeypatch.setattr(evidence, "source_hashes", lambda: {"source.py": "a" * 64})
    # Runtime tests isolate the retry gate; dedicated retry tests below use it in full.
    monkeypatch.setattr(evidence, "previous_retry_freeze", lambda output: {})
    monkeypatch.setattr(evidence, "freeze_retry_diff", lambda old, new: [])
    monkeypatch.setattr(evidence, "require_no_sidecars", lambda: None)
    monkeypatch.setattr(evidence, "guard", lambda: [])
    monkeypatch.setattr(evidence, "static_checks", lambda: {"status": "PASS"})
    monkeypatch.setattr(evidence, "wait_ready", lambda: None)
    monkeypatch.setattr(evidence, "prestart_clock_probe", lambda before, run: None)
    monkeypatch.setattr(evidence, "clock_warmup", lambda folder, before, run: {"status": "PASS", "blockers": []})
    import runtime
    monkeypatch.setattr(runtime, "disk_guard", lambda: 100 * 1024**3)
    before = [{"Id": service, "Config": {"Labels": {"com.docker.compose.service": service}}}
              for service in checks.SERVICES]
    monkeypatch.setattr(evidence, "runtime_snapshot", lambda **kwargs: before)
    monkeypatch.setattr(evidence, "stop", lambda rows: {"status": "PASS", "errors": [], "stopped": True, "after": rows})
    monkeypatch.setattr(evidence, "call", lambda *args, **kwargs: "")
    return folder, before


@pytest.mark.parametrize("name", ["metrilark-ci", "metrilark-ci-extra-primary", "metrilark-210p-dryrun-123-primary"])
def test_guard_rejects_ci_and_dryrun_even_stopped(monkeypatch, name):
    monkeypatch.setattr(checks, "call", lambda args: json.dumps({"Names": name, "State": "exited"}))
    with pytest.raises(ValueError, match="STOP"):
        checks.guard()


def test_guard_allows_only_unrelated_listing_without_inspecting(monkeypatch):
    calls = []
    monkeypatch.setattr(checks, "call", lambda args: calls.append(args) or json.dumps({"Names": "unrelated"}))
    assert checks.guard() == [{"Names": "unrelated"}]
    assert len(calls) == 1 and "inspect" not in calls[0]


def test_compose_explicit_project_and_worktree():
    assert checks.COMPOSE == ["docker", "compose", "--project-name", checks.PROJECT,
                              "-f", str(launcher.ROOT / "compose.yml")]
    assert checks.PROJECT == "metrilark-spike-journal-210"


def test_bind_sidecar_never_mounts_or_creates_volume(isolated):
    monitor = evidence.monitor("preflight", create=True)
    args = monitor.arguments("vm_primary", "primary")
    mounts = [args[i + 1] for i, value in enumerate(args) if value == "--mount"]
    assert not any("type=volume" in value or "/var/lib/postgresql" in value for value in mounts)
    assert f"type=bind,src={monitor.output_directory},dst=/monitor-output" in mounts
    assert "--user=65534:65534" in args and "--cap-drop=ALL" in args
    assert args[-1] == launcher.sha(launcher.ROOT / "c_clock_monitor.py")
    assert monitor.output_directory.stat().st_mode & 0o7777 == 0o1777
    with pytest.raises(ValueError, match="phase"):
        evidence.monitor("dryrun")


def test_preparation_never_calls_original_mutating_wrapper(monkeypatch, tmp_path):
    import c_runtime
    calls = []
    class Pg:
        def __init__(self, **kwargs): pass
        def __enter__(self): return self
        def __exit__(self, *args): pass
        def scalar(self, sql):
            calls.append(sql)
            return "0/123"
    class Session:
        processes = {}
        namespace_proofs = {}
        def __init__(self, *a, **k): pass
        def start(self): calls.append("monitor-start")
        def finish(self): return {}
    monkeypatch.setattr(c_runtime, "NamedPg", Pg)
    monkeypatch.setattr(checks, "wrapper_prerequisites", lambda admin: {"status": "PASS", "wrapper_executed": False})
    monkeypatch.setattr(c_preflight, "wrapper_rights", lambda admin: pytest.fail("preparation DDL forbidden"))
    monkeypatch.setattr(c_preflight, "check_postgres", lambda identifier: {})
    monkeypatch.setattr(c_preflight, "ClockSession", Session)
    monkeypatch.setattr(c_preflight.time, "sleep", lambda _: None)
    monkeypatch.setattr(c_preflight, "evaluate", lambda *a: {"status": "PASS", "blockers": []})
    monitor = launcher.Sidecar(launcher.PYTHON_IMAGE, checks.PROJECT, "unused", "preflight")
    result = c_preflight.run(tmp_path, "primary", "standby", monitor, read_only=True)
    assert result["status"] == "PASS" and result["wrapper_rights"]["wrapper_executed"] is False
    assert calls == ["SELECT pg_last_wal_replay_lsn()::text WHERE pg_is_in_recovery()", "monitor-start"]


def test_completion_publication_is_exclusive_and_only_after_durable_candidate(isolated):
    folder, _ = isolated
    evidence.publish_completion("a" * 64)
    before = (folder / evidence.COMPLETE).read_bytes()
    with pytest.raises(FileExistsError): evidence.publish_completion("b" * 64)
    assert (folder / evidence.COMPLETE).read_bytes() == before


@pytest.mark.parametrize("outcome", ["PASS", "FAIL", "INCOMPLETE", "exception", "seal", "stop"])
def test_execute_one_shot_original_path_and_always_shutdown(isolated, monkeypatch, outcome):
    folder, before = isolated
    calls = []
    count = 0
    def verify(*args):
        nonlocal count
        count += 1
        if outcome == "seal" and count == 3: raise ValueError("seal changed")
        return {"containers": evidence.identities(before)}
    def physical(*args, **kwargs):
        assert (folder / evidence.STARTED).is_file()
        assert args == (folder, "primary")
        assert kwargs["sidecar_config"].project == checks.PROJECT
        calls.append("physical")
        if outcome == "exception": raise ValueError("physical failed")
        return {"status": outcome if outcome in ("PASS", "FAIL", "INCOMPLETE") else "PASS",
                "failures": ["observed incident"] if outcome == "FAIL" else [],
                "incomplete": ["missing evidence"] if outcome == "INCOMPLETE" else []}
    import c_physical_attempt3
    monkeypatch.setattr(evidence, "verify", verify)
    monkeypatch.setattr(c_physical_attempt3, "execute_physical", physical)
    monkeypatch.setattr(evidence, "stop", lambda rows: calls.append("stop") or {"stopped": outcome != "stop", "errors": ["stop failed"] if outcome == "stop" else []})
    evidence.monitor("physical", create=True)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == (0 if outcome == "PASS" else 2)
    result = json.loads((folder / evidence.RESULT).read_text())
    assert result["freeze_sha256"] == "a" * 64
    assert result["final_stop"] is (outcome != "PASS")
    assert calls[-1] == "stop"
    assert "physical" in calls
    assert (folder / "STOP.json").exists() is (outcome != "PASS")
    old_calls = calls[:]
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    assert calls == old_calls


@pytest.mark.parametrize("prior", [evidence.STARTED, evidence.RESULT, evidence.RESULT_COMPLETE, "STOP.json"])
def test_prior_marker_or_result_refuses_before_verify_or_docker(isolated, monkeypatch, prior):
    folder, _ = isolated
    (folder / prior).write_text("prior evidence")
    monkeypatch.setattr(evidence, "verify", lambda *args: pytest.fail("must refuse before verify"))
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    assert (folder / prior).read_text() == "prior evidence"


def test_exclusive_durable_seal_cannot_be_replaced(tmp_path):
    path = tmp_path / "freeze.json"
    evidence.durable_write(path, {"status": "frozen"})
    captured = evidence.seal(path)
    assert captured == launcher.sha(path)
    path.write_text("modified")
    with pytest.raises(FileExistsError): evidence.seal(path)
    assert json.loads(path.with_suffix(".sha256").read_text())["sha256"] == captured


@pytest.mark.parametrize("failure", ["hash", "result", "stop", "result_and_stop"])
@pytest.mark.parametrize("prior_failure", [False, True])
def test_finalization_io_errors_are_structured_nonpass_and_best_effort_stop(isolated, monkeypatch, capsys, failure, prior_failure):
    folder, _ = isolated
    evidence.durable_write(folder / evidence.STARTED, {"test_physical_started": True})
    (folder / "raw").mkdir()
    raw = folder / "raw/evidence.jsonl"
    raw.write_text("raw evidence")
    original_write, original_sha = evidence.durable_write, evidence.sha
    def write(path, value):
        if (path.name == evidence.RESULT + ".tmp" and failure in ("result", "result_and_stop")
                or path.name == "STOP.json" and failure in ("stop", "result_and_stop")):
            raise OSError("injected " + path.name + " write error")
        original_write(path, value)
    def sha(path):
        if path == raw and failure == "hash": raise OSError("injected raw read error")
        return original_sha(path)
    monkeypatch.setattr(evidence, "durable_write", write)
    monkeypatch.setattr(evidence, "sha", sha)
    # A STOP write is only needed for a non-PASS input/result.
    failures = ["observed failure"] if prior_failure else []
    incomplete = ["missing evidence"] if failure == "stop" and not failures else []
    result = {"status": "FAIL" if failures else "INCOMPLETE" if incomplete else "PASS",
              "failures": failures, "incomplete": incomplete}
    assert evidence.finalize_result(result, "a" * 64) == 2
    reported = json.loads(capsys.readouterr().out)
    assert reported["status"] == ("FAIL" if prior_failure else "INCOMPLETE")
    assert reported["final_stop"] is True and reported["freeze_sha256"] == "a" * 64
    assert reported["failures"] == failures
    assert any("failure" in reason or "error" in reason for reason in reported["incomplete"])
    assert (folder / evidence.RESULT).exists() is (failure not in ("result", "result_and_stop"))
    assert (folder / "STOP.json").exists() is (failure not in ("stop", "result_and_stop"))
    if failure in ("result", "result_and_stop"): assert reported["result_persisted"] is False
    if failure in ("stop", "result_and_stop"): assert reported["stop_persisted"] is False


@pytest.mark.parametrize("change", ["none", "port", "command", "entrypoint", "worktree", "running", "duplicate",
                                    "pgdata", "env", "duplicate_env", "image_pgdata"])
def test_snapshot_requires_original_ports_commands_and_worktree(monkeypatch, change):
    import diagnose_c
    services = {service: {"command": ["postgres", service], "image": "postgres-pinned",
                          "environment": {"POSTGRES_DB": service}} for service in checks.SERVICES}
    rows = [{"Id": service, "State": {"Running": False},
             "Config": {"Cmd": services[service]["command"], "Entrypoint": ["docker-entrypoint.sh"],
                        "Env": ["PGDATA=" + checks.PGDATA, "PATH=/usr/bin", "POSTGRES_DB=" + service],
                        "Labels": {"com.docker.compose.project": checks.PROJECT,
                                   "com.docker.compose.service": service,
                                   "com.docker.compose.project.working_dir": str(launcher.ROOT),
                                   "com.docker.compose.project.config_files": str(launcher.ROOT / "compose.yml")}},
             "HostConfig": {"PortBindings": {"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": str(27432 + i)}]}}}
            for i, service in enumerate(checks.SERVICES)]
    if change == "port": rows[0]["HostConfig"]["PortBindings"]["5432/tcp"][0]["HostPort"] = "39532"
    if change == "command": rows[0]["Config"]["Cmd"] = ["postgres", "-c", "fsync=off"]
    if change == "entrypoint": rows[0]["Config"]["Entrypoint"] = ["foreign.sh"]
    if change == "worktree": rows[0]["Config"]["Labels"]["com.docker.compose.project.working_dir"] = "/foreign"
    if change == "running": rows[0]["State"]["Running"] = True
    if change == "duplicate": rows[0]["Config"]["Labels"]["com.docker.compose.service"] = "control"
    if change == "pgdata": rows[0]["Config"]["Env"][0] = "PGDATA=/alternate-empty-path"
    if change == "env": rows[0]["Config"]["Env"].append("POSTGRES_INITDB_ARGS=--data-checksums")
    if change == "duplicate_env": rows[0]["Config"]["Env"].append("PGDATA=" + checks.PGDATA)
    if change == "image_pgdata":
        rows[0]["Config"]["Env"][0] = "PGDATA=/alternate-empty-path"
    image_env = ["PGDATA=" + ("/alternate-empty-path" if change == "image_pgdata" else checks.PGDATA), "PATH=/usr/bin"]
    def call(args):
        if args[-1] == "-aq": return "primary standby control"
        if args[1] == "inspect": return json.dumps(rows)
        if "config" in args: return json.dumps({"services": services})
        if args[1:3] == ["image", "inspect"]: return json.dumps([{"Config": {"Entrypoint": ["docker-entrypoint.sh"], "Env": image_env}}])
        pytest.fail(str(args))
    monkeypatch.setattr(checks, "guard", lambda: [])
    monkeypatch.setattr(checks, "call", call)
    monkeypatch.setattr(checks, "pg_version", lambda identifier, pgdata: None if pgdata == checks.PGDATA else pytest.fail("wrong PGDATA"))
    monkeypatch.setattr(diagnose_c, "validate_saved_runtime", lambda rows: None)
    if change == "none": assert checks.runtime_snapshot(stopped=True) == rows
    else:
        with pytest.raises(ValueError): checks.runtime_snapshot(stopped=True)


@pytest.mark.parametrize("kind", ["regular", "empty", "symlink", "hardlink", "directory", "wrong_version"])
def test_pg_version_is_read_only_nonempty_regular_at_effective_pgdata(monkeypatch, kind):
    buffer = io.BytesIO()
    with tarfile.open(fileobj=buffer, mode="w") as target:
        member = tarfile.TarInfo("PG_VERSION")
        body = b"17\n" if kind == "wrong_version" else b"" if kind == "empty" else b"18\n"
        if kind in ("symlink", "hardlink", "directory"):
            member.type = {"symlink": tarfile.SYMTYPE, "hardlink": tarfile.LNKTYPE, "directory": tarfile.DIRTYPE}[kind]
            member.linkname = "other"
            target.addfile(member)
        else:
            member.size = len(body)
            target.addfile(member, io.BytesIO(body))
    calls = []
    monkeypatch.setattr(checks.subprocess, "run", lambda args, **kwargs: calls.append(args) or SimpleNamespace(stdout=buffer.getvalue()))
    if kind == "regular": checks.pg_version("primary", checks.PGDATA)
    else:
        with pytest.raises(ValueError): checks.pg_version("primary", checks.PGDATA)
    assert calls == [["docker", "cp", "primary:" + checks.PGDATA + "/PG_VERSION", "-"]]


def test_stop_attempts_all_three_after_compose_failure(isolated, monkeypatch):
    _, before = isolated
    calls = []
    def call(args, **kwargs):
        calls.append(args)
        if args[:3] == ["docker", "ps", "-a"]: return ""
        if args[:2] == ["docker", "compose"]: raise OSError("compose stop failed")
        if args[1] == "inspect": return json.dumps(before)
        return ""
    monkeypatch.setattr(evidence, "call", call)
    monkeypatch.setattr(evidence, "preserved", lambda *args: True)
    result = ORIGINAL_STOP(before)
    assert result["status"] == "INCOMPLETE" and "compose stop failed" in result["errors"][0]
    assert [args[-1] for args in calls if args[1] == "stop"] == list(checks.SERVICES)


def test_live_read_only_checks_exercise_actual_helper_dispatch(monkeypatch):
    import c_config
    import c_freeze_v4
    import c_runtime
    import runtime
    calls = []
    for name in ("show_writers", "binary_sessions", "seed_metadata", "fixtures"):
        monkeypatch.setattr(c_freeze_v4, name, lambda name=name: calls.append(name) or {"status": "PASS"})
    monkeypatch.setattr(checks, "guard", lambda: [])
    monkeypatch.setattr(runtime, "wait_sync", lambda: {"replication": [["streaming", "sync", "journal_standby"]]})
    monkeypatch.setattr(c_config, "inspect", lambda node: [[key, value, None] for key, value in c_config.LOG_SETTINGS.items()])
    result = checks.live_checks(full=False)
    assert result["status"] == "PASS" and result["ddl_executed"] is False
    assert calls == ["show_writers", "binary_sessions", "seed_metadata", "fixtures"]


def test_read_only_wrapper_prerequisites_execute_only_select(monkeypatch):
    import c_runtime
    statements = []
    roles = [[name, "false" if name == "journal_owner" else "true", "false", "false", "false"]
             for name in sorted(("journal_owner", "journal_maint", "ingest_writer", "worker_reader", "unrelated"))]
    class Pg:
        def __init__(self, *args): pass
        def __enter__(self): return self
        def __exit__(self, *args): pass
        def bound(self, statement, parameters): statements.append(statement); return roles
        def scalar(self, statement): statements.append(statement); return "3"
        def query(self, statement): statements.append(statement); return {"errors": [{"C": "42501"}]}
    monkeypatch.setattr(c_runtime, "NamedPg", Pg)
    result = checks.wrapper_prerequisites(Pg())
    assert result["status"] == "PASS" and result["wrapper_executed"] is False
    assert len(statements) == 3 and all(statement.startswith("SELECT ") for statement in statements)


def test_cli_unarmed_and_ambiguity_never_runs_live(monkeypatch):
    monkeypatch.setattr(evidence, "prepare", lambda: pytest.fail("unarmed"))
    monkeypatch.setattr(evidence, "execute", lambda *a: pytest.fail("unarmed"))
    assert launcher.main([]) == 2
    assert launcher.main(["--freeze", "/arbitrary", "--freeze-sha256", "a" * 64]) == 2
    with pytest.raises(SystemExit): launcher.main(["--prepare-evidence-freeze", "--execute-disposable-dry-run"])


@pytest.mark.parametrize("failure", ["file_fsync", "directory_fsync", "rename", "completion", "link"])
@pytest.mark.parametrize("stop_fails", [False, True])
def test_partial_pass_publication_is_never_valid(isolated, monkeypatch, capsys, failure, stop_fails):
    import os
    import stat
    folder, _ = isolated
    evidence.durable_write(folder / evidence.STARTED, {"test_physical_started": True})
    original_fsync, original_rename = os.fsync, os.rename
    original_write, original_link = evidence.durable_write, os.link
    observed_full_pass = []
    def fsync(descriptor):
        mode = os.fstat(descriptor).st_mode
        files = [path for path in folder.iterdir() if path.is_file()]
        if any('"status": "PASS"' in path.read_text() for path in files):
            observed_full_pass.append(True)
            if failure == "file_fsync" and stat.S_ISREG(mode):
                raise OSError("injected file fsync failure after complete PASS bytes")
            if failure == "directory_fsync" and stat.S_ISDIR(mode) and (folder / evidence.RESULT).exists():
                raise OSError("injected directory fsync failure after rename")
        original_fsync(descriptor)
    def rename(source, target):
        if failure == "rename": raise OSError("injected rename failure")
        original_rename(source, target)
    def write(path, value):
        if stop_fails and path.name == "STOP.json": raise OSError("injected STOP write failure")
        original_write(path, value)
        if failure == "completion" and path.name == "physical-completion-candidate.json":
            raise OSError("injected completion failure after complete marker bytes")
    def link(source, target):
        if failure == "link": raise OSError("injected marker link failure")
        original_link(source, target)
    monkeypatch.setattr(os, "fsync", fsync)
    monkeypatch.setattr(os, "rename", rename)
    monkeypatch.setattr(os, "link", link)
    monkeypatch.setattr(evidence, "durable_write", write)
    assert evidence.finalize_result({"status": "PASS", "failures": [], "incomplete": []}, "a" * 64) == 2
    reported = json.loads(capsys.readouterr().out)
    assert observed_full_pass
    assert reported["status"] == "INCOMPLETE" and reported["final_stop"] is True
    if (folder / evidence.RESULT).exists():
        assert evidence.read_result()["status"] != "PASS"
    assert not (folder / "physical-complete.json").exists()


def test_result_reader_requires_completion_and_matching_hash(isolated):
    folder, _ = isolated
    evidence.durable_write(folder / evidence.STARTED, {"test_physical_started": True})
    assert evidence.finalize_result({"status": "PASS", "failures": [], "incomplete": []}, "a" * 64) == 0
    assert evidence.read_result()["status"] == "PASS"
    marker = folder / "physical-complete.json"
    saved = marker.read_bytes()
    marker.unlink()
    assert evidence.read_result()["status"] == "INCOMPLETE"
    marker.write_bytes(saved)
    path = folder / evidence.RESULT
    path.write_text(path.read_text() + "\n")
    assert evidence.read_result()["status"] == "INCOMPLETE"
    marker.write_text("invalid JSON")
    assert evidence.read_result()["status"] == "INCOMPLETE"


@pytest.mark.parametrize("foreign_after_snapshot", [False, True])
def test_execute_has_no_second_preflight_and_guards_immediately_before_start(isolated, monkeypatch, foreign_after_snapshot):
    folder, before = isolated
    import c_physical_attempt3
    events = []
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    def snapshot(**kwargs):
        events.extend(["snapshot", "inspect", "config", "image", "cp", "cp", "cp"])
        return before
    def guard():
        events.append("guard")
        if foreign_after_snapshot and "cp" in events:
            raise ValueError("STOP: metrilark-ci appeared during snapshot")
        return []
    monkeypatch.setattr(evidence, "runtime_snapshot", snapshot)
    monkeypatch.setattr(evidence, "guard", guard)
    monkeypatch.setattr(evidence, "call", lambda *args, **kwargs: events.append("start") or "")
    monkeypatch.setattr(evidence, "live_checks", lambda **kwargs: pytest.fail("extra fast-preflight forbidden"))
    monkeypatch.setattr(c_preflight, "run", lambda *args, **kwargs: pytest.fail("second full preflight forbidden"))
    def physical(*args, **kwargs):
        events.append("physical")
        # A foreign stopped dryrun after physical must not reclassify its PASS.
        monkeypatch.setattr(evidence, "guard", lambda: (_ for _ in ()).throw(ValueError("foreign-dryrun")))
        return {"status": "PASS", "failures": [], "incomplete": []}
    monkeypatch.setattr(c_physical_attempt3, "execute_physical", physical)
    evidence.monitor("physical", create=True)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == (2 if foreign_after_snapshot else 0)
    if foreign_after_snapshot:
        assert "start" not in events and "physical" not in events
    else:
        assert events[events.index("start") - 1] == "guard"
        assert evidence.read_result()["status"] == "PASS"
    assert not (folder / "execution-preflight").exists()


@pytest.fixture(params=["prepare", "execute"])
def locked_action(isolated, monkeypatch, request):
    folder, before = isolated
    import c_physical_attempt3
    monkeypatch.setattr(evidence, "live_checks", lambda **kwargs: {"status": "PASS"})
    monkeypatch.setattr(c_preflight, "run", lambda *a, **k: {"status": "PASS", "blockers": []})
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    monkeypatch.setattr(c_physical_attempt3, "execute_physical", lambda *a, **k: {
        "status": "PASS", "failures": [], "incomplete": []})
    if request.param == "prepare":
        return evidence.prepare
    evidence.monitor("physical", create=True)
    return lambda: evidence.execute(folder / "freeze.json", "a" * 64)


def test_failed_pid_publication_refuses_without_spending_attempt(locked_action, isolated, monkeypatch, capsys):
    folder, _ = isolated
    path = Path(os.environ["METRILARK_CI_LOCK"])
    def replace(source, target):
        assert source == path / "pid.tmp" and target == path / "pid"
        assert source.read_text() == f"{os.getpid()}\n" and not target.exists()
        raise OSError("publication failed")
    monkeypatch.setattr(os, "replace", replace)
    monkeypatch.setattr(evidence, "call", lambda *a, **k: pytest.fail("compose forbidden"))
    assert locked_action() == 2
    assert json.loads(capsys.readouterr().out)["execution"] == "NOT_RUN"
    assert not any((folder / name).exists() for name in (
        "preparation-started.json", evidence.STARTED, "STOP.json"))
    assert not (path / "pid").exists() and (path / "pid.tmp").exists()


def test_shutdown_exception_quarantines_lock(locked_action, monkeypatch):
    path = Path(os.environ["METRILARK_CI_LOCK"])
    def fail(rows):
        assert (path / "pid").read_text() == f"{os.getpid()}\n"
        raise RuntimeError("shutdown exception")
    monkeypatch.setattr(evidence, "stop", fail)
    # Cleanup failures now produce a structured non-PASS result in both phases.
    assert locked_action() == 2
    assert path.is_dir()
    assert evidence.lock_owner(path).startswith("quarantine-3bis-")


@pytest.mark.parametrize("race", ["none", "reaper", "owner_changed", "publication"])
def test_stale_lock_reclaims_only_esrch_and_serializes_cleanup(monkeypatch, race):
    path = Path(os.environ["METRILARK_CI_LOCK"])
    path.mkdir()
    (path / "pid").write_text("12345\n")
    if race == "reaper":
        (path / "reap").mkdir()
    if race == "publication":
        (path / "pid.tmp").write_text("67890\n")
    def kill(pid, signal):
        assert (pid, signal) == (12345, 0)
        if race == "owner_changed":
            (path / "pid").write_text(f"{os.getpid()}\n")
        raise ProcessLookupError(errno.ESRCH, "No such process")
    monkeypatch.setattr(os, "kill", kill)
    if race == "none":
        lock = evidence.acquire_ci_lock()
        assert (path / "pid").read_text() == f"{os.getpid()}\n"
        assert sorted(p.name for p in path.iterdir()) == ["pid"]
        lock.release()
        assert not path.exists()
    else:
        with pytest.raises((OSError, ValueError)):
            evidence.acquire_ci_lock()
        assert path.is_dir()
        if race == "owner_changed":
            assert (path / "pid").read_text() == f"{os.getpid()}\n"
        if race == "publication":
            assert (path / "pid.tmp").read_text() == "67890\n"


@pytest.mark.parametrize("replacement", ["pid", "directory", "fork"])
def test_release_preserves_foreign_lock(monkeypatch, replacement):
    lock = evidence.acquire_ci_lock()
    path = lock.path
    if replacement == "pid":
        (path / "pid").write_text("12345\n")
    elif replacement == "directory":
        path.rename(path.with_name("previous-lock"))
        path.mkdir()
        (path / "pid").write_text(f"{os.getpid()}\n")
    else:
        monkeypatch.setattr(os, "getpid", lambda: lock.pid + 1)
    saved = (path / "pid").read_bytes()
    lock.release()
    assert path.is_dir() and (path / "pid").read_bytes() == saved


@pytest.mark.parametrize("schema", ["metrics", "journal_c210", "journal_c210_witness"])
def test_live_checks_use_only_original_fixture_scope(monkeypatch, schema):
    import c_config
    import c_freeze_v4
    import c_runtime
    import runtime
    for name in ("show_writers", "binary_sessions", "seed_metadata"):
        monkeypatch.setattr(c_freeze_v4, name, lambda: {"status": "PASS"})
    monkeypatch.setattr(checks, "guard", lambda: [])
    monkeypatch.setattr(runtime, "wait_sync", lambda: {})
    monkeypatch.setattr(c_config, "inspect", lambda node: [[key, value, None] for key, value in c_config.LOG_SETTINGS.items()])
    class Pg:
        def __init__(self, *args, **kwargs): pass
        def __enter__(self): return self
        def __exit__(self, *args): pass
        def bound(self, statement, parameters):
            if "pg_class" in statement:
                scoped = "n.nspname='journal_c210'" in statement
                return [[schema, "physical_sizes", "r"]] if not scoped or schema != "metrics" else []
            if "pg_namespace" in statement: return [["journal", "owner"], ["journal_c210", "owner"]]
            if "pg_roles" in statement: return [[str(i), "false"] for i in range(5)]
            if "to_regprocedure" in statement: return [["journal.lock_keys(bigint[])"]]
            pytest.fail(statement)
    monkeypatch.setattr(c_freeze_v4, "NamedPg", Pg)
    monkeypatch.setattr(c_runtime, "NamedPg", Pg)
    if schema == "metrics":
        assert checks.live_checks(full=False)["status"] == "PASS"
    else:
        with pytest.raises(ValueError, match="fixtures"):
            checks.live_checks(full=False)


@pytest.mark.parametrize("boundary", ["pid_tmp", "pid", "return"])
@pytest.mark.parametrize("signum", [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
def test_signal_during_lock_acquisition_releases_registered_owner(
        locked_action, isolated, monkeypatch, boundary, signum):
    folder, _ = isolated
    path = Path(os.environ["METRILARK_CI_LOCK"])
    original_write, original_replace = Path.write_text, os.replace
    original_acquire = evidence.acquire_ci_lock
    original_mask = signal.pthread_sigmask(signal.SIG_BLOCK, set())
    fired = []
    def interrupt():
        fired.append(True)
        os.kill(os.getpid(), signum)
    def write(target, *args, **kwargs):
        result = original_write(target, *args, **kwargs)
        if target == path / "pid.tmp" and boundary == "pid_tmp":
            interrupt()
        return result
    def replace(source, target, **kwargs):
        original_replace(source, target, **kwargs)
        if target == path / "pid" and boundary == "pid":
            interrupt()
    def acquire():
        lock = original_acquire()
        if boundary == "return":
            interrupt()
        return lock
    monkeypatch.setattr(Path, "write_text", write)
    monkeypatch.setattr(os, "replace", replace)
    monkeypatch.setattr(evidence, "acquire_ci_lock", acquire)
    monkeypatch.setattr(evidence, "call", lambda *a, **k: pytest.fail("start after acquisition signal"))
    assert locked_action() == 2
    assert fired == [True] and not path.exists()
    assert signal.pthread_sigmask(signal.SIG_BLOCK, set()) == original_mask
    event, = folder.glob("interrupted-*.json")
    interruption = json.loads(event.read_text())
    assert interruption["signal"] == signal.Signals(signum).name
    assert interruption["attempt_spent"] is False
    assert not any((folder / name).exists() for name in (
        "preparation-started.json", evidence.STARTED, "STOP.json", evidence.COMPLETE, evidence.RESULT_COMPLETE))


@pytest.mark.parametrize("managed", [False, True])
@pytest.mark.parametrize("signum", [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
def test_signal_after_reap_creation_never_leaks_reap(
        locked_action, isolated, monkeypatch, managed, signum):
    path = Path(os.environ["METRILARK_CI_LOCK"])
    path.mkdir()
    (path / "pid").write_text("12345\n")
    original_mkdir, original_kill = Path.mkdir, os.kill
    original_owner = evidence.lock_owner
    fired = []
    def mkdir(target, *args, **kwargs):
        result = original_mkdir(target, *args, **kwargs)
        if managed and target == path / "reap":
            fired.append(True)
            original_kill(os.getpid(), signum)
        return result
    def owner(target):
        if not managed and (target / "reap").exists() and not fired:
            fired.append(True)
            original_kill(os.getpid(), signum)
        return original_owner(target)
    def kill(pid, number):
        if (pid, number) == (12345, 0):
            raise ProcessLookupError(errno.ESRCH, "dead test owner")
        return original_kill(pid, number)
    monkeypatch.setattr(Path, "mkdir", mkdir)
    monkeypatch.setattr(os, "kill", kill)
    monkeypatch.setattr(evidence, "lock_owner", owner)
    if managed:
        monkeypatch.setattr(evidence, "call", lambda *a, **k: pytest.fail("start after reap signal"))
        assert locked_action() == 2
        assert not path.exists()
    else:
        with evidence.LauncherSignals().installed():
            with pytest.raises(evidence.LauncherInterrupted):
                evidence.acquire_ci_lock()
        assert evidence.lock_owner(path) == "12345"
    assert fired == [True] and not (path / "reap").exists()


@pytest.mark.parametrize("signum", [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
def test_signal_after_start_cleans_up_under_lock(locked_action, isolated, monkeypatch, signum):
    folder, _ = isolated
    path = Path(os.environ["METRILARK_CI_LOCK"])
    originals = {sig: signal.getsignal(sig) for sig in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
    stopped = []
    def start(*args, **kwargs):
        os.kill(os.getpid(), signum)
        pytest.fail("signal must interrupt execution")
    def stop(rows):
        assert evidence.lock_owner(path) == str(os.getpid())
        for sig in originals:
            os.kill(os.getpid(), sig)
        stopped.append(True)
        return {"status": "PASS", "errors": [], "stopped": True}
    monkeypatch.setattr(evidence, "call", start)
    monkeypatch.setattr(evidence, "stop", stop)
    assert locked_action() == 2
    assert stopped == [True] and not path.exists()
    assert {sig: signal.getsignal(sig) for sig in originals} == originals
    interruption, = folder.glob("interrupted-*.json")
    event = json.loads(interruption.read_text())
    assert event["signal"] == signal.Signals(signum).name and event["attempt_spent"] is evidence.physical_started()
    assert (folder / "STOP.json").exists() is evidence.physical_started()
    assert not (folder / evidence.RESULT_COMPLETE).exists()


def test_unconfirmed_stop_quarantines_and_ci_refuses_reclaim(locked_action, isolated, monkeypatch, capsys):
    path = Path(os.environ["METRILARK_CI_LOCK"])
    monkeypatch.setattr(evidence, "stop", lambda rows: {
        "status": "INCOMPLETE", "errors": ["still running"], "stopped": False})
    assert locked_action() == 2
    owner = evidence.lock_owner(path)
    assert path.is_dir() and owner.startswith("quarantine-3bis-") and not owner.isdecimal()
    assert str(path) in capsys.readouterr().err
    saved = (path / "pid").read_bytes()
    monkeypatch.setattr(os, "kill", lambda *a: pytest.fail("quarantine must never be probed/reclaimed"))
    with pytest.raises(ValueError, match="PID missing/invalid"):
        evidence.acquire_ci_lock()
    assert (path / "pid").read_bytes() == saved and not (path / "reap").exists()
    # Simulate only lib.sh's acquire_lock function, with the same invalid-PID branch.
    # No CI entry point, Docker, or preparation is executed.
    import subprocess
    lib = (Path(__file__).resolve().parents[3] / "scripts/ci/lib.sh").read_text()
    function = lib[lib.index("acquire_lock() {"):lib.index("\nrelease_lock()")]
    script = function + '\nlock_busy() { printf "%s" "$2"; exit 23; }\n' + (
        'reclaim_lock() { exit 99; }\nkill() { exit 98; }\nCI_LOCK="$1"\nacquire_lock\n')
    with monkeypatch.context() as shell:
        shell.setattr(subprocess, "Popen", REAL_SUBPROCESS_POPEN)
        result = REAL_SUBPROCESS_RUN(["bash", "-c", script, "lock-test", str(path)],
                                     capture_output=True, text=True, timeout=5)
    assert result.returncode == 23 and "owner PID is missing or invalid" in result.stdout
    assert (path / "pid").read_bytes() == saved and not (path / "reap").exists()


def test_first_signal_during_normal_cleanup_is_recorded(locked_action, isolated, monkeypatch):
    folder, _ = isolated
    path = Path(os.environ["METRILARK_CI_LOCK"])
    finished = []
    def stop(rows):
        os.kill(os.getpid(), signal.SIGTERM)
        os.kill(os.getpid(), signal.SIGTERM)
        assert evidence.lock_owner(path) == str(os.getpid())
        finished.append(True)
        return {"status": "PASS", "errors": [], "stopped": True}
    monkeypatch.setattr(evidence, "stop", stop)
    assert locked_action() == 2
    assert finished == [True] and not path.exists()
    event, = folder.glob("interrupted-*.json")
    assert json.loads(event.read_text())["attempt_spent"] is evidence.physical_started()
    assert (folder / "STOP.json").exists() is evidence.physical_started()
    if (folder / evidence.RESULT).exists():
        assert evidence.read_result()["status"] != "PASS"


@pytest.mark.parametrize("failure", ["none", "compose", "running_container", "sidecar", "inspect", "sidecar_listing"])
def test_shutdown_confirmation_checks_containers_and_sidecars(isolated, monkeypatch, failure):
    _, before = isolated
    events = []
    def call(args, **kwargs):
        events.append(args)
        if args[:3] == ["docker", "ps", "-a"]:
            return json.dumps({"Names": evidence.sidecar_names()[0], "ID": "sidecar"})
        if args[1] == "inspect":
            if args[-1] == "sidecar":
                return json.dumps([{"Id": "sidecar", "Config": {"Labels": {"metrilark.attempt3bis": checks.PROJECT}}}])
            if failure == "inspect":
                raise OSError("inspect unavailable")
            return json.dumps(before)
        if args[:2] == ["docker", "compose"] and failure == "compose":
            raise OSError("compose failed")
        if args[:3] == ["docker", "ps", "--no-trunc"]:
            if failure == "sidecar_listing":
                raise OSError("listing unavailable")
            return json.dumps({"Names": evidence.sidecar_names()[0]}) if failure == "sidecar" else ""
        return ""
    monkeypatch.setattr(evidence, "call", call)
    monkeypatch.setattr(evidence, "preserved", lambda *a: failure != "running_container")
    result = ORIGINAL_STOP(before)
    assert result["stopped"] is (failure in ("none", "compose"))
    assert result["status"] == ("PASS" if failure == "none" else "INCOMPLETE")
    assert [args[-1] for args in events if args[1] == "stop"] == (
        ["sidecar", *checks.SERVICES] if failure == "compose" else ["sidecar"])


def test_verified_fallback_stop_releases_lock_but_keeps_nonpass(locked_action, monkeypatch):
    path = Path(os.environ["METRILARK_CI_LOCK"])
    monkeypatch.setattr(evidence, "stop", lambda rows: {
        "status": "INCOMPLETE", "errors": ["compose failed; fallback verified"], "stopped": True})
    assert locked_action() == 2
    assert not path.exists()


@pytest.mark.parametrize("failure", ["write", "replace", "fsync"])
def test_quarantine_io_failure_still_prevents_reclaim(monkeypatch, failure):
    lock = evidence.acquire_ci_lock()
    original_open, original_replace, original_fsync = os.open, os.replace, os.fsync
    def open_path(path, *args, **kwargs):
        if path == "quarantine.tmp" and failure == "write":
            raise OSError("quarantine write failed")
        return original_open(path, *args, **kwargs)
    def replace(source, target, **kwargs):
        if failure == "replace":
            raise OSError("quarantine replace failed")
        return original_replace(source, target, **kwargs)
    def fsync(descriptor):
        if failure == "fsync":
            raise OSError("quarantine fsync failed")
        return original_fsync(descriptor)
    monkeypatch.setattr(os, "open", open_path)
    monkeypatch.setattr(os, "replace", replace)
    monkeypatch.setattr(os, "fsync", fsync)
    with pytest.raises(OSError, match="quarantine"):
        lock.quarantine()
    assert lock.path.is_dir() and not evidence.lock_owner(lock.path).isdecimal()
    monkeypatch.setattr(os, "kill", lambda *a: pytest.fail("invalid owner must never be probed"))
    with pytest.raises(ValueError, match="PID missing/invalid"):
        evidence.acquire_ci_lock()


@pytest.mark.parametrize("boundary", ["release", "quarantine"])
def test_signal_during_lock_disposition_never_leaves_pass(locked_action, isolated, monkeypatch, boundary):
    folder, _ = isolated
    original = getattr(evidence.CILock, boundary)
    completed = []
    def disposition(lock):
        os.kill(os.getpid(), signal.SIGTERM)
        os.kill(os.getpid(), signal.SIGTERM)
        original(lock)
        completed.append(True)
    monkeypatch.setattr(evidence.CILock, boundary, disposition)
    if boundary == "quarantine":
        monkeypatch.setattr(evidence, "stop", lambda rows: {
            "status": "INCOMPLETE", "errors": ["still running"], "stopped": False})
    assert locked_action() == 2
    assert completed == [True]
    event, = folder.glob("interrupted-*.json")
    assert json.loads(event.read_text())["attempt_spent"] is evidence.physical_started()
    assert (folder / "STOP.json").exists() is evidence.physical_started()
    if (folder / evidence.RESULT).exists():
        assert evidence.read_result()["status"] != "PASS"


@pytest.mark.parametrize("writers_fail", ["event", "both"])
def test_late_signal_and_evidence_io_failure_cannot_publish_completion(locked_action, isolated, monkeypatch, writers_fail):
    folder, _ = isolated
    original_release, original_write = evidence.CILock.release, evidence.durable_write
    attempted = []
    def release(lock):
        os.kill(os.getpid(), signal.SIGTERM)
        original_release(lock)
    def write(path, value):
        attempted.append(path.name)
        if path.name.startswith("interrupted-") or writers_fail == "both" and path.name == "STOP.json":
            raise OSError("interruption evidence unavailable")
        original_write(path, value)
    monkeypatch.setattr(evidence.CILock, "release", release)
    monkeypatch.setattr(evidence, "durable_write", write)
    assert locked_action() == 2
    assert ("STOP.json" in attempted) is evidence.physical_started()
    assert not (folder / evidence.RESULT_COMPLETE).exists()
    assert not (folder / evidence.COMPLETE).exists()
    if (folder / evidence.RESULT).exists():
        assert evidence.read_result()["status"] != "PASS"


@pytest.mark.parametrize("fallback", [False, True])
def test_quarantine_publication_preserves_replacement_directory(monkeypatch, fallback):
    lock = evidence.acquire_ci_lock()
    original_open, original_replace = os.open, os.replace
    previous = lock.path.with_name("original-lock")
    def open_path(path, *args, **kwargs):
        if path == "quarantine.tmp":
            lock.path.rename(previous)
            lock.path.mkdir()
            (lock.path / "pid").write_text("987654321\n")
        return original_open(path, *args, **kwargs)
    def replace(source, target, **kwargs):
        if fallback:
            raise OSError("publication failed")
        return original_replace(source, target, **kwargs)
    monkeypatch.setattr(os, "open", open_path)
    monkeypatch.setattr(os, "replace", replace)
    if fallback:
        with pytest.raises(OSError, match="publication failed"):
            lock.quarantine()
    else:
        lock.quarantine()
    assert (lock.path / "pid").read_text() == "987654321\n"
    assert sorted(p.name for p in lock.path.iterdir()) == ["pid"]
    assert not evidence.lock_owner(previous).isdecimal()


def test_stop_marker_overrides_a_previously_published_pass(isolated):
    folder, _ = isolated
    evidence.durable_write(folder / evidence.STARTED, {"test_physical_started": True})
    assert evidence.finalize_result({"status": "PASS", "failures": [], "incomplete": []}, "a" * 64) == 0
    evidence.record_stop("physical", ["interruption event unavailable"])
    assert evidence.read_result()["status"] == "INCOMPLETE"


def test_terminal_completion_publication_failure_is_nonpass(locked_action, isolated, monkeypatch, capsys):
    folder, _ = isolated
    monkeypatch.setattr(os, "link", lambda *a: (_ for _ in ()).throw(OSError("completion link failed")))
    assert locked_action() == 2
    reported = json.loads(capsys.readouterr().out)
    assert reported["status"] in ("INCOMPLETE", "PREPARED_BLOCKED") and reported["final_stop"] is evidence.physical_started()
    assert (folder / "STOP.json").exists() is evidence.physical_started()
    assert not (folder / evidence.RESULT_COMPLETE).exists() and not (folder / evidence.COMPLETE).exists()
    if (folder / evidence.RESULT).exists():
        assert evidence.read_result()["status"] != "PASS"


def test_signal_at_handler_restoration_boundary_is_controlled(locked_action, isolated, monkeypatch):
    folder, _ = isolated
    original_release = evidence.CILock.release
    disposed = []
    fired = []
    def release(lock):
        original_release(lock)
        disposed.append(True)
    def trace(frame, event, arg):
        if (disposed and not fired and event == "call"
                and frame.f_code is evidence.LauncherSignals.installed.__wrapped__.__code__):
            fired.append(True)
            os.kill(os.getpid(), signal.SIGTERM)
        return trace
    monkeypatch.setattr(evidence.CILock, "release", release)
    previous_trace = sys.gettrace()
    try:
        sys.settrace(trace)
        assert locked_action() == 2
    finally:
        sys.settrace(previous_trace)
    assert fired == [True]
    assert (folder / "STOP.json").exists() is evidence.physical_started()
    event, = folder.glob("interrupted-*.json")
    assert json.loads(event.read_text())["signal"] == "SIGTERM"
    assert not (folder / evidence.RESULT_COMPLETE).exists() and not (folder / evidence.COMPLETE).exists()


@pytest.mark.parametrize("boundary", ["shutdown", "finish", "local_finally"])
def test_first_signal_on_cleanup_entry_still_stops_before_release(locked_action, isolated, monkeypatch, boundary):
    folder, _ = isolated
    path = Path(os.environ["METRILARK_CI_LOCK"])
    original_stop = evidence.stop
    stopped = []
    fired = []
    def stop(rows):
        assert evidence.lock_owner(path) == str(os.getpid())
        stopped.append(True)
        return original_stop(rows)
    import inspect
    finally_lines = set()
    for function in (evidence._prepare_locked, evidence._execute_locked):
        lines, first_line = inspect.getsourcelines(function)
        finally_lines.update(first_line + index for index, line in enumerate(lines)
                             if "shutdown = run.shutdown(before)" in line)
    def trace(frame, event, arg):
        at_entry = event == "call" and frame.f_code.co_name == boundary
        at_finally = (boundary == "local_finally" and event == "line"
                      and frame.f_code in (evidence._prepare_locked.__code__, evidence._execute_locked.__code__)
                      and frame.f_lineno in finally_lines)
        if not fired and (at_entry or at_finally):
            fired.append(True)
            os.kill(os.getpid(), signal.SIGTERM)
        return trace
    monkeypatch.setattr(evidence, "stop", stop)
    previous_trace = sys.gettrace()
    try:
        sys.settrace(trace)
        assert locked_action() == 2
    finally:
        sys.settrace(previous_trace)
    assert fired == [True] and stopped == [True] and not path.exists()
    assert (folder / "STOP.json").exists() is evidence.physical_started()
    assert not (folder / evidence.RESULT_COMPLETE).exists() and not (folder / evidence.COMPLETE).exists()


def test_signal_entering_terminal_cleanup_after_shutdown_exception_quarantines(locked_action, isolated, monkeypatch):
    folder, _ = isolated
    path = Path(os.environ["METRILARK_CI_LOCK"])
    attempted = []
    fired = []
    def stop(rows):
        attempted.append(True)
        raise RuntimeError("shutdown failure")
    def trace(frame, event, arg):
        if not fired and event == "call" and frame.f_code.co_name == "finish":
            fired.append(True)
            os.kill(os.getpid(), signal.SIGTERM)
        return trace
    monkeypatch.setattr(evidence, "stop", stop)
    previous_trace = sys.gettrace()
    try:
        sys.settrace(trace)
        assert locked_action() == 2
    finally:
        sys.settrace(previous_trace)
    assert attempted == [True] and fired == [True]
    assert evidence.lock_owner(path).startswith("quarantine-3bis-")
    assert (folder / "STOP.json").exists() is evidence.physical_started()
    assert not (folder / evidence.RESULT_COMPLETE).exists() and not (folder / evidence.COMPLETE).exists()


@pytest.fixture
def resolved_compose_config():
    # Verbatim read-only capture on 2026-11-14:
    # docker compose -p metrilark-spike-journal-210 -f spikes/journal-capacity/compose.yml config --format json
    # Embedded here to keep this change within the explicitly allowed test file.
    return json.loads(r'''{
  "name": "metrilark-spike-journal-210",
  "networks": {
    "default": {
      "name": "metrilark-spike-journal-210_default",
      "ipam": {},
      "external": false
    }
  },
  "services": {
    "control": {
      "command": [
        "postgres",
        "-c",
        "shared_buffers=32MB",
        "-c",
        "max_connections=20",
        "-c",
        "log_parameter_max_length=0",
        "-c",
        "log_parameter_max_length_on_error=0",
        "-c",
        "log_error_verbosity=terse",
        "-c",
        "log_statement=none",
        "-c",
        "log_min_duration_statement=-1"
      ],
      "entrypoint": null,
      "environment": {
        "POSTGRES_DB": "control",
        "POSTGRES_HOST_AUTH_METHOD": "trust"
      },
      "image": "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5",
      "labels": {
        "metrilark.spike.owner": "journal-210"
      },
      "mem_limit": "268435456",
      "networks": {
        "default": null
      },
      "ports": [
        {
          "mode": "ingress",
          "host_ip": "127.0.0.1",
          "target": 5432,
          "published": "27434",
          "protocol": "tcp"
        }
      ],
      "volumes": [
        {
          "type": "volume",
          "source": "control",
          "target": "/var/lib/postgresql",
          "volume": {}
        }
      ]
    },
    "primary": {
      "command": [
        "postgres",
        "-c",
        "listen_addresses=*",
        "-c",
        "max_connections=60",
        "-c",
        "max_locks_per_transaction=1024",
        "-c",
        "shared_buffers=1GB",
        "-c",
        "work_mem=4MB",
        "-c",
        "maintenance_work_mem=256MB",
        "-c",
        "wal_level=replica",
        "-c",
        "wal_compression=lz4",
        "-c",
        "max_wal_size=2GB",
        "-c",
        "checkpoint_timeout=15min",
        "-c",
        "max_slot_wal_keep_size=4GB",
        "-c",
        "max_prepared_transactions=0",
        "-c",
        "hot_standby_feedback=off",
        "-c",
        "synchronous_commit=local",
        "-c",
        "fsync=on",
        "-c",
        "log_statement=none",
        "-c",
        "log_error_verbosity=terse",
        "-c",
        "log_min_duration_statement=-1",
        "-c",
        "log_parameter_max_length=0",
        "-c",
        "log_parameter_max_length_on_error=0"
      ],
      "entrypoint": null,
      "environment": {
        "POSTGRES_DB": "journal",
        "POSTGRES_HOST_AUTH_METHOD": "trust"
      },
      "image": "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5",
      "labels": {
        "metrilark.spike.owner": "journal-210"
      },
      "mem_limit": "3221225472",
      "networks": {
        "default": null
      },
      "ports": [
        {
          "mode": "ingress",
          "host_ip": "127.0.0.1",
          "target": 5432,
          "published": "27432",
          "protocol": "tcp"
        }
      ],
      "volumes": [
        {
          "type": "volume",
          "source": "primary",
          "target": "/var/lib/postgresql",
          "volume": {}
        },
        {
          "type": "bind",
          "source": "<repo>/spikes/journal-capacity/sql/bootstrap.sql",
          "target": "/docker-entrypoint-initdb.d/bootstrap.sql",
          "read_only": true,
          "bind": {
            "create_host_path": true
          }
        },
        {
          "type": "bind",
          "source": "<repo>/spikes/journal-capacity/sql/replication.sh",
          "target": "/journal-fixtures/replication.sh",
          "read_only": true,
          "bind": {
            "create_host_path": true
          }
        },
        {
          "type": "bind",
          "source": "<repo>/spikes/journal-capacity/sql/lock_keys.sql",
          "target": "/journal-fixtures/lock_keys.sql",
          "read_only": true,
          "bind": {
            "create_host_path": true
          }
        }
      ]
    },
    "standby": {
      "command": [
        "install -d -m 700 -o postgres -g postgres /var/lib/postgresql/18/docker\nif [ ! -f /var/lib/postgresql/18/docker/PG_VERSION ]; then\n  gosu postgres pg_basebackup -h primary -U replicator -D /var/lib/postgresql/18/docker -R -X stream --checkpoint=fast\n  echo \"primary_conninfo = 'host=primary user=replicator application_name=journal_standby'\" \u003e\u003e /var/lib/postgresql/18/docker/postgresql.auto.conf\nfi\nexec gosu postgres postgres -D /var/lib/postgresql/18/docker -c max_connections=60 -c max_locks_per_transaction=1024 -c shared_buffers=256MB -c synchronous_standby_names= -c hot_standby_feedback=off -c log_parameter_max_length=0 -c log_parameter_max_length_on_error=0 -c log_error_verbosity=terse -c log_statement=none -c log_min_duration_statement=-1\n"
      ],
      "entrypoint": [
        "/bin/bash",
        "-ec"
      ],
      "image": "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5",
      "labels": {
        "metrilark.spike.owner": "journal-210"
      },
      "mem_limit": "1073741824",
      "networks": {
        "default": null
      },
      "ports": [
        {
          "mode": "ingress",
          "host_ip": "127.0.0.1",
          "target": 5432,
          "published": "27433",
          "protocol": "tcp"
        }
      ],
      "volumes": [
        {
          "type": "volume",
          "source": "standby",
          "target": "/var/lib/postgresql",
          "volume": {}
        }
      ]
    }
  },
  "volumes": {
    "control": {
      "name": "metrilark-spike-journal-210_control",
      "external": false
    },
    "primary": {
      "name": "metrilark-spike-journal-210_primary",
      "external": false
    },
    "standby": {
      "name": "metrilark-spike-journal-210_standby",
      "external": false
    }
  },
  "x-pg": {
    "image": "postgres:18.6-bookworm@sha256:f1ea2a1a4fb7b68d4836be1fdcb8a6466a89b072158bf9d97663600538c294c5",
    "labels": {
      "metrilark.spike.owner": "journal-210"
    }
  }
}''')


@pytest.mark.parametrize("entrypoint_form", ["null", "missing", "empty", "foreign"])
def test_runtime_snapshot_real_compose_entrypoint(monkeypatch, resolved_compose_config, entrypoint_form):
    import diagnose_c
    services = resolved_compose_config["services"]
    assert services["primary"]["entrypoint"] is None
    assert services["control"]["entrypoint"] is None
    assert services["standby"]["entrypoint"] == ["/bin/bash", "-ec"]
    if entrypoint_form == "missing":
        for service in ("primary", "control"):
            services[service].pop("entrypoint")
    if entrypoint_form == "empty":
        services["primary"]["entrypoint"] = []
    rows = [{"Id": service, "State": {"Running": False}, "Config": {
        "Cmd": services[service]["command"],
        "Entrypoint": services[service].get("entrypoint") if service == "standby" else
                      [] if entrypoint_form == "empty" and service == "primary" else ["docker-entrypoint.sh"],
        "Env": ["PGDATA=" + checks.PGDATA, *[f"{k}={v}" for k, v in services[service].get("environment", {}).items()]],
        "Labels": {"com.docker.compose.service": service,
                   "com.docker.compose.project.working_dir": str(checks.ROOT),
                   "com.docker.compose.project.config_files": str(checks.ROOT / "compose.yml")}},
        "HostConfig": {"PortBindings": {"5432/tcp": [{"HostIp": "127.0.0.1", "HostPort": str(27432 + i)}]}}}
        for i, service in enumerate(checks.SERVICES)]
    if entrypoint_form == "foreign":
        rows[0]["Config"]["Entrypoint"] = ["foreign.sh"]
    def call(args):
        if args[-1] == "-aq": return "primary standby control"
        if args[1] == "inspect": return json.dumps(rows)
        if "config" in args: return json.dumps(resolved_compose_config)
        if args[1:3] == ["image", "inspect"]:
            return json.dumps([{"Config": {"Entrypoint": ["docker-entrypoint.sh"], "Env": ["PGDATA=" + checks.PGDATA]}}])
        pytest.fail(str(args))
    monkeypatch.setattr(checks, "guard", lambda: [])
    monkeypatch.setattr(checks, "call", call)
    monkeypatch.setattr(checks, "pg_version", lambda *args: None)
    monkeypatch.setattr(diagnose_c, "validate_saved_runtime", lambda rows: None)
    if entrypoint_form == "foreign":
        with pytest.raises(ValueError, match="entrypoint"):
            checks.runtime_snapshot(stopped=True)
    else:
        assert checks.runtime_snapshot(stopped=True) == rows


@pytest.mark.parametrize("failure", ["disk", "sidecars", "snapshot", "identity", "guard", "verify", "marker_write"])
def test_execute_readiness_failure_does_not_reserve_physical(isolated, monkeypatch, failure, capsys):
    folder, before = isolated
    def fail(*args, **kwargs): raise ValueError("injected " + failure)
    monkeypatch.setattr(evidence, "verify", fail if failure == "verify" else
                        lambda *args: {"containers": {} if failure == "identity" else evidence.identities(before)})
    import runtime
    if failure == "disk": monkeypatch.setattr(runtime, "disk_guard", fail)
    if failure == "sidecars": monkeypatch.setattr(evidence, "require_no_sidecars", fail)
    if failure == "snapshot": monkeypatch.setattr(evidence, "runtime_snapshot", fail)
    if failure == "guard": monkeypatch.setattr(evidence, "guard", fail)
    if failure == "marker_write":
        original_write = evidence.durable_write
        def write(path, value):
            if path.name == evidence.STARTED: fail()
            original_write(path, value)
        monkeypatch.setattr(evidence, "durable_write", write)
        # STARTED follows compose start/readiness; failed publication must stop.
        started, stopped = [], []
        monkeypatch.setattr(evidence, "call", lambda *a, **k: started.append(True))
        monkeypatch.setattr(evidence, "stop", lambda rows: stopped.append(True) or {
            "status": "PASS", "errors": [], "stopped": True})
    else:
        monkeypatch.setattr(evidence, "call", lambda *a, **k: pytest.fail("start before prerequisites"))
        monkeypatch.setattr(evidence, "stop", lambda *a, **k: pytest.fail("stopped snapshot needs no stop"))
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    assert report["status"] == "BLOCKED" and report["execution"] == "NOT_RUN"
    assert not any((folder / name).exists() for name in (evidence.STARTED, evidence.RESULT, "STOP.json"))
    assert not Path(os.environ["METRILARK_CI_LOCK"]).exists()
    if failure == "marker_write":
        assert started == stopped == [True]
        assert len(list(folder.glob("physical-prestart-stop-*.json"))) == 1


@pytest.mark.parametrize("prior", [evidence.STARTED, evidence.RESULT, evidence.RESULT_COMPLETE, "STOP.json"])
def test_prepare_cannot_archive_or_retry_a_physical_attempt(isolated, monkeypatch, prior):
    folder, _ = isolated
    marker = folder / prior
    marker.write_text("physical evidence")
    monkeypatch.setattr(evidence, "static_checks", lambda: pytest.fail("must refuse before inspection"))
    assert evidence.prepare() == 2
    assert marker.read_text() == "physical evidence"
    assert not list(folder.glob("preparation-*-archive"))


def test_no_physical_finalization_or_stop_without_start_marker(isolated):
    folder, _ = isolated
    with pytest.raises(ValueError, match="requires physical-started"):
        evidence.record_stop("preparation", ["not spent"])
    assert evidence.finalize_result({"status": "FAIL", "failures": ["not run"], "incomplete": []}, "a" * 64) == 2
    assert not (folder / "STOP.json").exists() and not (folder / evidence.RESULT).exists()


@pytest.mark.parametrize("failure", ["sources", "reservation", "archive", "shutdown_exception"])
def test_preparation_early_and_cleanup_exceptions_are_retryable_blocked(isolated, monkeypatch, failure, capsys):
    folder, _ = isolated
    def fail(*a, **k): raise OSError("injected " + failure)
    monkeypatch.setattr(evidence, "live_checks", lambda **kwargs: {"status": "PASS"})
    monkeypatch.setattr(c_preflight, "run", lambda *a, **k: {"status": "PASS", "blockers": []})
    if failure == "sources": monkeypatch.setattr(evidence, "source_hashes", fail)
    if failure == "archive": monkeypatch.setattr(evidence, "archive_preparation", fail)
    if failure == "shutdown_exception": monkeypatch.setattr(evidence, "stop", fail)
    if failure == "reservation":
        original_write = evidence.durable_write
        def write(path, value):
            if path.name == "preparation-started.json": raise OSError("injected reservation")
            original_write(path, value)
        monkeypatch.setattr(evidence, "durable_write", write)
    assert evidence.prepare() == 2
    report = json.loads(capsys.readouterr().out)
    assert report["status"] == "PREPARED_BLOCKED" and report["final_stop"] is False
    assert not (folder / "STOP.json").exists() and not (folder / evidence.STARTED).exists()
    blocked, = folder.glob("preparation-blocked-*.json")
    assert any(failure in reason for reason in json.loads(blocked.read_text())["blockers"])
    if failure == "shutdown_exception":
        assert evidence.lock_owner(Path(os.environ["METRILARK_CI_LOCK"])).startswith("quarantine-3bis-")


@pytest.fixture
def readiness(monkeypatch):
    import c_runtime
    now = [0.0]
    events = []
    attempts = {node: 0 for node in checks.SERVICES}
    errors = []
    recovery = []
    failures = {node: 0 for node in checks.SERVICES}
    codes = {node: 1 for node in checks.SERVICES}
    def call(args, **kwargs):
        assert args[3] == "psql"
        assert args[2] == checks.PROJECT + "-control-1"
        assert args[3:] == ["psql", "-X", "-At", "-v", "ON_ERROR_STOP=1",
                            "-U", "postgres", "-d", "control", "-c", "SELECT 1"]
        events.append("control-select")
        return "1\n"
    def run(args, **kwargs):
        import subprocess
        node = next(node for node in checks.SERVICES if args[2] == checks.PROJECT + "-" + node + "-1")
        assert args[3:] == ["pg_isready", "-U", "postgres", "-d", "control" if node == "control" else "journal"]
        assert kwargs == {"check": False, "capture_output": True, "text": True, "timeout": 60 - now[0]}
        attempts[node] += 1
        events.append(node)
        code = codes[node] if attempts[node] <= failures[node] else 0
        status = {0: "accepting connections", 1: "rejecting connections", 2: "no response"}[code]
        return subprocess.CompletedProcess(args, code, f"/var/run/postgresql:5432 - {status}\n", "")
    class Pg:
        def __init__(self, **kwargs): self.replica = kwargs.get("port") == 27433
        def __enter__(self):
            if not self.replica and errors:
                error = errors.pop(0)
                if error is not None: raise error
            return self
        def __exit__(self, *args): pass
        def scalar(self, sql):
            events.append("recovery" if self.replica else "select")
            if self.replica:
                assert sql == "SELECT pg_last_wal_replay_lsn()::text WHERE pg_is_in_recovery()"
                return recovery.pop(0) if recovery else "0/123"
            return "1"
    monkeypatch.setattr(checks, "call", call)
    monkeypatch.setattr(checks.subprocess, "run", run)
    monkeypatch.setattr(checks, "guard", lambda **kwargs: events.append("guard"))
    monkeypatch.setattr(checks.time, "monotonic", lambda: now[0])
    monkeypatch.setattr(checks.time, "sleep", lambda seconds: now.__setitem__(0, now[0] + seconds))
    monkeypatch.setattr(c_runtime, "NamedPg", Pg)
    return SimpleNamespace(now=now, events=events, attempts=attempts, errors=errors, recovery=recovery, failures=failures, codes=codes)


@pytest.mark.parametrize("payload", [{"C": "57P03", "M": "starting up"},
    [{"C": "57P03"}], {"errors": [{"C": "57P03"}]},
    "{'C': '57P03', 'M': 'starting up'}"])
def test_wait_ready_retries_startup_sqlstate_then_succeeds(readiness, payload):
    readiness.errors[:] = [RuntimeError(payload), RuntimeError(payload)]
    checks.wait_ready()
    assert readiness.now[0] == 1.0
    assert readiness.events.count("guard") == 3
    assert readiness.events[-1] == "control-select"
    assert readiness.attempts == dict.fromkeys(checks.SERVICES, 3)


@pytest.mark.parametrize("payload", [{"C": "28P01", "M": "57P03 starting up"},
    {"errors": [{"C": "XX000", "M": "starting up"}]},
    [{"C": "57P03"}, {"M": "unclassified error"}],
    [{"C": "57P03"}, {"C": "XX000"}], "starting up", "57P03"])
def test_wait_ready_other_errors_fail_immediately(readiness, payload):
    readiness.errors[:] = [RuntimeError(payload)]
    with pytest.raises(RuntimeError): checks.wait_ready()
    assert readiness.now[0] == 0


@pytest.mark.parametrize("node", checks.SERVICES)
@pytest.mark.parametrize("code", [1, 2])
def test_wait_ready_checks_every_service_until_accepting(readiness, node, code):
    readiness.failures[node] = 2
    readiness.codes[node] = code
    checks.wait_ready()
    assert readiness.attempts[node] == 3
    assert readiness.now[0] == 1.0
    assert "select" in readiness.events and "recovery" in readiness.events


@pytest.mark.parametrize("cleanup_error", [False, True])
def test_readiness_deadline_does_not_spend_attempt_and_retry_uses_same_freeze(isolated, monkeypatch, capsys, cleanup_error):
    folder, before = isolated
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    stopped = []
    def stop(rows):
        stopped.append(True)
        return {"status": "INCOMPLETE" if cleanup_error else "PASS", "errors": ["cleanup problem"] if cleanup_error else [], "stopped": True}
    monkeypatch.setattr(evidence, "stop", stop)
    monkeypatch.setattr(evidence, "wait_ready", lambda: (_ for _ in ()).throw(TimeoutError("210 standby readiness timeout")))
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    assert report["status"] == "BLOCKED" and report["execution"] == "NOT_RUN"
    assert report["attempt_spent"] is False
    if cleanup_error: assert "cleanup problem" in str(report)
    assert stopped == [True]
    assert len(list(folder.glob("physical-prestart-stop-*.json"))) == 1
    assert not any((folder / name).exists() for name in (evidence.STARTED, "STOP.json", "physical-stop.json", evidence.RESULT))
    import c_physical_attempt3
    evidence.monitor("physical", create=True)
    monkeypatch.setattr(evidence, "wait_ready", lambda: None)
    monkeypatch.setattr(evidence, "stop", lambda rows: {"status": "PASS", "errors": [], "stopped": True})
    monkeypatch.setattr(c_physical_attempt3, "execute_physical", lambda *a, **k: {"status": "PASS", "failures": [], "incomplete": []})
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 0


def test_started_marker_follows_all_readiness_and_guard(isolated, monkeypatch):
    folder, before = isolated
    import c_physical_attempt3
    events = []
    monkeypatch.setattr(evidence, "verify", lambda *args: events.append("verify") or {"containers": evidence.identities(before)})
    monkeypatch.setattr(evidence, "guard", lambda: events.append("guard") or [])
    monkeypatch.setattr(evidence, "call", lambda *a, **k: events.append("start"))
    monkeypatch.setattr(evidence, "wait_ready", lambda: events.append("ready"))
    original_write = evidence.durable_write
    def write(path, value):
        if path.name == evidence.STARTED: events.append("marker")
        original_write(path, value)
    monkeypatch.setattr(evidence, "durable_write", write)
    monkeypatch.setattr(c_physical_attempt3, "execute_physical", lambda *a, **k: events.append("physical") or {"status": "PASS", "failures": [], "incomplete": []})
    evidence.monitor("physical", create=True)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 0
    start = events.index("start")
    assert events[start - 1:start + 6] == ["guard", "start", "ready", "guard", "marker", "verify", "physical"]


def test_prestart_stop_is_archived_on_repeat_preparation(isolated):
    folder, _ = isolated
    prior = folder / "physical-prestart-stop-123.json"
    prior.write_bytes(b"preserved stop")
    evidence.archive_preparation()
    assert (folder / "preparation-1-archive" / prior.name).read_bytes() == b"preserved stop"


@pytest.mark.parametrize("node", ["primary", "standby", "control"])
def test_wait_ready_real_deadline_names_pending_node(readiness, node):
    readiness.failures[node] = 1000
    with pytest.raises(TimeoutError, match=node): checks.wait_ready()
    assert readiness.now[0] == 60.0
    assert readiness.events.count("guard") == 120
    assert "select" not in readiness.events


@pytest.mark.parametrize("error", [ConnectionRefusedError("opening"), ConnectionResetError("reset"),
                                   ConnectionAbortedError("aborted"), EOFError("restarting")])
def test_wait_ready_retries_connection_failures(readiness, error):
    readiness.errors[:] = [error]
    checks.wait_ready()
    assert readiness.now[0] == 0.5


@pytest.mark.parametrize("code", [3, 125, 126, 127])
@pytest.mark.parametrize("node", checks.SERVICES)
def test_wait_ready_invalid_pg_isready_exit_fails_immediately(readiness, monkeypatch, code, node):
    import subprocess
    original = checks.subprocess.run
    def run(args, **kwargs):
        if args[2] == checks.PROJECT + "-" + node + "-1":
            return subprocess.CompletedProcess(args, code, "", "exec failed")
        return original(args, **kwargs)
    monkeypatch.setattr(checks.subprocess, "run", run)
    with pytest.raises(RuntimeError, match=rf"{node}.*{code}.*exec failed"):
        checks.wait_ready()
    assert readiness.now[0] == 0


def test_wait_ready_stopped_container_exit_one_fails_without_retry(readiness, monkeypatch):
    import subprocess
    probes = []
    stderr = "Error response from daemon: Container primary is not running"
    def run(args, **kwargs):
        probes.append(args)
        assert len(probes) == 1, "Docker exec failure must not be retried"
        return subprocess.CompletedProcess(args, 1, "", stderr)
    monkeypatch.setattr(checks.subprocess, "run", run)
    with pytest.raises(RuntimeError, match="primary.*code 1.*Container primary is not running"):
        checks.wait_ready()
    assert len(probes) == 1
    assert readiness.now[0] == 0


@pytest.mark.parametrize("code,stdout,stderr", [
    (0, "", "exec returned no readiness result"),
    (0, "/var/run/postgresql:5432 - rejecting connections\n", "wrong exit"),
    (0, "/var/run/postgresql:5432 - no response\n", "wrong exit"),
    (1, "/var/run/postgresql:5432 - accepting connections\n", "wrong exit"),
    (1, "/var/run/postgresql:5432 - no response\n", "wrong exit"),
    (2, "/var/run/postgresql:5432 - accepting connections\n", "wrong exit"),
    (2, "/var/run/postgresql:5432 - rejecting connections\n", "wrong exit"),
    (3, "/var/run/postgresql:5432 - no response\n", "invalid utility exit"),
    (1, "", "/var/run/postgresql:5432 - rejecting connections\n"),
    (2, "", "/var/run/postgresql:5432 - no response\n"),
    (0, "", "/var/run/postgresql:5432 - accepting connections\n"),
    (1, "rejecting connections\n", "missing endpoint"),
    (2, "localhost:service - no response\n", "invalid port"),
    (0, "localhost:5432 - accepting connections extra\n", "status suffix"),
    (0, "localhost:5432 - accepting connections\n\n", "extra blank line"),
    (1, "\nlocalhost:5432 - rejecting connections\n", "leading blank line"),
    (2, "docker error\nlocalhost:5432 - no response\n", "extra leading line"),
    (0, "localhost:5432 - accepting connections\ndocker error", "extra trailing line"),
    (0, "localhost:5432 - accepting connections \n", "trailing whitespace"),
    (0, "localhost:5432 - accepting connections\r\n", "unexpected carriage return"),
])
def test_wait_ready_rejects_unverified_pg_isready_output(readiness, monkeypatch, code, stdout, stderr):
    probes = []
    def run(args, **kwargs):
        probes.append(args)
        return checks.subprocess.CompletedProcess(args, code, stdout, stderr)
    monkeypatch.setattr(checks.subprocess, "run", run)
    with pytest.raises(RuntimeError, match=rf"primary.*code {code}") as raised:
        checks.wait_ready()
    assert f"stderr={stderr!r}" in str(raised.value)
    assert len(probes) == 1
    assert readiness.now[0] == 0
    assert "select" not in readiness.events and "control-select" not in readiness.events


@pytest.mark.parametrize("host", ["localhost", "127.0.0.1", "::1", "[2001:db8::1]", "/var/run/postgresql"])
@pytest.mark.parametrize("ending", ["", "\n"])
def test_wait_ready_accepts_single_readiness_line_for_host_or_socket(readiness, monkeypatch, host, ending):
    monkeypatch.setattr(checks.subprocess, "run", lambda args, **kwargs: checks.subprocess.CompletedProcess(
        args, 0, f"{host}:5432 - accepting connections{ending}", ""))
    checks.wait_ready()
    assert readiness.now[0] == 0
    assert readiness.events[-1] == "control-select"


def test_wait_ready_failure_truncates_captured_stderr(readiness, monkeypatch):
    stderr = "captured " + "x" * 1000 + " omitted suffix"
    monkeypatch.setattr(checks.subprocess, "run", lambda args, **kwargs: checks.subprocess.CompletedProcess(
        args, 0, "", stderr))
    with pytest.raises(RuntimeError, match="primary.*code 0") as raised:
        checks.wait_ready()
    assert f"stderr={stderr[:1000]!r}" in str(raised.value)
    assert "omitted suffix" not in str(raised.value)
    assert readiness.now[0] == 0


@pytest.mark.parametrize("error", [PermissionError("denied"), OSError("other failure")])
def test_wait_ready_nonconnection_oserror_fails_immediately(readiness, error):
    readiness.errors[:] = [error]
    with pytest.raises(type(error), match=str(error)):
        checks.wait_ready()
    assert readiness.now[0] == 0


@pytest.mark.parametrize("failure", ["error", "wrong_result", "timeout"])
def test_wait_ready_control_select_is_required_and_bounded(readiness, monkeypatch, failure):
    import subprocess
    original = checks.call
    def call(args, **kwargs):
        if args[3] == "psql":
            assert kwargs["timeout"] == 60
            if failure == "error": raise RuntimeError("control query denied")
            if failure == "timeout": raise subprocess.TimeoutExpired(args, kwargs["timeout"])
            return "0\n"
        return original(args, **kwargs)
    monkeypatch.setattr(checks, "call", call)
    with pytest.raises((RuntimeError, TimeoutError), match="control"):
        checks.wait_ready()
    assert readiness.now[0] == 0


@pytest.mark.parametrize("boundary", ["ready", "marker", "post_marker"])
@pytest.mark.parametrize("cleanup", ["pass", "errors", "exception"])
def test_signal_boundary_reports_cleanup_and_spends_only_marker(isolated, monkeypatch, capsys, boundary, cleanup):
    folder, before = isolated
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    def stop(rows):
        if cleanup == "exception": raise RuntimeError("cleanup exploded")
        return {"status": "PASS" if cleanup == "pass" else "INCOMPLETE", "stopped": True,
                "errors": [] if cleanup == "pass" else ["cleanup incomplete"]}
    monkeypatch.setattr(evidence, "stop", stop)
    if boundary == "ready":
        monkeypatch.setattr(evidence, "wait_ready", lambda: os.kill(os.getpid(), signal.SIGTERM))
    else:
        original_write = evidence.durable_write
        def write(path, value):
            if path.name == evidence.STARTED and boundary == "marker":
                os.kill(os.getpid(), signal.SIGTERM)
            original_write(path, value)
            if path.name == evidence.STARTED and boundary == "post_marker":
                os.kill(os.getpid(), signal.SIGTERM)
        monkeypatch.setattr(evidence, "durable_write", write)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    spent = boundary == "post_marker"
    assert report["attempt_spent"] is spent and report["final_stop"] is spent
    assert report["status"] == ("INCOMPLETE" if spent else "BLOCKED")
    assert (folder / "STOP.json").exists() is spent
    assert (folder / "physical-stop.json").exists() is spent
    assert bool(list(folder.glob("physical-prestart-stop-*.json"))) is (not spent)
    if cleanup != "pass": assert "cleanup" in report["reason"]
    if cleanup == "exception":
        assert evidence.lock_owner(Path(os.environ["METRILARK_CI_LOCK"])).startswith("quarantine-")
    else:
        assert not Path(os.environ["METRILARK_CI_LOCK"]).exists()


@pytest.mark.parametrize("cleanup_error", [False, True])
def test_recovery_before_marker_stops_with_unspent_evidence(isolated, monkeypatch, capsys, cleanup_error):
    folder, before = isolated
    fired = []
    original = evidence.LockedRun.shutdown
    def shutdown(run, rows):
        if not fired:
            fired.append(True)
            os.kill(os.getpid(), signal.SIGTERM)
        return original(run, rows)
    monkeypatch.setattr(evidence.LockedRun, "shutdown", shutdown)
    if cleanup_error:
        monkeypatch.setattr(evidence, "stop", lambda rows: (_ for _ in ()).throw(RuntimeError("recovery cleanup failed")))
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    monkeypatch.setattr(evidence, "wait_ready", lambda: (_ for _ in ()).throw(TimeoutError("control")))
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    assert report["attempt_spent"] is False
    if cleanup_error: assert "recovery cleanup failed" in report["reason"]
    assert len(list(folder.glob("physical-prestart-stop-*.json"))) == 1
    assert not (folder / "physical-stop-recovery.json").exists()
    assert not (folder / "STOP.json").exists()


def test_wait_ready_requires_standby_recovery(readiness):
    readiness.recovery[:] = [None, None, "0/123"]
    checks.wait_ready()
    assert readiness.now[0] == 1.0
    assert readiness.events.count("recovery") == 3


def test_wait_ready_does_not_swallow_unrelated_exec_error(readiness, monkeypatch):
    monkeypatch.setattr(checks.subprocess, "run", lambda *a, **k: (_ for _ in ()).throw(RuntimeError("docker unavailable")))
    with pytest.raises(RuntimeError, match="docker unavailable"): checks.wait_ready()
    assert readiness.now[0] == 0


def test_post_readiness_guard_failure_stops_without_marker(isolated, monkeypatch, capsys):
    folder, before = isolated
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    ready = []
    monkeypatch.setattr(evidence, "wait_ready", lambda: ready.append(True))
    def guard():
        if ready: raise ValueError("foreign container appeared")
        return []
    monkeypatch.setattr(evidence, "guard", guard)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    assert report["status"] == "BLOCKED" and report["attempt_spent"] is False
    assert "foreign container appeared" in report["reason"]
    assert len(list(folder.glob("physical-prestart-stop-*.json"))) == 1
    assert not (folder / evidence.STARTED).exists() and not (folder / "STOP.json").exists()


@pytest.mark.parametrize("slow_phase", ["startup", "query", "send"])
def test_wait_ready_actual_namedpg_fragmented_io_obeys_shared_deadline(monkeypatch, slow_phase):
    import diagnose_c
    import struct
    now = [0.0]
    sockets = []
    def frame(tag, body): return tag + struct.pack("!I", len(body) + 4) + body
    class Socket:
        def __init__(self):
            self.timeout = None
            self.timeouts = []
            self.sent = 0
            self.closed = False
            self.data = bytearray(frame(b"Z", b"I"))
        def settimeout(self, seconds):
            self.timeout = seconds
            self.timeouts.append((now[0], seconds))
        def consume(self, seconds):
            if seconds > self.timeout:
                now[0] += self.timeout
                raise TimeoutError("fake socket timed out")
            now[0] += seconds
        def sendall(self, data):
            self.sent += 1
            if self.sent == 2:
                if slow_phase == "send": self.consume(19)
                self.data = bytearray(frame(b"D", struct.pack("!Hi", 1, 1) + b"1") + frame(b"Z", b"I"))
        def recv(self, count):
            delay = (19 if slow_phase == "startup" else 8 if slow_phase == "send" else 0) if self.sent == 1 else (19 if slow_phase == "query" else 0)
            self.consume(delay)
            chunk = bytes(self.data[:1])
            del self.data[:1]
            return chunk
        def close(self): self.closed = True
    def connect(address, timeout):
        assert address == ("127.0.0.1", 27432), "deadline must expire while primary is still pending"
        sock = Socket()
        sockets.append(sock)
        return sock
    monkeypatch.setattr(diagnose_c.socket, "create_connection", connect)
    monkeypatch.setattr(checks.time, "monotonic", lambda: now[0])
    monkeypatch.setattr(checks.time, "sleep", lambda seconds: now.__setitem__(0, now[0] + seconds))
    monkeypatch.setattr(checks, "guard", lambda **kwargs: [])
    monkeypatch.setattr(checks.subprocess, "run", lambda args, **k: checks.subprocess.CompletedProcess(
        args, 0, "/var/run/postgresql:5432 - accepting connections\n", ""))
    with pytest.raises(TimeoutError, match="210 primary readiness timeout"):
        checks.wait_ready()
    assert now[0] == 60.0
    assert all(sock.closed for sock in sockets)
    assert all(timeout <= 60.0 - at for sock in sockets for at, timeout in sock.timeouts)


def test_wait_ready_guard_uses_remaining_shared_deadline(monkeypatch):
    import subprocess
    now = [0.0]
    guard_timeouts = []
    def call(args, **kwargs):
        assert args[1] == "ps"
        timeout = kwargs.get("timeout", 30)
        guard_timeouts.append(timeout)
        if len(guard_timeouts) == 1:
            return ""
        now[0] += timeout
        raise subprocess.TimeoutExpired(args, timeout)
    def run(args, **kwargs):
        now[0] += 19
        return subprocess.CompletedProcess(args, 1, "/var/run/postgresql:5432 - rejecting connections\n", "")
    monkeypatch.setattr(checks, "call", call)
    monkeypatch.setattr(checks.subprocess, "run", run)
    monkeypatch.setattr(checks.time, "monotonic", lambda: now[0])
    monkeypatch.setattr(checks.time, "sleep", lambda seconds: now.__setitem__(0, now[0] + seconds))
    with pytest.raises(TimeoutError, match="210 primary readiness timeout"):
        checks.wait_ready()
    assert now[0] <= 60
    assert guard_timeouts == [30, 2.5]


def test_wait_ready_primary_probe_cannot_expire_then_name_next_node(monkeypatch):
    now = [0.0]
    def run(args, **kwargs):
        now[0] = 60.0
        return checks.subprocess.CompletedProcess(args, 0, "/var/run/postgresql:5432 - accepting connections\n", "")
    monkeypatch.setattr(checks, "guard", lambda **kwargs: [])
    monkeypatch.setattr(checks.subprocess, "run", run)
    monkeypatch.setattr(checks.time, "monotonic", lambda: now[0])
    with pytest.raises(TimeoutError, match="210 primary readiness timeout"):
        checks.wait_ready()


@pytest.fixture
def retry_pair():
    output = launcher.ROOT / "results/2-10-3bis"
    active = output / "freeze.json"
    old = (json.loads(active.read_text())
           if active.is_file() and launcher.sha(active) == checks.PREVIOUS_FREEZE_SHA
           else checks.previous_retry_freeze(output))
    new = {**deepcopy(old), **checks.RETRY, "frozen_utc_ns": old["frozen_utc_ns"] + 1}
    new["source_sha256"] = {name: "a" * 64 if name in checks.RETRY_SOURCES else digest
                            for name, digest in old["source_sha256"].items()}
    new["file_hashes"] = {name: "b" * 64 if name in checks.RETRY_EVIDENCE else digest
                          for name, digest in old["file_hashes"].items()}
    return old, new


@pytest.mark.parametrize("case", ["missing", "wrong_hash", "duplicate", "symlink", "malformed", "not_object"])
def test_previous_retry_freeze_requires_one_authenticated_archive(tmp_path, monkeypatch, case):
    if case == "missing":
        with pytest.raises(ValueError, match="exactly one"): checks.previous_retry_freeze(tmp_path)
        return
    archive = tmp_path / "preparation-1-archive"
    archive.mkdir()
    path = archive / "freeze.json"
    path.write_text("{" if case == "malformed" else "[]" if case == "not_object" else '{"old": true}')
    monkeypatch.setattr(checks, "PREVIOUS_FREEZE_SHA", "0" * 64 if case == "wrong_hash" else launcher.sha(path))
    if case == "duplicate":
        other = tmp_path / "preparation-2-archive"
        other.mkdir()
        (other / "freeze.json").write_bytes(path.read_bytes())
    if case == "symlink":
        saved = archive / "saved.json"
        path.rename(saved)
        path.symlink_to(saved)
    with pytest.raises(ValueError): checks.previous_retry_freeze(tmp_path)


def test_previous_retry_freeze_parses_only_authenticated_bytes(tmp_path, monkeypatch):
    archive = tmp_path / "preparation-1-archive"
    archive.mkdir()
    path = archive / "freeze.json"
    path.write_text('{"authenticated": true}')
    monkeypatch.setattr(checks, "PREVIOUS_FREEZE_SHA", launcher.sha(path))
    original = Path.read_bytes
    reads = []
    def read_bytes(item):
        payload = original(item)
        if item == path:
            reads.append(True)
            path.write_text('{"substituted": true}')
        return payload
    monkeypatch.setattr(Path, "read_bytes", read_bytes)
    assert checks.previous_retry_freeze(tmp_path) == {"authenticated": True}
    assert reads == [True]


@pytest.fixture
def retry_finalization(isolated, monkeypatch, retry_pair):
    folder, before = isolated
    old, new = retry_pair
    old = {**old, "containers": evidence.identities(before)}
    archive = folder / "preparation-1-archive"
    archive.mkdir()
    (archive / "freeze.json").write_text(json.dumps(old))
    monkeypatch.setattr(checks, "PREVIOUS_FREEZE_SHA", launcher.sha(archive / "freeze.json"))
    monkeypatch.setattr(evidence, "previous_retry_freeze", checks.previous_retry_freeze)
    monkeypatch.setattr(evidence, "freeze_retry_diff", checks.freeze_retry_diff)
    monkeypatch.setattr(evidence, "source_hashes", lambda: new["source_sha256"])
    for name in set(old["file_hashes"]) - {old["binary_path"]}:
        path = evidence.ROOT / name
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("fresh evidence " + name)
    physical = folder / "physical-1-incomplete-57p03"
    physical.mkdir()
    (physical / "STOP.json").write_text("preserved failed physical evidence")
    original_sha = evidence.sha
    monkeypatch.setattr(evidence, "sha", lambda path: old["binary_sha256"]
                        if str(path).endswith(old["binary_path"]) else original_sha(path))
    binary = evidence.ROOT / old["binary_path"]
    binary.parent.mkdir(parents=True)
    binary.write_text("fake binary bytes; digest mocked")
    live = {"full_seed": {"combined_sha256": old["full_seed_sha256"]}}
    return folder, before, old, new, live


@pytest.mark.parametrize("cleanup_error", [False, True])
def test_signal_after_prestart_shutdown_retains_exact_stop_without_rerun(isolated, monkeypatch, capsys, cleanup_error):
    folder, before = isolated
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    monkeypatch.setattr(evidence, "wait_ready", lambda: (_ for _ in ()).throw(TimeoutError("control")))
    retained = {"status": "INCOMPLETE" if cleanup_error else "PASS", "stopped": True,
                "after": before, "errors": ["cleanup observed"] if cleanup_error else []}
    stops = []
    def stop(rows):
        stops.append(True)
        return retained
    monkeypatch.setattr(evidence, "stop", stop)
    import inspect
    lines, first = inspect.getsourcelines(evidence._execute_locked)
    target = next(first + index for index, line in enumerate(lines)
                  if 'result = {**result, **decision' in line and '*shutdown["errors"]' in line)
    fired = []
    def trace(frame, event, arg):
        if (not fired and event == "line" and frame.f_code is evidence._execute_locked.__code__
                and frame.f_lineno == target):
            fired.append(True)
            os.kill(os.getpid(), signal.SIGTERM)
        return trace
    previous = sys.gettrace()
    try:
        sys.settrace(trace)
        assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    finally:
        sys.settrace(previous)
    assert fired == [True] and stops == [True]
    report = json.loads(capsys.readouterr().out)
    assert report["attempt_spent"] is False and report["final_stop"] is False
    persisted, = folder.glob("physical-prestart-stop-*.json")
    assert json.loads(persisted.read_text()) == retained
    assert not (folder / evidence.STARTED).exists() and not (folder / "STOP.json").exists()
    assert not Path(os.environ["METRILARK_CI_LOCK"]).exists()


@pytest.fixture
def prestart_launch(isolated, monkeypatch):
    import c_clock_fixture_cases
    import c_physical_attempt3
    folder, before = isolated
    events = []
    state = {"gap": 50_000_000, "node": "host", "error": None, "sessions": []}
    identity = {"time": 1, "time_for_children": 2}
    postgres = {node: {"uid": 999, "gid": 999, "self_namespaces": identity,
                       "namespaces": identity, "boot_id": "boot"}
                for node in evidence.DOMAINS if node != "host"}
    proofs = {node: {"uid": 65534, "gid": 65534, "monitor": identity, "boot_id": "boot",
                    "python": [3, 13, 0], "isolation": {"proc_root_errno": 13, "pgdata_write_errno": 13}}
              for node in postgres}
    class Session:
        def __init__(self, path, primary, standby, *, sidecar_config):
            self.folder, self.sidecar = path, sidecar_config
            self.phase = "warmup" if "warmup" in path.name else "probe"
            self.namespace_proofs, self.postgres_identities = proofs, postgres
            self.processes = {}
            self.finished = False
            state["sessions"].append(self)
            assert primary == "primary" and standby == "standby"
        def start(self):
            events.append(self.phase + "-start-references")
            if state["error"] == self.phase + "-start":
                raise RuntimeError("injected starting reference failure")
        def finish(self):
            events.append(self.phase + "-finish")
            monitors = c_clock_fixture_cases.cases()["clean"]["monitors"]
            gap = 103_700_000 if self.phase == "warmup" else state["gap"]
            monitors[state["node"]] = [
                {**row, "mono_ns": row["mono_ns"] + gap - 50_000_000,
                 "realtime_ns": row["realtime_ns"] + gap - 50_000_000}
                if row.get("type") == "sample" and row.get("seq") == 1 else row
                for row in monitors[state["node"]]]
            if state["error"] == self.phase + "-finish":
                monitors["host"].insert(-1, {"type": "error", "message": "injected finish failure"})
            if state["error"] == "classification" and self.phase == "probe":
                monitors["vm_standby"] = []
            if state["error"] == "duration" and self.phase == "probe":
                monitors = {node: [{**row, "mono_ns": row["mono_ns"] // 2,
                                    **({"realtime_ns": c_clock_fixture_cases.BASE +
                                        (row["realtime_ns"] - c_clock_fixture_cases.BASE) // 2}
                                       if row["type"] == "sample" else {})}
                                   if row["type"] in ("sample", "reference") else row for row in rows]
                            for node, rows in monitors.items()}
            if state["error"] == "samples" and self.phase == "probe":
                monitors = {node: [row for row in rows if row.get("seq", 0) < 49]
                            for node, rows in monitors.items()}
            for node, rows in monitors.items():
                (self.folder / "raw" / f"clock-{node}.jsonl").write_text(
                    "".join(json.dumps(row) + "\n" for row in rows))
                (self.folder / "raw" / f"clock-{node}.stderr").write_text("stderr preserved\n")
                if node != "host":
                    (self.sidecar.output_directory / (node + ".jsonl")).write_text("isolated sidecar raw\n")
            self.finished = True
            return monitors
    monkeypatch.setattr(evidence, "ClockSession", Session)
    monkeypatch.setattr(evidence, "prestart_clock_probe", ORIGINAL_PRESTART)
    monkeypatch.setattr(evidence, "clock_warmup", ORIGINAL_WARMUP)
    monkeypatch.setattr(evidence.time, "sleep", lambda duration: events.append(("sleep", duration)))
    monkeypatch.setattr(evidence, "wait_ready", lambda: events.append("ready"))
    monkeypatch.setattr(evidence, "guard", lambda: events.append("guard") or [])
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    monkeypatch.setattr(evidence, "stop", lambda rows: events.append("shutdown") or {
        "status": "PASS", "errors": [], "stopped": True, "after": rows})
    original_write = evidence.durable_write
    def write(path, value):
        if path.name == evidence.STARTED: events.append("marker")
        original_write(path, value)
    monkeypatch.setattr(evidence, "durable_write", write)
    def physical(*args, **kwargs):
        events.append("physical")
        sidecar = kwargs["sidecar_config"]
        sidecar.validate()
        assert sidecar == evidence.monitor("physical")
        assert list(sidecar.output_directory.iterdir()) == []
        return {"status": "PASS", "failures": [], "incomplete": []}
    monkeypatch.setattr(c_physical_attempt3, "execute_physical", physical)
    evidence.monitor("physical", create=True)
    return folder, state, events


@pytest.mark.parametrize("node", evidence.DOMAINS)
@pytest.mark.parametrize("gap", [85_000_000, 85_000_001, 90_000_000])
def test_prestart_probe_all_domains_boundary_and_isolated_raw(prestart_launch, node, gap, capsys):
    folder, state, events = prestart_launch
    state.update(node=node, gap=gap)
    allowed = gap <= 85_000_000
    assert evidence.execute(folder / "freeze.json", "a" * 64) == (0 if allowed else 2)
    report = json.loads(capsys.readouterr().out)
    warmup, = folder.glob("physical-prestart-warmup-*")
    probe, = folder.glob("physical-prestart-probe-*")
    verdict = json.loads((probe / "probe.json").read_text())
    assert verdict["status"] == ("PASS" if allowed else "BLOCKED")
    assert verdict["probe"]["clock_classification"]["nodes"][node]["max_sample_gap_ns"] == gap
    assert ("sleep", 12.0) in events
    assert events.index("ready") < events.index("warmup-start-references")
    assert events.index("warmup-finish") < events.index("probe-start-references") < events.index("probe-finish")
    assert all(session.finished for session in state["sessions"])
    for directory in (warmup, probe):
        for domain in evidence.DOMAINS:
            assert (directory / "raw" / f"clock-{domain}.stderr").read_text() == "stderr preserved\n"
            rows = [json.loads(line) for line in (directory / "raw" / f"clock-{domain}.jsonl").read_text().splitlines()]
            assert next(row for row in rows if row["type"] == "sample")["seq"] == 0
        sidecar = next(session.sidecar for session in state["sessions"] if session.folder == directory)
        args = sidecar.arguments("vm_primary", "primary")
        assert f"type=bind,src={directory / 'sidecar-output'},dst=/monitor-output" in args
        assert not any("type=volume" in value or str(folder / "physical-sidecar-output") in value for value in args)
        assert evidence.PYTHON_IMAGE in args and "--cpus=1.0" in args and "--user=65534:65534" in args
    assert list((folder / "physical-sidecar-output").iterdir()) == []
    assert not (folder / "raw").exists() or list((folder / "raw").iterdir()) == []
    assert not (folder / "STOP.json").exists()
    assert "shutdown" in events and not Path(os.environ["METRILARK_CI_LOCK"]).exists()
    if allowed:
        assert events.index("probe-finish") < events.index("marker") < events.index("physical")
    else:
        assert report["execution"] == "NOT_RUN" and report["attempt_spent"] is False
        assert "marker" not in events and "physical" not in events
        assert list(folder.glob("physical-prestart-stop-*.json"))


@pytest.mark.parametrize("failure", ["warmup-start", "warmup-finish", "probe-start", "probe-finish", "classification", "duration", "samples", "leftover"])
def test_prestart_failures_persist_verdict_without_spending_attempt(prestart_launch, monkeypatch, capsys, failure):
    folder, state, events = prestart_launch
    state["error"] = failure
    calls = []
    def no_sidecars():
        calls.append(True)
        if failure == "leftover" and len(calls) == 3:
            raise ValueError("existing evidence sidecar collision")
    monkeypatch.setattr(evidence, "require_no_sidecars", no_sidecars)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    probe, = folder.glob("physical-prestart-probe-*")
    verdict = json.loads((probe / "probe.json").read_text())
    assert verdict["status"] == "BLOCKED"
    if failure in ("duration", "samples"):
        assert any("insufficient preflight samples/duration" in reason for reason in verdict["probe"]["blockers"])
    if failure == "classification":
        assert "probe" in verdict and verdict["probe"]["clock_classification"]["status"] != "PASS"
    assert report["execution"] == "NOT_RUN" and report["attempt_spent"] is False
    assert "marker" not in events and "physical" not in events and "shutdown" in events
    assert all(session.finished for session in state["sessions"])
    assert not (folder / "STOP.json").exists() and not evidence.physical_started()
    assert list(folder.glob("physical-prestart-stop-*.json"))


@pytest.mark.parametrize("signum", [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
def test_prestart_signal_during_probe_finishes_all_and_remains_unspent(prestart_launch, monkeypatch, capsys, signum):
    folder, state, events = prestart_launch
    monkeypatch.setattr(evidence.time, "sleep", lambda duration: signal.raise_signal(signum))
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    probe, = folder.glob("physical-prestart-probe-*")
    assert json.loads((probe / "probe.json").read_text())["status"] == "BLOCKED"
    assert report["attempt_spent"] is False and report["execution"] == "NOT_RUN"
    assert all(session.finished for session in state["sessions"])
    assert "probe-finish" in events and "shutdown" in events
    assert "marker" not in events and not (folder / "STOP.json").exists()
    assert not Path(os.environ["METRILARK_CI_LOCK"]).exists()


@pytest.mark.parametrize("boundary", ["session", "verdict"])
def test_prestart_first_signal_entering_cleanup_recovers_session_and_verdict(prestart_launch, capsys, boundary):
    import inspect
    folder, state, events = prestart_launch
    function = evidence.prestart_session if boundary == "session" else evidence.prestart_clock_probe
    lines, first = inspect.getsourcelines(function)
    target = first + [index for index, line in enumerate(lines) if "with run.signals.cleanup():" in line][-1]
    fired = False
    def trace(frame, event, arg):
        nonlocal fired
        if not fired and event == "line" and frame.f_code is function.__code__ and frame.f_lineno == target:
            fired = True
            signal.raise_signal(signal.SIGTERM)
        return trace
    sys.settrace(trace)
    try:
        assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    finally:
        sys.settrace(None)
    report = json.loads(capsys.readouterr().out)
    probe, = folder.glob("physical-prestart-probe-*")
    assert fired and json.loads((probe / "probe.json").read_text())["status"] == "BLOCKED"
    assert all(session.finished for session in state["sessions"])
    assert report["attempt_spent"] is False and report["execution"] == "NOT_RUN"
    assert "shutdown" in events and "marker" not in events
    assert not (folder / "STOP.json").exists()
    assert not Path(os.environ["METRILARK_CI_LOCK"]).exists()


@pytest.mark.parametrize("host_stop_fails", [False, True])
def test_prestart_finish_exception_still_stops_host_and_containers(prestart_launch, monkeypatch, capsys, host_stop_fails):
    folder, state, events = prestart_launch
    original_session = evidence.ClockSession
    class Process:
        running = True
        def poll(self): return None if self.running else -9
        def kill(self):
            events.append("host-kill")
            if host_stop_fails: raise OSError("host kill failed")
            self.running = False
        def wait(self, timeout):
            events.append(("host-wait", timeout))
            return -9
    process = Process()
    class Session(original_session):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.processes = {"host": process}
        def finish(self):
            raise OSError("protected finish threw")
    monkeypatch.setattr(evidence, "ClockSession", Session)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    captured = capsys.readouterr()
    report = json.loads(captured.out)
    assert "host-kill" in events and "shutdown" in events and "marker" not in events
    assert report["attempt_spent"] is False and report["execution"] == "NOT_RUN"
    probe, = folder.glob("physical-prestart-probe-*")
    assert json.loads((probe / "probe.json").read_text())["status"] == "BLOCKED"
    lock = Path(os.environ["METRILARK_CI_LOCK"])
    if host_stop_fails:
        assert lock.exists() and evidence.lock_owner(lock).startswith("quarantine-3bis-")
        assert "CI lock QUARANTINED" in captured.err
    else:
        assert not lock.exists() and process.running is False
    assert not (folder / "STOP.json").exists()


@pytest.mark.parametrize("signum", [signal.SIGTERM, signal.SIGINT, signal.SIGHUP])
@pytest.mark.parametrize("startup_fails", [False, True])
def test_prestart_signal_inside_protected_popen_registers_then_stops_host(
        isolated, monkeypatch, capsys, signum, startup_fails):
    import c_clock_fixture_cases
    import c_clock_session
    folder, before = isolated
    sessions, processes, events = [], [], []
    class Session(c_clock_session.ClockSession):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            sessions.append(self)
    class Input(io.StringIO):
        def __init__(self, process):
            super().__init__()
            self.process = process
        def write(self, value):
            if value == "STOP\n":
                events.append(self.process.node + "-stop")
                self.process.returncode = 0
            return super().write(value)
    class Process:
        def __init__(self, node):
            self.node, self.returncode = node, None
            self.stdin = Input(self)
            rows = c_clock_fixture_cases.series(node)
            self.stdout = io.StringIO("".join(json.dumps(row) + "\n" for row in rows))
        def wait(self, timeout):
            assert self.returncode == 0
            return self.returncode
        def poll(self): return self.returncode
    def popen(arguments, **kwargs):
        node = "host" if arguments[-1] == "host" else arguments[-2]
        process = Process(node)
        processes.append(process)
        if node == "host":
            assert node not in sessions[-1].processes
            signal.raise_signal(signum)
            events.append("signal-before-registration")
        return process
    def postgres_identity(target):
        if startup_fails:
            raise OSError("injected partial startup failure after host Popen")
        return {}
    monkeypatch.setattr(evidence, "ClockSession", Session)
    monkeypatch.setattr(c_clock_session.subprocess, "Popen", popen)
    monkeypatch.setattr(c_clock_session, "postgres_identity", postgres_identity)
    monkeypatch.setattr(evidence, "prestart_clock_probe", ORIGINAL_PRESTART)
    monkeypatch.setattr(evidence, "verify", lambda *args: {"containers": evidence.identities(before)})
    monkeypatch.setattr(evidence.time, "sleep", lambda duration: pytest.fail("signal must unwind before hold"))
    def shutdown(rows):
        assert processes and all(process.poll() == 0 for process in processes)
        assert all(session.processes.get("host") is processes[0] for session in sessions)
        assert Path(os.environ["METRILARK_CI_LOCK"]).exists()
        events.append("container-stop")
        return {"status": "PASS", "errors": [], "stopped": True}
    monkeypatch.setattr(evidence, "stop", shutdown)
    assert evidence.execute(folder / "freeze.json", "a" * 64) == 2
    report = json.loads(capsys.readouterr().out)
    assert "signal-before-registration" in events
    assert events.index("host-stop") < events.index("container-stop")
    assert report["status"] == "BLOCKED" and report["execution"] == "NOT_RUN"
    assert report["attempt_spent"] is False and report["final_stop"] is False
    assert not (folder / evidence.STARTED).exists() and not (folder / "STOP.json").exists()
    probe, = folder.glob("physical-prestart-probe-*")
    assert json.loads((probe / "probe.json").read_text())["status"] == "BLOCKED"
    assert not Path(os.environ["METRILARK_CI_LOCK"]).exists()


def test_prestart_blocked_probe_can_repeat_same_freeze_with_fresh_isolated_folders(prestart_launch, capsys):
    folder, state, events = prestart_launch
    freeze = folder / "freeze.json"
    freeze.write_bytes(b"same sealed freeze bytes")
    state["gap"] = 85_000_001
    assert evidence.execute(freeze, "a" * 64) == 2
    first = json.loads(capsys.readouterr().out)
    prior = {path: path.read_bytes() for path in folder.glob("physical-prestart-*/**/*") if path.is_file()}
    assert first["attempt_spent"] is False and not (folder / "raw").exists()
    state["gap"] = 85_000_000
    assert evidence.execute(freeze, "a" * 64) == 0
    assert json.loads(capsys.readouterr().out)["status"] == "PASS"
    assert freeze.read_bytes() == b"same sealed freeze bytes"
    assert all(path.read_bytes() == payload for path, payload in prior.items())
    assert len(list(folder.glob("physical-prestart-warmup-*"))) == 2
    assert len(list(folder.glob("physical-prestart-probe-*"))) == 2
    assert list((folder / "physical-sidecar-output").iterdir()) == []
    assert list((folder / "raw").iterdir()) == []


@pytest.mark.parametrize("failure", ["warmup-start", "warmup-finish", "leftover"])
def test_preparation_warmup_failure_blocks_quietly_and_stops(prestart_launch, monkeypatch, capsys, failure):
    folder, state, events = prestart_launch
    state["error"] = failure
    def no_sidecars():
        if failure == "leftover" and state["sessions"]:
            assert state["sessions"][-1].finished
            raise ValueError("existing evidence sidecar collision")
    monkeypatch.setattr(evidence, "require_no_sidecars", no_sidecars)
    monkeypatch.setattr(evidence, "live_checks", lambda **kwargs: {"status": "PASS"})
    monkeypatch.setattr(c_preflight, "run", lambda *args, **kwargs: pytest.fail("warmup failure must block preflight"))
    run = evidence.LockedRun(SimpleNamespace(), evidence.LauncherSignals())
    assert evidence._prepare_locked(run) == 2
    assert capsys.readouterr().out == ""
    assert run.report["status"] == "PREPARED_BLOCKED"
    assert any(("sidecar collision" if failure == "leftover" else "failure") in reason
               for reason in run.report["blockers"])
    assert run.report["attempt_spent"] is False and run.report["final_stop"] is False
    assert run.stopped and "shutdown" in events
    assert all(session.finished for session in state["sessions"])
    assert list(folder.glob("preparation-blocked-*.json"))
    assert not any((folder / name).exists() for name in (evidence.COMPLETE, evidence.STARTED, "STOP.json"))
    assert not (folder / "preflight.json").exists()
    assert list((folder / "preflight/raw").iterdir()) == []
    assert list((folder / "preflight-sidecar-output").iterdir()) == []


def test_archive_preparation_moves_warmups_without_using_their_number(isolated):
    folder, _ = isolated
    (folder / "preparation-7-archive").mkdir()
    warmup = folder / "preparation-warmup-9999999999999999999/raw/clock-host.jsonl"
    warmup.parent.mkdir(parents=True)
    warmup.write_bytes(b"preserved warmup")
    blocker = folder / "preparation-blocked-123.json"
    blocker.write_bytes(b"preserved blocker")
    evidence.archive_preparation()
    archive = folder / "preparation-8-archive"
    assert (archive / warmup.relative_to(folder)).read_bytes() == b"preserved warmup"
    assert (archive / blocker.name).read_bytes() == b"preserved blocker"
    assert not warmup.exists() and not blocker.exists()
    assert sorted(path.name for path in folder.iterdir()) == ["preparation-7-archive", "preparation-8-archive"]


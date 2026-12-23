"""Offline package safety and immutable classifier tests; no Docker execution."""
from __future__ import annotations

from dataclasses import replace
import hashlib
import json
from pathlib import Path
import sys
from types import SimpleNamespace

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import c_attempt3bis as package
import c_clock_fixture_cases as fixtures
import c_dryrun_binding as binding
import c_dryrun_cleanup as cleanup
import c_monitor_sidecar as sidecars
import c_preflight as preflight

IMAGE = "python:3.13-slim-bookworm@sha256:" + "a" * 64


def config() -> dict:
    return package.profile("abcdef012345", [38432, 38433, 38434], IMAGE)


def test_unarmed_launcher_never_calls_docker(monkeypatch, capsys) -> None:
    monkeypatch.setattr(package.subprocess, "run", lambda *_a, **_k: pytest.fail("unexpected subprocess"))
    assert package.main([]) == 2
    assert json.loads(capsys.readouterr().out)["execution"] == "NOT_RUN"


def test_placeholder_blocks_before_any_docker_call(monkeypatch) -> None:
    monkeypatch.setattr(package.subprocess, "run", lambda *_a, **_k: pytest.fail("unexpected subprocess"))
    with pytest.raises(ValueError, match="digest unresolved"):
        package._run({**config(), "python_image": "python:3.13-slim-bookworm@sha256:RESOLVE_BEFORE_FREEZE"})


@pytest.mark.parametrize("image", ["python:3.13-slim-bookworm", "evil/python:3.13-slim-bookworm@sha256:" + "a" * 64,
                                   "python:3.13-bookworm@sha256:" + "a" * 64])
def test_only_official_digest_pinned_slim(image) -> None:
    with pytest.raises(ValueError):
        sidecars.Sidecar(image, "dryrun-test", "dryrun-output", "dryrun-clock").validate()


def test_sidecar_exact_source_resources_pid_and_separate_output() -> None:
    monitor = sidecars.Sidecar(IMAGE, "dryrun-test", "dryrun-output", "dryrun-clock")
    args = monitor.arguments("vm_primary", "pg-primary")
    assert "--pid=container:pg-primary" in args
    assert "--user=65534:65534" in args and "--cap-drop=ALL" in args
    assert "--cpus=1.0" in args and "--memory=67108864" in args
    assert "--privileged" not in args
    assert not any("/var/lib/postgresql" in arg for index, arg in enumerate(args) if index and args[index-1] == "--mount")
    assert "type=volume,src=dryrun-output,dst=/monitor-output" in args
    assert args[-1] == hashlib.sha256((package.ROOT / "c_clock_monitor.py").read_bytes()).hexdigest()
    assert "hashlib.sha256(source.read_bytes()).hexdigest()==sys.argv[2]" in sidecars.WRAPPER
    assert "os.getuid()==65534" in sidecars.WRAPPER
    assert package.sidecar(config(), "preflight").output_volume != package.sidecar(config(), "physical").output_volume


def test_namespace_boot_and_python_validation() -> None:
    identity = {"time": 1, "time_for_children": 2}
    postgres = {"uid": 999, "gid": 999, "self_namespaces": identity, "namespaces": identity, "boot_id": "boot-uuid"}
    proof = {"uid": 65534, "gid": 65534, "isolation": {"proc_root_errno": 13,"pgdata_write_errno": 13}, "monitor": identity, "boot_id": "boot-uuid", "python": [3, 13, 0]}
    assert sidecars.namespace_errors(proof, postgres) == []
    for altered in ({**proof, "boot_id": "wrong"}, {**proof, "python": [3, 9, 0]},
                    {**proof, "monitor": {"time": 2, "time_for_children": 2}}, {}):
        assert sidecars.namespace_errors(altered, postgres)


def test_preflight_requires_all_domains_sample_count_duration_and_pass() -> None:
    monitors = fixtures.cases()["clean"]["monitors"]
    identity = {"time": 1, "time_for_children": 2}
    postgres = {domain: {"uid": 999, "gid": 999, "self_namespaces": identity, "namespaces": identity, "boot_id": "boot"} for domain in ("vm_primary", "vm_standby")}
    proof = {domain: {"uid": 65534, "gid": 65534, "isolation": {"proc_root_errno": 13,"pgdata_write_errno": 13}, "monitor": identity, "boot_id": "boot", "python": [3, 13, 0]}
             for domain in postgres}
    assert preflight.evaluate(monitors, proof, postgres)["status"] == "PASS"
    assert preflight.evaluate({**monitors, "host": []}, proof, postgres)["status"] == "PREPARED_BLOCKED"
    assert preflight.evaluate(monitors, {}, postgres)["status"] == "PREPARED_BLOCKED"
    assert preflight.evaluate(fixtures.cases()["injected_jump"]["monitors"], proof, postgres)["status"] == "PREPARED_BLOCKED"
    shorter = {domain: [row for row in rows if row.get("seq", 0) < 50] for domain, rows in monitors.items()}
    assert preflight.evaluate(shorter, proof, postgres)["status"] == "PREPARED_BLOCKED"


def test_preflight_errors_become_blocked(monkeypatch, tmp_path) -> None:
    monkeypatch.setattr(preflight, "command", lambda *_: (_ for _ in ()).throw(OSError("no Docker")))
    result = preflight.run(tmp_path, "primary", "standby", package.sidecar(config(), "preflight"))
    assert result["status"] == "PREPARED_BLOCKED" and "no Docker" in result["blockers"][0]


@pytest.mark.parametrize("name", list(fixtures.cases()))
def test_immutable_classifier_sleep_and_missing_fixtures(name) -> None:
    result = fixtures.results()["cases"][name]
    assert result["actual"] == result["expected"], result
    assert not result["unexpected_pass"]


@pytest.mark.parametrize("alter", [
    lambda c: {**c, "project": "metrilark-spike-journal-210"},
    lambda c: {**c, "ports": [27432, 38433, 38434]},
    lambda c: {**c, "volumes": {**c["volumes"], "primary": "metrilark-spike-journal-210_primary"}},
    lambda c: {**c, "folder": str(package.ROOT / "results/2-10c-stage1")},
])
def test_disposable_profile_rejects_preserved_resources(alter) -> None:
    with pytest.raises(ValueError):
        binding.validate_profile(alter(config()))


def test_compose_has_only_disposable_names_ports_and_absolute_sources() -> None:
    text = package.compose_text(config())
    assert "metrilark-spike-journal-210" not in text
    assert not any(str(port) in text for port in (27432, 27433, 27434))
    for service in ("primary", "standby", "control"):
        assert "container_name: " + config()["containers"][service] in text
        assert "name: " + config()["volumes"][service] in text
    assert str(package.ROOT / "sql/bootstrap.sql") in text


def test_bindings_route_default_explicit_ports_and_finalize_child(monkeypatch) -> None:
    import wire
    import runtime
    import c_lifecycle
    import diagnose_c
    seen = []
    monkeypatch.setattr(binding.socket if hasattr(binding, "socket") else package.socket, "create_connection", lambda *_a, **_k: pytest.fail("real socket forbidden"))
    monkeypatch.setattr(wire.Pg, "__init__", lambda self, **kwargs: seen.append(kwargs))
    monkeypatch.setattr(package.subprocess, "Popen", lambda args, *a, **k: seen.append(args))
    monkeypatch.setattr(diagnose_c.BoundPg, "__init__", lambda self, **kwargs: seen.append(kwargs))
    original = runtime.PROJECT, runtime.COMPOSE, c_lifecycle.OUTPUT
    with binding.bind(config(), Path(config()["folder"]) / "profile.json"):
        wire.Pg()
        wire.Pg(port=27433)
        diagnose_c.BoundPg(port=27434)
        c_lifecycle.NamedPg(port=27433)
        assert [row["port"] for row in seen] == [*config()["ports"], config()["ports"][1]]
        with pytest.raises(ValueError):
            wire.Pg(port=5432)
        package.subprocess.Popen([sys.executable, "-B", str(package.ROOT / "c_finalize.py"), "state.json"])
        assert str(package.ROOT / "c_attempt3bis.py") in seen[-1]
        assert "--profile" in seen[-1] and "--finalize-child" in seen[-1]
        assert runtime.PROJECT == config()["project"]
        assert c_lifecycle.OUTPUT == Path(config()["folder"])
    assert (runtime.PROJECT, runtime.COMPOSE, c_lifecycle.OUTPUT) == original


def test_cleanup_inspects_all_before_exact_owned_removal(monkeypatch) -> None:
    calls = []
    def command(args, **kwargs):
        calls.append(args)
        if "inspect" in args:
            return SimpleNamespace(returncode=0, stdout=json.dumps([{"Config": {"Labels": {"com.docker.compose.project": config()["project"], "metrilark.attempt3bis": config()["project"]}}, "Labels": {"metrilark.attempt3bis": config()["project"]}}]), stderr="", check_returncode=lambda: None)
        return SimpleNamespace(returncode=0)
    monkeypatch.setattr(cleanup.subprocess, "run", command)
    result = cleanup.cleanup(config())
    assert result["evidence"] is False
    first_remove = next(i for i, args in enumerate(calls) if "rm" in args)
    assert all("inspect" in args for args in calls[:first_remove])
    assert all(len(args[-1].split()) == 1 and "*" not in args[-1] and "prune" not in args for args in calls)
    assert all("metrilark-spike-journal-210" not in " ".join(args) for args in calls)


def test_cleanup_foreign_label_never_mutates(monkeypatch) -> None:
    calls = []
    def command(args, **kwargs):
        calls.append(args)
        return SimpleNamespace(returncode=0, stdout='[{"Config":{"Labels":{}}}]', stderr="", check_returncode=lambda: None)
    monkeypatch.setattr(cleanup.subprocess, "run", command)
    with pytest.raises(ValueError, match="foreign resource"):
        cleanup.cleanup(config())
    assert all("inspect" in args for args in calls)


def test_collision_includes_sidecars_and_initializers(monkeypatch) -> None:
    inspected = []
    def command(args, **kwargs):
        inspected.append(args[-1])
        return SimpleNamespace(returncode=1, stderr="No such object")
    monkeypatch.setattr(package.subprocess, "run", command)
    class Socket:
        def __enter__(self): return self
        def __exit__(self, *_): pass
        def bind(self, _): pass
    monkeypatch.setattr(package.socket, "socket", Socket)
    package.assert_unused(config())
    assert any("-init-preflight" in name for name in inspected)
    assert any("-physical-vm_standby" in name for name in inspected)


def clock_proofs() -> tuple[dict, dict]:
    identity = {"time": 1, "time_for_children": 2}
    postgres = {domain: {"uid": 999, "gid": 999, "self_namespaces": identity, "namespaces": identity, "boot_id": "boot"} for domain in ("vm_primary", "vm_standby")}
    proofs = {domain: {"uid": 65534, "gid": 65534, "isolation": {"proc_root_errno": 13,"pgdata_write_errno": 13}, "monitor": identity, "boot_id": "boot", "python": [3, 13, 0]}
              for domain in postgres}
    return proofs, postgres


def staggered_monitors(delay_ns: int) -> dict:
    clean = fixtures.cases()["clean"]["monitors"]
    return {domain: [{**row, "mono_ns": row["mono_ns"] + delay_ns,
                     **({"realtime_ns": row["realtime_ns"] + delay_ns} if row["type"] == "sample" else {})}
                    if domain != "host" and row["type"] in ("sample", "reference") else row
                    for row in rows] for domain, rows in clean.items()}


@pytest.mark.parametrize("delay_ns", [0, 2_000_000_000, 5_900_000_000])
def test_clean_staggered_start_uses_common_reference_coverage(delay_ns) -> None:
    proofs, postgres = clock_proofs()
    result = preflight.evaluate(staggered_monitors(delay_ns), proofs, postgres)
    assert result["status"] == "PASS", result
    window = result["common_window"]
    assert window["received_at_ns"] < window["standby_readback_ns"]
    lower, upper = window["host_offset_envelope_ns"]
    for node in result["clock_classification"]["nodes"].values():
        start, end = node["reference_coverage_utc_ns"]
        for anchor in (window["received_at_ns"], window["standby_readback_ns"]):
            assert start < anchor + lower <= anchor + upper < end


def test_common_window_converts_nonzero_host_offset_and_variable_rtt() -> None:
    monitors = staggered_monitors(2_000_000_000)
    monitors["host"] = [{**row, "offset_ns": 200_000_000 if row["kind"] == "start" else 250_000_000,
                         "rtt_ns": 400_000_000 if row["kind"] == "start" else 600_000_000}
                        if row["type"] == "reference" else row for row in monitors["host"]]
    result = preflight.evaluate(monitors, *clock_proofs())
    assert result["status"] == "PASS", result
    assert result["common_window"]["host_offset_envelope_ns"] == [-50_000_000, 550_000_000]


def test_nonoverlapping_clean_monitors_are_incomplete_and_blocked() -> None:
    result = preflight.evaluate(staggered_monitors(10_000_000_000), *clock_proofs())
    assert result["status"] == "PREPARED_BLOCKED"
    assert result["clock_classification"]["status"] == "INCOMPLETE"
    assert "no conservative overlap" in result["common_window"]["blockers"][0]


@pytest.mark.parametrize("alter", [
    lambda row: {**row, "rtt_ns": -1},
    lambda row: {key: value for key, value in row.items() if key != "offset_ns"},
    lambda row: {**row, "mono_ns": 100_000_000_000},
])
def test_invalid_reference_never_selects_a_pass_window(alter) -> None:
    monitors = staggered_monitors(2_000_000_000)
    monitors["vm_primary"] = [alter(row) if row["type"] == "reference" and row["kind"] == "start" else row
                               for row in monitors["vm_primary"]]
    result = preflight.evaluate(monitors, *clock_proofs())
    assert result["status"] == "PREPARED_BLOCKED"
    assert result["common_window"]["status"] == "INCOMPLETE"
    assert result["clock_classification"]["status"] != "PASS"


def test_breach_before_common_window_cannot_be_erased_by_anchor_selection() -> None:
    monitors = staggered_monitors(2_000_000_000)
    monitors["host"] = [{**row, "realtime_ns": row["realtime_ns"] + 100_000_000}
                        if row["type"] == "sample" and row["seq"] == 10 else row for row in monitors["host"]]
    result = preflight.evaluate(monitors, *clock_proofs())
    assert result["status"] == "PREPARED_BLOCKED"
    assert result["clock_classification"]["status"] == "FAIL"
    assert any("step exceeds50ms" in reason for reason in result["clock_classification"]["failures"])


def test_sidecar_runs_as_different_unprivileged_uid() -> None:
    monitor = sidecars.Sidecar(IMAGE, "dryrun-test", "dryrun-output", "dryrun-clock")
    assert (monitor.uid, monitor.gid) == (65534, 65534)
    with pytest.raises(ValueError):
        replace(monitor, uid=999, gid=999).validate()
    assert "os.stat('/proc/1').st_uid" not in sidecars.WRAPPER


@pytest.mark.parametrize("mutation", ["file_hashes", "source_sha256", "status", "remove"])
def test_lifecycle_cannot_reseal_its_own_mutation(monkeypatch, tmp_path, mutation) -> None:
    lifecycle_harness(monkeypatch, tmp_path, mutation, "PASS")


def test_final_freeze_failure_preserves_fail_priority(monkeypatch, tmp_path) -> None:
    lifecycle_harness(monkeypatch, tmp_path, "status", "FAIL")


def lifecycle_harness(monkeypatch, tmp_path, mutation, initial_status) -> None:
    import runtime, wire, seed, c_equivalence, c_runtime
    import c_physical_attempt3 as attempt
    monkeypatch.setattr(package, "ROOT", tmp_path)
    monkeypatch.setattr(binding, "ROOT", tmp_path)
    monkeypatch.setattr(package, "compose_text", lambda _: "name: disposable\n")
    monkeypatch.setattr(package, "reconciliation", lambda: {"files": []})
    monkeypatch.setattr(runtime, "disk_guard", lambda: 10**12)
    (tmp_path / "results").mkdir()
    selected = package.profile("abcdef012345", [38432,38433,38434], IMAGE)
    folder = Path(selected["folder"])
    monkeypatch.setattr(package, "assert_unused", lambda _: None)
    monkeypatch.setattr(package, "docker_snapshot", lambda: {"containers": [], "volumes": []})
    monkeypatch.setattr(c_runtime, "gate", lambda _: [])
    monkeypatch.setattr(__import__("diagnose_c"), "ci_sample", lambda label: {"label": label, "ci_count": 0})
    monkeypatch.setattr(cleanup, "cleanup", lambda _: {"status":"CLEANED"})
    monkeypatch.setattr(package, "prepare_output", lambda *_: None)
    monkeypatch.setattr(package, "call", lambda *_a, **_k: "999\n999\n")
    class Pg:
        def __init__(self, **kwargs): pass
        def __enter__(self): return self
        def __exit__(self, *_): pass
        def scalar(self, _): return "1"
    monkeypatch.setattr(wire, "Pg", Pg)
    monkeypatch.setattr(c_runtime, "NamedPg", Pg)
    monkeypatch.setattr(runtime, "sql", lambda _: None)
    monkeypatch.setattr(runtime, "wait_sync", lambda: None)
    monkeypatch.setattr(runtime, "owned", lambda service: selected["containers"][service])
    monkeypatch.setattr(seed, "run", lambda: None)
    monkeypatch.setattr(c_equivalence, "fixture", lambda _: None)
    manifest = {"status":"FROZEN_BEFORE_PHYSICAL_ATTEMPT3", "file_hashes":{"evidence":"original"}, "source_sha256":{"monitor":"original"}}
    def freeze(*_):
        package.write(folder / "freeze.json", manifest)
        return manifest
    monkeypatch.setattr(package, "freeze", freeze)
    monkeypatch.setattr(attempt, "verify_freeze", lambda path, expected: [] if path.is_file() and package.sha(path)==expected else ["freeze SHA-256 mismatch"])
    def execute(*_a, **_k):
        assert (folder / "freeze.sha256").is_file(), "independent seal must exist BEFORE lifecycle"
        if mutation == "remove":
            (folder / "freeze.json").unlink()
        else:
            changed = {**manifest, mutation: {} if mutation != "status" else "PREPARED_BLOCKED"}
            (folder / "freeze.json").write_text(json.dumps(changed))
        return {"status":initial_status,"failures":["clock breach"] if initial_status=="FAIL" else [],"incomplete":[]}
    monkeypatch.setattr(attempt, "execute_physical", execute)
    assert package.run(selected) == 2
    result = json.loads((folder / "attempt3bis-result.json").read_text())
    assert result["status"] == ("FAIL" if initial_status=="FAIL" else "INCOMPLETE")
    assert "freeze" in " ".join(result["incomplete"])


@pytest.mark.parametrize("errno_value", [1, 13, 2, None])
def test_sidecar_isolation_probe_requires_denied_access(monkeypatch, errno_value) -> None:
    # Run the exact wrapper prefix with fake proc operations, before runpy/sampler.
    import os
    prefix = sidecars.WRAPPER.split("with open('/monitor-output/", 1)[0]
    source = package.ROOT / "c_clock_monitor.py"
    class FakePath:
        def __init__(self, value): self.value = value
        def read_bytes(self): return source.read_bytes()
        def read_text(self): return "boot"
    def stat(path):
        if path == "/proc/1/root":
            if errno_value is not None: raise OSError(errno_value, "probe denied")
            return SimpleNamespace(st_ino=1)
        return SimpleNamespace(st_ino=1)
    monkeypatch.setattr(os, "getuid", lambda: 65534)
    monkeypatch.setattr(os, "getgid", lambda: 65534)
    monkeypatch.setattr(os, "stat", stat)
    monkeypatch.setattr(os, "open", lambda *_: (_ for _ in ()).throw(OSError(errno_value or 0, "probe denied")))
    monkeypatch.setattr(sys, "argv", ["wrapper", "vm_primary", hashlib.sha256(source.read_bytes()).hexdigest()])
    monkeypatch.setattr(__import__("pathlib"), "Path", FakePath)
    if errno_value in (1,13):
        scope = {}
        exec(prefix, scope)
        assert scope["proof"]["isolation"]["proc_root_errno"] == errno_value
    else:
        with pytest.raises(AssertionError): exec(prefix, {})


def test_postgres_identity_uses_external_postgres_user(monkeypatch) -> None:
    calls = []
    monkeypatch.setattr(sidecars.subprocess, "run", lambda args, **kwargs: calls.append(args) or SimpleNamespace(stdout="999\n999\n1\n2\n1\n2\nboot\n"))
    result = sidecars.postgres_identity("own-primary")
    assert calls[0][:6] == ["docker", "exec", "--user", "postgres", "own-primary", "sh"]
    assert "/proc/self/ns/time" in calls[0][-1] and "/proc/1/ns/time" in calls[0][-1]
    assert result["self_namespaces"] == result["namespaces"]


def test_wrapper_clean_exit_flushes_raw_before_close(tmp_path) -> None:
    import subprocess
    source = tmp_path / "sampler.py"
    source.write_text("print(" + repr(json.dumps({"type": "end", "clean": True})) + ", flush=True)\n")
    wrapper = sidecars.WRAPPER[sidecars.WRAPPER.index("class Tee:"):]
    wrapper = wrapper.replace("/monitor-output/", str(tmp_path) + "/")
    code = "import runpy,sys\nfrom pathlib import Path\nsource=Path(" + repr(str(source)) + ")\nsys.argv=['wrapper','vm_primary']\n" + wrapper
    result = subprocess.run([sys.executable, "-B", "-c", code], capture_output=True, text=True, timeout=5)
    assert result.returncode == 0, result.stderr
    assert json.loads((tmp_path / "vm_primary.jsonl").read_text())["clean"]
    assert result.stderr == ""


def test_cleanup_diagnostics_are_unique_and_keep_original_error(tmp_path) -> None:
    result = {"status": "CLEANED_EXACT_OWNED_RESOURCES", "commands": [["docker", "volume", "rm", "own-volume"]]}
    package.write(tmp_path / "cleanup.json", result)
    original = (tmp_path / "cleanup.json").read_bytes()
    package.write(tmp_path / "cleanup-error-1.json", {"earlier": "preserve"})
    error = OSError("Docker daemon unavailable after successful cleanup")
    for index in (2,3):
        with pytest.raises(RuntimeError, match="Docker daemon unavailable") as caught:
            package.cleanup_error(tmp_path, error, "after-snapshot", result)
        assert caught.value.__cause__ is error
        record = json.loads((tmp_path / f"cleanup-error-{index}.json").read_text())
        assert record["cleanup_result"] == result
        assert "recovery" not in record
    assert (tmp_path / "cleanup.json").read_bytes() == original
    assert json.loads((tmp_path / "cleanup-error-1.json").read_text()) == {"earlier": "preserve"}


def test_cleanup_diagnostic_write_failure_keeps_original_cause(monkeypatch, tmp_path) -> None:
    error = OSError("original cleanup observation unavailable")
    monkeypatch.setattr(package, "write", lambda *_: (_ for _ in ()).throw(OSError("diagnostic disk unavailable")))
    with pytest.raises(RuntimeError, match="original cleanup observation unavailable.*diagnostic disk unavailable") as caught:
        package.cleanup_error(tmp_path, error, "after-snapshot", {"status":"CLEANED"})
    assert caught.value.__cause__ is error

"""Semantic deletion boundaries without a database or physical execution."""
import json
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import c_attempt2_cleanup_r3 as cleanup
import c_freeze_v4_r4 as freeze


def root(catalog="pg_class", oid="10", name="journal_c210.writer_generation"):
    return {"catalog": catalog, "oid": oid, "name": name}


def edge(child, parent, kind="a", catalog="pg_class", parent_catalog="pg_class", subid="0"):
    return [catalog, child, subid, parent_catalog, parent, "0", kind]


def test_intrinsic_constraint_index_type_toast_and_subobjects_have_root_provenance():
    deps = [edge("11", "10", "a", "pg_constraint"),
            edge("12", "11", "i", parent_catalog="pg_constraint"),
            edge("13", "10", "i", "pg_type"),
            edge("14", "13", "i", "pg_type", "pg_type"),
            edge("15", "10", "i"), edge("16", "15", "a"),
            edge("17", "10", "a", "pg_attrdef", subid="2")]
    result = cleanup.closure([root()], deps, [])
    assert not result["blockers"]
    assert len(result["objects"]) == 8
    assert all(item["roots"] == [root()["name"]] for item in result["objects"])
    assert deps[-1] in result["dependency_edges"]


@pytest.mark.parametrize("kind", ["n", "e", "x"])
def test_foreign_dependent_blocks_even_when_its_namespace_could_be_allowed(kind):
    result = cleanup.closure([root()], [edge("11", "10", kind)], [])
    assert len(result["objects"]) == 1
    assert result["blockers"][0]["reason"].startswith("external dependent")


def test_normal_edge_between_intrinsic_objects_is_not_external():
    result = cleanup.closure([root()], [edge("11", "10", "i"), edge("11", "10", "n")], [])
    assert not result["blockers"]


@pytest.mark.parametrize("kind", ["i", "e", "P", "S"])
def test_owner_escalation_outside_closure_blocks(kind):
    result = cleanup.closure([root()], [edge("10", "99", kind)], [])
    assert result["blockers"][0]["reason"].startswith("internal/extension/partition owner")


def test_outgoing_normal_prerequisites_do_not_delete_schema_or_roles():
    result = cleanup.closure([root()], [edge("10", "99", "n", parent_catalog="pg_namespace")], [])
    assert result["objects"] == [{"catalog": "pg_class", "oid": "10", "roots": [root()["name"]]}]
    assert not result["blockers"]


def test_schema_root_does_not_authorize_its_unrelated_contents():
    roots = [root(), root("pg_namespace", "20", "journal_c210_witness")]
    deps = [edge("10", "20", "n", parent_catalog="pg_namespace"),
            edge("99", "20", "n", parent_catalog="pg_namespace")]
    result = cleanup.closure(roots, deps, [])
    assert len(result["blockers"]) == 1
    assert result["blockers"][0]["edge"][1] == "99"


def test_partition_index_and_toast_ownership_is_transitive():
    ownership = [edge("11", "10", "partition"), edge("12", "11", "toast"),
                 edge("13", "12", "index")]
    result = cleanup.closure([root()], [], ownership)
    assert not result["blockers"] and len(result["objects"]) == 4


def test_failed_locked_revalidation_rolls_back_before_drop(monkeypatch):
    statements = []
    class Admin:
        def __enter__(self): return self
        def __exit__(self, *_): pass
    class Quiet:
        def wait(self): pass
    snapshot = {"schemas": [], "functions": [], "journal": [], "roles": []}
    dry = {"status": "PASS", "roots": [], "objects": [], "blockers": []}
    calls = iter([dry, {**dry, "blockers": ["raced dependency"]}])
    monkeypatch.setattr(cleanup, "NamedPg", lambda **_: Admin())
    monkeypatch.setattr(cleanup.historical, "preserved", lambda _: snapshot)
    monkeypatch.setattr(cleanup.previous, "all_relations", lambda _: [])
    monkeypatch.setattr(cleanup, "plan", lambda *_: next(calls))
    monkeypatch.setattr(cleanup, "graph", lambda _: ([], []))
    monkeypatch.setattr(cleanup, "fixtures", lambda: {"status": "PASS", "existing_create_targets": [], "schemas": []})
    monkeypatch.setattr(cleanup, "execute", lambda _, sql: statements.append(sql))
    monkeypatch.setattr(cleanup, "quiescence", lambda _: {"status": "PASS"})
    result = cleanup.cleanup(Quiet())
    assert result["status"] == "BLOCKED" and result["drop_statements"] == []
    assert result["transaction_rolled_back"]
    assert cleanup.CATALOG_LOCK in statements and statements[-1] == "ROLLBACK"
    assert not any(sql.startswith("DROP") for sql in statements)


def test_refused_drop_rolls_back_every_root(monkeypatch):
    statements = []
    class Admin:
        def __enter__(self): return self
        def __exit__(self, *_): pass
    class Quiet:
        def wait(self): pass
    snapshot = {"schemas": [], "functions": [], "journal": [], "roles": []}
    roots = [{**root(), "statement": "DROP TABLE journal_c210.writer_generation RESTRICT"},
             {**root(oid="11"), "statement": "DROP TABLE journal_c210.retired_rows RESTRICT"}]
    dry = {"status": "PASS", "roots": roots, "objects": [], "blockers": []}
    def execute(_, sql):
        statements.append(sql)
        if sql == roots[1]["statement"]:
            raise RuntimeError("dependent objects still exist")
    monkeypatch.setattr(cleanup, "NamedPg", lambda **_: Admin())
    monkeypatch.setattr(cleanup.historical, "preserved", lambda _: snapshot)
    monkeypatch.setattr(cleanup.previous, "all_relations", lambda _: [])
    monkeypatch.setattr(cleanup, "plan", lambda *_: dry)
    monkeypatch.setattr(cleanup, "graph", lambda _: ([], []))
    monkeypatch.setattr(cleanup, "fixtures", lambda: {"status": "PASS", "existing_create_targets": [], "schemas": []})
    monkeypatch.setattr(cleanup, "execute", execute)
    monkeypatch.setattr(cleanup, "quiescence", lambda _: {"status": "PASS"})
    result = cleanup.cleanup(Quiet())
    assert result["status"] == "BLOCKED" and result["drop_statements"] == []
    assert result["rolled_back_statements"] == [roots[0]["statement"]]
    assert statements[-1] == "ROLLBACK" and "COMMIT" not in statements


@pytest.mark.parametrize("writers,prepared", [
    ([["123", "456", "ExclusiveLock"]], []),
    ([[None, "456", "ExclusiveLock"]], [["456", "prepared", "other_database", "postgres"]]),
])
def test_invisible_uncommitted_or_prepared_catalog_write_blocks_before_drop(monkeypatch, writers, prepared):
    statements = []
    class Admin:
        def __enter__(self): return self
        def __exit__(self, *_): pass
        def bound(self, query, values):
            if "pg_locks" in query:
                assert "pid IS DISTINCT FROM pg_backend_pid()" in query
                assert "database=" not in query
                return writers
            assert "pg_prepared_xacts" in query
            return prepared
    class Quiet:
        def wait(self): pass
    snapshot = {"schemas": [], "functions": [], "journal": [], "roles": []}
    dry = {"status": "PASS", "roots": [], "objects": [], "blockers": []}
    monkeypatch.setattr(cleanup, "NamedPg", lambda **_: Admin())
    monkeypatch.setattr(cleanup.historical, "preserved", lambda _: snapshot)
    monkeypatch.setattr(cleanup.previous, "all_relations", lambda _: [])
    monkeypatch.setattr(cleanup, "plan", lambda *_: dry)
    monkeypatch.setattr(cleanup, "graph", lambda _: ([], []))
    monkeypatch.setattr(cleanup, "fixtures", lambda: {"status": "PASS", "existing_create_targets": [], "schemas": []})
    monkeypatch.setattr(cleanup, "execute", lambda _, sql: statements.append(sql))
    result = cleanup.cleanup(Quiet())
    assert result["status"] == "BLOCKED" and result["drop_statements"] == []
    assert result["locked_quiescence"]["status"] == "BLOCKED"
    assert cleanup.CATALOG_LOCK in statements
    assert statements[0] == "BEGIN ISOLATION LEVEL READ COMMITTED"
    assert statements[-1] == "ROLLBACK"
    assert not any(sql.startswith("DROP") for sql in statements)


def test_r4_history_and_readiness_are_append_only(monkeypatch, tmp_path):
    assert freeze.PREFIX == "freeze-v4-r4-"
    assert freeze.MANIFEST.name == "preparation-freeze-v4-r4.json"
    monkeypatch.setattr(freeze, "OUTPUT", tmp_path)
    freeze.save("evidence", {"first": True})
    with pytest.raises(FileExistsError):
        freeze.save("evidence", {})
    assert json.loads((tmp_path / "evidence.json").read_text()) == {"first": True}
    assert freeze.readiness_blockers({"cleanup": {"status": "BLOCKED"}})


def test_historical_corruption_is_a_preseal_blocker(monkeypatch, tmp_path):
    monkeypatch.setattr(freeze, "ROOT", tmp_path)
    monkeypatch.setattr(freeze, "OUTPUT", tmp_path)
    fixture = tmp_path / "fixture"
    fixture.write_text("original")
    expected = freeze.digest(fixture)
    historical = tmp_path / "historical.json"
    historical.write_text(json.dumps({"file_hashes": {"fixture": expected}}))
    sha = freeze.digest(historical)
    historical.with_suffix(".sha256").write_text(sha)
    (tmp_path / (freeze.PREFIX + "baseline.json")).write_text(json.dumps({
        "preexisting_source_sha256": {}, "historical": {
            "historical": {"sha256": sha, "files": {"fixture": expected}}}}))
    assert freeze.historical_validation()["status"] == "PASS"
    fixture.write_text("corrupt")
    checked = freeze.historical_validation()
    assert checked["status"] == "FAIL"
    assert checked["historical"]["historical"]["file_hash_mismatches"] == ["fixture"]
    assert any(item.startswith("historical_validation:") for item in freeze.readiness_blockers({"historical_validation": checked}))


def test_refusal_requires_explicit_message_no_markers_and_exit_two(monkeypatch, tmp_path):
    monkeypatch.setattr(freeze, "ROOT", tmp_path)
    good = {"returncode": 2, "stdout": "explicit --execute-physical-attempt3 required", "performance_started_exists": False}
    assert freeze.refused_without_execution(good, physical=True)
    assert not freeze.refused_without_execution({**good, "stdout": "unrelated crash"}, physical=True)
    assert not freeze.refused_without_execution({**good, "returncode": 0}, physical=True)
    assert not freeze.refused_without_execution({**good, "performance_started_exists": True}, physical=True)
    (tmp_path / "results/2-10c-physical-attempt3").mkdir(parents=True)
    assert not freeze.refused_without_execution(good, physical=True)

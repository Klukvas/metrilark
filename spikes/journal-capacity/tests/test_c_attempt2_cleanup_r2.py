"""Literal cleanup boundary: TOAST proof never authorizes other dependents."""
import json
from pathlib import Path
import sys

import pytest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
import c_attempt2_cleanup_r2 as cleanup
import c_freeze_v4_r3 as freeze


@pytest.mark.parametrize("outside", [
    ["pg_type", "11", "0", "type journal_c210.physical_event"],
    ["pg_constraint", "12", "0", "constraint fixture_pkey"],
    ["pg_class", "13", "0", "index journal_c210.writer_generation_pkey"],
    ["pg_class", "10", "4", "column accepted_at"],
])
def test_nonallowlisted_object_blocks_dry_run(outside) -> None:
    class Admin:
        def bound(self, query, values):
            return [outside] if query == cleanup.GRAPH else []
    result = cleanup.dry_run(Admin(), ["journal_c210", "physical_event", "p", "10"],
                             {"original": [["journal_c210", "physical_event", "p", "10"]],
                              "toast": [], "toast_indexes": []})
    assert result["status"] == "BLOCKED"
    assert result["outside_extended_allowlist"] == [outside]


def test_toast_extension_requires_catalog_parent_namespace_kind_and_owner() -> None:
    queries = []
    class Admin:
        def bound(self, query, values):
            queries.append(query)
            assert values in (["{10}"], ["{10}", "{}"])
            return []
    cleanup.extended_allowlist(Admin(), [["journal_c210", "physical_event", "p", "10"]])
    assert "c.oid=p.reltoastrelid" in queries[0]
    assert "c.relkind='t'" in queries[0] and "n.nspname='pg_toast'" in queries[0]
    assert "c.relowner=p.relowner" in queries[0]
    assert "i.indrelid=t.oid" in queries[1] and "c.relkind='i'" in queries[1]
    assert "c.relowner=p.relowner" in queries[1]


def test_graph_includes_internal_owner_escalation_and_subobjects() -> None:
    assert "FROM pg_depend WHERE deptype IN ('i','e')" in cleanup.GRAPH
    assert "a.objsubid=0 OR e.ss=a.objsubid" in cleanup.GRAPH
    assert "pg_describe_object(a.classid,a.objid,a.objsubid)" in cleanup.GRAPH


def test_frozen_requires_cleanup_and_fresh_setup_pass() -> None:
    live = {name: {"status": "PASS"} for name in ("cleanup", "show", "binary_sessions", "fixtures", "full_seed")}
    live = {**live, "seed_metadata": {"counts": "current"}, "stopped_volumes_preserved": True}
    assert freeze.readiness_blockers(live) == []
    blocked = {**live, "cleanup": {"status": "BLOCKED", "blockers": ["pg_type outside union"]}}
    assert freeze.readiness_blockers(blocked) == ['cleanup: ["pg_type outside union"]']


def test_append_only_output_refuses_overwrite(monkeypatch, tmp_path: Path) -> None:
    monkeypatch.setattr(freeze, "OUTPUT", tmp_path)
    freeze.save("evidence", {"first": True})
    with pytest.raises(FileExistsError):
        freeze.save("evidence", {"first": False})
    assert json.loads((tmp_path / "evidence.json").read_text()) == {"first": True}


def test_toast_index_allowed_while_ordinary_primary_key_index_blocks() -> None:
    graph_rows = [["pg_class", "12", "0", "toast index"],
                  ["pg_class", "13", "0", "index journal_c210.writer_generation_pkey"]]
    class Admin:
        def bound(self, query, values):
            return graph_rows if query == cleanup.GRAPH else []
    result = cleanup.dry_run(Admin(), ["journal_c210", "writer_generation", "r", "10"],
        {"original": [["journal_c210", "writer_generation", "r", "10"]],
         "toast": [["pg_toast", "pg_toast_10", "t", "11"]],
         "toast_indexes": [["pg_toast", "pg_toast_10_index", "i", "12"]]})
    assert result["outside_extended_allowlist"] == [graph_rows[1]]
    assert result["status"] == "BLOCKED"


def test_preserved_runtime_ignores_only_mount_order() -> None:
    before = [{"Id": str(i), "State": {"Running": False},
               "Mounts": [{"Name": "data", "Destination": "/data", "RW": True},
                          {"Type": "bind", "Destination": "/config", "RW": False}]}
              for i in range(3)]
    reordered = [{**row, "Mounts": list(reversed(row["Mounts"]))} for row in reversed(before)]
    assert freeze.preserved_stopped_runtime(before, reordered)
    changed = [{**reordered[0], "Mounts": [{"Name": "foreign"}]}, *reordered[1:]]
    assert not freeze.preserved_stopped_runtime(before, changed)
    running = [{**reordered[0], "State": {"Running": True}}, *reordered[1:]]
    assert not freeze.preserved_stopped_runtime(before, running)
    replaced = [{**reordered[0], "Id": "foreign"}, *reordered[1:]]
    assert not freeze.preserved_stopped_runtime(before, replaced)

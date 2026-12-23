"""Reclassify the first recorded engine counterexample, preserving its ERROR provenance.

Reads existing small metadata/command records only; never touches a running DB.
The initial runner stopped at a nonzero backup restore and classified it ERROR.
The source metadata proves a valid counterexample to the ADR configuration.
"""

from __future__ import annotations

import json
from harness import ROOT, Manifest


def recover() -> None:
    original = ROOT / "results/backup"
    output = ROOT / "results/backup-baseline"
    metadata_path = original / "backup/masked-metadata-example.json"
    command_path = original / "backup/restore.json"
    fresh_volume_path = original / "backup/restore-config-init.json"
    metadata = json.loads(metadata_path.read_text())
    restored = json.loads(command_path.read_text())
    fresh = json.loads(fresh_volume_path.read_text())
    assert "'[masked]'" in metadata["query"]
    assert restored["exit_code"] == 1 and "code: 376" in restored["stderr"].lower()
    assert fresh["target_absent_before_create"] is True
    manifest = Manifest(output)
    manifest.metadata.update(
        {
            "original_harness_status": "ERROR",
            "reclassification": "valid engine counterexample, raw ERROR run retained",
            "source_config": "config/server.xml",
            "initial_manifest": str((original / "manifest.json").relative_to(ROOT)),
        }
    )
    manifest.record(
        "backup-masking-compatibility",
        "REFUTED",
        "global masking leaves restorable UUID/Enum/timezone literals in backup metadata",
        {
            "query": metadata["query"],
            "restore_exit": 1,
            "server_code": 376,
            "fresh_own_volume": fresh["target_inspect"],
            "original_backup_not_deleted": True,
        },
        evidence=[
            str(path.relative_to(ROOT))
            for path in [
                metadata_path,
                command_path,
                fresh_volume_path,
                original / "manifest.json",
            ]
        ],
    )


if __name__ == "__main__":
    recover()

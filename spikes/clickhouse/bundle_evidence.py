"""Package explicitly selected experiment records and their raw evidence closure.

Never chooses an older PASS automatically and never removes original runs.
Large intermediate runs may be moved to ignored runtime only after this bundle
records their provenance. Selection is a reviewed mapping: test ID -> manifest.
"""

from __future__ import annotations

import argparse
import json
from pathlib import Path
from typing import Any

from harness import REQUIRED, ROOT, Manifest, digest

REFERENCE_FIELDS = frozenset(
    {
        "evidence",
        "raw_evidence",
        "response_path",
        "initial_manifest",
        "create_command_evidence",
    }
)


class Bundle:
    def __init__(self, output: Path) -> None:
        self.manifest = Manifest(output)
        self.output = output
        self.copied: dict[str, str] = {}
        self.provenance: list[dict[str, Any]] = []

    def copy(self, reference: str) -> str:
        path = Path(reference)
        path = path.resolve() if path.is_absolute() else (ROOT / path).resolve()
        if not path.is_relative_to(ROOT) or not path.is_file():
            raise ValueError(f"missing/out-of-scope raw evidence: {reference}")
        original = str(path.relative_to(ROOT))
        if original in self.copied:
            return self.copied[original]
        if path.suffix in {".key", ".age", ".qcow2", ".raw", ".tar"}:
            raise ValueError(
                "private identities/ciphertext/VM/dataset files cannot enter evidence bundle"
            )
        destination = self.output / "raw" / original
        destination.parent.mkdir(parents=True, exist_ok=True)
        final = str(destination.relative_to(ROOT))
        self.copied[original] = final
        source = path.read_bytes()
        if path.suffix == ".json":
            document = self.remap(json.loads(source))
            packed = (json.dumps(document, indent=2, sort_keys=True) + "\n").encode()
        else:
            packed = source
        destination.write_bytes(packed)
        self.provenance.append(
            {
                "source": original,
                "source_sha256": digest(source),
                "packed": final,
                "packed_sha256": digest(packed),
                "reference_paths_only_rewritten": path.suffix == ".json",
            }
        )
        return final

    def remap(self, value: Any, field: str | None = None) -> Any:
        if isinstance(value, dict):
            return {key: self.remap(content, key) for key, content in value.items()}
        if isinstance(value, list):
            return [self.remap(content, field) for content in value]
        if isinstance(value, str) and field in REFERENCE_FIELDS:
            return self.copy(value)
        return value

    def select(self, selection: dict[str, str]) -> None:
        sources = {}
        for identifier, reference in selection.items():
            if identifier not in REQUIRED:
                raise ValueError(f"unknown experiment ID {identifier}")
            source_path = (ROOT / reference).resolve()
            if not source_path.is_relative_to(ROOT):
                raise ValueError("manifest must belong to this spike")
            document = json.loads(source_path.read_text())
            record = document["results"][identifier]
            # Unexecuted statuses must never be silently replaced by an older green record.
            remapped = self.remap(record)
            self.manifest.record(
                identifier,
                record["status"],
                record["expected"],
                remapped["observed"],
                blocker=record.get("blocker"),
                evidence=remapped.get("evidence", []),
            )
            self.manifest.results[identifier] = {
                **remapped,
                "selected_from": reference,
                "source_manifest_sha256": digest(source_path.read_bytes()),
            }
            sources[reference] = {
                key: value
                for key, value in document.items()
                if key not in {"results", "required"}
            }
        for identifier, profile in REQUIRED.items():
            if identifier not in self.manifest.results:
                self.manifest.record(
                    identifier,
                    "NOT_RUN_PARENT_GATE" if profile != "functional" else "BLOCKED",
                    "actual required experiment",
                    None,
                    blocker="parent resource gate"
                    if profile != "functional"
                    else "no completed selected experiment",
                )
        self.manifest.metadata.update(
            {
                "selection_is_explicit": selection,
                "source_metadata": sources,
                "raw_provenance": self.provenance,
                "intermediate_runs_removed": False,
            }
        )
        self.manifest.save()


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--selection", type=Path, required=True)
    parser.add_argument("--output", type=Path, required=True)
    arguments = parser.parse_args()
    output = arguments.output.resolve()
    if not output.is_relative_to(ROOT):
        parser.error("output must stay in spike")
    selection = json.loads(arguments.selection.read_text())
    Bundle(output).select(selection)


if __name__ == "__main__":
    main()

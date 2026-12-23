"""Verified experiment facts survive later incomplete stages and cleanup errors."""
from __future__ import annotations

import json
import hashlib
import os
import tempfile
import stat
from pathlib import Path
from typing import Any, NoReturn

from harness import ROOT
from vm.control import PROFILE_IDS, Blocked, Refuted
from vm.lifecycle import stop_safe_cleanup, evidence_write_target


def evidence_directory(directory: Path) -> Path:
    absolute=directory.absolute()
    resolved=absolute.resolve()
    if not resolved.is_relative_to(ROOT) or resolved == ROOT:
        raise Blocked("experiment checkpoints must stay inside the owned spike ROOT")
    for component in (absolute,*absolute.parents):
        if component == ROOT:
            break
        if component.is_symlink():
            raise Blocked("evidence directory must not traverse symlinks")
    return resolved


def owned_bytes(path: Path) -> bytes:
    try:
        descriptor=os.open(path,os.O_RDONLY|os.O_NOFOLLOW|os.O_NONBLOCK)
    except OSError as error:
        raise Blocked("owned proof/checkpoint is missing or unreadable: "+str(error)) from error
    with os.fdopen(descriptor,"rb") as source:
        attributes=os.fstat(source.fileno())
        if (not stat.S_ISREG(attributes.st_mode) or attributes.st_uid != os.getuid()
                or attributes.st_nlink != 1):
            raise Blocked("proof/checkpoint must be a regular exclusively owned file")
        return source.read()


def checkpoint_path(directory: Path, identifier: str) -> Path:
    if identifier not in PROFILE_IDS:
        raise Blocked("unknown experiment fact identifier")
    resolved = evidence_directory(directory)
    return resolved / f"{identifier}-checkpoint.json"


def validate(document: dict[str, Any], identifier: str, *, directory: Path) -> dict[str, Any]:
    directory=evidence_directory(directory)
    store=directory/"immutable-facts"
    if (document.get("evidence_directory") != str(directory.relative_to(ROOT))
            or document.get("immutable_store") != str(store.relative_to(ROOT)) or store.is_symlink()):
        raise Blocked("checkpoint/proof store is not bound to this evidence directory")
    if (document.get("identifier") != identifier or document.get("status") not in
            {"PASS", "REFUTED", "MEASURED_UNQUANTIFIED"} or not isinstance(document.get("observed"), dict)
            or not document["observed"]
            or not isinstance(document.get("proofs"), list) or not document["proofs"]):
        raise Blocked("experiment checkpoint lacks a verified observation/proof set")
    if (document["status"] == "MEASURED_UNQUANTIFIED"
            and document["observed"].get("claim_not_validated") is not True):
        raise Blocked("unquantified fact must retain claim_not_validated=true")
    if (document["status"] in {"PASS", "MEASURED_UNQUANTIFIED"}
            and document["observed"].get("measurement_complete") is not True):
        raise Blocked("positive scientific fact requires completed measurement")
    if identifier == "fsync-powercut" and document["status"] == "PASS":
        digests: list[str]=[]
        sensitivity=load_checkpoint(directory,"powercut-negative-control",digest_out=digests)
        if sensitivity is None or sensitivity["status"] != "PASS":
            raise Blocked("positive durability PASS requires a currently verified sensitivity proof")
        expected=[{"identifier":"powercut-negative-control","required_status":"PASS",
                   "checkpoint":str(checkpoint_path(directory,"powercut-negative-control").relative_to(ROOT)),
                   "sha256":digests[0]}]
        if document.get("dependencies") != expected:
            raise Blocked("positive durability PASS lacks its declared sensitivity dependency")
    binary_proofs = []
    completion_documents = []
    for proof in document["proofs"]:
        if not isinstance(proof, dict):
            raise Blocked("checkpoint proof lacks immutable size/hash metadata")
        relative=Path(proof["path"])
        path=ROOT/relative
        if (relative.is_absolute() or ".." in relative.parts or path.parent != store
                or path.is_symlink() or path.resolve() != path):
            raise Blocked("checkpoint proof must be in this exact owned immutable store")
        provenance=Path(proof["source_path"])
        if provenance.is_absolute() or ".." in provenance.parts or not (ROOT/provenance).is_relative_to(directory):
            raise Blocked("checkpoint proof provenance is outside this evidence directory")
        data = owned_bytes(path)
        if len(data) != proof.get("bytes") or hashlib.sha256(data).hexdigest() != proof.get("sha256"):
            raise Blocked("immutable checkpoint proof size/hash changed")
        if not data and path.suffix != ".rowbinary":
            raise Blocked("empty non-RowBinary proof cannot establish a fact")
        if path.suffix == ".rowbinary":
            binary_proofs.append((proof,data))
        if path.suffix == ".json":
            parsed = json.loads(data)
            if not parsed:
                raise Blocked("empty JSON cannot prove an experiment fact")
            completion_documents.append(parsed)
    for proof,data in binary_proofs:
        identifier_value=proof.get("verified_rowbinary_query_id")
        if not isinstance(identifier_value,str) or not any(
                isinstance(value,dict) and value.get("response_path") == proof.get("source_path")
                and verified_completion(value,identifier_value,data) for value in completion_documents):
            raise Blocked("RowBinary proof lost its exact verified completion/body binding")
    return document


def verified_empty_completion(document: Any, identifier: str) -> bool:
    return verified_completion(document,identifier,b"")


def verified_completion(document: Any, identifier: str, body: bytes) -> bool:
    return (isinstance(document, dict) and document.get("query_id") == identifier and document.get("status") == 200
            and document.get("classification") == "VERIFIED_QUERY_FINISH"
            and document.get("transport_complete") is True and document.get("body_bytes") == len(body)
            and document.get("body_sha256") == hashlib.sha256(body).hexdigest()
            and document.get("completion") == [{"query_id": identifier, "type": "QueryFinish", "exception_code": 0}])


def immutable_json(path: Path, value: Any) -> None:
    if not value:
        raise Blocked("immutable JSON proof must be nonempty and inside ROOT")
    data = (json.dumps(value, indent=2, sort_keys=True) + "\n").encode()
    atomic_new(path, data)


def atomic_new(path: Path, data: bytes) -> None:
    path=evidence_write_target(path)
    descriptor, name = tempfile.mkstemp(prefix=".proof-", dir=path.parent)
    temporary = Path(name)
    try:
        with os.fdopen(descriptor, "wb") as output:
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        os.link(temporary, path)  # No replacement of any earlier/foreign proof.
    finally:
        with stop_safe_cleanup():
            temporary.unlink(missing_ok=True)


def snapshot_proofs(directory: Path, proofs: list[Path], proof_digests: dict[str,str] | None = None) -> list[dict[str, Any]]:
    directory=evidence_directory(directory)
    material = []
    documents = []
    for source in proofs:
        path = source.absolute()
        if path.is_symlink() or path.resolve() != path or not path.is_relative_to(directory):
            raise Blocked("checkpoint source proof is outside its own evidence directory or traverses symlinks")
        data = owned_bytes(path)
        expected=(proof_digests or {}).get(str(path.relative_to(ROOT)))
        if expected is not None and hashlib.sha256(data).hexdigest() != expected:
            raise Blocked("retained proof bytes changed after verified observation")
        if path.suffix == ".json":
            parsed = json.loads(data)
            if not parsed:
                raise Blocked("empty JSON value cannot prove an experiment fact")
            documents.append(parsed)
        elif path.suffix == ".jsonl":
            if not data.strip() or any(not json.loads(line) for line in data.splitlines()):
                raise Blocked("empty JSONL cannot prove an experiment fact")
        material.append((path, data))
    store = directory / "immutable-facts"
    if store.is_symlink() or not store.resolve().is_relative_to(ROOT):
        raise Blocked("immutable proof store must remain inside its owned ROOT")
    evidence_write_target(store).mkdir(exist_ok=True)
    snapshots = []
    for path, data in material:
        completion = None
        if path.suffix == ".rowbinary":
            for document in documents:
                if (isinstance(document, dict)
                        and document.get("response_path") == str(path.relative_to(ROOT))
                        and isinstance(document.get("query_id"), str)
                        and verified_completion(document, document["query_id"],data)):
                    completion = document["query_id"]
                    break
            if not completion:
                raise Blocked("RowBinary proof lacks matching verified completion/body metadata")
        elif not data:
            raise Blocked("empty non-RowBinary proof cannot establish a fact")
        digest = hashlib.sha256(data).hexdigest()
        target = store / f"{digest}{path.suffix}"
        if target.exists():
            if target.is_symlink() or owned_bytes(target) != data:
                raise Blocked("immutable proof collision or corruption")
        else:
            atomic_new(target, data)
        snapshots.append({"path": str(target.relative_to(ROOT)), "source_path":str(path.relative_to(ROOT)),
                          "bytes": len(data), "sha256": digest,
                          "verified_rowbinary_query_id":completion,
                          "verified_empty_rowbinary_query_id": completion if not data else None})
    return snapshots


def load_checkpoint(directory: Path, identifier: str, *, digest_out: list[str] | None = None) -> dict[str, Any] | None:
    if digest_out is not None:
        digest_out.clear()
    path = checkpoint_path(directory, identifier)
    if path.is_symlink():
        raise Blocked("canonical checkpoint must not be a symlink")
    if not path.exists():
        return None
    data=owned_bytes(path)
    document=validate(json.loads(data),identifier,directory=directory)
    if digest_out is not None:
        digest_out.append(hashlib.sha256(data).hexdigest())
    return document


def checkpoint(directory: Path, identifier: str, status: str, observed: dict,
               proofs: list[Path], *, proof_digests: dict[str,str] | None = None) -> dict[str, Any]:
    prior = load_checkpoint(directory, identifier)
    if prior is not None:
        if prior["observed"].get("measurement_complete") is True:
            return prior  # Completed scientific observations are immutable.
        if prior["status"] == "REFUTED" and not (
                status == "REFUTED" and observed.get("measurement_complete") is True):
            return prior  # Only completed REFUTED enrichment may replace a partial fact.
    directory=evidence_directory(directory)
    dependencies=[]
    if identifier == "fsync-powercut" and status == "PASS":
        digests: list[str]=[]
        sensitivity=load_checkpoint(directory,"powercut-negative-control",digest_out=digests)
        if sensitivity is None or sensitivity["status"] != "PASS":
            raise Blocked("positive durability PASS requires verified sensitivity proof")
        dependencies=[{"identifier":"powercut-negative-control","required_status":"PASS",
                       "checkpoint":str(checkpoint_path(directory,"powercut-negative-control").relative_to(ROOT)),
                       "sha256":digests[0]}]
    document = validate({"identifier": identifier, "status": status, "observed": observed,"dependencies":dependencies,
                         "evidence_directory":str(directory.relative_to(ROOT)),
                         "immutable_store":str((directory/"immutable-facts").relative_to(ROOT)),
                         "proofs": snapshot_proofs(directory, proofs,proof_digests)}, identifier,directory=directory)
    target = checkpoint_path(directory, identifier)
    evidence_write_target(target)
    descriptor, name = tempfile.mkstemp(prefix=".verified-fact-", dir=target.parent)
    temporary = Path(name)
    try:
        with os.fdopen(descriptor, "w") as output:
            output.write(json.dumps(document, indent=2, sort_keys=True) + "\n")
            output.flush()
            os.fsync(output.fileno())
        os.replace(temporary, target)
    finally:
        with stop_safe_cleanup():
            if temporary.exists():
                temporary.unlink()
    return document


def refute(directory: Path, identifier: str, observed: dict, proofs: list[Path],
           *, proof_digests: dict[str,str] | None = None) -> NoReturn:
    try:
        checkpoint(directory, identifier, "REFUTED", {"measurement_complete": True, **observed}, proofs,
                   proof_digests=proof_digests)
    except Exception as error:
        if load_checkpoint(directory, identifier) is not None:
            raise  # A successful replace followed by IO failure is still a committed fact.
        raise Blocked(f"initial counterexample proof commit incomplete: {error}") from error
    raise Refuted(json.dumps(observed, sort_keys=True))


def retain_after_error(fact: dict[str, Any], error: BaseException) -> dict[str, Any]:
    return {**fact["observed"], "subsequent_execution": {
        "status": "BLOCKED", "error": str(error), "error_type": type(error).__name__,
        "prior_verified_fact_preserved": True, "measurement_complete": fact["observed"].get("measurement_complete", False)}}


def resolve_result(directory: Path, identifier: str, *, error: BaseException | None = None,
                   diagnostics: dict | None = None,
                   fact_out: list[dict[str, Any]] | None = None) -> tuple[str, dict, str | None]:
    """The only projection from durable scientific facts to an official result."""
    observed: dict[str, Any]
    if fact_out is not None:
        fact_out.clear()
    try:
        fact = load_checkpoint(directory, identifier)
    except Exception as validation_error:
        # Describe the rejected request lexically. Re-entering checkpoint_path
        # would repeat the same failed ownership check and suppress BLOCKED.
        requested=directory/f"{identifier}-checkpoint.json"
        try:
            description=str(requested.relative_to(ROOT))
        except ValueError:
            description="rejected checkpoint path outside spike ROOT"
        observed = {"checkpoint_unverifiable": True, "classification": "UNVERIFIABLE_CHECKPOINT",
                    "validation_error": str(validation_error), "error_type": type(validation_error).__name__,
                    "checkpoint_preserved": description}
        if diagnostics:
            observed["diagnostics"] = diagnostics
        return "BLOCKED", observed, "checkpoint proof is unverifiable: " + str(validation_error)
    if fact is None:
        reason = str(error) if error is not None else "experiment has no committed scientific fact"
        observed = {"error": reason, "error_type": type(error).__name__ if error is not None else "Incomplete"}
        status, blocker = "BLOCKED", reason
    else:
        if fact_out is not None:
            fact_out.append(fact)
        observed = retain_after_error(fact, error) if error is not None else dict(fact["observed"])
        status, blocker = fact["status"], None
    if diagnostics:
        observed = {**observed, "diagnostics": diagnostics}
    return status, observed, blocker

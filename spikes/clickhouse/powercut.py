"""Gated private-VM durability experiment; a container restart is insufficient."""
from __future__ import annotations

import hashlib
import json
import re
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path, PurePosixPath
from typing import Any

from harness import ROOT, Client, Manifest, Reply, stamp
from vm.bootstrap import prepare
from vm.control import (ACK_FAULT_BOUND_NS, MAX_FAULT_ATTEMPTS, PROFILE_IDS, RUNTIME,
                        TABLES, Blocked, Refuted, append_receipt as record_receipt, compare_receipts,
                        fault_is_timely, percentile95, require_gate, scheduled_coverage)
from vm.fixture import Row, create, effective_fsync, effective_guards, prepare_row, ttl_window
from vm.guest import Guest
from vm.lifecycle import (OwnerStopped, private_directory, termination_signals, write_owned_json,
                          prefer_failure, raise_if_stopped)
from vm.lifecycle import evidence_write_target, write_evidence_bytes, write_evidence_text
from vm.negative_control import SIZE as NEGATIVE_CONTROL_BYTES
from vm.recovery import (verified_rowbinary, worker_broken_script, worker_data_paths, validate_table_check,
                         verified_pair, required_recovery_proofs)
from vm.facts import checkpoint, checkpoint_path, immutable_json, refute, resolve_result

REPETITIONS = 3
SAMPLES_PER_BLOCK = 30
EXPECTED = {
    "fsync-powercut": "all acknowledged RowBinary content survives 3 cuts at each worker-table placement; detached/broken empty",
    "powercut-negative-control": "unsynced same-filesystem control loses dirty content after a guest memory-loss fault",
    "fsync-throughput": "measure ON/OFF ABBA cost at the same 2 INSERT/s schedule; no numeric negligible-cost criterion exists",
}


class ExpiredSlot(RuntimeError):
    def __init__(self, observed: float) -> None:
        self.observed = observed


class PublicationFailure(RuntimeError):
    """Evidence was retained but one or more publication destinations failed."""


def progress(message: str) -> None:
    try:
        print(message, flush=True)
    except OSError:
        pass  # Progress is not evidence. OwnerStopped/BaseException still propagates.


def save(path: Path, value: Any) -> None:
    write_evidence_text(path,json.dumps(value, indent=2, sort_keys=True) + "\n")


def append_receipt(path: Path, value: dict) -> None:
    record_receipt(evidence_write_target(path),value)


def save_manifest(manifest: Manifest) -> None:
    evidence_write_target(Path(manifest.directory))
    manifest.save()


def ready(client: Client) -> None:
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        raise_if_stopped()
        try:
            if client.scalar("SELECT 1", timeout=5) == "1":
                return
        except (OSError, RuntimeError):
            raise_if_stopped()
            time.sleep(1)
    raise Blocked("guest booted but ClickHouse HTTP did not become ready")


def recovery(client: Client, guest: Guest, receipts: list[dict], *, baseline_uncertain: bool = False,
             raw_evidence: Path | None = None, response_evidence: Path | None = None,
             fact_directory: Path | None = None, adjudicate: bool = True,
             baseline_proofs: list[Path] | None = None,
             health_baseline_uncertain: bool | None = None) -> dict:
    raise_if_stopped()
    if raw_evidence is None and response_evidence is None:
        raise Blocked("recovery requires an explicit owned response evidence directory")
    response_directory = raw_evidence if raw_evidence is not None else response_evidence
    assert response_directory is not None
    response_directory = evidence_write_target(response_directory)
    response_directory.mkdir(parents=True, exist_ok=True)
    fact_directory = fact_directory or response_directory
    baseline_proofs = baseline_proofs or []
    health_uncertain = baseline_uncertain if health_baseline_uncertain is None else health_baseline_uncertain
    parts = []
    ttl_validity = ttl_window(client, receipts)
    checked_rows = 0
    verified_reads = []
    for receipt in receipts:
        key = receipt["table"], receipt["id"]
        row = receipt["row"]
        read_proofs: list[Path] = []
        data = verified_rowbinary(client, row, response_directory, proofs_out=read_proofs)
        binding=verified_pair(row.table,row.identifier,read_proofs)
        verified_reads.append(binding)
        if data != read_proofs[0].read_bytes():
            raise Blocked("recovery comparison bytes differ from the exact verified proof")
        # Adjudicate this verified response before attempting any later read. A
        # later transport/log error must never erase a known valid-chain mismatch.
        try:
            compare_receipts([receipt], {key: data} if data else {})
        except Refuted as error:
            if baseline_uncertain:
                raise Blocked("invalid-fault baseline cannot establish acknowledged-content loss") from error
            if not adjudicate:
                raise
            if len(read_proofs) != 2:
                raise Blocked("counterexample lacks immutable verified read/completion proof") from error
            expected = response_directory / f"expected-{uuid.uuid4().hex}.json"
            immutable_json(expected, {key: value for key, value in receipt.items() if key != "row"})
            refute(fact_directory, "fsync-powercut", {"verdict": "REFUTED", "kind": "verified_ack_content_loss",
                   "failure": str(error), "table": row.table, "id": row.identifier}, [expected, *read_proofs, *baseline_proofs],
                   proof_digests={binding["response_path"]:binding["body_sha256"],binding["metadata_path"]:binding["completion_sha256"]})
        checked_rows += 1
    observation = {"acknowledged_rows_checked": checked_rows, "content_matches": True}
    guards = effective_guards(client)
    for receipt in receipts:
        observed_parts = client.rows("SELECT name,active,rows,bytes_on_disk FROM system.parts "
                                     "WHERE database='powercut' AND table={table:String} AND partition_id={partition:String}",
                                     params={"table": receipt["table"], "partition": receipt["partition_id"]})
        active = [part for part in observed_parts if part["active"]]
        if len(active) != 1 or active[0]["rows"] != 1:
            raise Blocked("acknowledged content intact, but isolated partition/part identity is uncertain: "
                          + json.dumps(observed_parts))
        parts.append({"table": receipt["table"], "partition_id": receipt["partition_id"],
                      "active_part": active[0], "replaced_or_inactive_parts": [part for part in observed_parts if not part["active"]]})
    detached = client.rows("SELECT database,table,name,reason FROM system.detached_parts WHERE database='powercut'")
    for row in detached:
        if (row.get("database") != "powercut" or row.get("table") not in TABLES
                or not isinstance(row.get("name"), str) or not row["name"] or not isinstance(row.get("reason"), str)):
            raise Blocked("detached observation is not a definitive scoped worker part")
        adjudicate_worker_damage("detached_part", row, response_directory, baseline_uncertain=health_uncertain,
                                 fact_directory=fact_directory, adjudicate=adjudicate, baseline_proofs=baseline_proofs)
    paths = worker_data_paths(client)
    scan = json.loads(guest.ssh(worker_broken_script(paths)))
    if (not isinstance(scan, dict) or not isinstance(scan.get("verified_base_paths"), list)
            or not isinstance(scan.get("broken_paths"), list)):
        raise Blocked("worker directory probe shape is inconclusive")
    broken = scan["broken_paths"]
    for path in broken:
        if (not isinstance(path, str) or not PurePosixPath(path).name.startswith("broken")
                or not any(PurePosixPath(path).parent == PurePosixPath(base) / "detached"
                           for base in scan["verified_base_paths"] if base in paths)):
            raise Blocked("physical broken-part observation is outside a verified worker directory")
        adjudicate_worker_damage("physical_broken_path", {"path": path, "verified_worker_paths": paths},
                                 response_directory, baseline_uncertain=health_uncertain,
                                 fact_directory=fact_directory, adjudicate=adjudicate, baseline_proofs=baseline_proofs)
    if scan["verified_base_paths"] != paths or scan.get("errors"):
        raise Blocked("worker data directories were not explicitly verified accessible")
    checks = {}
    for table in TABLES:
        rows = client.rows(f"CHECK TABLE powercut.{table}")
        try:
            validate_table_check(table, rows, baseline_uncertain=health_uncertain)
        except Refuted as error:
            if not adjudicate:
                raise
            proof = response_directory / f"negative-check-{uuid.uuid4().hex}.json"
            immutable_json(proof, {"table": table, "rows": rows, "query": f"CHECK TABLE powercut.{table}"})
            refute(fact_directory, "fsync-powercut", {"verdict": "REFUTED", "kind": "negative_worker_check",
                   "failure": str(error), "table": table, "rows": rows}, [proof, *baseline_proofs])
        checks[table] = rows
    return {**observation, "parts": parts, "effective_guards": guards, "ttl_validity": ttl_validity,
            "verified_reads":verified_reads,
            "worker_directory_probe": scan,
            "worker_data_paths": paths,
            "detached": detached, "broken_paths": broken, "table_checks": checks}


def unrelated_damage(client: Client) -> dict:
    try:
        rows=client.rows("SELECT database,table,name,reason FROM system.detached_parts WHERE database!='powercut'")
        return {"unrelated_detached_parts":rows,"worker_fsync_verdict_affected":False}
    except Exception as error:
        raise_if_stopped()
        return {"unrelated_damage_observation_error":str(error),"worker_fsync_verdict_affected":False}


def adjudicate_worker_damage(kind: str, proof: dict, directory: Path, *, baseline_uncertain: bool,
                            fact_directory: Path | None = None, adjudicate: bool = True,
                            baseline_proofs: list[Path] | None = None) -> None:
    record = {"kind": kind, "proof": proof, "baseline_uncertain": baseline_uncertain,
              "classification": "INCONCLUSIVE_INVALID_BASELINE" if baseline_uncertain else "VERIFIED_WORKER_DAMAGE"}
    message = json.dumps(record, sort_keys=True)
    if baseline_uncertain:
        append_receipt(directory / "worker-damage.jsonl", record)
        raise Blocked(message)
    if not adjudicate:
        append_receipt(directory / "worker-damage.jsonl", record)
        raise Refuted(message)
    proof_path = directory / f"worker-damage-{uuid.uuid4().hex}.json"
    immutable_json(proof_path, record)
    refute(fact_directory or directory, "fsync-powercut", {"verdict": "REFUTED", **record},
           [proof_path, *(baseline_proofs or [])])


def reboot(guest: Guest, client: Client, before: str) -> str:
    guest.boot()
    ready(client)
    after = guest.boot_id()
    if before == after:
        raise Blocked("guest boot_id did not change; memory-loss injection was not established")
    return after


def insert_ack(client: Client, row: Row, guest: Guest, receipt_path: Path,
               before: str, repetition: int, placement: str) -> dict:
    receipt = {"type": "insert_ack", "table": row.table, "id": row.identifier,
               "partition_id": row.partition_id, "partition_isolated_before_insert": True,
               "fixture_day": row.params["day"], "fixture_day_is_guest_utc_future": True,
               "row_binary_sha256": hashlib.sha256(row.payload).hexdigest(),
               "boot_id": before, "repetition": repetition, "placement": placement,
               "columns": list(row.columns)}
    reply = synchronous_insert(client, row, receipt_path.parent)
    receipt = {**receipt, "query_id": reply.query_id, "http_status": reply.status,
               "ack_monotonic_ns": reply.ack_monotonic_ns, "ack_utc": stamp()}
    append_receipt(receipt_path, receipt)
    # No HTTP/SSH/QMP, part lookup or unrelated write may follow the target ACK.
    return {**receipt, "row": row}


def synchronous_insert(client: Client, row: Row, evidence: Path, *, deadline: float | None = None) -> Reply:
    raise_if_stopped()
    checked = time.monotonic()
    if deadline is not None and checked >= deadline:
        raise ExpiredSlot(checked)  # No request or evidence allocation has occurred.
    reply = client.query(row.insert, payload=row.payload, check=False,
                         settings={"async_insert": 0, "wait_for_async_insert": 1, "wait_end_of_query": 1})
    if reply.status != 200 or reply.data != b"" or reply.ack_monotonic_ns is None:
        body_path = evidence / f"protocol-inconclusive-{uuid.uuid4().hex}.response"
        write_evidence_bytes(body_path,reply.data)
        append_receipt(evidence / "protocol-inconclusive.jsonl", {
            "query_id": reply.query_id, "http_status": reply.status,
            "body_bytes": len(reply.data), "body_sha256": hashlib.sha256(reply.data).hexdigest(),
            "response_path": str(body_path.relative_to(ROOT)), "classification": "PROTOCOL_INCONCLUSIVE",
            "fault_issued": False, "expected": "HTTP200 with exactly empty body after wait_end_of_query=1"})
        raise Blocked("INSERT success was not an empty synchronous HTTP200 completion; no ACK/fault claimed")
    return reply


def positive(client: Client, guest: Guest, evidence: Path, columns: dict,
             *, sensitivity_proven: bool) -> dict:
    raise_if_stopped()
    receipts: list[dict] = []
    cycles = []
    receipt_path = evidence / "ack-receipts.jsonl"
    next_identifier = 1
    base_date = datetime.now(timezone.utc).date()
    valid_cycles = 0
    invalid_anomaly = False
    total_acks = 0
    recovery_proofs: list[Path] = []
    recovery_digests: dict[str,str] = {}
    for repetition in range(REPETITIONS):
        for final_table in TABLES:
            for attempt in range(MAX_FAULT_ATTEMPTS):
                raise_if_stopped()
                before = guest.boot_id()
                order = [table for table in TABLES if table != final_table] + [final_table]
                rows = [prepare_row(client, columns, table, next_identifier + index, guest.run_id, base_date)
                        for index, table in enumerate(order)]
                next_identifier += len(rows)
                guards_before = effective_guards(client)
                ownership = guest.verify_owned()
                trial_receipts = []
                for row in rows:
                    receipt = insert_ack(client, row, guest, receipt_path, before, repetition, final_table)
                    trial_receipts.append(receipt)
                    total_acks += 1
                raise_if_stopped()
                fault = guest.hard_cut(verified=True)
                timely = fault_is_timely(receipt["ack_monotonic_ns"], fault)
                fault = {**fault, "ack_to_fault_ns": fault["confirmed_dead_monotonic_ns"] - receipt["ack_monotonic_ns"],
                         "ack_to_signal_lower_bound_ns": fault["kill_call_before_monotonic_ns"] - receipt["ack_monotonic_ns"],
                         "ack_to_signal_upper_bound_ns": fault["kill_call_after_monotonic_ns"] - receipt["ack_monotonic_ns"],
                         "validity_bound_ns": ACK_FAULT_BOUND_NS, "test_validity": "VALID" if timely else "INVALID_OVERDUE",
                         "boot_before": before, "placement": final_table, "repetition": repetition, "attempt": attempt}
                append_receipt(evidence / "faults.jsonl", fault)
                after = reboot(guest, client, before)
                if timely:
                    checked = recovery(client, guest, receipts + trial_receipts, baseline_uncertain=False,
                                       health_baseline_uncertain=invalid_anomaly,
                                       response_evidence=evidence / "verified-recovery", fact_directory=evidence,
                                       baseline_proofs=[evidence / "faults.jsonl", receipt_path,
                                                        evidence / "test-validity-policy.json"])
                    recovery_proofs.extend(required_recovery_proofs(checked,receipts+trial_receipts))
                    for binding in checked["verified_reads"]:
                        recovery_digests[binding["response_path"]]=binding["body_sha256"]
                        recovery_digests[binding["metadata_path"]]=binding["completion_sha256"]
                    receipts = receipts + trial_receipts
                else:
                    diagnostic = evidence / f"invalid-attempt-{uuid.uuid4().hex}"
                    evidence_write_target(diagnostic).mkdir()
                    try:
                        checked = recovery(client, guest, receipts + trial_receipts, baseline_uncertain=True,
                                           raw_evidence=diagnostic, fact_directory=evidence, adjudicate=False)
                    except Exception as error:
                        raise_if_stopped()
                        checked = {"classification": "INCONCLUSIVE_INVALID_FAULT", "anomaly": str(error),
                                   "official_refutation": False}
                        invalid_anomaly = True
                        # Never assume an uncertain ACK set survived, and never carry
                        # invalid-trial ACKs into a later valid-trial adjudication.
                        receipts = []
                    save(diagnostic / "diagnostic.json", checked)
                cycles.append({**fault, "boot_after": after, "recovery": checked,
                               "guards_before": guards_before, "ownership": ownership})
                save(evidence / "positive-cycles.json", cycles)
                if timely:
                    valid_cycles += 1
                    break
            else:
                raise Blocked(f"ACK-to-fault exceeded 250ms in {MAX_FAULT_ATTEMPTS} attempts for {final_table}")
            if valid_cycles < REPETITIONS * len(TABLES):
                progress(f"WIP | role=developer | phase=verify | action=valid powercut {valid_cycles}/15 survived")
    passed = sensitivity_proven and not invalid_anomaly
    observation: dict[str, Any] = {"verdict": "PASS" if passed else "BLOCKED", "measurement_complete": True,
            "blocker": None if passed else ("invalid fault produced an inconclusive/contaminated baseline" if invalid_anomaly
                                             else "unsynced control did not establish fault sensitivity"),
            "cycles": len(cycles), "valid_cycles": valid_cycles, "test_validity_bound_ns": ACK_FAULT_BOUND_NS,
            "repetitions_per_table_placement": REPETITIONS,
            "fixture_scope": "actual worker DDL/full rows on explicitly synthetic future dates; no ingestion event-time admissibility claim",
            "acknowledged_rows": total_acks, "current_valid_chain_acknowledged_rows": len(receipts),
            "invalid_attempt_anomaly": invalid_anomaly, "valid_trial_acknowledged_content_intact": True,
            "invalid_trial_acknowledgements_adjudicated": False,
            "ack_to_fault_ns": [cycle["ack_to_fault_ns"] for cycle in cycles],
            "scope": "private guest RAM loss; host process, host page cache and physical disk remain powered",
            "limitations": "does not establish host power-loss/device power-loss durability or production resource performance"}
    if passed:
        if not recovery_proofs or len(set(recovery_proofs)) != len(recovery_proofs):
            raise Blocked("positive completion requires distinct verified proofs from every recovery")
        checkpoint(evidence, "fsync-powercut", "PASS", observation,
                   [evidence / "positive-cycles.json", receipt_path, evidence / "faults.jsonl",
                    evidence / "test-validity-policy.json",*recovery_proofs],proof_digests=recovery_digests)
    observation["environment_damage"] = unrelated_damage(client)  # Optional, after completed scientific commit.
    progress(f"WIP | role=developer | phase=verify | action=valid powercut {valid_cycles}/15 survived")
    return observation


def negative(client: Client, guest: Guest, evidence: Path) -> dict:
    raise_if_stopped()
    if guest.provisioned is not True:
        raise Blocked("durable guest provisioning barrier was not established before dirty control")
    cycles = []
    expected_hash = hashlib.sha256(b"D" * NEGATIVE_CONTROL_BYTES).hexdigest()
    for repetition in range(REPETITIONS):
        before = guest.boot_id()
        guest.verify_owned()
        # Prepare a durable baseline first. The subsequent overwrite deliberately
        # omits fsync; its memory-only completion receipt is stored on the host.
        baseline = json.loads(guest.ssh("python3 /home/spike/negative-control baseline"))
        if (baseline.get("fsync_called") is not True or baseline.get("complete_write_verified") is not True
                or baseline.get("written_bytes") != NEGATIVE_CONTROL_BYTES):
            raise Blocked("negative baseline setup did not complete")
        dirty = json.loads(guest.ssh("python3 /home/spike/negative-control dirty"))
        if (dirty.get("complete_write_verified") is not True or dirty.get("fsync_called") is not False
                or dirty.get("written_bytes") != NEGATIVE_CONTROL_BYTES
                or dirty.get("guest_visible_bytes") != NEGATIVE_CONTROL_BYTES
                or dirty.get("sha256") != expected_hash or dirty.get("guest_visible_sha256") != expected_hash):
            raise Blocked("dirty control lacks complete guest-visible unsynced write evidence")
        receipt = {"repetition": repetition, "boot_before": before, "dirty_completion": dirty,
                   "host_received_monotonic_ns": time.monotonic_ns()}
        append_receipt(evidence / "negative-receipts.jsonl", receipt)
        fault = guest.hard_cut(verified=True)
        append_receipt(evidence / "negative-receipts.jsonl", {"type": "fault", **fault})
        after = reboot(guest, client, before)
        recovered_hash = guest.ssh("sha256sum /var/lib/clickhouse/powercut-negative.bin").split()[0]
        lost = recovered_hash != receipt["dirty_completion"]["sha256"]
        cycles.append({**receipt, "fault": fault, "boot_after": after,
                       "recovered_sha256": recovered_hash, "dirty_content_lost": lost})
        save(evidence / "negative-cycles.json", cycles)
    losses = sum(cycle["dirty_content_lost"] for cycle in cycles)
    observation = {"verdict": "PASS" if losses else "BLOCKED", "measurement_complete": True, "cycles": cycles,
            "dirty_content_loss_observed": losses,
            "blocker": None if losses else "all unsynced controls persisted; fault sensitivity unproven"}
    if losses:
        checkpoint(evidence, "powercut-negative-control", "PASS", observation,
                   [evidence / "negative-cycles.json", evidence / "negative-receipts.jsonl"])
    return observation


def throughput(client: Client, guest: Guest, evidence: Path, columns: dict) -> dict:
    raise_if_stopped()
    samples: list[dict[str, Any]] = []
    blocks: list[dict[str, Any]] = []
    base_date = datetime.now(timezone.utc).date()
    prepared = {(block, index): prepare_row(client, columns, TABLES[index % len(TABLES)],
                                          10000 + block * SAMPLES_PER_BLOCK + index,
                                          guest.run_id, base_date)
                for block in range(4) for index in range(SAMPLES_PER_BLOCK)}
    for block, enabled in enumerate((1, 0, 0, 1)):
        for table in TABLES:
            client.query(f"ALTER TABLE powercut.{table} MODIFY SETTING "
                         f"fsync_after_insert={enabled},fsync_part_directory={enabled}")
        settings = effective_fsync(client, enabled)
        save(evidence / f"throughput-settings-block-{block}.json", settings)
        resources_before = guest.collect_resources()
        save(evidence / f"throughput-resources-before-{block}.json", resources_before)
        scheduled = time.monotonic()
        block_samples: list[dict[str, Any]] = []
        previous_finished = None
        for index in range(SAMPLES_PER_BLOCK):
            row = prepared[block, index]
            if previous_finished is not None and previous_finished > scheduled:
                skipped: dict[str, Any] = {"block": block, "fsync": enabled, "slot": index, "skipped": True,
                           "scheduled_monotonic": scheduled, "started_monotonic": None,
                           "finished_monotonic": None, "http_seconds": None}
                samples.append(skipped)
                block_samples.append(skipped)
                scheduled += 0.5
                continue  # Never issue catch-up bursts for release slots missed while busy.
            delay = scheduled - time.monotonic()
            if delay > 0:
                time.sleep(delay)
            started = time.monotonic()
            try:
                reply = synchronous_insert(client, row, evidence, deadline=scheduled + 0.5)
            except ExpiredSlot as expired:
                skipped = {"block": block, "fsync": enabled, "slot": index, "skipped": True,
                           "scheduled_monotonic": scheduled, "started_monotonic": None,
                           "finished_monotonic": None, "http_seconds": None,
                           "dispatch_checked_monotonic": expired.observed, "reason": "expired_before_dispatch"}
                samples.append(skipped)
                block_samples.append(skipped)
                scheduled += 0.5
                continue
            previous_finished = time.monotonic()
            sample: dict[str, Any] = {"block": block, "fsync": enabled, "table": row.table, "slot": index, "skipped": False,
                      "query_id": reply.query_id, "scheduled_monotonic": scheduled,
                      "started_monotonic": started, "late_seconds": max(0, started - scheduled),
                      "http_seconds": reply.wall_seconds, "finished_monotonic": previous_finished}
            samples.append(sample)
            block_samples.append(sample)
            scheduled += 0.5
        # Preserve even an entirely skipped block before any aggregation/probe can fail.
        raw_block = evidence / f"throughput-raw-block-{block}.json"
        immutable_json(raw_block, block_samples)
        resources_after = guest.collect_resources()
        save(evidence / f"throughput-resources-after-{block}.json", resources_after)
        blocks.append({"block": block, "fsync": enabled, **scheduled_coverage(block_samples),
                       "resources_before": resources_before, "resources_after": resources_after})
        block_proof = evidence / f"throughput-block-{block}.json"
        immutable_json(block_proof, blocks[-1])
        if not blocks[-1]["scheduled_coverage"]:
            checkpoint(evidence, "fsync-throughput", "REFUTED", {
                "verdict": "REFUTED", "cadence_verdict": "REFUTED", "measurement_complete": False,
                "completed_blocks": blocks, "failure": "a verified block missed the scheduled 2 INSERT/s",
                "claim_not_validated": True}, [block_proof, raw_block,
                    evidence / f"throughput-resources-before-{block}.json",
                    evidence / f"throughput-resources-after-{block}.json",
                    evidence / f"throughput-settings-block-{block}.json"])
        if block < 3:
            progress(f"WIP | role=developer | phase=verify | action=fsync ABBA block {block + 1}/4")
    metrics: dict[str, dict[str, Any]] = {}
    for enabled in (0, 1):
        selected = [sample for sample in samples if sample["fsync"] == enabled and not sample["skipped"]]
        metrics[str(enabled)] = {"samples": len(selected),
                                 "p95_http_seconds": percentile95([sample["http_seconds"] for sample in selected]) if selected else None,
                                 "mean_http_seconds": sum(sample["http_seconds"] for sample in selected) / len(selected) if selected else None,
                                 "max_schedule_lateness_seconds": max((sample["late_seconds"] for sample in selected), default=None)}
    off_p95, on_p95 = metrics["0"]["p95_http_seconds"], metrics["1"]["p95_http_seconds"]
    cadence_passed = all(block["scheduled_coverage"] for block in blocks)
    observation: dict[str, Any] = {"verdict": "MEASURED_UNQUANTIFIED" if cadence_passed else "REFUTED", "criterion_unquantified": True,
                   "claim_not_validated": True, "claim": "цена fsync незаметна",
                   "order": ["ON", "OFF", "OFF", "ON"], "target_inserts_per_second": 2,
                   "rows_per_insert": 1, "metrics": metrics,
                   "measurement_complete": True,
                   "cadence_blocks": blocks,
                   "cadence_verdict": "PASS" if cadence_passed else "REFUTED",
                   "p95_on_off_ratio": on_p95 / off_p95 if off_p95 and on_p95 is not None else None,
                   "environment": blocks[-1]["resources_after"],
                   "scope": "one complete synthetic worker row per INSERT, actual five schemas, private 2-vCPU/3-GiB guest; not production 5-02 batches",
                   "proposed_followup": "5-02: agree a numeric p95 overhead budget and sustained worker-cadence budget before applying production SLO"}
    if not cadence_passed:
        observation = {**observation, "failure": "tiny inserts did not sustain the scheduled 2 INSERT/s"}
    measurement = evidence / "throughput-measurement.json"
    immutable_json(measurement, observation)
    proofs = [measurement,*[evidence/name for index in range(4) for name in (
        f"throughput-raw-block-{index}.json",f"throughput-block-{index}.json",
        f"throughput-resources-before-{index}.json",f"throughput-resources-after-{index}.json",
        f"throughput-settings-block-{index}.json")]]
    checkpoint(evidence, "fsync-throughput", observation["verdict"], observation, proofs)
    save(evidence / "throughput-raw.json", samples)  # Optional convenience view after scientific commit.
    progress("WIP | role=developer | phase=verify | action=fsync ABBA block 4/4")
    cleanup: dict[str, Any] = {"status": "NOT_RUN", "operation": "restore fsync settings", "restored_tables": []}
    try:
        for table in TABLES:
            client.query(f"ALTER TABLE powercut.{table} MODIFY SETTING fsync_after_insert=1,fsync_part_directory=1")
            cleanup["restored_tables"].append(table)
        settings = effective_fsync(client, 1)
        save(evidence / "throughput-settings-restored.json", settings)
        cleanup = {**cleanup, "status": "PASS", "settings": settings}
    except Exception as error:
        cleanup = {**cleanup, "status": "ERROR", "error": str(error), "error_type": type(error).__name__,
                   "measurement_verdict_unchanged": True}
    save(evidence / "throughput-cleanup.json", cleanup)
    observation = {**observation, "cleanup": cleanup}
    save(evidence / "throughput-summary.json", observation)
    return observation


def record_experiment(manifest: Manifest, identifier: str, action: Any, evidence: Path,
                      *, diagnostics_state: dict[str,dict] | None = None) -> None:
    failure: BaseException | None = None
    diagnostics = diagnostics_state.setdefault(identifier,{}) if diagnostics_state is not None else {}
    try:
        raise_if_stopped()
        prior_status,prior_observed,prior_blocker = resolve_result(evidence,identifier)
        if prior_observed.get("checkpoint_unverifiable"):
            raise Blocked(str(prior_blocker))
        if prior_status == "BLOCKED" or prior_observed.get("measurement_complete") is not True:
            returned = action()
            if isinstance(returned, dict) and returned.get("verdict") == "BLOCKED":
                diagnostics["inconclusive_result"] = returned
                failure = Blocked(str(returned.get("blocker") or "experiment returned inconclusive evidence"))
            if isinstance(returned, dict) and "environment_damage" in returned:
                diagnostics["environment_damage"] = returned["environment_damage"]
            if isinstance(returned, dict) and "cleanup" in returned:
                diagnostics["cleanup"] = returned["cleanup"]
                if returned["cleanup"].get("status") == "ERROR":
                    failure = RuntimeError("post-measurement cleanup incomplete: " + str(returned["cleanup"]))
    except BaseException as error:
        failure = error
    try:
        status,state,blocker = resolve_result(evidence,identifier)  # Also reload after replace followed by IO error.
        if isinstance(failure, Refuted) and status == "REFUTED":
            failure = None  # A committed scientific counterexample is a complete evidence outcome.
        elif isinstance(failure, Refuted):
            failure = Blocked("uncommitted counterexample: " + str(failure))
        if state.get("checkpoint_unverifiable"):
            failure = prefer_failure(failure,Blocked(str(blocker)))
        elif failure is None and (status == "BLOCKED" or state.get("measurement_complete") is not True):
            failure = Blocked("experiment unfinished or initial scientific proof commit incomplete")
        publish_result(manifest, identifier, evidence, error=failure, diagnostics=diagnostics)
    except BaseException as error:
        failure = prefer_failure(failure, error)
    if failure is not None:
        raise failure


def publish_result(manifest: Manifest, identifier: str, evidence: Path,
                   *, error: BaseException | None = None, diagnostics: dict | None = None) -> None:
    interrupted: BaseException | None = None
    failures: list[BaseException] = []
    for _attempt in range(2):
        try:
            facts: list[dict[str, Any]] = []
            status, observed, blocker = resolve_result(evidence, identifier, error=error, diagnostics=diagnostics,fact_out=facts)
            known = facts[0] if facts else None
        except BaseException as resolution_error:
            raise prefer_failure(interrupted, resolution_error)
        references = ([str(checkpoint_path(evidence, identifier).relative_to(ROOT)),
                       *[proof["path"] for proof in known["proofs"]]] if known is not None else [])
        failures = []
        try:
            save(evidence / f"{identifier}.json", observed)
        except BaseException as sidecar_error:
            failures.append(sidecar_error)
        # Manifest publication is independent of the convenience sidecar. Its
        # proof references include the verified checkpoint and immutable copies.
        try:
            evidence_write_target(Path(manifest.directory))
            manifest.record(identifier, status, EXPECTED[identifier], observed, blocker=blocker,
                            evidence=references)
        except BaseException as manifest_error:
            failures.append(manifest_error)
        for publication_error in failures:
            if not isinstance(publication_error, Exception):
                interrupted = prefer_failure(interrupted, publication_error)
        if not failures:
            if interrupted is not None:
                raise interrupted
            if observed.get("checkpoint_unverifiable") is True:
                raise PublicationFailure(str(blocker))
            if status == "BLOCKED" or observed.get("measurement_complete") is not True:
                raise PublicationFailure(f"required experiment {identifier} remains incomplete: {blocker}")
            return
        error = prefer_failure(error, failures[0])
    if interrupted is not None:
        raise interrupted
    raise PublicationFailure(f"{identifier}: " + "; ".join(str(error) for error in failures))


def reconcile_remaining(manifest: Manifest, evidence: Path, error: BaseException | None = None,
                        *, diagnostics_state: dict[str,dict] | None = None) -> None:
    failures: list[BaseException] = []
    for identifier in PROFILE_IDS:
        try:
            publish_result(manifest, identifier, evidence, error=error,
                           diagnostics=(diagnostics_state or {}).get(identifier))
        except BaseException as failure:
            failures.append(failure)  # Reconcile every ID before surfacing persistent failure.
    if failures:
        interrupted: BaseException | None = next((failure for failure in failures if isinstance(failure, OwnerStopped)), None)
        interrupted = interrupted or next((failure for failure in failures if not isinstance(failure, Exception)), None)
        if interrupted is not None:
            raise interrupted
        raise PublicationFailure("profile reconciliation: " + "; ".join(str(failure) for failure in failures))


def run(arguments: Any, manifest: Manifest) -> None:
    evidence_write_target(Path(manifest.directory))
    output = Path(manifest.directory).resolve()
    if (not output.is_relative_to(ROOT) or output == ROOT or Path(manifest.directory).is_symlink()):
        raise Blocked("direct powercut output must be contained inside the owned spike ROOT")
    # The caller Manifest reserves a fresh directory. A direct second invocation
    # must also refuse before record/save/mkdir can alter any prior counterexample.
    if ((manifest.directory / "powercut").exists() or (manifest.directory / "manifest.json").exists()
            or manifest.results):
        raise Blocked("powercut output already used; preserve all bytes and choose a fresh output")
    require_gate(arguments)  # Direct cross-profile/missing gates refuse before any write.
    directory = RUNTIME / uuid.uuid4().hex
    private_directory(RUNTIME)
    private_directory(directory)
    evidence = manifest.directory / "powercut"
    evidence_write_target(evidence).mkdir(parents=True)
    manifest.metadata["vm_terminal_path"] = str((directory / "terminal.json").relative_to(ROOT))
    save(evidence / "test-validity-policy.json", {"ack_to_fault_bound_ns": ACK_FAULT_BOUND_NS,
         "max_attempts_per_placement": MAX_FAULT_ATTEMPTS, "declared_before_boot": True,
         "scope": "experiment-validity bound only, not a production or negligible-latency SLO"})
    with termination_signals():
        execute_profile(manifest, directory, evidence)


def execute_profile(manifest: Manifest, directory: Path, evidence: Path) -> None:
    guest = None
    failure: BaseException | None = None
    diagnostics_state: dict[str,dict] = {}
    try:
        write_owned_json(directory / "terminal.json", {"status": "STARTING"}, directory.name, create=True)
        bootstrap = prepare(directory, directory.name)
        save(evidence / "bootstrap.json", bootstrap)
        guest = Guest(directory, directory.name)
        guest.boot()
        guest.install()
        client = Client(manifest.directory / "queries", port=guest.http_port, user="default")
        ready(client)
        version = client.scalar("SELECT version()")
        if version != "26.8.36.3":
            raise Blocked(f"guest ClickHouse version differs from pinned experiment: {version}")
        environment = {"version": version, "guest": guest.verify_owned(),
                       "kernel_filesystem": guest.ssh("uname -a; findmnt -J -T /var/lib/clickhouse; lsblk -J -o NAME,SERIAL,FSTYPE,MOUNTPOINTS; sysctl vm.dirty_writeback_centisecs vm.dirty_expire_centisecs"),
                       "boot_id": guest.boot_id(), "limitation": "guest RAM loss only; host remains powered"}
        save(evidence / "environment.json", environment)
        columns = create(client)
        save(evidence / "settings.json", client.rows(
            "SELECT name,create_table_query FROM system.tables WHERE database='powercut' ORDER BY name"))
        guest.upload(ROOT / "vm" / "negative_control.py", "negative-control")
        establish_provisioning_barrier(client, guest, evidence)
        record_experiment(manifest, "powercut-negative-control", lambda: negative(client, guest, evidence), evidence,
                          diagnostics_state=diagnostics_state)
        sensitivity = resolve_result(evidence, "powercut-negative-control")[0] == "PASS"
        record_experiment(manifest, "fsync-powercut", lambda: positive(
            client, guest, evidence, columns, sensitivity_proven=sensitivity), evidence,diagnostics_state=diagnostics_state)
        record_experiment(manifest, "fsync-throughput", lambda: throughput(client, guest, evidence, columns), evidence,
                          diagnostics_state=diagnostics_state)
    except BaseException as error:
        failure = error
    # Each bounded own-resource cleanup/publication attempt is independent. The
    # first stop is sticky even if a later ordinary IO error or stop is observed.
    terminal: dict[str, Any] = {"status": "STOPPED", "finished_at": stamp(),
                                "cleanup":{"status":"NOT_STARTED","operation":"no_guest_created"}}
    try:
        if guest is not None:
            terminal["cleanup"]=guest.close()
    except BaseException as cleanup_error:
        failure = prefer_failure(failure, cleanup_error)
        terminal = {**terminal, "status": "BLOCKED", "cleanup_error": str(cleanup_error),
                    "cleanup":{"status":"UNCONFIRMED","error":str(cleanup_error)}}
    if isinstance(failure, OwnerStopped):
        terminal = {**terminal, "owner_interrupted": True, "signal": failure.signum}
    elif failure is not None:
        terminal = {**terminal, "execution_error": str(failure), "error_type": type(failure).__name__}
    for finish in (lambda: write_owned_json(directory / "terminal.json", terminal, directory.name),
                   lambda: save(evidence / "owner-terminal.json", terminal),
                   lambda: reconcile_remaining(manifest,evidence,failure,diagnostics_state=diagnostics_state),
                   lambda: save_manifest(manifest)):
        manifest.metadata["vm_control"] = dict(terminal)
        try:
            finish()
        except BaseException as finish_error:
            failure = prefer_failure(failure, finish_error)
            if isinstance(failure, OwnerStopped):
                terminal = {**terminal, "owner_interrupted": True, "signal": failure.signum}
            elif failure is not None:
                terminal = {**terminal,"execution_error":str(failure),"error_type":type(failure).__name__}
            manifest.metadata["vm_control"] = dict(terminal)
    if failure is not None:
        raise failure


def establish_provisioning_barrier(client: Client, guest: Guest, evidence: Path) -> None:
    metadata = client.rows("SELECT name,metadata_path,create_table_query FROM system.tables WHERE database='powercut'")
    if {table["name"] for table in metadata} != set(TABLES):
        raise Blocked("provisioning barrier lacks all five worker DDL metadata files")
    files = ["/usr/local/bin/clickhouse", "/home/spike/negative-control",
             "/etc/metrilark-powercut/config.xml", "/etc/metrilark-powercut/users.xml",
             "/etc/systemd/system/metrilark-powercut.service"]
    for table in metadata:
        path = table["metadata_path"]
        if (not re.fullmatch(r"/var/lib/clickhouse/(?:metadata|store)/[A-Za-z0-9_./-]+", path)
                or ".." in path.split("/")):
            raise Blocked("unexpected private worker metadata path")
        files.append(path)
    guest.verify_owned()
    flush = client.query("SYSTEM FLUSH LOGS", settings={"wait_end_of_query": 1})
    if flush.status != 200 or flush.data != b"":
        raise Blocked("cannot complete provisioning log flush before durability barrier")
    script = "set -eu\nsystemctl is-enabled metrilark-powercut.service >/dev/null\nsystemctl is-active metrilark-powercut.service >/dev/null\n"
    script += "python3 - <<'PY'\nimport hashlib,json,os,time\nfrom pathlib import Path\nfiles=" + repr(files) + "\n"
    script += ("def snapshot():\n return {path:{'bytes':Path(path).stat().st_size,'sha256':hashlib.sha256(Path(path).read_bytes()).hexdigest()} for path in files}\n"
               "before=snapshot()\nos.sync()\nafter=snapshot()\n"
               "if before!=after: raise RuntimeError('provisioning files changed across sync barrier')\n"
               "print(json.dumps({'barrier':'guest-os.sync','verified_files':after,'guest_monotonic_ns':time.monotonic_ns()}))\nPY")
    observed = json.loads(guest.ssh(script, timeout=120))
    if observed.get("barrier") != "guest-os.sync" or set(observed.get("verified_files", {})) != set(files):
        raise Blocked("guest provisioning barrier verification is incomplete")
    save(evidence / "provisioning-barrier.json", {**observed, "worker_ddl": metadata,
         "placement": "after binary/helper/service/worker DDL, before any dirty control write",
         "guest_only": True, "dirty_to_cut_flush": False})
    guest.provisioned = True

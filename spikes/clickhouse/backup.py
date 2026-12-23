"""Actual pinned backup -> streaming age -> localhost HTTP -> new-volume restore.

Only controller can open the ignored 0600 private identity. Backup containers
never receive it. No plaintext tar archive is persisted. Receiver stores ciphertext.
"""

from __future__ import annotations

import http.client
import argparse
import io
import json
import subprocess
import tarfile
import threading
import time
import urllib.request
import uuid
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from typing import Any

from harness import COMPOSE, PROJECT, ROOT, Client, Manifest, command, container, digest
from backup_cleanup import verify_deleted

IMAGE = "altinity/clickhouse-backup:2.8.3@sha256:252ffbe19b5059c5080d087c0c822d406d4878318f9a71b56862c4060209bb9b"
CH_IMAGE = "clickhouse/clickhouse-server:26.8@sha256:d426d2f612e1e189c90f9a3f8dcd85a03c6851273833817a296bb327e63aa7a7"
RUNTIME = ROOT / "runtime" / "backup"


class Receiver(BaseHTTPRequestHandler):
    """Own loopback test receiver; PUT is provisional until controller commits."""

    objects: dict[str, bytes] = {}

    def log_message(self, *_args: Any) -> None:
        return

    def do_PUT(self) -> None:
        if self.headers.get("Transfer-Encoding") != "chunked":
            self.send_error(411)
            return
        chunks = []
        while True:
            size = int(self.rfile.readline().strip(), 16)
            if size == 0:
                self.rfile.readline()
                break
            chunks.append(self.rfile.read(size))
            if self.rfile.read(2) != b"\r\n":
                self.send_error(400)
                return
        ciphertext = b"".join(chunks)
        if not ciphertext.startswith(b"age-encryption.org/v1\n"):
            self.send_error(400)
            return
        type(self).objects = {**type(self).objects, self.path: ciphertext}
        self.send_response(200)
        self.end_headers()

    def do_GET(self) -> None:
        value = type(self).objects.get(self.path)
        if value is None:
            self.send_error(404)
            return
        self.send_response(200)
        self.send_header("Content-Length", str(len(value)))
        self.end_headers()
        self.wfile.write(value)


def setup_age() -> tuple[Path, Path, dict[str, Any]]:
    tools = ROOT / "runtime" / "tools"
    tools.mkdir(parents=True, exist_ok=True)
    provenance = tools / "provenance.json"
    if not (tools / "age").is_file():
        url = "https://github.com/FiloSottile/age/releases/download/v1.2.1/age-v1.2.1-darwin-arm64.tar.gz"
        with urllib.request.urlopen(url, timeout=60) as response:
            archive = response.read()
        with tarfile.open(fileobj=io.BytesIO(archive), mode="r:gz") as bundle:
            for member in ["age/age", "age/age-keygen"]:
                extracted = bundle.extractfile(member)
                assert extracted is not None
                target = tools / Path(member).name
                target.write_bytes(extracted.read())
                target.chmod(0o700)
        provenance.write_text(
            json.dumps({"url": url, "sha256": digest(archive)}, indent=2) + "\n"
        )
    version = command([str(tools / "age"), "--version"], text=True)
    version.check_returncode()
    assert version.stdout.strip() == "v1.2.1"
    return tools / "age", tools / "age-keygen", json.loads(provenance.read_text())


def backup_command(
    service: str, args: list[str], evidence: Path, name: str
) -> subprocess.CompletedProcess:
    identifier = container(service)
    started = time.monotonic()
    result = command(
        ["docker", "exec", identifier, "clickhouse-backup", *args], text=True
    )
    (evidence / f"{name}.json").write_text(
        json.dumps(
            {
                "command": ["docker", "exec", identifier, "clickhouse-backup", *args],
                "exit_code": result.returncode,
                "wall_seconds": time.monotonic() - started,
                "stdout": result.stdout,
                "stderr": result.stderr,
            },
            indent=2,
        )
        + "\n"
    )
    return result


def initialize_restore_config(evidence: Path) -> None:
    # Compose creates the owned config volume without starting restore.
    existing = command(
        ["docker", "volume", "inspect", f"{PROJECT}_restored"], text=True
    )
    if existing.returncode == 0:
        raise RuntimeError(
            "restore volume already exists; require a fresh owned volume (do not reuse)"
        )
    result = command(COMPOSE + ["--profile", "backup", "create", "restore"], text=True)
    result.check_returncode()
    volume = f"{PROJECT}_restored-config"
    inspected = command(["docker", "volume", "inspect", volume], text=True)
    inspected.check_returncode()
    assert (
        json.loads(inspected.stdout)[0]["Labels"]["com.docker.compose.project"]
        == PROJECT
    )
    initialized = command(
        [
            "docker",
            "run",
            "--rm",
            "--label",
            "metrilark.spike.ticket=3-00",
            "-v",
            f"{ROOT / 'config'}:/bootstrap:ro",
            "-v",
            f"{volume}:/dest",
            "--entrypoint",
            "sh",
            CH_IMAGE,
            "-c",
            "cp -a /etc/clickhouse-server/. /dest/ && "
            "cp /bootstrap/restore-bootstrap-server.xml /dest/config.d/spike.xml && "
            "cp /bootstrap/restore-bootstrap-users.xml /dest/users.d/spike.xml",
        ],
        text=True,
    )
    initialized.check_returncode()
    (evidence / "restore-config-init.json").write_text(
        json.dumps(
            {
                "volume": volume,
                "exit_code": initialized.returncode,
                "target_absent_before_create": True,
                "target_inspect": json.loads(
                    command(
                        ["docker", "volume", "inspect", f"{PROJECT}_restored"],
                        text=True,
                    ).stdout
                ),
            }
        )
        + "\n"
    )


def snapshots(client: Client) -> dict[str, Any]:
    result = {}
    tables = client.rows(
        "SELECT database,name,engine,create_table_query FROM system.tables "
        "WHERE database NOT IN ('system','INFORMATION_SCHEMA','information_schema','default') "
        "AND engine NOT IN ('View','MaterializedView') ORDER BY database,name"
    )
    for table in tables:
        database, name = table["database"], table["name"]
        assert all(value.replace("_", "").isalnum() for value in [database, name])
        # Background replacement merges may legitimately remove identical copies.
        # Compare canonical all-column rows for RMT; keep physical part evidence in backup metadata.
        final = " FINAL" if "ReplacingMergeTree" in table["engine"] else ""
        data = client.query(
            f"SELECT * FROM {database}.{name}{final} ORDER BY tuple(*) FORMAT RowBinary",
            settings={
                "do_not_merge_across_partitions_select_final": 1,
                "optimize_move_to_prewhere_if_final": 1,
            },
        )
        result[f"{database}.{name}"] = {
            "rows": client.scalar(f"SELECT count() FROM {database}.{name}{final}"),
            "rowbinary_sha256": digest(data.data),
            "ddl": table["create_table_query"],
            "comparison": "FINAL canonical rows" if final else "all rows",
        }
    return result


def upload_stream(
    age: Path, recipient: str, source: str, name: str, port: int, fail: bool = False
) -> dict[str, Any]:
    tar_args = [
        "docker",
        "exec",
        source,
        "tar",
        "-C",
        "/var/lib/clickhouse/backup",
        "-cf",
        "-",
        "not-present-negative-control" if fail else name,
    ]
    with subprocess.Popen(
        tar_args, stdout=subprocess.PIPE, stderr=subprocess.PIPE
    ) as tar_process:
        with subprocess.Popen(
            [str(age), "-r", recipient],
            stdin=tar_process.stdout,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        ) as encrypt:
            assert tar_process.stdout is not None and encrypt.stdout is not None
            tar_process.stdout.close()
            connection = http.client.HTTPConnection("127.0.0.1", port, timeout=60)
            key = "/" + name + ("-failed" if fail else "")
            connection.putrequest("PUT", key)
            connection.putheader("Transfer-Encoding", "chunked")
            connection.endheaders()
            size = 0
            while chunk := encrypt.stdout.read(65536):
                connection.send(f"{len(chunk):X}\r\n".encode() + chunk + b"\r\n")
                size += len(chunk)
            connection.send(b"0\r\n\r\n")
            reply = connection.getresponse()
            status = reply.status
            reply.read()
            connection.close()
            encrypt.wait(timeout=60)
            tar_process.wait(timeout=60)
            encrypted_error = encrypt.stderr.read().decode() if encrypt.stderr else ""
            tar_error = tar_process.stderr.read().decode() if tar_process.stderr else ""
    success = tar_process.returncode == encrypt.returncode == 0 and status == 200
    if not success:
        Receiver.objects = {
            key_: value for key_, value in Receiver.objects.items() if key_ != key
        }
    return {
        "tar_exit": tar_process.returncode,
        "age_exit": encrypt.returncode,
        "http": status,
        "ciphertext_bytes": size,
        "successful": success,
        "committed": key in Receiver.objects,
        "tar_stderr": tar_error,
        "age_stderr": encrypted_error,
    }


def decrypt_restore(
    age: Path, identity: Path, ciphertext: bytes, target: str
) -> dict[str, Any]:
    # Identity is a file path, never secret content in argv, environment, container or log.
    with subprocess.Popen(
        [str(age), "-d", "-i", str(identity)],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    ) as decrypt:
        with subprocess.Popen(
            [
                "docker",
                "exec",
                "-i",
                target,
                "tar",
                "-C",
                "/var/lib/clickhouse/backup",
                "-xf",
                "-",
            ],
            stdin=decrypt.stdout,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
        ) as extract:
            assert decrypt.stdin is not None and decrypt.stdout is not None
            decrypt.stdout.close()
            decrypt.stdin.write(ciphertext)
            decrypt.stdin.close()
            extract_output, extract_error = extract.communicate(timeout=60)
            decrypt.wait(timeout=60)
            decrypt_error = decrypt.stderr.read() if decrypt.stderr else b""
    return {
        "age_exit": decrypt.returncode,
        "tar_exit": extract.returncode,
        "tar_stderr": extract_error.decode(),
        "age_stderr": decrypt_error.decode(),
        "tar_stdout": extract_output.decode(),
    }


def run(client: Client, manifest: Manifest, configuration: str = "baseline") -> None:
    RUNTIME.mkdir(parents=True, exist_ok=True)
    evidence = manifest.directory / "backup"
    evidence.mkdir(parents=True, exist_ok=True)
    manifest.metadata.update(
        {
            "source_version": client.scalar("SELECT version()"),
            "configuration": configuration,
            "source_container": json.loads(
                command(["docker", "inspect", container()], text=True).stdout
            )[0],
            "backup_role_gap": "uses synthetic admin for engine compatibility; model backup role has no explicit grant list",
        }
    )
    name = "spike300-" + uuid.uuid4().hex
    age, keygen, provenance = setup_age()
    identity = RUNTIME / f"{name}.key"
    wrong_identity = RUNTIME / f"{name}-wrong.key"
    for target in [identity, wrong_identity]:
        result = command([str(keygen), "-o", str(target)], text=True)
        result.check_returncode()
        target.chmod(0o600)
    public = command([str(keygen), "-y", str(identity)], text=True)
    public.check_returncode()
    recipient = public.stdout.strip()
    source_config = ROOT / "runtime" / "source-config"
    source_config.mkdir(parents=True, exist_ok=True)
    copied = command(
        ["docker", "cp", f"{container()}:/etc/clickhouse-server/.", str(source_config)],
        text=True,
    )
    copied.check_returncode()
    initialize_restore_config(evidence)
    started = command(
        COMPOSE
        + [
            "--profile",
            "backup",
            "up",
            "-d",
            "restore",
            "backup-src",
            "backup-restore",
        ],
        text=True,
    )
    started.check_returncode()
    restored = Client(client.evidence, port=18301)
    for attempt in range(30):
        try:
            restored.scalar("SELECT 1")
            break
        except Exception:
            if attempt == 29:
                raise
            time.sleep(1)
    client.query("CREATE ROLE IF NOT EXISTS backup_sentinel")
    client.query("CREATE USER IF NOT EXISTS backup_reader IDENTIFIED WITH no_password")
    client.query("GRANT SELECT ON spike.map_probe TO backup_sentinel")
    client.query("GRANT backup_sentinel TO backup_reader")
    client.query("SET DEFAULT ROLE backup_sentinel TO backup_reader")
    # Freeze a stable fixture. Remove only owned failed experimental mutations first.
    client.query("KILL MUTATION WHERE database='spike' AND table='kill_mutation'")
    recipient_before = {
        "macro_count": restored.scalar(
            "SELECT count() FROM system.macros WHERE macro='spike_config_sentinel'"
        ),
        "query_ro_user_count": restored.scalar(
            "SELECT count() FROM system.users WHERE name='query_ro'"
        ),
        "xml_max_ast_depth": restored.scalar(
            "SELECT value FROM system.settings WHERE name='max_ast_depth'"
        ),
    }
    assert recipient_before == {
        "macro_count": "0",
        "query_ro_user_count": "0",
        "xml_max_ast_depth": "173",
    }
    source_xml_setting = Client(client.evidence, user="query_ro").scalar(
        "SELECT value FROM system.settings WHERE name='max_ast_depth'"
    )
    assert source_xml_setting == "411", (
        "source query_ro must inherit the source-only XML setting"
    )
    (evidence / "recipient-before-restore.json").write_text(
        json.dumps(recipient_before, indent=2) + "\n"
    )
    before = snapshots(client)
    model_tables = [
        "events_raw",
        "events_raw_staging",
        "visits",
        "agg_day",
        "agg_15m",
        "agg_dim_daily",
        "diag_daily",
        "dirty_days",
        "ingest_checkpoint",
        "diag_purge",
        "quarantine",
    ]
    assert all(
        int(before[f"spike_full_syntax.{table}"]["rows"]) > 0 for table in model_tables
    ), "all 11 model fixtures must be populated"
    (evidence / "before.json").write_text(json.dumps(before, indent=2) + "\n")
    source_grants = client.scalar("SHOW GRANTS FOR backup_sentinel")
    version = backup_command("backup-src", ["--version"], evidence, "version")
    version.check_returncode()
    assert "2.8.3" in version.stdout
    admin_settings = client.rows(
        "SELECT name,value FROM system.settings WHERE name IN ('log_queries','log_formatted_queries')"
    )
    assert any(
        row["name"] == "log_queries" and row["value"] == "1" for row in admin_settings
    )
    manifest.metadata["freeze_measurement_channel"] = {
        "user": "spike_admin",
        "actual_settings": admin_settings,
        "scope": "synthetic admin measurement capability; not certification of model backup role",
        "production_fixture_roles_log_queries": 0
        if configuration == "no-global-regex-candidate"
        else "baseline",
    }
    previous_freezes = {
        row["query_id"]
        for row in client.rows(
            "SELECT query_id FROM system.query_log WHERE type='QueryFinish' "
            "AND query ILIKE '%FREEZE%' AND query NOT ILIKE '%query_log%'"
        )
    }
    created = backup_command(
        "backup-src", ["create", "--rbac", "--configs", name], evidence, "create"
    )
    created.check_returncode()
    # Separate FREEZE query server durations from entire backup create wall time.
    client.query("SYSTEM FLUSH LOGS")
    freezes = client.rows(
        "SELECT query_id,query_duration_ms,query FROM system.query_log WHERE type='QueryFinish' "
        "AND query ILIKE '%FREEZE%' AND query NOT ILIKE '%query_log%' ORDER BY event_time_microseconds"
    )
    freezes = [
        row
        for row in freezes
        if row["query_id"] not in previous_freezes
        and " FREEZE " in row["query"].upper()
    ]
    assert freezes, "backup did not produce actual FREEZE evidence"
    server = ThreadingHTTPServer(("127.0.0.1", 0), Receiver)
    receiver_thread = threading.Thread(target=server.serve_forever, daemon=True)
    receiver_thread.start()
    port = server.server_address[1]
    try:
        failed_stream = upload_stream(
            age, recipient, container("backup-src"), name, port, fail=True
        )
        assert not failed_stream["successful"] and not failed_stream["committed"]
        local_exists = command(
            [
                "docker",
                "exec",
                container("backup-src"),
                "test",
                "-d",
                f"/var/lib/clickhouse/backup/{name}",
            ]
        )
        assert local_exists.returncode == 0
        upload = upload_stream(age, recipient, container("backup-src"), name, port)
        assert upload["successful"]
        with urllib.request.urlopen(
            f"http://127.0.0.1:{port}/{name}", timeout=60
        ) as response:
            ciphertext = response.read()
        cipher_path = RUNTIME / f"{name}.age"
        cipher_path.write_bytes(ciphertext)
        negatives = []
        for label, key, data in [
            ("wrong_key", wrong_identity, ciphertext),
            ("corrupted", identity, ciphertext[:-1] + bytes([ciphertext[-1] ^ 1])),
        ]:
            negative = command([str(age), "-d", "-i", str(key)], input=data)
            assert negative.returncode != 0
            negatives.append(
                {
                    "case": label,
                    "exit": negative.returncode,
                    "plaintext_not_saved": True,
                    "stderr": negative.stderr.decode(),
                }
            )
            assert (
                command(
                    [
                        "docker",
                        "exec",
                        container("backup-src"),
                        "test",
                        "-d",
                        f"/var/lib/clickhouse/backup/{name}",
                    ]
                ).returncode
                == 0
            )
        # Restore tool needs its backup directory before tar extraction.
        command(
            [
                "docker",
                "exec",
                container("backup-restore"),
                "mkdir",
                "-p",
                "/var/lib/clickhouse/backup",
            ]
        ).check_returncode()
        decrypted = decrypt_restore(
            age, identity, ciphertext, container("backup-restore")
        )
        assert decrypted["age_exit"] == decrypted["tar_exit"] == 0
        transport = {
            "configuration": configuration,
            "backup_name": name,
            "upload": upload,
            "decrypted": decrypted,
            "failed_stream": failed_stream,
            "negatives": negatives,
            "original_preserved": True,
            "ciphertext_sha256": digest(ciphertext),
            "plaintext_tar_saved": False,
            "age_provenance": provenance,
            "freeze_queries": freezes,
            "source_tables": before,
        }
        (evidence / "transport.json").write_text(json.dumps(transport, indent=2) + "\n")
        paths = [str(path.relative_to(ROOT)) for path in evidence.glob("*.json")]
        manifest.record(
            "backup-negative-stream",
            "PASS",
            "wrong key/corrupt ciphertext/failed upstream preserve original local backup",
            {
                "failed_stream": failed_stream,
                "negatives": negatives,
                "original_preserved": True,
            },
            evidence=paths,
        )
        restore_result = backup_command(
            "backup-restore",
            ["restore", "--rbac", "--configs", name],
            evidence,
            "restore",
        )
        if restore_result.returncode != 0:
            metadata = command(
                [
                    "docker",
                    "exec",
                    container("backup-src"),
                    "cat",
                    f"/var/lib/clickhouse/backup/{name}/metadata/spike_full_syntax/events_raw.json",
                ],
                text=True,
            )
            metadata.check_returncode()
            (evidence / "source-events_raw-metadata.json").write_text(metadata.stdout)
            source_ddl = json.loads(metadata.stdout)["query"]
            if (
                "'[masked]'" in source_ddl
                and "code: 376" in restore_result.stderr.lower()
            ):
                manifest.record(
                    "backup-masking-compatibility",
                    "REFUTED",
                    "ADR global literal masking preserves restorable backup DDL",
                    {
                        "source_ddl": source_ddl,
                        "restore_exit": restore_result.returncode,
                        "code": 376,
                        "configuration": configuration,
                        "new_volume": f"{PROJECT}_restored",
                        "original_local_backup_preserved": True,
                    },
                    evidence=paths
                    + [
                        str((evidence / "restore.json").relative_to(ROOT)),
                        str(
                            (evidence / "source-events_raw-metadata.json").relative_to(
                                ROOT
                            )
                        ),
                    ],
                )
                return
            restore_result.check_returncode()
        restarted = command(
            COMPOSE + ["--profile", "backup", "restart", "restore"], text=True
        )
        restarted.check_returncode()
        for attempt in range(30):
            try:
                restored.scalar("SELECT 1")
                break
            except Exception:
                if attempt == 29:
                    raise
                time.sleep(1)
        after = snapshots(restored)
        assert before == after, "data or DDL mismatch after new-volume restore"
        assert restored.scalar("SHOW GRANTS FOR backup_sentinel") == source_grants
        assert (
            restored.scalar(
                "SELECT substitution FROM system.macros WHERE macro='spike_config_sentinel'"
            )
            == "ticket-3-00-synthetic"
        )
        reader = Client(client.evidence, port=18301, user="backup_reader")
        positive = reader.query("SELECT count() FROM spike.map_probe")
        forbidden = reader.query("SELECT payload FROM spike.quarantine", check=False)
        write_denied = reader.query(
            "INSERT INTO spike.map_probe (tenant) VALUES (88)", check=False
        )
        assert forbidden.status != 200 and write_denied.status != 200
        query_reader = Client(client.evidence, port=18301, user="query_ro")
        query_positive = query_reader.query("SELECT count() FROM spike.map_probe")
        memory_zero = query_reader.query(
            "SELECT 1", settings={"max_memory_usage": 0}, check=False
        )
        restored_readonly = query_reader.scalar(
            "SELECT value FROM system.settings WHERE name='readonly'"
        )
        restored_xml_setting = query_reader.scalar(
            "SELECT value FROM system.settings WHERE name='max_ast_depth'"
        )
        assert memory_zero.status != 200 and restored_readonly == "2"
        assert restored_xml_setting == source_xml_setting == "411"
        observed = {
            "backup_name": name,
            "backup_image": IMAGE,
            "actual_version": version.stdout,
            "age_provenance": provenance,
            "source_tables": before,
            "restored_tables": after,
            "freeze_queries": freezes,
            "create_command_evidence": str(
                (evidence / "create.json").relative_to(ROOT)
            ),
            "upload": upload,
            "decrypted": decrypted,
            "ciphertext_sha256": digest(ciphertext),
            "new_volume": f"{PROJECT}_restored",
            "post_restart_rights": {
                "positive": positive.status,
                "payload_denied": forbidden.status,
                "insert_denied": write_denied.status,
                "query_ro_positive": query_positive.status,
                "query_ro_memory_zero_denied": memory_zero.status,
                "query_ro_readonly": restored_readonly,
                "query_ro_xml_max_ast_depth": restored_xml_setting,
            },
            "recipient_before_restore": recipient_before,
            "configuration_proof": "source macro absent before restore, query_ro absent, bootstrap XML value 173; after --configs/restart macro present and query_ro XML value 411",
            "scope": "local HTTP ciphertext receiver, not S3 Object Lock / real bucket (6-01)",
            "configuration": configuration,
        }
        paths = [str(path.relative_to(ROOT)) for path in evidence.glob("*.json")]
        manifest.record(
            "backup-encrypted-roundtrip",
            "PASS",
            "all tables, data/DDL/RBAC/config restored on new volume after encrypted HTTP roundtrip",
            observed,
            evidence=paths,
        )
        manifest.record(
            "backup-negative-stream",
            "PASS",
            "wrong key/corrupt ciphertext/failed upstream preserve original local backup",
            {
                "failed_stream": failed_stream,
                "negatives": negatives,
                "original_preserved": True,
            },
            evidence=paths,
        )
        deleted = backup_command(
            "backup-src", ["delete", "local", name], evidence, "delete"
        )
        deleted.check_returncode()
        cleanup = verify_deleted(name, evidence)
        # Compare still-live raw data after backup hardlink removal.
        assert snapshots(client) == before
        manifest.record(
            "backup-delete-local",
            "PASS",
            "named local backup and shadow links gone; live parts readable",
            {
                "delete_exit": deleted.returncode,
                "shadow_data_files": 0,
                "physical_audit": cleanup,
                "live_snapshot_unchanged": True,
            },
            evidence=paths
            + [
                str((evidence / "delete.json").relative_to(ROOT)),
                str((evidence / "delete-physical-audit.json").relative_to(ROOT)),
            ],
        )
    finally:
        server.shutdown()
        server.server_close()
        receiver_thread.join(timeout=5)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--output", type=Path, default=ROOT / "results" / "backup")
    parser.add_argument(
        "--configuration",
        choices=["baseline", "no-global-regex-candidate"],
        default="baseline",
    )
    arguments = parser.parse_args()
    output = arguments.output.resolve()
    if not output.is_relative_to(ROOT):
        parser.error("output must stay within this spike")
    manifest = Manifest(output)
    client = Client(output / "queries")
    try:
        run(client, manifest, arguments.configuration)
    except Exception as error:
        (output / "failure.txt").write_text(str(error) + "\n")
        for identifier in [
            "backup-encrypted-roundtrip",
            "backup-negative-stream",
            "backup-delete-local",
        ]:
            if identifier not in manifest.results:
                manifest.record(
                    identifier,
                    "ERROR",
                    "complete actual backup experiment",
                    {"error": str(error)},
                    blocker=str(error),
                )
        raise

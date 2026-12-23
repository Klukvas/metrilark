"""Owned disposable PostgreSQL cluster and psql-only transport (stdlib)."""

from __future__ import annotations

import os
import subprocess
import time
import uuid
from pathlib import Path


class Postgres:
    def __init__(self, existing: str | None = None) -> None:
        self.name = existing or f"metrilark-cp-ci-{uuid.uuid4().hex[:12]}"
        self.owned = existing is None
        self.port = 0

    def __enter__(self) -> Postgres:
        if self.owned:
            subprocess.run(
                [
                    "docker",
                    "run",
                    "--name",
                    self.name,
                    "--cpus",
                    "1",
                    "--memory",
                    "512m",
                    "-d",
                    "-p",
                    "127.0.0.1::5432",
                    "-e",
                    "POSTGRES_HOST_AUTH_METHOD=trust",
                    "-e",
                    "POSTGRES_DB=metrilark",
                    "postgres:18.6-bookworm",
                    "-c",
                    "log_parameter_max_length=0",
                    "-c",
                    "log_parameter_max_length_on_error=0",
                    "-c",
                    "log_error_verbosity=terse",
                    "-c",
                    "log_statement=none",
                    "-c",
                    "log_min_duration_statement=-1",
                ],
                check=True,
                capture_output=True,
                text=True,
            )
        deadline = time.monotonic() + 40
        while subprocess.run(
            [
                "docker",
                "exec",
                self.name,
                "pg_isready",
                "-h",
                "127.0.0.1",
                "-U",
                "postgres",
            ],
            capture_output=True,
        ).returncode:
            if time.monotonic() > deadline:
                self.close()
                raise RuntimeError("owned PostgreSQL did not become ready")
            time.sleep(0.2)
        published = subprocess.check_output(
            ["docker", "port", self.name, "5432"], text=True
        ).strip()
        self.port = int(published.rsplit(":", 1)[1])
        return self

    def command(self, role: str = "postgres", database: str = "metrilark") -> list[str]:
        # TCP makes session_user the actual LOGIN, including NOLOGIN rejection.
        return [
            "docker",
            "exec",
            "-i",
            self.name,
            "psql",
            "-X",
            "-h",
            "127.0.0.1",
            "-U",
            role,
            "-d",
            database,
            "-v",
            "ON_ERROR_STOP=1",
            "-A",
            "-t",
            "-F",
            "\t",
        ]

    def run(
        self,
        sql: str,
        role: str = "postgres",
        *,
        fail: bool = False,
        variables: dict[str, str] | None = None,
    ) -> str:
        # Callers use :'name' in SQL so psql quotes fixture values as literals.
        arguments = [f"--set={key}={value}" for key, value in (variables or {}).items()]
        result = subprocess.run(
            self.command(role) + arguments,
            input=sql,
            text=True,
            capture_output=True,
            timeout=35,
        )
        if fail:
            if result.returncode == 0:
                raise AssertionError(f"unexpected SQL success for {role}: {sql[:100]}")
            return result.stderr
        if result.returncode:
            raise AssertionError(f"SQL failed for {role}: {result.stderr.strip()}")
        return result.stdout.rstrip("\n")

    def file(self, path: Path) -> None:
        self.run(path.read_text())

    def logs(self) -> str:
        return subprocess.check_output(
            ["docker", "logs", self.name], stderr=subprocess.STDOUT, text=True, timeout=10
        )

    def env(self) -> dict[str, str]:
        return {
            **{key: value for key, value in os.environ.items() if not key.startswith("METRILARK__")},
            "METRILARK__ENV": "test",
            "METRILARK__CLICKHOUSE__PASSWORD": "throwaway-ci",
            **{
                f"METRILARK__{section}__{key}": value
                for section in ("CONTROL_DB", "JOURNAL_DB", "MIGRATION_DB")
                for key, value in {
                    "HOST": "127.0.0.1",
                    "PORT": str(self.port),
                    "USER": "postgres",
                    "DATABASE": "metrilark",
                    "PASSWORD": "throwaway-ci",
                    "MAX_CONNECTIONS": "2",
                }.items()
            },
        }

    def close(self) -> None:
        if self.owned:
            subprocess.run(
                ["docker", "rm", "-f", "-v", self.name], check=True, capture_output=True
            )

    def __exit__(self, *_: object) -> None:
        self.close()

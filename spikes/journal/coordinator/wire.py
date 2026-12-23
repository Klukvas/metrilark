"""Minimal simple-query PostgreSQL wire observer; never records backend keys."""

from __future__ import annotations

import socket
import struct
from typing import Any


class Pg:
    def __init__(
        self,
        user: str = "postgres",
        port: int = 26432,
        application: str = "journal_spike",
    ) -> None:
        self.sock = socket.create_connection(("127.0.0.1", port), timeout=10)
        self.sock.settimeout(35)
        body = (
            struct.pack("!I", 196608)
            + (
                f"user\0{user}\0database\0journal\0application_name\0{application}\0\0"
            ).encode()
        )
        self.sock.sendall(struct.pack("!I", len(body) + 4) + body)
        self.pid = 0
        while True:
            tag, payload = self.message()
            if tag == "K":
                self.pid = struct.unpack("!II", payload)[0]
                self._cancel_payload = payload
            if tag == "E":
                raise RuntimeError(self.fields(payload))
            if tag == "Z":
                break

    def read(self, count: int) -> bytes:
        chunks = bytearray()
        while len(chunks) < count:
            chunk = self.sock.recv(count - len(chunks))
            if not chunk:
                raise EOFError("PostgreSQL closed connection")
            chunks.extend(chunk)
        return bytes(chunks)

    def message(self) -> tuple[str, bytes]:
        tag = self.read(1).decode()
        length = struct.unpack("!I", self.read(4))[0]
        return tag, self.read(length - 4)

    @staticmethod
    def fields(payload: bytes) -> dict[str, str]:
        fields: dict[str, str] = {}
        offset = 0
        while offset < len(payload) and payload[offset]:
            key = chr(payload[offset])
            end = payload.index(0, offset + 1)
            fields[key] = payload[offset + 1 : end].decode()
            offset = end + 1
        return fields

    def send(self, sql: str) -> None:
        payload = sql.encode() + b"\0"
        self.sock.sendall(b"Q" + struct.pack("!I", len(payload) + 4) + payload)

    def receive(self) -> dict[str, Any]:
        result: dict[str, Any] = {
            "rows": [],
            "commands": [],
            "notices": [],
            "errors": [],
        }
        try:
            while True:
                tag, payload = self.message()
                if tag == "D":
                    count = struct.unpack("!H", payload[:2])[0]
                    row: list[str | None] = []
                    offset = 2
                    for _ in range(count):
                        length = struct.unpack("!i", payload[offset : offset + 4])[0]
                        offset += 4
                        row.append(
                            None
                            if length == -1
                            else payload[offset : offset + length].decode()
                        )
                        offset += max(length, 0)
                    result["rows"].append(row)
                elif tag == "C":
                    result["commands"].append(payload[:-1].decode())
                elif tag in ("E", "N"):
                    result["errors" if tag == "E" else "notices"].append(
                        self.fields(payload)
                    )
                elif tag == "Z":
                    return result
        except EOFError:
            return {**result, "eof": True}

    def query(self, sql: str) -> dict[str, Any]:
        self.send(sql)
        return self.receive()

    def scalar(self, sql: str) -> str | None:
        result = self.query(sql)
        if result["errors"]:
            raise RuntimeError(result["errors"])
        return result["rows"][0][0] if result["rows"] else None

    def cancel(self, port: int) -> None:
        with socket.create_connection(("127.0.0.1", port), timeout=5) as control:
            control.sendall(struct.pack("!II", 16, 80877102) + self._cancel_payload)

    def close(self) -> None:
        self.sock.close()

    def __enter__(self) -> Pg:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()

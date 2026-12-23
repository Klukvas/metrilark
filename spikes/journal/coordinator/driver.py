"""SQLx drop/timeout experiments and positive-control CancelRequest detector."""

from __future__ import annotations

import json
import select
import socket
import struct
import subprocess
import threading
from typing import Any
from runtime import ROOT, receiver_signal, save, sync_ready, until, waiting
from wire import Pg
from runtime import resume_receiver_after


class Proxy:
    def __init__(self) -> None:
        self.listener = socket.socket()
        self.listener.bind(("127.0.0.1", 26434))
        self.listener.listen()
        self.port = self.listener.getsockname()[1]
        self.cancel_packets = 0
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self) -> None:
        while True:
            try:
                client, _ = self.listener.accept()
            except OSError:
                return
            threading.Thread(target=self.bridge, args=(client,), daemon=True).start()

    def bridge(self, client: socket.socket) -> None:
        server = socket.create_connection(("127.0.0.1", 26432))
        try:
            header = self.exact(client, 4)
            length = struct.unpack("!I", header)[0]
            startup = self.exact(client, length - 4)
            if length == 16 and struct.unpack("!I", startup[:4])[0] == 80877102:
                self.cancel_packets += 1
            server.sendall(header + startup)
            sockets = [client, server]
            while sockets:
                readable, _, _ = select.select(sockets, [], [], 5)
                for source in readable:
                    data = source.recv(65536)
                    target = server if source is client else client
                    if not data:
                        return
                    target.sendall(data)
        except (OSError, EOFError):
            # Disconnects are the experiment stimulus; packet payloads are never logged.
            return
        finally:
            client.close()
            server.close()

    @staticmethod
    def exact(connection: socket.socket, size: int) -> bytes:
        data = bytearray()
        while len(data) < size:
            chunk = connection.recv(size - len(data))
            if not chunk:
                raise EOFError("proxy startup EOF")
            data.extend(chunk)
        return bytes(data)


def positive_control(proxy: Proxy) -> dict[str, Any]:
    with Pg(port=proxy.port) as client:
        client.send("SELECT pg_sleep(30)")
        state = waiting(client.pid, "PgSleep")
        client.cancel(proxy.port)
        result = client.receive()
    until(lambda: proxy.cancel_packets == 1)
    assert result["errors"][0]["C"] == "57014"
    return {"precondition": state, "wire": result, "detected": proxy.cancel_packets}


@resume_receiver_after
def run() -> dict[str, Any]:
    proxy = Proxy()
    control = positive_control(proxy)
    results = []
    for mode in ("drop-query", "timeout-query", "drop-commit", "timeout-commit"):
        sync_ready()
        is_commit = mode.endswith("commit")
        if is_commit:
            receiver_signal("STOP")
        url = f"postgres://ingest_writer@127.0.0.1:{proxy.port}/journal?sslmode=disable"
        process = subprocess.Popen(
            [str(ROOT / "target/release/journal-spike"), mode, url],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        try:
            assert process.stdout is not None and process.stdin is not None
            connected = json.loads(process.stdout.readline())
            state = waiting(connected["pid"], "SyncRep" if is_commit else "PgSleep")
            before = proxy.cancel_packets
            process.stdin.write("abandon\n")
            process.stdin.flush()
            output, error = process.communicate(timeout=10)
            assert process.returncode == 0, error
            discarded = json.loads(output.strip())
            with Pg() as observer:
                still_executing = observer.query(
                    f"SELECT pid,wait_event FROM pg_stat_activity WHERE pid={connected['pid']}"
                )
                observer.query(f"SELECT pg_terminate_backend({connected['pid']})")
            assert proxy.cancel_packets == before
            results.append(
                {
                    "mode": mode,
                    "precondition": state,
                    "discard": discarded,
                    "backend_after_drop": still_executing,
                    "cancel_packet_delta": proxy.cancel_packets - before,
                    "returncode": process.returncode,
                    "outcome": "PASS",
                }
            )
        finally:
            if process.poll() is None:
                process.terminate()
                process.wait(timeout=5)
            if is_commit:
                receiver_signal("CONT")
            sync_ready()
    proxy.listener.close()
    return {
        "version": "sqlx 0.9.0 / tokio 1.54.1 / PostgreSQL 180006",
        "positive_control": control,
        "cases": results,
        "outcome": "PASS",
    }


if __name__ == "__main__":
    result = run()
    save("driver", result)
    print("SQLx", result["outcome"], flush=True)

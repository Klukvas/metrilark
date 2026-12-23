"""Standalone host/VM sampler. VM: one unprivileged long-lived docker exec.

Only the explicitly armed attempt3 runner starts it. No clock adjustment or
privileges, no dependency installation. stdout is append-only raw JSONL.
"""
from __future__ import annotations

import json
import socket
import struct
import sys
import threading
import time
from typing import Any

# Keep standalone: the VM receives this source as a python -c argument, no copied files.
PERIOD_NS = 50_000_000
REFERENCE_SECONDS = 60
SOURCE = "time.cloudflare.com"
METHOD = "SNTPv4 UDP/123 four timestamps; originate-correlated, unauthenticated"
NTP_EPOCH = 2_208_988_800


def ntp_stamp(unix_ns: int) -> bytes:
    seconds, nanos = divmod(unix_ns, 1_000_000_000)
    return struct.pack("!II", (seconds + NTP_EPOCH) & 0xFFFFFFFF,
                       nanos * 2**32 // 1_000_000_000)


def unix_ns(stamp: bytes) -> int:
    seconds, fraction = struct.unpack("!II", stamp)
    return (seconds - NTP_EPOCH) * 1_000_000_000 + fraction * 1_000_000_000 // 2**32


def sntp(mono_clock: int | None) -> dict[str, Any]:
    """SNTP offset = reference UTC minus local wall time (RFC four timestamps)."""
    peer = socket.gethostbyname(SOURCE)
    with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
        sock.settimeout(3)
        sock.connect((peer, 123))
        t1 = time.time_ns()
        sent = ntp_stamp(t1)
        sock.send(bytes([0x23]) + bytes(39) + sent)
        packet = sock.recv(512)
        t4 = time.time_ns()
        observed = time.monotonic_ns() if mono_clock is None else time.clock_gettime_ns(mono_clock)
    if (len(packet) < 48 or packet[0] >> 6 == 3 or packet[0] & 7 != 4
            or (packet[0] >> 3) & 7 not in (3, 4) or not 1 <= packet[1] <= 15
            or packet[24:32] != sent or packet[32:40] == bytes(8)
            or packet[40:48] == bytes(8)):
        raise ValueError("invalid/unsynchronized/uncorrelated SNTP response")
    t2, t3 = unix_ns(packet[32:40]), unix_ns(packet[40:48])
    rtt = (t4 - t1) - (t3 - t2)
    if t3 < t2 or rtt < 0:
        raise ValueError("invalid SNTP timestamp order/RTT")
    return {"mono_ns": observed, "offset_ns": ((t2 - t1) + (t3 - t4)) // 2,
            "rtt_ns": rtt, "peer": peer}


def select_clock() -> tuple[str, int]:
    for name in ("CLOCK_MONOTONIC_RAW", "CLOCK_MONOTONIC"):
        identifier = getattr(time, name, None)
        if identifier is not None:
            try:
                time.clock_gettime_ns(identifier)
                return name, identifier
            except OSError:
                continue
    raise RuntimeError("no supported monotonic clock")


def monitor(domain: str) -> None:
    # On macOS Python's monotonic is mach_absolute_time, with a different epoch
    # from clock_gettime(CLOCK_MONOTONIC). Use the journal's exact API on host.
    clock_name, mono_clock = (("time.monotonic_ns", None) if domain == "host" else select_clock())
    read_mono = time.monotonic_ns if mono_clock is None else lambda: time.clock_gettime_ns(mono_clock)
    stop = threading.Event()
    references_done = threading.Event()
    output_lock = threading.Lock()
    errors: list[str] = []

    def emit(record: dict[str, Any]) -> None:
        with output_lock:
            print(json.dumps(record, separators=(",", ":")), flush=True)

    def reference(kind: str) -> None:
        try:
            emit({"type": "reference", "kind": kind, **sntp(mono_clock)})
        except Exception as error:
            errors.append(str(error))
            emit({"type": "error", "message": f"SNTP {kind}: {error}"})

    def references() -> None:
        reference("start")
        deadline = time.monotonic() + REFERENCE_SECONDS
        while not stop.wait(max(0, deadline - time.monotonic())):
            reference("periodic")
            deadline += REFERENCE_SECONDS
        reference("end")
        references_done.set()

    def read_stop() -> None:
        # A closed/broken controller is an error, never a clean completion.
        if sys.stdin.readline().strip() != "STOP":
            errors.append("controller EOF/invalid command")
            emit({"type": "error", "message": errors[-1]})
        stop.set()

    emit({"type": "meta", "domain": domain, "clock": clock_name,
          "period_ns": PERIOD_NS, "source": SOURCE, "method": METHOD})
    threading.Thread(target=read_stop, daemon=True).start()
    seq = 0
    stopping_at: float | None = None
    deadline = read_mono()
    # First sample precedes the start reference; final sample follows end reference.
    while True:
        before = read_mono()
        realtime = time.time_ns()
        after = read_mono()
        emit({"type": "sample", "seq": seq, "mono_ns": (before + after) // 2,
              "realtime_ns": realtime, "read_span_ns": after - before})
        seq += 1
        if seq == 1:
            threading.Thread(target=references, daemon=True).start()
        if references_done.is_set():
            break
        if stop.is_set():
            stopping_at = time.monotonic() if stopping_at is None else stopping_at
            if time.monotonic() - stopping_at > 5:
                errors.append("end reference timeout")
                emit({"type": "error", "message": errors[-1]})
                break
        # Never skip slots or fabricate backfill. Delays are visible to classifier.
        deadline += PERIOD_NS
        time.sleep(max(0, (deadline - read_mono()) / 1e9))
    emit({"type": "end", "samples": seq, "clean": not errors})


if __name__ == "__main__":
    if len(sys.argv) != 2 or sys.argv[1] not in ("host", "vm_primary", "vm_standby"):
        raise SystemExit("usage: c_clock_monitor.py host|vm_primary|vm_standby (runner-owned stdin STOP)")
    monitor(sys.argv[1])

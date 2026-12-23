"""Lifetime peak memory of a host process, so a spike between two `ps` samples still counts.

The stand runs api/ingest/worker as host processes, not containers, so there
is no cgroup `memory.peak` for them. The OS keeps the peak instead:
- macOS: proc_pid_rusage(RUSAGE_INFO_V4).ri_lifetime_max_phys_footprint
  (<sys/resource.h>: after the 16-byte uuid, the 29th uint64 field);
- Linux: VmHWM in /proc/<pid>/status.
It is the peak since the process started, so a run on a stand that already
had a heavier run reports that one too; the README says to restart the stand
between profiles for this reason.
"""
from __future__ import annotations

import ctypes
import ctypes.util
import platform
from pathlib import Path

MIB = 1024 * 1024
RUSAGE_INFO_V4 = 4
UUID_BYTES = 16
V4_UINT64_FIELDS = 35
LIFETIME_MAX_FOOTPRINT = 28  # ri_lifetime_max_phys_footprint, 0-based among the uint64 fields


class RusageInfoV4(ctypes.Structure):
    _fields_ = [("uuid", ctypes.c_uint8 * UUID_BYTES), ("values", ctypes.c_uint64 * V4_UINT64_FIELDS)]


def _darwin_peak(pid: int) -> float | None:
    path = ctypes.util.find_library("proc") or "/usr/lib/libSystem.B.dylib"
    library = ctypes.CDLL(path, use_errno=True)
    info = RusageInfoV4()
    if library.proc_pid_rusage(ctypes.c_int(pid), ctypes.c_int(RUSAGE_INFO_V4), ctypes.byref(info)) != 0:
        return None
    return info.values[LIFETIME_MAX_FOOTPRINT] / MIB


def _linux_peak(pid: int) -> float | None:
    try:
        lines = Path(f"/proc/{pid}/status").read_text().splitlines()
    except OSError:
        return None
    for line in lines:
        if line.startswith("VmHWM:"):
            return int(line.split()[1]) / 1024
    return None


def lifetime_peak_mib(pid: int) -> float | None:
    """None when the OS does not say (other user, gone, unsupported OS)."""
    system = platform.system()
    if system == "Darwin":
        return _darwin_peak(pid)
    if system == "Linux":
        return _linux_peak(pid)
    return None

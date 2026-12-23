"""Launcher-only sidecar transport; the frozen sampler is executed byte for byte."""
from __future__ import annotations

from dataclasses import dataclass
import hashlib
import json
from pathlib import Path
import re
import subprocess
from typing import Any

MONITOR_SHA256 = "3a7c3e4f7fa79d0da177d52c6b15e80b907f387b157d3017457cbd51b00f95e7"
PYTHON_IMAGE = "python:3.13-slim-bookworm@sha256:a5a7017efc5969e00ae2b91c8eb0631049a569652aa4ffc4501769049ae45c72"
MEMORY_BYTES = 64 * 1024**2
CPU_LIMIT = "1.0"
MIN_PYTHON = (3, 10)

# This wrapper adds transport/provenance only; all sampling remains in frozen source.
WRAPPER = r'''
import errno,hashlib,json,os,pathlib,runpy,sys
source=pathlib.Path('/monitor.py')
assert hashlib.sha256(source.read_bytes()).hexdigest()==sys.argv[2], 'monitor hash mismatch'
assert sys.version_info >= (3,10), 'python3 >= 3.10 required'
def identity(pid):
    return {key:os.stat('/proc/'+str(pid)+'/ns/'+key).st_ino for key in ('time','time_for_children')}
assert os.getuid()==65534 and os.getgid()==65534, 'unprivileged monitor UID/GID required'
def denied(operation):
    try:
        operation()
    except OSError as error:
        assert error.errno in (errno.EACCES,errno.EPERM), 'unexpected isolation probe error: '+str(error)
        return error.errno
    raise AssertionError('PREPARED_BLOCKED sidecar can access postgres root/PGDATA')
root='/proc/1/root'
def writable():
    descriptor=os.open(root+'/var/lib/postgresql/18/docker/PG_VERSION',os.O_WRONLY)
    os.close(descriptor)
proof={'monitor':identity('self'),'boot_id':pathlib.Path('/proc/sys/kernel/random/boot_id').read_text().strip(),'python':list(sys.version_info[:3]),'uid':os.getuid(),'gid':os.getgid(),'isolation':{'proc_root_errno':denied(lambda:os.stat(root)),'pgdata_write_errno':denied(writable)}}
with open('/monitor-output/'+sys.argv[1]+'-namespace.json','x') as out:
    json.dump(proof,out)
print(json.dumps({'launcher_namespace':proof}),flush=True)
class Tee:
    def __init__(self,stream,file): self.stream,self.file=stream,file
    def write(self,text):
        self.file.write(text); self.file.flush()
        return self.stream.write(text)
    def flush(self): self.file.flush(); self.stream.flush()
with open('/monitor-output/'+sys.argv[1]+'.jsonl','x') as raw:
    original_stdout=sys.stdout
    try:
        sys.stdout=Tee(original_stdout,raw)
        sys.argv=[str(source),sys.argv[1]]
        runpy.run_path(str(source),run_name='__main__')
    finally:
        sys.stdout=original_stdout
'''


@dataclass(frozen=True)
class Sidecar:
    image: str
    project: str
    output_volume: str
    prefix: str
    uid: int = 65534
    gid: int = 65534

    def validate(self) -> None:
        if re.fullmatch(r"python:3\.[0-9]+(?:\.[0-9]+)?-slim-bookworm@sha256:[a-f0-9]{64}", self.image) is None:
            raise ValueError("PREPARED_BLOCKED official Python slim digest unresolved/invalid")
        if (self.uid, self.gid) != (65534, 65534):
            raise ValueError("PREPARED_BLOCKED monitor requires UID/GID 65534")
        if not all(re.fullmatch(r"[a-z0-9][a-z0-9_-]{1,100}", name)
                   for name in (self.project, self.output_volume, self.prefix)):
            raise ValueError("PREPARED_BLOCKED invalid sidecar resource name")

    def arguments(self, node: str, postgres: str) -> list[str]:
        self.validate()
        source = Path(__file__).with_name("c_clock_monitor.py")
        if hashlib.sha256(source.read_bytes()).hexdigest() != MONITOR_SHA256:
            raise ValueError("PREPARED_BLOCKED frozen monitor changed")
        if node not in ("vm_primary", "vm_standby") or not re.fullmatch(r"[a-zA-Z0-9_-]+", postgres):
            raise ValueError("invalid sidecar domain/container")
        return ["docker", "run", "--rm", "-i", "--pull=never", "--name", self.prefix + "-" + node,
                "--label", "metrilark.attempt3bis=" + self.project,
                "--pid=container:" + postgres, "--cpus=" + CPU_LIMIT,
                "--memory=" + str(MEMORY_BYTES), "--memory-swap=" + str(MEMORY_BYTES),
                "--pids-limit=32", "--read-only", "--cap-drop=ALL",
                "--security-opt=no-new-privileges", f"--user={self.uid}:{self.gid}",
                "--mount", f"type=bind,src={source},dst=/monitor.py,readonly",
                "--mount", f"type=volume,src={self.output_volume},dst=/monitor-output",
                self.image, "python3", "-B", "-u", "-c", WRAPPER, node, MONITOR_SHA256]


def namespace_errors(proof: dict[str, Any], postgres: dict[str, Any]) -> list[str]:
    try:
        valid = (proof["monitor"] == postgres["namespaces"] == postgres["self_namespaces"]
                 and set(proof["monitor"]) == {"time", "time_for_children"}
                 and all(type(value) is int and value > 0 for value in proof["monitor"].values())
                 and proof["boot_id"] == postgres["boot_id"] and bool(proof["boot_id"])
                 and tuple(proof["python"][:2]) >= MIN_PYTHON
                 and proof["uid"] == proof["gid"] == 65534
                 and postgres["uid"] != 65534 and postgres["gid"] != 65534
                 and set(proof["isolation"]) == {"proc_root_errno", "pgdata_write_errno"}
                 and all(value in (1, 13) for value in proof["isolation"].values()))
        return [] if valid else ["monitor/postgres time namespaces, boot_id or python version mismatch"]
    except (KeyError, TypeError, ValueError):
        return ["missing/invalid sidecar namespace/python proof"]


def postgres_identity(container: str) -> dict[str, Any]:
    """Read target namespaces outside the sidecar, with PostgreSQL's own user."""
    output = subprocess.run(["docker", "exec", "--user", "postgres", container, "sh", "-ec",
        "id -u; id -g; stat -Lc '%i' /proc/self/ns/time /proc/self/ns/time_for_children "
        "/proc/1/ns/time /proc/1/ns/time_for_children; cat /proc/sys/kernel/random/boot_id"],
        check=True, capture_output=True, text=True, timeout=20).stdout.splitlines()
    return {"uid": int(output[0]), "gid": int(output[1]),
            "self_namespaces": dict(zip(("time", "time_for_children"), map(int, output[2:4]))),
            "namespaces": dict(zip(("time", "time_for_children"), map(int, output[4:6]))),
            "boot_id": output[6]}

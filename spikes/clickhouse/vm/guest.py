"""Own exactly one private QEMU child; never operate Docker Desktop or another VM."""
from __future__ import annotations

import json
import os
import socket
import stat
import subprocess
import time
import uuid
from pathlib import Path
from typing import Any

from harness import ROOT
from vm.bootstrap import QEMU
from vm.control import Blocked, Resources, owned_path, validate_identity
from vm.lifecycle import private_directory, raise_if_stopped, stop_safe_cleanup
from vm.process import OwnedQemu
from vm.disk import RUNTIME_HEADROOM, require_space


def free_port() -> int:
    with socket.socket() as listener:
        listener.bind(("127.0.0.1", 0))
        return listener.getsockname()[1]


class Guest:
    def __init__(self, directory: Path, run_id: str, resources: Resources = Resources(),
                 *, http_port: int | None = None, status_path: Path | None = None) -> None:
        private_directory(directory)
        self.directory = directory
        self.run_id = run_id
        self.resources = resources
        self.status_path = status_path
        self.name = f"metrilark-300-{run_id}"
        self.disk = owned_path(directory / "guest.qcow2", directory)
        if http_port is not None and not (1024 <= http_port <= 65535):
            raise Blocked("explicit HTTP port must be between 1024 and 65535")
        self.http_port = http_port or free_port()
        self.ssh_port = free_port()
        while self.ssh_port == self.http_port:
            self.ssh_port = free_port()
        self.qmp_socket = owned_path(directory / "qmp.sock", directory)
        self.process: OwnedQemu | None = None
        self.boot_number = 0
        self.provisioned = False
        self.argv: list[str] = []
        host_key = (directory / "guest_host_key.pub").read_text().split()[:2]
        (directory / "known_hosts").write_text(
            f"[127.0.0.1]:{self.ssh_port} {' '.join(host_key)}\n")

    def boot(self) -> None:
        raise_if_stopped()
        require_space(RUNTIME_HEADROOM, phase="before owned VM launch")
        if self.process is not None and self.process.poll() is None:
            raise Blocked("owned guest is already running")
        self.boot_number += 1
        if self.qmp_socket.exists() or self.qmp_socket.is_symlink():
            attributes = self.qmp_socket.lstat()
            if not stat.S_ISSOCK(attributes.st_mode) or attributes.st_uid != os.getuid():
                raise Blocked("stale QMP socket ownership mismatch")
            self.qmp_socket.unlink()
        artifacts = self.directory / "artifacts"
        self.argv = [
            str(QEMU), "-name", self.name, "-uuid", str(uuid.UUID(self.run_id)),
            "-machine", "virt-8.0,accel=hvf", "-cpu", "host", "-smp", str(self.resources.cpus),
            "-m", str(self.resources.memory_mib),
            "-display", "none", "-no-reboot",
            "-kernel", str(artifacts / "noble-server-cloudimg-arm64-vmlinuz-generic"),
            "-initrd", str(artifacts / "noble-server-cloudimg-arm64-initrd-generic"),
            "-append", "root=LABEL=cloudimg-rootfs rootwait rw console=ttyAMA0 ds=nocloud",
            "-drive", f"file={self.disk},if=none,format=qcow2,id=system,cache=writeback,aio=threads",
            "-device", f"virtio-blk-pci,drive=system,serial=spike300-{self.run_id}",
            "-drive", f"file={self.directory / 'seed.iso'},if=none,format=raw,id=seed,readonly=on",
            "-device", "virtio-blk-pci,drive=seed",
            "-netdev", (f"user,id=private,restrict=on,hostfwd=tcp:127.0.0.1:{self.ssh_port}-:22,"
                        f"hostfwd=tcp:127.0.0.1:{self.http_port}-:8123"),
            "-device", "virtio-net-pci,netdev=private,romfile=",
            "-qmp", "unix:qmp.sock,server=on,wait=off",
            "-serial", f"file:{self.directory / f'boot-{self.boot_number}.serial.log'}",
        ]
        log = self.directory / f"boot-{self.boot_number}.qemu.log"
        self.process = OwnedQemu(self.directory, {"argv": self.argv, "log": str(log),
                                 "name": self.name, "run_id": self.run_id, "disk": str(self.disk),
                                 "directory": str(self.directory), "boot_number": self.boot_number,
                                 "status_path": str(self.status_path) if self.status_path else None},
                                 on_created=lambda process:setattr(self,"process",process))
        deadline = time.monotonic() + 240
        last_update = time.monotonic()
        while time.monotonic() < deadline:
            raise_if_stopped()
            if self.process.poll() is not None:
                raise Blocked(f"private QEMU exited: {log.read_text()[-1200:]}")
            try:
                self.ssh("true", timeout=5)
                return
            except Blocked:
                raise_if_stopped()
                time.sleep(1)
            if time.monotonic() - last_update >= 30:
                print(f"WIP | role=developer | phase=verify | action=waiting VM boot {self.boot_number}", flush=True)
                last_update = time.monotonic()
        raise Blocked(f"private guest SSH did not become ready; inspect {log.name} and serial log")

    def ssh_options(self) -> list[str]:
        return ["-F", "/dev/null", "-i", str(self.directory / "controller_key"), "-o", "IdentitiesOnly=yes",
                "-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=yes",
                "-o", f"UserKnownHostsFile={self.directory / 'known_hosts'}",
                "-o", "GlobalKnownHostsFile=/dev/null", "-o", "ControlMaster=no", "-o", "ControlPath=none",
                "-o", "ConnectTimeout=5", "-o", "LogLevel=ERROR"]

    def ssh(self, script: str, *, timeout: float = 60) -> str:
        try:
            result = subprocess.run(
                ["ssh", *self.ssh_options(), "-p", str(self.ssh_port), "spike@127.0.0.1",
                 "sudo -n sh -s"], input=script, capture_output=True, text=True,
                timeout=timeout, check=False)
        except subprocess.TimeoutExpired as error:
            raise Blocked("private guest command timed out") from error
        if result.returncode:
            raise Blocked(f"private guest command failed: {result.stderr[-1200:]}")
        return result.stdout.strip()

    def upload(self, source: Path, basename: str) -> None:
        require_space(max(RUNTIME_HEADROOM, source.stat().st_size * 2), phase="before guest upload/provision allocation")
        if not basename.replace("-", "").isalnum():
            raise Blocked("invalid upload basename")
        result = subprocess.run(["scp", *self.ssh_options(), "-P", str(self.ssh_port),
                                 str(source), f"spike@127.0.0.1:{basename}"],
                                capture_output=True, text=True, timeout=120, check=False)
        if result.returncode:
            raise Blocked(f"private guest upload failed: {result.stderr[-1200:]}")

    def install(self, *, preserve_dirty_pages: bool = True) -> None:
        self.upload(self.directory / "clickhouse", "clickhouse")
        script = (ROOT / "vm" / "setup.sh").read_text()
        script = script.replace("@@MEMORY_BYTES@@", str(self.resources.clickhouse_memory_mib * 1024**2))
        script = script.replace("@@CPUS@@", str(self.resources.cpus))
        script = script.replace("@@DIRTY_WRITEBACK@@", "60000" if preserve_dirty_pages else "500")
        script = script.replace("@@DIRTY_EXPIRE@@", "60000" if preserve_dirty_pages else "3000")
        self.ssh(script, timeout=120)

    def qmp(self, operation: str) -> Any:
        attributes = self.qmp_socket.lstat()
        if (not stat.S_ISSOCK(attributes.st_mode) or attributes.st_uid != os.getuid()
                or stat.S_IMODE(attributes.st_mode) != 0o600):
            raise Blocked("QMP must be an owned mode-0600 Unix socket")
        # Relative connect avoids Darwin's short sockaddr_un path limit. No other
        # controller thread runs; restore cwd immediately after the connect.
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as connection:
            connection.settimeout(5)
            previous = os.open(".", os.O_RDONLY)
            try:
                os.chdir(self.directory)
                connection.connect("qmp.sock")
            finally:
                with stop_safe_cleanup():
                    os.fchdir(previous)
                    os.close(previous)
            with connection.makefile("rwb") as stream:
                greeting = json.loads(stream.readline())
                if "QMP" not in greeting:
                    raise Blocked("invalid QMP greeting")
                for command in ("qmp_capabilities", operation):
                    stream.write(json.dumps({"execute": command, "id": command}).encode() + b"\n")
                    stream.flush()
                    while True:
                        reply = json.loads(stream.readline())
                        if reply.get("id") == command:
                            if "error" in reply:
                                raise Blocked(f"QMP operation failed: {reply['error']}")
                            break
                return reply["return"]

    def verify_child(self) -> None:
        if self.process is None or self.process.poll() is not None:
            raise Blocked("owned QEMU child is no longer alive")
        result = subprocess.run(["ps", "-ww", "-p", str(self.process.pid), "-o", "pid=,command="],
                                capture_output=True, text=True, timeout=5, check=True)
        fields = result.stdout.strip().split(None, 1)
        if len(fields) != 2:
            raise Blocked("owned QEMU PID could not be inspected")
        validate_identity(self.name, self.run_id, self.disk, self.directory,
                          fields[1], self.process.pid, int(fields[0]))

    def verify_owned(self) -> dict:
        self.verify_child()
        assert self.process is not None
        assert self.process.guardian is not None
        if self.qmp("query-name").get("name") != self.name:
            raise Blocked("QMP run name differs from owned child")
        blocks = self.qmp("query-block")
        disks = [block["inserted"] for block in blocks if block.get("device") == "system"]
        if len(disks) != 1 or Path(disks[0]["file"]).resolve() != self.disk:
            raise Blocked("QMP effective disk differs from owned guest disk")
        cache = disks[0].get("cache", {})
        if cache.get("no-flush") is not False or cache.get("writeback") is not True:
            raise Blocked("QMP effective cache must honor guest flushes with writeback enabled")
        virtual_size = disks[0].get("image", {}).get("virtual-size")
        if type(virtual_size) is not int or virtual_size != self.resources.disk_gib * 1024**3:
            raise Blocked("QMP actual image virtual-size differs from the configured owned disk")
        return {"pid": self.process.pid, "name": self.name, "block_devices": blocks,
                "disk_virtual_bytes": virtual_size,
                "guardian_pid": self.process.guardian.pid, "controller_pid": os.getpid(),
                "owner_death_policy": "private controller pipe EOF kills guardian's exact unreaped QEMU child",
                "cache": cache, "argv": self.argv}

    def hard_cut(self, *, verified: bool = False) -> dict:
        raise_if_stopped()
        if not verified:
            self.verify_owned()
        if self.process is None or self.process.poll() is not None:
            raise Blocked("owned guest exited before the intended hard cut")
        return self.process.hard_cut()

    def close(self) -> dict:
        if self.process is None:
            return {"status":"NOT_STARTED","operation":"no_guest_child"}
        try:
            if self.process.cleanup_outcome is not None or not self.process.started:
                return self.process.shutdown()
            code=self.process.poll()
            if code is None:
                # Cleanup verifies argv even if QMP failed during boot. It is not
                # experimental evidence; guardian EOF is the final cleanup fallback.
                self.verify_child()
                return self.process.shutdown()
            return {"status":"STOPPED","operation":"already_exited","returncode":code}
        finally:
            # A previously latched stop controls the caller's eventual exit. It
            # does not turn successfully confirmed cleanup into a cleanup error.
            with stop_safe_cleanup(reraise_latched=False):
                self.process.owner_close()

    def boot_id(self) -> str:
        identifier = self.ssh("cat /proc/sys/kernel/random/boot_id")
        if len(identifier) != 36:
            raise Blocked("guest boot_id is invalid")
        return identifier

    def collect_resources(self) -> dict:
        ownership = self.verify_owned()
        actual = json.loads(self.ssh("""python3 - <<'PY'
import json,os,platform,subprocess
from pathlib import Path
meminfo=Path('/proc/meminfo').read_text().splitlines()
memory_kib=int(next(line.split()[1] for line in meminfo if line.startswith('MemTotal:')))
filesystem=os.statvfs('/var/lib/clickhouse')
limit=Path('/sys/fs/cgroup/system.slice/metrilark-powercut.service/memory.max')
value=limit.read_text().strip() if limit.exists() else None
current=Path('/sys/fs/cgroup/system.slice/metrilark-powercut.service/memory.current')
block_size=Path('/sys/class/block/vda/size')
def allocated(path):
    if not Path(path).exists():
        return 0
    result=subprocess.run(['du','-sk',path],capture_output=True,text=True,check=True,timeout=25)
    return int(result.stdout.split()[0])*1024
print(json.dumps({'target_kind':'qemu-hvf','memory_bytes':memory_kib*1024,
 'cpu_count':os.cpu_count(),'data_disk_free_bytes':filesystem.f_bavail*filesystem.f_frsize,
 'cgroup_memory_max':int(value) if value and value.isdigit() else None,
 'clickhouse_memory_current_bytes':int(current.read_text()) if current.exists() else None,
 'guest_block_device_bytes':int(block_size.read_text())*512 if block_size.exists() else None,
 'data_filesystem_total_bytes':filesystem.f_blocks*filesystem.f_frsize,
 'shadow_bytes':allocated('/var/lib/clickhouse/shadow'),
 'clickhouse_data_allocated_bytes':allocated('/var/lib/clickhouse'),
 'allocated_bytes_method':'du -sk; shadow is a separate hard-link accounting view, not additive physical bytes',
 'kernel':platform.release(),'guest_platform':platform.platform(),
 'boot_id':Path('/proc/sys/kernel/random/boot_id').read_text().strip()}))
PY"""))
        if actual["guest_block_device_bytes"] != ownership["disk_virtual_bytes"]:
            raise Blocked("guest block-device capacity differs from actual QMP disk virtual-size")
        if (actual["cpu_count"] != self.resources.cpus
                or actual["cgroup_memory_max"] != self.resources.clickhouse_memory_mib * 1024**2
                or not 0 < actual["memory_bytes"] <= self.resources.memory_mib * 1024**2):
            raise Blocked("actual guest RAM/CPU/service cgroup differs from declared measurement resources")
        return {**actual, "configured_memory_bytes": self.resources.memory_mib * 1024**2,
                "configured_cpu_count": self.resources.cpus,
                "clickhouse_hard_budget_bytes": self.resources.clickhouse_memory_mib * 1024**2,
                "configured_disk_virtual_bytes": self.resources.disk_gib * 1024**3,
                "disk_virtual_bytes": ownership["disk_virtual_bytes"],
                "disk_virtual_bytes_source": "QMP query-block inserted.image.virtual-size; cross-checked with guest vda sectors",
                "http_port": self.http_port, "full_port": self.http_port,
                "http_url": f"http://127.0.0.1:{self.http_port}", "user": "default",
                "observed_host_load_average": list(os.getloadavg()),
                "host_workload_control": "private guest isolation only; unrelated host workloads are observed, never managed",
                "ownership": ownership}

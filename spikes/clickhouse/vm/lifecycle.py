"""Private metadata writes and owner termination handling for VM controllers."""
from __future__ import annotations

import json
import os
import signal
import stat
import tempfile
import sys
from contextlib import contextmanager
from contextvars import ContextVar
from pathlib import Path
from typing import Any, Iterator

from harness import ROOT
from vm.control import RUNTIME, Blocked, owned_path


class OwnerStopped(BaseException):
    def __init__(self, signum: int) -> None:
        self.signum = signum


_first_stop: ContextVar[OwnerStopped | None] = ContextVar("vm_first_stop", default=None)


def prefer_failure(prior: BaseException | None, later: BaseException) -> BaseException:
    if isinstance(prior, OwnerStopped):
        return prior
    if isinstance(later, OwnerStopped):
        return later
    if prior is not None and not isinstance(prior, Exception):
        return prior
    if not isinstance(later, Exception):
        return later
    return prior if prior is not None else later


def raise_if_stopped() -> None:
    stopped = _first_stop.get()
    if stopped is not None:
        raise stopped


@contextmanager
def stop_safe_cleanup(*, reraise_latched: bool = True) -> Iterator[None]:
    pending = sys.exception()
    try:
        yield
    except BaseException as cleanup_error:
        raise prefer_failure(_first_stop.get() or pending, cleanup_error)
    if reraise_latched:
        raise_if_stopped()


@contextmanager
def termination_signals() -> Iterator[None]:
    token = _first_stop.set(None)
    def stop(signum: int, _frame: Any) -> None:
        first = _first_stop.get() or OwnerStopped(signum)
        _first_stop.set(first)
        raise first

    previous = {number: signal.signal(number, stop) for number in (signal.SIGINT, signal.SIGTERM)}
    try:
        try:
            yield
        finally:
            with stop_safe_cleanup():
                for number, handler in previous.items():
                    signal.signal(number, handler)
    finally:
        first = _first_stop.get()
        _first_stop.reset(token)
        if first is not None:
            raise first


def evidence_write_target(path: Path) -> Path:
    """Validate the lexical destination before any directory/file mutation."""
    target=path.absolute()
    if target == ROOT or not target.is_relative_to(ROOT) or ".." in target.parts:
        raise Blocked("VM evidence write must stay inside the owned spike ROOT")
    component=ROOT
    for part in target.relative_to(ROOT).parts:
        component=component/part
        try:
            attributes=component.lstat()
        except FileNotFoundError:
            continue
        if stat.S_ISLNK(attributes.st_mode):
            raise Blocked("VM evidence write must not traverse a symlink")
        if attributes.st_uid != os.getuid():
            raise Blocked("VM evidence write destination has a foreign owner")
        if component != target and not stat.S_ISDIR(attributes.st_mode):
            raise Blocked("VM evidence write ancestor is not a directory")
        if component == target and not stat.S_ISDIR(attributes.st_mode):
            if not stat.S_ISREG(attributes.st_mode) or attributes.st_nlink != 1:
                raise Blocked("VM evidence write target must be an exclusively owned regular file")
    return target


def write_evidence_bytes(path: Path, data: bytes) -> None:
    target=evidence_write_target(path)
    descriptor=os.open(target,os.O_WRONLY|os.O_CREAT|os.O_NOFOLLOW|os.O_NONBLOCK,0o600)
    with os.fdopen(descriptor,"wb") as output:
        attributes=os.fstat(output.fileno())
        if (not stat.S_ISREG(attributes.st_mode) or attributes.st_uid != os.getuid()
                or attributes.st_nlink != 1):
            raise Blocked("VM evidence descriptor is not exclusively owned")
        output.truncate(0)
        output.write(data)


def write_evidence_text(path: Path, text: str) -> None:
    write_evidence_bytes(path,text.encode())


def private_directory(path: Path) -> None:
    path=evidence_write_target(path)
    if path.is_symlink():
        raise Blocked("private VM directory must not be a symlink")
    path.mkdir(parents=True, mode=0o700, exist_ok=True)
    attributes = path.stat()
    if attributes.st_uid != os.getuid() or not stat.S_ISDIR(attributes.st_mode):
        raise Blocked("private VM directory must be owned by this user")
    if stat.S_IMODE(attributes.st_mode) != 0o700:
        path.chmod(0o700)


def metadata_target(path: Path) -> Path:
    path=evidence_write_target(path)
    if path.is_symlink():
        raise Blocked("VM metadata target must not be a symlink")
    resolved = owned_path(path, RUNTIME)
    for parent in (path.parent, *path.parent.parents):
        if parent == RUNTIME.parent:
            break
        if parent.is_symlink():
            raise Blocked("VM metadata parent must not be a symlink")
    private_directory(resolved.parent)
    return resolved


def write_owned_json(path: Path, value: dict, run_id: str, *, create: bool = False) -> None:
    """Never follow a target symlink or touch a predictable sibling temporary file."""
    target = metadata_target(path)
    data = (json.dumps({**value, "run_id": run_id}, indent=2, sort_keys=True) + "\n").encode()
    if create:
        descriptor = os.open(target, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600)
        with os.fdopen(descriptor, "wb") as output:
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        return
    descriptor = os.open(target, os.O_RDONLY | os.O_NOFOLLOW)
    with os.fdopen(descriptor, "r") as source:
        attributes = os.fstat(source.fileno())
        prior = json.load(source)
    if (not stat.S_ISREG(attributes.st_mode) or attributes.st_uid != os.getuid()
            or attributes.st_nlink != 1 or prior.get("run_id") != run_id):
        raise Blocked("VM metadata target ownership changed")
    if prior.get("status") in {"STOPPED", "OWNER_LOST", "EXITED", "BLOCKED"} and value.get("status") == "SERVING":
        raise Blocked("terminal VM metadata cannot return to SERVING")
    descriptor, temporary_name = tempfile.mkstemp(prefix=".vm-metadata-", dir=target.parent)
    temporary = Path(temporary_name)
    try:
        with os.fdopen(descriptor, "wb") as output:
            output.write(data)
            output.flush()
            os.fsync(output.fileno())
        current = target.lstat()
        if (current.st_dev, current.st_ino) != (attributes.st_dev, attributes.st_ino):
            raise Blocked("VM metadata target changed during atomic update")
        os.replace(temporary, target)
    finally:
        with stop_safe_cleanup():
            if temporary.exists():
                temporary.unlink()  # Only the exclusive temporary created by this call.

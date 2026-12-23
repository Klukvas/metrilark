"""Typed immutable seed sink policy MODEL; no real IPC, UID or fsync proof.

Launcher-derived expected peer identities are external axioms. This models their
binding to closed kinds/sections and operation, never a new service or OS grant.
"""

from dataclasses import dataclass
from hashlib import sha256
import json
from uuid import UUID

from accounting import Request
from model_types import Closed

KINDS = {
    "seed_source",
    "seed_input",
    "seed_overlap",
    "seed_gap_actuals",
    "seed_verification",
}
STAGES = (
    "temp_write",
    "file_fsync",
    "no_replace_publish",
    "directory_fsync",
    "readback",
)
SECTIONS = {
    "seed_source": (("cp_header", "worker"), ("quota_rows", "ingestion")),
    "seed_input": (("cp", "worker"), ("source", "ingestion")),
    "seed_overlap": (("source", "ingestion"),),
    "seed_gap_actuals": (("cp", "worker"),),
    "seed_verification": (("cp", "worker"), ("source", "ingestion")),
}


@dataclass(frozen=True)
class Section:
    name: str
    uid: int
    pid: int
    content: bytes


@dataclass(frozen=True)
class Artifact:
    kind: str
    request: Request
    sections: tuple[Section, ...]
    row_count: int
    byte_count: int
    content_hash: str


def raw_body(sections: tuple[Section, ...]) -> bytes:
    return b"".join(
        section.name.encode()
        + b"\x00"
        + str(len(section.content)).encode()
        + b"\x00"
        + section.content
        for section in sections
    )


def artifact(kind: str, request: Request, sections: tuple[Section, ...]) -> Artifact:
    raw = raw_body(sections)
    rows = sum(len(section.content.splitlines()) for section in sections)
    return Artifact(kind, request, sections, rows, len(raw), sha256(raw).hexdigest())


@dataclass(frozen=True)
class Invocation:
    kind: str
    request: Request
    worker_uid: int
    worker_pid: int
    ingestion_uid: int
    ingestion_pid: int
    actor_uid: int
    file_cap: int = 256 * 1024 * 1024
    store_cap: int = 1024 * 1024 * 1024
    buffer_cap: int = 8 * 1024 * 1024

    def validate(self) -> None:
        if (
            self.kind not in KINDS
            or self.actor_uid in {self.worker_uid, self.ingestion_uid}
            or self.worker_uid == self.ingestion_uid
            or any(
                type(value) is not int or value <= 0
                for value in (
                    self.worker_uid,
                    self.worker_pid,
                    self.ingestion_uid,
                    self.ingestion_pid,
                    self.actor_uid,
                    self.file_cap,
                    self.store_cap,
                    self.buffer_cap,
                )
            )
        ):
            raise Closed(
                "fixed launcher/distinct actor and producer identities required"
            )
        try:
            if str(UUID(self.request.operation)) != self.request.operation:
                raise Closed("canonical operation UUID required")
        except (ValueError, AttributeError) as error:
            raise Closed("operation cannot select arbitrary filesystem path") from error


@dataclass(frozen=True)
class Published:
    value: Artifact
    path: str
    body: bytes
    stages: tuple[str, ...]


@dataclass(frozen=True)
class SeedSink:
    entries: tuple[Published, ...] = ()

    def capture(
        self,
        invocation: Invocation,
        value: Artifact,
        *,
        free_bytes: int,
        crash_after: str = "",
    ) -> tuple["SeedSink", Published | None]:
        invocation.validate()
        if invocation.kind != value.kind or invocation.request != value.request:
            raise Closed("actor envelope operation/kind/origin/cut/scope mismatch")
        section_policy = SECTIONS[value.kind]
        if tuple(section.name for section in value.sections) != tuple(
            name for name, _ in section_policy
        ):
            raise Closed("closed fixed role-tagged sections required")
        for section, (_, role) in zip(value.sections, section_policy):
            peer = (
                (invocation.worker_uid, invocation.worker_pid)
                if role == "worker"
                else (invocation.ingestion_uid, invocation.ingestion_pid)
            )
            if (section.uid, section.pid) != peer:
                raise Closed("kernel peer UID/PID model mismatch")
            if len(section.content) > invocation.buffer_cap:
                raise Closed("bounded streaming chunk cap")
            for line in section.content.splitlines():
                try:
                    if not isinstance(json.loads(line), dict):
                        raise Closed("typed row must be object")
                except (ValueError, UnicodeError) as error:
                    raise Closed("partial/corrupt typed body") from error
        raw = raw_body(value.sections)
        if (
            value.byte_count != len(raw)
            or value.row_count
            != sum(len(section.content.splitlines()) for section in value.sections)
            or value.content_hash != sha256(raw).hexdigest()
        ):
            raise Closed("header/body count/bytes/hash mismatch")
        path = f"seed-artifacts/{value.request.origin.dataset}/{value.request.operation}/{value.kind}"
        if any(
            char in value.request.origin.dataset for char in ("/", "\\", "\x00")
        ) or value.request.origin.dataset in {".", ".."}:
            raise Closed("dataset cannot traverse derived namespace")
        for previous in self.entries:
            if previous.path == path:
                if (
                    previous.value != value
                    or previous.body != raw
                    or previous.stages != STAGES
                ):
                    raise Closed(
                        "create-once conflicting retry or corrupt durable body"
                    )
                return self, previous
        if (
            len(raw) > invocation.file_cap
            or sum(len(item.body) for item in self.entries) + len(raw)
            > invocation.store_cap
            or free_bytes - len(raw) < 2 * 1024 * 1024 * 1024
        ):
            raise Closed("seed file/store/free-space cap")
        if crash_after and crash_after not in STAGES:
            raise Closed("unknown crash point")
        if crash_after in STAGES[:-1]:
            return self, None
        published = Published(value, path, raw, STAGES)
        return SeedSink((*self.entries, published)), published

    def reopen(self, expected: Artifact) -> Published:
        for published in self.entries:
            if published.value == expected:
                if (
                    published.stages != STAGES
                    or published.body != raw_body(expected.sections)
                    or sha256(published.body).hexdigest() != expected.content_hash
                ):
                    raise Closed("missing/corrupt readback body")
                return published
        raise Closed("hash-only or missing seed body")

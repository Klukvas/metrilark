"""Shared value types; position ordering requires caller-verified provenance.

None is a *verified* bottom, never an unknown or unavailable observation.
"""

from dataclasses import dataclass
from hashlib import sha256
from typing import TypeAlias

Position: TypeAlias = tuple[int, int] | None
INT64_MAX = (1 << 63) - 1
MAX_EPOCH = (1 << 23) - 1


class Closed(ValueError):
    """Required evidence is absent, invalid, or outside the supported model."""


@dataclass(frozen=True)
class Origin:
    dataset: str
    activation: str
    epoch: int

    def __post_init__(self) -> None:
        if type(self.dataset) is not str or type(self.activation) is not str or not self.dataset or not self.activation:
            raise Closed("origin identity is required")
        if type(self.epoch) is not int or not 1 <= self.epoch <= MAX_EPOCH:
            raise Closed("origin epoch outside supported range")


def validate_position(position: Position) -> Position:
    if position is None:
        return None
    if (
        not isinstance(position, tuple)
        or len(position) != 2
        or any(type(value) is not int for value in position)
        or not 1 <= position[0] <= (1 << 64) - 1
        or not 1 <= position[1] <= INT64_MAX
    ):
        raise Closed("invalid paired txid/seq position")
    return position


def position_key(position: Position) -> tuple[int, int]:
    """Order only positions whose origin/lineage the caller has proved."""
    return validate_position(position) or (0, 0)


def min_position(*positions: Position) -> Position:
    """Return verified bottom if any input is bottom; reject empty input."""
    if not positions:
        raise Closed("position minimum requires evidence")
    return min(positions, key=position_key)


WIDTH = 1 << 40


def bounds(epoch: int) -> tuple[int, int]:
    if type(epoch) is not int or not 1 <= epoch <= MAX_EPOCH:
        raise Closed("epoch exhaustion/overflow; no automatic rollover")
    lower, upper = (epoch - 1) * WIDTH + 1, epoch * WIDTH
    if upper > INT64_MAX:
        raise Closed("bigint overflow")
    return lower, upper


@dataclass(frozen=True)
class Binding:
    parent: Origin
    slot: str
    incarnation: str
    assignment: str
    operation: str


@dataclass(frozen=True)
class Session:
    name: str
    origin: Origin
    slot: str
    incarnation: str
    cache_size: int
    cached: tuple[int, ...] = ()
    connected: bool = True


@dataclass(frozen=True)
class Row:
    origin: Origin
    txid: int
    seq: int


@dataclass(frozen=True)
class Meta:
    origin: Origin
    slot: str
    incarnation: str
    phase: str = "active"
    assignment: str | None = None
    target: str | None = None
    target_incarnation: str | None = None
    operation: str | None = None


def digest(label: str) -> str:
    """Deterministic non-secret fixture digest, not an authenticity claim."""
    return sha256(label.encode()).hexdigest()

"""Frozen input contract; SQL arrays must be validated before native UNNEST."""

from __future__ import annotations

from collections.abc import Sequence
from pathlib import Path
from uuid import UUID

ROOT = Path(__file__).resolve().parent


def validate_triples(
    environments: Sequence[str | None],
    dimensions: Sequence[str | int | None],
    keys: Sequence[str | bytes | None],
    *,
    business: bool,
) -> None:
    if not len(environments) == len(dimensions) == len(keys):
        raise ValueError("lookup input: unequal parallel array lengths")
    for index, (environment, dimension, key) in enumerate(
        zip(environments, dimensions, keys, strict=True)
    ):
        if environment is None or dimension is None or key is None:
            raise ValueError(f"lookup input[{index}]: NULL-bearing tuple")
        UUID(environment)
        if business:
            valid = isinstance(dimension, str) and isinstance(key, bytes)
        else:
            valid = (
                type(dimension) is int
                and -32768 <= dimension <= 32767
                and isinstance(key, str)
            )
        if not valid:
            raise ValueError(f"lookup input[{index}]: invalid typed tuple")

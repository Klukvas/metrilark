"""Necessary whole-partition retention feasibility, not a runtime allocator model."""

from dataclasses import dataclass

MICROSECOND = 1
MINUTE = 60 * 1_000_000
HOUR = 60 * MINUTE
PHYSICAL_OVERHANG = 90 * MINUTE


@dataclass(frozen=True)
class DropBounds:
    """Inclusive integer-microsecond interval for one atomic whole-table DROP."""

    earliest_us: int
    latest_us: int

    @property
    def is_feasible(self) -> bool:
        return self.earliest_us <= self.latest_us


def drop_bounds(
    first_accepted_us: int,
    last_accepted_us: int,
    window_us: int,
    overhang_us: int = PHYSICAL_OVERHANG,
) -> DropBounds:
    """Retain the last row through exact W; remove the first by W+overhang.

    Excludes scheduling, lock/snapshot waits and DETACH/DROP latency. Feasibility
    here is sufficient only for this ideal atomic DROP arithmetic, not the ADR.
    """
    values = (first_accepted_us, last_accepted_us, window_us, overhang_us)
    if any(type(value) is not int for value in values):
        raise ValueError("timestamps and durations must be integer microseconds")
    if last_accepted_us < first_accepted_us or window_us <= 0 or overhang_us < 0:
        raise ValueError("ordered timestamps, positive W and nonnegative overhang required")
    return DropBounds(
        last_accepted_us + window_us + MICROSECOND,
        first_accepted_us + window_us + overhang_us,
    )


@dataclass(frozen=True)
class RetentionCase:
    topology: str
    table: str
    width_us: int
    window_us: int

    @property
    def bounds(self) -> DropBounds:
        # Two rows suffice to refute a universal whole-partition guarantee.
        return drop_bounds(0, self.width_us - MICROSECOND, self.window_us)


CASES = (
    RetentionCase("both_4h", "event", 4 * HOUR, 96 * HOUR),
    RetentionCase("both_4h", "business", 4 * HOUR, 168 * HOUR),
    RetentionCase("event_4h_business_1h", "event", 4 * HOUR, 96 * HOUR),
    RetentionCase("event_4h_business_1h", "business", HOUR, 168 * HOUR),
)


@dataclass(frozen=True)
class MaintenanceWitness:
    """One schedule permitted by ADR §5, not a trace from PostgreSQL."""

    threshold_us: int
    previous_job_us: int
    job_us: int
    snapshot_wait_us: int
    physical_drop_us: int
    deadline_us: int


def hourly_snapshot_witness() -> MaintenanceWitness:
    """Hourly leaf [0,1h); grid :04/:14/:24; nine minutes of old snapshot."""
    threshold = HOUR + 96 * HOUR + 15 * MINUTE
    grid_origin = 4 * MINUTE
    period = 10 * MINUTE
    job = grid_origin + ((threshold - grid_origin) // period + 1) * period
    snapshot_wait = 9 * MINUTE
    return MaintenanceWitness(
        threshold,
        job - period,
        job,
        snapshot_wait,
        job + snapshot_wait,
        96 * HOUR + PHYSICAL_OVERHANG,
    )

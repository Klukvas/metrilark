"""Offline Harrell–Davis estimates and paired acquisition-block bootstrap.

The beta continued fraction follows the incomplete-beta identity (DLMF 8.17).
No SciPy dependency, asymptotic estimator, or beta evaluation inside resampling.
"""
from __future__ import annotations

import math
import random
from functools import lru_cache
from typing import Any

QUANTILES = tuple(range(10, 100, 10)) + (95, 99)
THRESHOLDS = {50: 5.0, 95: 10.0}
BLOCK_SIZE = 10
BOOTSTRAPS = 2000
SEED = 120105


def _beta_fraction(a: float, b: float, x: float) -> float:
    tiny = 1e-300
    qab, qap, qam = a + b, a + 1, a - 1
    c = 1.0
    d = 1 - qab * x / qap
    d = tiny if abs(d) < tiny else d
    d = 1 / d
    result = d
    for iteration in range(1, 1001):
        twice = 2 * iteration
        for coefficient in (
            iteration * (b - iteration) * x / ((qam + twice) * (a + twice)),
            -(a + iteration) * (qab + iteration) * x / ((a + twice) * (qap + twice)),
        ):
            d = 1 + coefficient * d
            d = tiny if abs(d) < tiny else d
            c = 1 + coefficient / c
            c = tiny if abs(c) < tiny else c
            d = 1 / d
            change = d * c
            result *= change
        if abs(change - 1) <= 3e-14:
            return result
    raise ArithmeticError("incomplete beta continued fraction did not converge")


def regularized_beta(x: float, a: float, b: float) -> float:
    if not all(math.isfinite(v) for v in (x, a, b)) or not 0 <= x <= 1 or min(a, b) <= 0:
        raise ValueError("beta requires finite x in [0,1] and positive shapes")
    if x in (0, 1):
        return x
    factor = math.exp(math.lgamma(a + b) - math.lgamma(a) - math.lgamma(b)
                      + a * math.log(x) + b * math.log1p(-x))
    if x < (a + 1) / (a + b + 2):
        result = factor * _beta_fraction(a, b, x) / a
    else:
        result = 1 - factor * _beta_fraction(b, a, 1 - x) / b
    if not math.isfinite(result) or result < -1e-12 or result > 1 + 1e-12:
        raise ArithmeticError("invalid incomplete beta result")
    return min(1.0, max(0.0, result))


@lru_cache(maxsize=256)
def hd_weights(size: int, quantile: float) -> tuple[tuple[int, float], ...]:
    if size < 1 or not 0 < quantile < 1:
        raise ValueError("HD requires N >= 1 and quantile in (0,1)")
    a, b = (size + 1) * quantile, (size + 1) * (1 - quantile)
    weights = []
    for index in range(size):
        low, high = index / size, (index + 1) / size
        if low >= (a + 1) / (a + b + 2):
            weight = regularized_beta(1 - low, b, a) - regularized_beta(1 - high, b, a)
        else:
            weight = regularized_beta(high, a, b) - regularized_beta(low, a, b)
        if weight < -1e-12:
            raise ArithmeticError("negative HD weight")
        weights.append(max(0.0, weight))
    total = math.fsum(weights)
    if not math.isfinite(total) or abs(total - 1) > 1e-9:
        raise ArithmeticError("HD weights do not sum to one")
    return tuple((index, weight / total) for index, weight in enumerate(weights) if weight > 0)


def _estimate(ordered: list[float], weights: tuple[tuple[int, float], ...]) -> float:
    # Centering preserves an exactly constant sample, including strict boundaries.
    center = ordered[0]
    return center + math.fsum((ordered[index] - center) * weight for index, weight in weights)


def harrell_davis(values: list[float], quantile: float) -> float:
    if not values or not all(math.isfinite(value) and value >= 0 for value in values):
        raise ValueError("HD requires finite nonnegative timings")
    return _estimate(sorted(values), hd_weights(len(values), quantile))


def linear_percentile(ordered: list[float], probability: float) -> float:
    """Type 7 linear interpolation, used only for bootstrap interval endpoints."""
    position = (len(ordered) - 1) * probability
    low = math.floor(position)
    fraction = position - low
    return ordered[low] + fraction * (ordered[min(low + 1, len(ordered) - 1)] - ordered[low])


def absolute_interval(signed: list[float]) -> list[float]:
    low, high = signed
    return [0.0 if low <= 0 <= high else min(abs(low), abs(high)), max(abs(low), abs(high))]


def classify(intervals: dict[str, dict[str, Any]]) -> str:
    if any(intervals[f"p{q}"]["absolute_ci95_ms"][0] > limit for q, limit in THRESHOLDS.items()):
        return "fail"
    if any(intervals[f"p{q}"]["absolute_ci95_ms"][1] - intervals[f"p{q}"]["absolute_ci95_ms"][0] > limit
           for q, limit in THRESHOLDS.items()):
        return "inconclusive"
    if all(intervals[f"p{q}"]["absolute_ci95_ms"][1] < limit for q, limit in THRESHOLDS.items()):
        return "pass"
    return "inconclusive"


def statistics(existing: list[float], missing: list[float], *, minimum: int = 1000,
               block_size: int = BLOCK_SIZE, replicates: int = BOOTSTRAPS,
               bootstrap_seed: int = SEED) -> dict[str, Any]:
    size = len(existing)
    if (size != len(missing) or size < minimum or block_size < 1 or size % block_size
            or replicates < BOOTSTRAPS):
        raise ValueError("complete equal-class blocks and >=2000 bootstrap replicates required")
    if not all(math.isfinite(value) and value >= 0 for value in existing + missing):
        raise ValueError("finite nonnegative timings required")
    weights = {q: hd_weights(size, q / 100) for q in QUANTILES}
    groups = {}
    ordered_groups = []
    for label, values in (("existing", existing), ("nonexisting", missing)):
        ordered = sorted((value, index // block_size) for index, value in enumerate(values))
        ordered_groups.append(ordered)
        groups[label] = {"N": size, **{f"p{q}": _estimate([value for value, _ in ordered], weights[q])
                                       for q in QUANTILES}}
    distribution: dict[int, list[float]] = {q: [] for q in QUANTILES}
    rng = random.Random(bootstrap_seed)
    blocks = size // block_size
    for _ in range(replicates):
        multiplicities = [0] * blocks
        for _ in range(blocks):
            multiplicities[rng.randrange(blocks)] += 1
        # Multiplicity expansion preserves the original value order: no replicate sorting.
        resampled = [[value for value, block in ordered for _ in range(multiplicities[block])]
                     for ordered in ordered_groups]
        for q in QUANTILES:
            distribution[q].append(_estimate(resampled[0], weights[q]) - _estimate(resampled[1], weights[q]))
    shifts = {}
    for q in QUANTILES:
        ordered = sorted(distribution[q])
        signed = [linear_percentile(ordered, .025), linear_percentile(ordered, .975)]
        delta = groups["existing"][f"p{q}"] - groups["nonexisting"][f"p{q}"]
        shifts[f"p{q}"] = {"signed_delta_ms": delta, "signed_ci95_ms": signed,
                             "absolute_delta_ms": abs(delta), "absolute_ci95_ms": absolute_interval(signed)}
    return {**groups, "shifts": shifts, "classification": classify(shifts),
            "absolute_delta_p95_ms": shifts["p95"]["absolute_delta_ms"],
            "bootstrap": {"replicates": replicates, "seed": bootstrap_seed, "block_size_per_class": block_size,
                          "blocks": blocks, "interval": "pointwise percentile, type-7 linear endpoints",
                          "absolute_interval": "image of signed 95% interval; not percentiles of absolute replicates"},
            "criterion": "upper CI95 |delta p50| <5 ms AND |delta p95| <10 ms"}


def aa_diagnostics(rows: list[dict[str, Any]]) -> dict[str, Any]:
    biased_runs = [row["run"] for row in rows
                   if any(row["shifts"][f"p{q}"]["absolute_ci95_ms"][0] >= limit
                          for q, limit in THRESHOLDS.items())]
    warnings = [f"{row['run']}: A/A CI inconclusive; E2E decision unchanged" for row in rows
                if row["classification"] == "inconclusive" and row["run"] not in biased_runs]
    return {"aa_calibration_status": "biased" if biased_runs else (
                "pass" if rows and all(row["classification"] == "pass" for row in rows) else "inconclusive"),
            "aa_bias_runs": biased_runs, "aa_warnings": warnings,
            "aa_classifications": [{"run": row["run"], "classification": row["classification"]} for row in rows]}


def combine_classification(e2e: str, aa_biased: bool) -> str:
    return "inconclusive" if aa_biased else e2e

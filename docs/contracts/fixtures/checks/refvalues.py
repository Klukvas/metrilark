"""Wire representation of exact report values, from metrics.md «Формат значений»."""
from __future__ import annotations

from .refreport import Numbers
from .rules import RATE_KEYS, SPEC, round4


def number(value):
    return None if value is None else int(value) if value.denominator == 1 else float(value)


def fields(current: Numbers, previous: Numbers | None = None, compare: bool = False) -> dict:
    result = {"value": float(round4(current.value)) if current.value is not None else None}
    if current.reason:
        result["reason"] = current.reason
    if current.denominator is not None:
        result.update(numerator=number(current.numerator), denominator=number(current.denominator),
                      low_sample=current.denominator < 30 or
                      (previous is not None and previous.denominator is not None and previous.denominator < 30))
    if compare:
        result["previous"] = float(round4(previous.value)) if previous and previous.value is not None else None
        if previous and previous.reason:
            result["previous_reason"] = previous.reason
        if previous and previous.denominator is not None:
            result.update(previous_numerator=number(previous.numerator), previous_denominator=number(previous.denominator))
    return result


def metric(key: str, current: Numbers, previous: Numbers | None = None,
           compare: bool = False, incomplete: bool = False, basis: str = "daily_unique_sum") -> dict:
    unit, estimate = SPEC[key]
    result = {"key": key, "unit": unit, **fields(current, previous, compare),
              "estimate": estimate, "suppressed": False}
    if key == "visitors":
        result["basis"] = basis
    if compare:
        result["change_kind"] = "absolute" if key in RATE_KEYS else "relative"
        if incomplete:
            result.update(previous=None, change=None, change_reason="incomplete_baseline")
            for field in ("previous_reason", "previous_numerator", "previous_denominator"):
                result.pop(field, None)
        elif current.value is None:
            result.update(change=None, change_reason="no_value")
        elif previous is None or previous.value is None or (key not in RATE_KEYS and previous.value == 0):
            result.update(change=None, change_reason="no_baseline")
        else:
            delta = current.value - previous.value
            result["change"] = float(round4(delta if key in RATE_KEYS else delta / previous.value))
    return result


def metrics(model, query: dict, now, goal: dict | None, keys: list[str], row_predicate=None) -> list[dict]:
    comparison = model.comparison(query, now)
    current = model.metrics(query, model.current(query, now), goal, row_predicate)
    previous_window = model.previous_window(comparison)
    previous = model.metrics(query, previous_window, goal, row_predicate) if previous_window else {}
    return [metric(key, current[key], previous.get(key), comparison is not None,
                   bool(comparison and comparison.get("_incomplete"))) for key in keys]


def comparison_data(model, query: dict, now) -> dict:
    comparison = model.comparison(query, now)
    return {"comparison": {k: v for k, v in comparison.items() if not k.startswith("_")}} if comparison else {}

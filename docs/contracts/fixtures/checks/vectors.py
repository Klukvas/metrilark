"""Vectors: replay fingerprint (ADR-0002 п. 6), visitor_id (ADR-0005 п. 2), public ids (ADR-0003 п. 10),
quota thresholds (ADR-0004 п. 11)."""
from __future__ import annotations

import copy
import hashlib
import hmac
import ipaddress
import json
import math
import struct
import uuid
from decimal import Decimal
from typing import Callable

from .common import FIXTURES, NegativeCase, fail, load_json, parse_instant

HERE = FIXTURES

# --- JCS (RFC 8785) -----------------------------------------------------------

def es_number(value: int | float) -> str:
    """Serialize a number exactly like ECMAScript Number#toString (RFC 8785 §3.2.2.3)."""
    if isinstance(value, bool):
        raise TypeError("bool is not a number")
    if isinstance(value, int) and abs(value) < 2**53:
        return str(value)
    value = float(value)
    if not math.isfinite(value):
        raise ValueError("JCS forbids NaN and Infinity")
    if value == 0:
        return "0"
    sign = "-" if value < 0 else ""
    # repr gives the shortest round-trip digits, as ECMAScript requires.
    parts = Decimal(repr(abs(value))).normalize().as_tuple()
    digits = "".join(map(str, parts.digits))
    k = len(digits)
    n = parts.exponent + k
    if k <= n <= 21:
        body = digits + "0" * (n - k)
    elif 0 < n <= 21:
        body = digits[:n] + "." + digits[n:]
    elif -6 < n <= 0:
        body = "0." + "0" * (-n) + digits
    else:
        exponent = n - 1
        mantissa = digits[0] + ("." + digits[1:] if k > 1 else "")
        body = f"{mantissa}e{'+' if exponent >= 0 else '-'}{abs(exponent)}"
    return sign + body


def jcs(value) -> str:
    if value is None:
        return "null"
    if value is True:
        return "true"
    if value is False:
        return "false"
    if isinstance(value, (int, float)):
        return es_number(value)
    if isinstance(value, str):
        return json.dumps(value, ensure_ascii=False)
    if isinstance(value, list):
        return "[" + ",".join(jcs(item) for item in value) + "]"
    if isinstance(value, dict):
        keys = sorted(value, key=lambda key: key.encode("utf-16-be"))
        return "{" + ",".join(json.dumps(k, ensure_ascii=False) + ":" + jcs(value[k]) for k in keys) + "}"
    raise TypeError(f"unsupported JSON value: {value!r}")


def hmac_tag(key: bytes, obj, length: int) -> str:
    return hmac.new(key, jcs(obj).encode("utf-8"), hashlib.sha256).digest()[:length].hex()


def check_relations(where: str, vectors: list[dict], value_field: str) -> None:
    by_id = {vector["id"]: vector[value_field] for vector in vectors}
    for vector in vectors:
        relation = vector.get("relation")
        if not relation:
            continue
        must_differ = relation.startswith("!")
        other = relation.lstrip("!")
        if other not in by_id:
            fail(where, f"{vector['id']} refers to unknown vector {other}")
        elif (by_id[other] == vector[value_field]) == must_differ:
            fail(where, f"{vector['id']} relation {relation} does not hold")


def check_payload_matches_object(where: str, vector: dict) -> None:
    payload, obj = vector["payload"], vector["stage1_fingerprint_object"]
    occurred = parse_instant(payload["occurred_at"])
    occurred_ms = int(occurred.timestamp()) * 1000 + occurred.microsecond // 1000
    if obj["occurred_at_ms"] != occurred_ms:
        fail(where, f"{vector['id']} occurred_at_ms does not match payload")
    if obj["name"] != payload["name"] or obj["business_key"] != payload.get("business_key"):
        fail(where, f"{vector['id']} name/business_key do not match payload")
    for field in ("pageview_id", "engaged_ms"):  # present in both or in neither (ADR-0011)
        if (field in obj) != (field in payload) or obj.get(field) != payload.get(field):
            fail(where, f"{vector['id']} {field} does not match payload")


def check_fingerprint_doc(where: str, doc: dict, validate_event) -> None:
    key = bytes.fromhex(doc["hmac_key_hex"])
    length = doc["tag_bytes"]
    for number, expected in doc["jcs_number_vectors"]:
        if es_number(number) != expected:
            fail(where, f"JCS number {number!r} -> {es_number(number)}, expected {expected}")
    for vector in doc["vectors"]:
        obj = vector["stage1_fingerprint_object"]
        if jcs(obj) != vector["canonical_jcs"]:
            fail(where, f"{vector['id']} canonical_jcs does not match its object")
        if hmac_tag(key, obj, length) != vector["fp_tag"]:
            fail(where, f"{vector['id']} fp_tag mismatch")
        if obj["env"] != vector["context"]["environment_id"] or obj["src"] != vector["context"]["source_class"]:
            fail(where, f"{vector['id']} env/src differ from context")
        check_payload_matches_object(where, vector)
        if validate_event:
            for error in validate_event(vector["payload"]):
                fail(where, f"{vector['id']} payload: {error}")
    check_relations(where, doc["vectors"], "fp_tag")
    for vector in doc["bk_vectors"]:
        if jcs(vector["object"]) != vector["canonical_jcs"] or hmac_tag(key, vector["object"], length) != vector["bk_tag"]:
            fail(where, f"{vector['id']} bk_tag mismatch")


# --- visitor_id (ADR-0005, п. 2) ---------------------------------------------

def length_prefixed(data: bytes) -> bytes:
    return struct.pack(">I", len(data)) + data


def normalize_ip(text: str) -> bytes:
    address = ipaddress.ip_address(text)
    if address.version == 6 and address.ipv4_mapped:
        address = address.ipv4_mapped
    return address.packed if address.version == 4 else address.packed[:8]


def normalize_user_agent(text: str | None) -> bytes:
    data = (text or "").strip(" \t").encode("utf-8")
    return data[:512].decode("utf-8", "ignore").encode("utf-8")


def visitor_id(salt: bytes, project_id: str, environment_id: str, ip: str, user_agent: str) -> tuple[int, str]:
    info = b"mlk.visitor.v1" + length_prefixed(uuid.UUID(project_id).bytes) + length_prefixed(uuid.UUID(environment_id).bytes)
    prk = hmac.new(b"", salt, hashlib.sha256).digest()
    project_key = hmac.new(prk, info + b"\x01", hashlib.sha256).digest()
    message = length_prefixed(normalize_ip(ip)) + length_prefixed(normalize_user_agent(user_agent))
    digest = hmac.new(project_key, message, hashlib.sha256).digest()[:8]
    return int.from_bytes(digest, "big"), digest.hex()


def check_visitor_doc(where: str, doc: dict) -> None:
    salt = bytes.fromhex(doc["salt_hex"])
    for vector in doc["vectors"]:
        number, hex_value = visitor_id(salt, doc["project_id"], vector["environment_id"], vector["ip"], vector["user_agent"])
        if str(number) != vector["visitor_id"] or hex_value != vector["visitor_id_hex"]:
            fail(where, f"{vector['id']} visitor_id mismatch")
    check_relations(where, doc["vectors"], "visitor_id")


# --- quota thresholds (ADR-0004 п. 11, 4-04 S1) -------------------------------

THRESHOLD_MARKS = {"trial": (80, 100), "paid": (50, 80, 100)}  # 50 % is a paid scale mark only
STOP_POINT_PCT = {"trial": 100, "paid": 120}
LETTER_MARKS = ("80", "100")


def threshold_expectation(given: dict) -> dict:
    """Mark = included × pct / 100 + credits (integer, floored as admission does); reached at billable ≥ mark."""
    kind, q, credits = given["plan_kind"], given["included_events"], given["credits"]
    marks = {str(pct): q * pct // 100 + credits for pct in THRESHOLD_MARKS[kind]}
    reached = [mark for mark, value in marks.items() if given["billable"] >= value]
    stop_point = q * given["stop_point_pct"] // 100
    return {"marks": marks, "stop_point_events": stop_point, "stop_mark": stop_point + credits,
            "level": reached[-1] if reached else "none", "letters": [mark for mark in reached if mark in LETTER_MARKS]}


def check_quota_thresholds(where: str, doc: dict) -> None:
    covered = set()
    for vector in doc["vectors"]:
        given = vector["input"]
        kind = given.get("plan_kind")
        if kind not in THRESHOLD_MARKS or given.get("stop_point_pct") != STOP_POINT_PCT[kind]:
            fail(where, f"{vector['id']}: plan_kind trial or paid with its stop point 100 / 120 %")
            continue
        expected = threshold_expectation(given)
        for key, value in expected.items():
            if vector["expected"].get(key) != value:
                fail(where, f"{vector['id']} {key}: {vector['expected'].get(key)} != {value}")
        if set(vector["expected"]) != set(expected):
            fail(where, f"{vector['id']}: expected holds exactly {sorted(expected)}")
        on_mark = given["billable"] in expected["marks"].values()
        covered |= {(kind, given["credits"] > 0), ("on_mark", on_mark)}
    needed = {(kind, credits) for kind in THRESHOLD_MARKS for credits in (False, True)} | {("on_mark", True)}
    if not needed <= covered:
        fail(where, f"quota threshold vectors must cover trial/paid × with/without credits and a billable exactly on a mark; "
                    f"missing {sorted(needed - covered)}")


def check(schemas) -> int:
    validate_event = schemas.event if schemas else None
    fingerprint = load_json(HERE / "vectors" / "fingerprint.json")
    visitor = load_json(HERE / "vectors" / "visitor.json")
    thresholds = load_json(HERE / "vectors" / "quota_thresholds.json")
    check_fingerprint_doc("vectors/fingerprint.json", fingerprint, validate_event)
    check_visitor_doc("vectors/visitor.json", visitor)
    check_quota_thresholds("vectors/quota_thresholds.json", thresholds)
    return (len(fingerprint["vectors"]) + len(fingerprint["bk_vectors"]) + len(visitor["vectors"])
            + len(thresholds["vectors"]))


def negative_cases() -> list[NegativeCase]:
    def fingerprint_tag(schemas) -> None:
        doc = load_json(HERE / "vectors" / "fingerprint.json")
        vectors = [dict(v) for v in doc["vectors"]]
        vectors[0]["fp_tag"] = "00" * doc["tag_bytes"]
        check_fingerprint_doc("selftest:vectors/fingerprint.json", {**doc, "vectors": vectors}, None)

    def visitor_value(schemas) -> None:
        doc = load_json(HERE / "vectors" / "visitor.json")
        vectors = [dict(v) for v in doc["vectors"]]
        vectors[0]["visitor_id"] = str(int(vectors[0]["visitor_id"]) + 1)
        check_visitor_doc("selftest:vectors/visitor.json", {**doc, "vectors": vectors})

    def jcs_number(schemas) -> None:
        doc = load_json(HERE / "vectors" / "fingerprint.json")
        numbers = [list(pair) for pair in doc["jcs_number_vectors"]]
        numbers[0][1] = numbers[0][1] + "0"
        check_fingerprint_doc("selftest:vectors/fingerprint.json", {**doc, "jcs_number_vectors": numbers}, None)

    def thresholds(mutate) -> Callable[[object], None]:
        def run(schemas) -> None:
            doc = copy.deepcopy(load_json(HERE / "vectors" / "quota_thresholds.json"))
            mutate(doc["vectors"])
            check_quota_thresholds("selftest:vectors/quota_thresholds.json", doc)
        return run

    def _trial_has_50pct(vectors: list[dict]) -> None:
        trial = next(v for v in vectors if v["input"]["plan_kind"] == "trial")
        trial["expected"]["marks"] = {"50": trial["input"]["included_events"] // 2 + trial["input"]["credits"],
                                      **trial["expected"]["marks"]}

    def _credits_ignored(vectors: list[dict]) -> None:
        vector = next(v for v in vectors if v["input"]["credits"] > 0)
        given = vector["input"]
        vector["expected"]["marks"] = {mark: given["included_events"] * int(mark) // 100 for mark in vector["expected"]["marks"]}

    def _letter_for_50pct(vectors: list[dict]) -> None:
        vector = next(v for v in vectors if v["expected"]["level"] == "50")
        vector["expected"]["letters"] = ["50"]

    def _no_vector_on_mark(vectors: list[dict]) -> None:
        for vector in vectors:
            if vector["input"]["billable"] in vector["expected"]["marks"].values():
                vector["input"]["billable"] -= 1
                vector["expected"] = threshold_expectation(vector["input"])

    return [NegativeCase("vectors: trial quota vector has a 50 % mark", thresholds(_trial_has_50pct), expect="marks"),
            NegativeCase("vectors: quota marks ignore window credits", thresholds(_credits_ignored), expect="marks"),
            NegativeCase("vectors: 50 % mark sends a letter", thresholds(_letter_for_50pct), expect="letters"),
            NegativeCase("vectors: no quota vector exactly on a mark", thresholds(_no_vector_on_mark), expect="exactly on a mark"),
            NegativeCase("vectors: wrong fp_tag", fingerprint_tag, expect="fp_tag mismatch"),
            NegativeCase("vectors: wrong visitor_id", visitor_value, expect="visitor_id mismatch"),
            NegativeCase("vectors: wrong JCS number", jcs_number, expect="JCS number")]

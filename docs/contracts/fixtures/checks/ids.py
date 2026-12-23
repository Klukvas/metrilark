"""Identifier codecs: TypeID of API ids and public id / diagnostic token values.

* TypeID (api.openapi.yaml, `org_…`, `prj_…`): 128-bit UUID, big-endian, padded
  with two zero bits at the FRONT to 130 bits, 26 Crockford base32 chars, lower
  case — the first char is therefore 0-7.
* Credential channel (ADR-0003 п. 10, consilium 0-26): literal prefix decides
  403 `wrong_key_type` before any format check, see `channel_outcome`.
* Public id `mlk_{prod,stg}_pk_` and diagnostic token `mlk_{prod,stg}_dt_`
  (ADR-0003 п. 10, `DiagnosticTokenValue`): 16 bytes big-endian padded with two
  zero bits at the END to 130 bits (26 chars), then CRC32 (IEEE 802.3) of the
  ASCII bytes of those 26 chars, big-endian, padded with three zero bits at the
  END to 35 bits (7 chars). Input is case-insensitive; output is lower case.
* Backend key `mlk_{prod,stg}_sk_` (ADR-0003 п. 10, «Упаковка», consilium 1-06):
  32 bytes big-endian in base62 `0-9A-Za-z` (ASCII order), zero-padded on the
  LEFT to 43 chars, then CRC32 (IEEE 802.3) of the ASCII bytes of those 43
  chars in the same alphabet, zero-padded on the LEFT to 6 chars. The prefix is
  not covered by the CRC; case is significant.
"""
from __future__ import annotations

import copy
import re
import uuid
import zlib

from .common import FIXTURES, NegativeCase, fail, load_json

ALPHABET = "0123456789abcdefghjkmnpqrstvwxyz"
DECODE = {char: index for index, char in enumerate(ALPHABET)}
TYPEID = re.compile(r"([a-z]+)_([0-7][0-9a-hjkmnp-tv-z]{25})", re.ASCII)
SECRET_LIKE = re.compile(r"(mlk)_(prod|stg)_(pk|dt)_([0-9a-hjkmnp-tv-z]{26})([0-9a-hjkmnp-tv-z]{7})", re.ASCII)


def encode_bits(value: int, bits: int) -> str:
    if bits % 5 or value >> bits:
        raise ValueError("value does not fit the requested width")
    return "".join(ALPHABET[(value >> shift) & 31] for shift in range(bits - 5, -1, -5))


def decode_bits(text: str) -> int:
    value = 0
    for char in text:
        value = (value << 5) | DECODE[char]
    return value


def typeid(prefix: str, raw_uuid: str) -> str:
    return f"{prefix}_{encode_bits(uuid.UUID(raw_uuid).int, 130)}"


def typeid_to_uuid(value: str) -> str | None:
    match = TYPEID.fullmatch(value)
    return str(uuid.UUID(int=decode_bits(match.group(2)))) if match else None


def crc_chars(body: str) -> str:
    return encode_bits(zlib.crc32(body.encode("ascii")) << 3, 35)


def public_value(prefix: str, raw: bytes) -> str:
    """prefix like `mlk_prod_pk_`; raw is 16 bytes."""
    if len(raw) != 16:
        raise ValueError("public values carry exactly 16 bytes")
    body = encode_bits(int.from_bytes(raw, "big") << 2, 130)
    return prefix + body + crc_chars(body)


def parse_public_value(value: str, kind: str) -> tuple[str | None, str | None]:
    """Return (normalized value, None) or (None, reason) for an input of `kind` (pk|dt)."""
    if not value.isascii():  # lower-casing first would turn U+212A KELVIN SIGN into `k`
        return None, "invalid_format"
    match = SECRET_LIKE.fullmatch(value.lower())
    if not match or match.group(3) != kind:
        return None, "invalid_format"
    body, crc = match.group(4), match.group(5)
    if decode_bits(body) & 0b11:
        return None, "invalid_padding"
    if crc != crc_chars(body):
        return None, "invalid_crc"
    return value.lower(), None


def check_public_vector(where: str, vector: dict) -> None:
    name = vector["id"]
    if "bytes_hex" in vector:
        prefix = f"mlk_{vector['environment']}_{vector['kind']}_"
        built = public_value(prefix, bytes.fromhex(vector["bytes_hex"]))
        if built != vector.get("normalized"):
            fail(where, f"{name}: encoding gives {built}, expected {vector.get('normalized')}")
    normalized, reason = parse_public_value(vector["input"], vector["kind"])
    if vector["valid"] and "normalized" not in vector:
        fail(where, f"{name}: a valid vector needs `normalized`")
    elif vector["valid"] != (normalized is not None):
        fail(where, f"{name}: valid must be {normalized is not None} ({reason})")
    elif normalized is not None and normalized != vector["normalized"]:
        fail(where, f"{name}: normalizes to {normalized}, expected {vector['normalized']}")
    elif normalized is None and reason != vector.get("reason"):
        fail(where, f"{name}: rejected with {reason}, expected {vector.get('reason')}")


SECRET_PREFIX = re.compile(r"mlk_(prod|stg)_sk_", re.ASCII)
PUBLIC_PREFIX = re.compile(r"mlk_(prod|stg)_pk_", re.ASCII)
CHANNELS = {"bearer": "Authorization: Bearer", "header": "X-Metrilark-Project", "pid": "pid"}


BASE62 = "0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz"
SECRET_KEY = re.compile(r"mlk_(prod|stg)_sk_([0-9A-Za-z]{43})([0-9A-Za-z]{6})", re.ASCII)


def base62(value: int, width: int) -> str:
    digits = ""
    while value:
        value, rest = divmod(value, 62)
        digits = BASE62[rest] + digits
    return digits.rjust(width, "0")


def secret_key(environment: str, raw: bytes) -> str:
    body = base62(int.from_bytes(raw, "big"), 43)
    return f"mlk_{environment}_sk_{body}{base62(zlib.crc32(body.encode('ascii')), 6)}"


def secret_key_valid(value: str) -> bool:
    match = SECRET_KEY.fullmatch(value)
    return bool(match) and base62(zlib.crc32(match.group(2).encode("ascii")), 6) == match.group(3)


def check_secret_vector(where: str, vector: dict) -> None:
    if secret_key_valid(vector["input"]) != vector["valid"]:
        fail(where, f"{vector['id']}: valid must be {not vector['valid']}")
    if "bytes_hex" in vector:
        expected = secret_key(vector["environment"], bytes.fromhex(vector["bytes_hex"]))
        if expected != vector["input"]:
            fail(where, f"{vector['id']}: secret key encoding gives {expected}")
    if "display_suffix" in vector and vector["input"][-4:] != vector["display_suffix"]:
        fail(where, f"{vector['id']}: display_suffix must be the last 4 characters")


def channel_outcome(channel: str, value: str) -> str:
    """ADR-0003 п. 10: the channel is decided by the literal prefix before format, CRC, cache and PostgreSQL.

    Bearer takes only `_sk_`, the header and `pid` only `_pk_`; a credential of the other channel is 403
    `wrong_key_type`. Anything else that fails the format of its own channel is 401, like an unknown value.
    `checked` — the value goes on to the cache and PostgreSQL. The backend key body format is 1-06's.
    """
    if channel == "bearer":
        if PUBLIC_PREFIX.match(value):
            return "wrong_key_type"
        return "checked" if SECRET_PREFIX.match(value) else "unauthorized"
    if SECRET_PREFIX.match(value):
        return "wrong_key_type"
    normalized, _ = parse_public_value(value, "pk")
    return "checked" if normalized else "unauthorized"


def check_channel_vector(where: str, vector: dict) -> None:
    if vector["channel"] not in CHANNELS:
        fail(where, f"{vector['id']}: channel must be one of {sorted(CHANNELS)}")
        return
    outcome = channel_outcome(vector["channel"], vector["input"])
    if outcome != vector["outcome"]:
        fail(where, f"{vector['id']}: channel check gives {outcome}, expected {vector['outcome']}")
    if vector.get("http_status") != {"wrong_key_type": 403, "unauthorized": 401, "checked": None}[outcome]:
        fail(where, f"{vector['id']}: http_status disagrees with outcome {outcome}")


def check_typeid_vector(where: str, vector: dict) -> None:
    if typeid(vector["prefix"], vector["uuid"]) != vector["typeid"]:
        fail(where, f"{vector['id']}: typeid of {vector['uuid']} != {vector['typeid']}")
    if typeid_to_uuid(vector["typeid"]) != vector["uuid"]:
        fail(where, f"{vector['id']}: {vector['typeid']} does not decode to {vector['uuid']}")


def check_doc(where: str, doc: dict, schemas) -> None:
    for vector in doc["public_ids"]:
        check_public_vector(where, vector)
        if schemas and vector["valid"] and "normalized" in vector:
            component = "PublicId" if vector["kind"] == "pk" else "DiagnosticTokenValue"
            for error in schemas.openapi(component)(vector["normalized"]):
                fail(where, f"{vector['id']}: {error}")
        if schemas and vector["kind"] == "dt":
            schema_ok = not schemas.openapi("DiagnosticTokenInput")(vector["input"])
            if schema_ok != vector.get("input_schema_valid", vector["valid"]):
                fail(where, f"{vector['id']}: DiagnosticTokenInput acceptance is {schema_ok}")
    for vector in doc["typeids"]:
        check_typeid_vector(where, vector)
    for vector in doc["channels"]:
        check_channel_vector(where, vector)
    for vector in doc["secret_keys"]:
        check_secret_vector(where, vector)
        if schemas and vector["valid"]:
            secret = schemas.openapi("BackendKeyCreated")({"key": None, "secret": vector["input"]})
            if any("secret" in str(error) for error in secret):
                fail(where, f"{vector['id']}: BackendKeyCreated.secret rejects a valid key")


def check(schemas) -> int:
    doc = load_json(FIXTURES / "vectors" / "ids.json")
    check_doc("vectors/ids.json", doc, schemas)
    return len(doc["public_ids"]) + len(doc["typeids"]) + len(doc["channels"]) + len(doc["secret_keys"])


def _mutated(mutate) -> NegativeCase:
    def run(schemas) -> None:
        doc = copy.deepcopy(load_json(FIXTURES / "vectors" / "ids.json"))
        mutate(doc)
        check_doc("selftest:vectors/ids.json", doc, schemas)
    return run


def negative_cases() -> list[NegativeCase]:
    def flip_crc(doc: dict) -> None:
        first = doc["public_ids"][0]
        last = first["normalized"][-1]
        first["normalized"] = first["normalized"][:-1] + ("0" if last != "0" else "1")

    def accept_bad_crc(doc: dict) -> None:
        bad = next(v for v in doc["public_ids"] if v.get("reason") == "invalid_crc")
        bad["valid"] = True
        bad["normalized"] = bad["input"]

    def wrong_typeid(doc: dict) -> None:
        doc["typeids"][0]["typeid"] = doc["typeids"][0]["typeid"][:-1] + "0"

    def secret_in_pid_unauthorized(doc: dict) -> None:
        vector = next(v for v in doc["channels"] if v["outcome"] == "wrong_key_type" and v["channel"] == "pid")
        vector["outcome"], vector["http_status"] = "unauthorized", 401

    def flip_secret_crc(doc: dict) -> None:
        first = doc["secret_keys"][0]
        last = first["input"][-1]
        first["input"] = first["input"][:-1] + ("0" if last != "0" else "1")

    return [NegativeCase("ids: wrong CRC in a valid public id", _mutated(flip_crc), expect="encoding gives"),
            NegativeCase("ids: wrong CRC in a valid backend key", _mutated(flip_secret_crc),
                         expect="secret key encoding gives"),
            NegativeCase("ids: secret key in pid answered 401 (wrong_key_type)", _mutated(secret_in_pid_unauthorized),
                         expect="channel check gives wrong_key_type"),
            NegativeCase("ids: invalid CRC marked valid", _mutated(accept_bad_crc), expect="valid must be False"),
            NegativeCase("ids: TypeID does not match its UUID", _mutated(wrong_typeid), expect="typeid of")]

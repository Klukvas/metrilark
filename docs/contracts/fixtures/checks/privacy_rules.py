"""Reference implementation of the stage 1 cleaning rules of privacy.md.

Written from docs/contracts/privacy.md alone, without the ingestion code, so the
cleaner of ticket 2-02 is checked against expectations it did not write (gate G-30).
checks/privacy.py runs every fixtures/privacy/*.json case through these functions.

URL parsing covers the subset of the WHATWG URL Standard the fixtures use: special
and non-special schemes, userinfo, ports, IPv4/IPv6/IDN hosts, dot segments, path
percent-encoding. IDN labels go through the stdlib IDNA 2003 codec, which agrees
with UTS #46 for every label in the fixtures (no ß, ς, joiners or emoji).
"""
from __future__ import annotations

import ipaddress
import json
import math
import re
import string
from collections import Counter
from dataclasses import dataclass
from decimal import Decimal
from encodings import idna as idna_codec
from pathlib import Path
from typing import Any, Callable

REDACTED = "[redacted]"
ALLOWED_PARAMS = ("utm_source", "utm_medium", "utm_campaign", "utm_term", "utm_content", "ref")
PATH_LIMIT = 512
TRUNCATED = "/:truncated"
PARAM_LIMIT = 128
FIELD_LIMIT = 2048
EVENT_LIMIT = 16384
PROPERTIES_MAX = 30
PROPERTY_STRING_LIMIT = 256
PROPERTIES_JCS_LIMIT = 4096
BUSINESS_KEY_LIMIT = 128
EVENT_FIELDS = frozenset({"schema_version", "event_id", "name", "occurred_at",
                          "url", "referrer", "properties", "business_key"})

# --- WHATWG URL subset ----------------------------------------------------------

SPECIAL_SCHEMES = frozenset({"http", "https", "ws", "wss", "ftp", "file"})
SCHEME = re.compile(r"([A-Za-z][A-Za-z0-9+.\-]*):")
C0_OR_SPACE = "".join(chr(code) for code in range(0x21))
FORBIDDEN_HOST = frozenset("\x00\t\n\r #/:<>?@[\\]^|")
FORBIDDEN_DOMAIN = FORBIDDEN_HOST | frozenset("%\x7f") | frozenset(chr(code) for code in range(0x20))
PATH_ENCODE = frozenset(' "#<>?^`{}')  # WHATWG path percent-encode set
DOUBLE_DOT = frozenset({"..", ".%2e", "%2e.", "%2e%2e"})
SINGLE_DOT = frozenset({".", "%2e"})
DUMMY_BASE = "https://base.invalid"
PERCENT = re.compile(r"%([0-9A-Fa-f]{2})")
UNRESERVED = frozenset(string.ascii_letters + string.digits + "-._~")
IPV4_PART = {16: re.compile(r"[0-9A-Fa-f]*"), 8: re.compile(r"[0-7]*"), 10: re.compile(r"[0-9]+")}


class UrlError(ValueError):
    """The input cannot be parsed as a URL (privacy.md, URL step 1)."""


class OpaqueUrlError(UrlError):
    """A URL with an opaque path (privacy.md, URL step 2): rejected with field code opaque_url."""


@dataclass(frozen=True)
class ParsedUrl:
    scheme: str
    host: str | None
    path: str
    query: str | None


def parse_url(raw: str) -> ParsedUrl:
    text = re.sub(r"[\t\n\r]", "", raw.strip(C0_OR_SPACE))
    match = SCHEME.match(text)
    if match is None:
        raise UrlError("no scheme")
    scheme = match.group(1).lower()
    rest = text[match.end():].partition("#")[0]
    rest, has_query, query = rest.partition("?")
    query_or_none = query if has_query else None
    if scheme == "file":
        return ParsedUrl(scheme, None, _file_path(rest), query_or_none)
    if scheme in SPECIAL_SCHEMES:
        return _parse_special(scheme, rest, query_or_none)
    return _parse_non_special(scheme, rest, query_or_none)


def _first_slash(text: str, special: bool) -> int:
    hits = [index for index in (text.find("/"), text.find("\\") if special else -1) if index >= 0]
    return min(hits, default=len(text))


def _parse_special(scheme: str, rest: str, query: str | None) -> ParsedUrl:
    rest = rest.lstrip("/\\")
    cut = _first_slash(rest, special=True)
    host = _parse_authority(rest[:cut], special=True)
    return ParsedUrl(scheme, host, _serialize_path(rest[cut:], special=True), query)


def _file_path(rest: str) -> str:
    if rest[:2].replace("\\", "/") == "//":
        rest = rest[2:]
        rest = rest[_first_slash(rest, special=True):]
    return _serialize_path(rest, special=True)


def _parse_non_special(scheme: str, rest: str, query: str | None) -> ParsedUrl:
    if rest.startswith("//"):
        rest = rest[2:]
        cut = _first_slash(rest, special=False)
        host = _parse_authority(rest[:cut], special=False)
        return ParsedUrl(scheme, host, _serialize_path(rest[cut:], special=False), query)
    if rest.startswith("/"):
        return ParsedUrl(scheme, None, _serialize_path(rest, special=False), query)
    # Opaque path (mailto:, data:, javascript:, about:): the canonical form «{path}» of such a
    # path could not be parsed again, and the path may carry content, so the URL is rejected.
    raise OpaqueUrlError("opaque path")


def _parse_authority(authority: str, special: bool) -> str:
    host, port = _split_port(authority.rpartition("@")[2])
    if not re.fullmatch(r"[0-9]*", port) or (port and int(port) > 65535):
        raise UrlError("invalid port")
    if host == "" and (special or port):
        raise UrlError("empty host")
    return _parse_host(host, special)


def _split_port(text: str) -> tuple[str, str]:
    if not text.startswith("["):
        host, _, port = text.partition(":")
        return host, port
    end = text.find("]")
    if end < 0:
        return text, ""
    tail = text[end + 1:]
    if tail and not tail.startswith(":"):
        raise UrlError("garbage after IPv6 host")
    return text[:end + 1], tail[1:]


def _parse_host(text: str, special: bool) -> str:
    if text.startswith("["):
        if not text.endswith("]") or "%" in text:
            raise UrlError("invalid IPv6 host")
        try:
            return f"[{ipaddress.IPv6Address(text[1:-1]).compressed}]"
        except ValueError as error:
            raise UrlError("invalid IPv6 host") from error
    if not special:
        if any(char in FORBIDDEN_HOST for char in text):
            raise UrlError("forbidden host code point")
        return _percent_encode(text, frozenset())
    domain = _domain_to_ascii(percent_decode(text))
    if any(char in FORBIDDEN_DOMAIN for char in domain):
        raise UrlError("forbidden domain code point")
    return _ipv4(domain) if _ends_in_number(domain) else domain


def _domain_to_ascii(domain: str) -> str:
    # WHATWG/UTS #46 maps these separators before processing IDNA labels.
    # Preserve empty labels: the host parser and trailing-dot rule handle them.
    labels = re.split(r"[.\u3002\uff0e\uff61]", domain)
    try:
        return ".".join(label.lower() if label.isascii() else idna_codec.ToASCII(label).decode("ascii")
                        for label in labels)
    except UnicodeError as error:
        raise UrlError("invalid IDN host") from error


def _ipv4_parts(domain: str) -> list[str]:
    parts = domain.split(".")
    return parts[:-1] if parts[-1] == "" and len(parts) > 1 else parts


def _ends_in_number(domain: str) -> bool:
    last = _ipv4_parts(domain)[-1]
    return bool(re.fullmatch(r"[0-9]+|0[xX][0-9A-Fa-f]*", last))


def _ipv4_number(part: str) -> int:
    if part[:2].lower() == "0x":
        digits, base = part[2:], 16
    elif len(part) > 1 and part.startswith("0"):
        digits, base = part[1:], 8
    else:
        digits, base = part, 10
    if not IPV4_PART[base].fullmatch(digits):
        raise UrlError("invalid IPv4 part")
    return int(digits, base) if digits else 0


def _ipv4(domain: str) -> str:
    parts = _ipv4_parts(domain)
    if len(parts) > 4:
        raise UrlError("invalid IPv4 host")
    numbers = [_ipv4_number(part) for part in parts]
    if any(number > 255 for number in numbers[:-1]) or numbers[-1] >= 256 ** (5 - len(numbers)):
        raise UrlError("invalid IPv4 host")
    value = sum(number * 256 ** (3 - index) for index, number in enumerate(numbers[:-1])) + numbers[-1]
    return str(ipaddress.IPv4Address(value))


def _percent_encode(text: str, extra: frozenset[str]) -> str:
    return "".join("".join(f"%{byte:02X}" for byte in char.encode("utf-8"))
                   if ord(char) < 0x20 or ord(char) > 0x7E or char in extra else char
                   for char in text)


def percent_decode(text: str) -> str:
    parts = re.split(r"(%[0-9A-Fa-f]{2})", text)
    data = b"".join(bytes([int(part[1:], 16)]) if PERCENT.fullmatch(part) else part.encode("utf-8")
                    for part in parts)
    return data.decode("utf-8", errors="replace")


def _serialize_path(raw: str, special: bool) -> str:
    text = raw.replace("\\", "/") if special else raw
    if not text:
        return "/" if special else ""
    segments = (text if text.startswith("/") else "/" + text).split("/")[1:]
    return "/" + "/".join(_resolve_dots(segments))


def _resolve_dots(segments: list[str]) -> tuple[str, ...]:
    output: tuple[str, ...] = ()
    last = len(segments) - 1
    for index, segment in enumerate(segments):
        tail = ("",) if index == last else ()
        lowered = segment.lower()
        if lowered in DOUBLE_DOT:
            output = output[:-1] + tail
        elif lowered in SINGLE_DOT:
            output = output + tail
        else:
            output = output + (_percent_encode(segment, PATH_ENCODE),)
    return output


# --- PII value heuristics (privacy.md, «Значения») -------------------------------

EMAIL = re.compile(r"[^\s@]+@[^\s@]+\.[^\s@]{2,}")
JWT = re.compile(r"eyJ[A-Za-z0-9_-]{5,}\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]*")
IBAN = re.compile(r"[A-Z]{2}[0-9]{2}[A-Z0-9]{11,30}")
PHONE = re.compile(r"[+0-9 ().\-]+")
# A maximal run of digits joined by at most one space or hyphen, anywhere in the value
# (decision 0-23, P2). Expressible without look-around, as in the Rust regex crate.
DIGIT_RUN = re.compile(r"[0-9](?:[ \-]?[0-9])*")
UUID = re.compile(r"[0-9a-fA-F]{8}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{4}-[0-9a-fA-F]{12}")
HEX = re.compile(r"[0-9a-fA-F]{32,}")
SECRET = re.compile(r"[A-Za-z0-9+/_=\-]{32,}")
E164 = re.compile(r"\+[0-9]{8,15}")


def _digits(value: str) -> str:
    return "".join(char for char in value if char in string.digits)


def _luhn(digits: str) -> bool:
    doubled = (int(digit) * (2 if index % 2 else 1) for index, digit in enumerate(reversed(digits)))
    return sum(number - 9 if number > 9 else number for number in doubled) % 10 == 0


def _has_card_window(run: str) -> bool:
    """Some consecutive groups of the run hold 13–19 digits in total and pass Luhn.

    A window starts and ends at a separator or at the edge of the run, so a card next to other
    digits is found while a date range or a long unseparated id is not cut into arbitrary windows.
    """
    groups = re.split(r"[ \-]", run)
    return any(13 <= len(digits := "".join(groups[first:last])) <= 19 and _luhn(digits)
               for first in range(len(groups)) for last in range(first + 1, len(groups) + 1))


def _is_card(value: str) -> bool:
    """privacy.md, «Номер карты»."""
    return any(_has_card_window(match.group()) for match in DIGIT_RUN.finditer(value))


def _is_iban(value: str) -> bool:
    compact = value.replace(" ", "")
    if IBAN.fullmatch(compact) is None:
        return False
    rearranged = compact[4:] + compact[:4]
    return int("".join(str(int(char, 36)) for char in rearranged)) % 97 == 1


def _is_ip(value: str) -> bool:
    if "%" in value:
        return False
    try:
        ipaddress.ip_address(value)
    except ValueError:
        return False
    return True


def shannon_entropy(value: str) -> float:
    data = value.encode("utf-8")
    return -sum(count / len(data) * math.log2(count / len(data)) for count in Counter(data).values())


KEY_PREFIXES = frozenset("sk pk rk mlk whsec ghp gho ghs ghu ghr glpat pat xapp xoxa xoxb xoxp xoxs".split())
MAIL_PROVIDERS = frozenset("gmail yahoo outlook hotmail icloud proton protonmail yandex ukr mail".split())
MAIL_DOMAINS = frozenset("com net org ua ru me".split())
VOWEL = re.compile(r"[aeiouy]")


def _is_slugged_email(parts: list[str]) -> bool:
    for index, part in enumerate(parts):
        if part == "at" and parts[index + 1:index + 2] and parts[index + 1] in MAIL_PROVIDERS:
            domain = next((item for item in parts[index + 2:] if item != "dot"), "")
            if domain in MAIL_DOMAINS:
                return True
    return False


def _is_readable_slug(value: str) -> bool:
    """privacy.md, «Читаемый slug»: exempt from the «Секрет» heuristic only."""
    parts = value.split("-")
    if len(parts) < 3 or not KEY_PREFIXES.isdisjoint(parts) or _is_slugged_email(parts):
        return False
    words = long_words = unhexed = tags = digits = 0
    for part in parts:
        if re.fullmatch(r"[0-9]+", part):
            digits += len(part)
        elif re.fullmatch(r"[a-z]{1,24}", part):
            if re.search(r"[^aeiouy]{6}", part):
                return False
            if len(part) > 1 and VOWEL.search(part):
                words += 1
                long_words += len(part) >= 5
                unhexed += re.search(r"[g-z]", part) is not None
        elif re.fullmatch(r"[a-z0-9]{1,4}", part):
            tags += 1
            digits += sum(character.isdigit() for character in part)
        else:
            return False
    return digits <= 8 and tags <= 2 and unhexed >= 2 and long_words >= 2 and words * 2 >= len(parts)


HEURISTICS: tuple[tuple[str, Callable[[str], bool]], ...] = (
    ("email", lambda value: EMAIL.search(value) is not None),
    ("jwt", lambda value: JWT.search(value) is not None),
    ("bearer", lambda value: value[:7].lower() == "bearer "),
    ("card", _is_card),
    ("iban", _is_iban),
    ("phone", lambda value: PHONE.fullmatch(value) is not None and len(_digits(value)) >= 9),
    ("ip", _is_ip),
    ("uuid", lambda value: UUID.fullmatch(value) is not None),
    ("hex", lambda value: HEX.fullmatch(value) is not None),
    ("secret", lambda value: SECRET.fullmatch(value) is not None and shannon_entropy(value) >= 3.0
     and not _is_readable_slug(value)),
)


def pii_matches(value: str) -> tuple[str, ...]:
    return tuple(name for name, matches in HEURISTICS if matches(value))


# --- URL stage 1 (privacy.md, «URL») ---------------------------------------------

ULID = re.compile(r"[0-9A-HJKMNP-TV-Za-hjkmnp-tv-z]{26}")
ALNUM16 = re.compile(r"[A-Za-z0-9]{16,}")
TOKEN16 = re.compile(r"[A-Za-z0-9_\-]{16,}")


def segment_rule(segment: str) -> int | None:
    """Number of the first matching row of the identifier-segment table, or None."""
    decoded = percent_decode(segment)
    has_digit = any(char in string.digits for char in decoded)
    rules = (
        (1, lambda: bool(pii_matches(decoded))),
        (2, lambda: decoded.startswith("@")),
        (3, lambda: re.fullmatch(r"[0-9]{5,}", decoded) is not None),
        (4, lambda: ULID.fullmatch(decoded) is not None),
        (5, lambda: ALNUM16.fullmatch(decoded) is not None and has_digit
            and any(char in string.ascii_letters for char in decoded)),
        (6, lambda: TOKEN16.fullmatch(decoded) is not None and has_digit
            and any(char in string.ascii_uppercase for char in decoded)
            and any(char in string.ascii_lowercase for char in decoded)),
    )
    return next((number for number, matches in rules if matches()), None)


def _normalize_percent(segment: str) -> str:
    def normalize(match: re.Match[str]) -> str:
        char = chr(int(match.group(1), 16))
        return char if char in UNRESERVED else "%" + match.group(1).upper()
    escaped = re.sub(r"%(?![0-9A-Fa-f]{2})", "%25", segment)
    return PERCENT.sub(normalize, escaped)


def path_segments(path: str) -> tuple[str, ...]:
    """Collapse '//', drop the trailing '/', normalize percent-encoding (step 6)."""
    return tuple(_normalize_percent(segment) for segment in path.split("/") if segment)


def _replace_segment(segment: str) -> str:
    rule = segment_rule(segment)
    if rule is None:
        return segment
    return ":redacted" if rule == 1 else ":id"


def _join(segments: tuple[str, ...]) -> str:
    return "/" + "/".join(segments)


def _limit_path(segments: tuple[str, ...]) -> str:
    if len(_join(segments).encode("utf-8")) <= PATH_LIMIT:
        return _join(segments)
    kept = segments
    while kept and len(_join(kept).encode("utf-8")) + len(TRUNCATED) > PATH_LIMIT:
        kept = kept[:-1]
    return (_join(kept) if kept else "") + TRUNCATED


def clean_path(path: str) -> str:
    protected = path.replace("\\", "%5C")
    return _limit_path(tuple(_replace_segment(segment) for segment in path_segments(protected)))


def form_decode(text: str) -> str:
    return percent_decode(text.replace("+", " "))


def _form_pairs(query: str) -> tuple[tuple[str, str], ...]:
    return tuple((form_decode(name), form_decode(value))
                 for name, _, value in (chunk.partition("=") for chunk in query.split("&") if chunk))


def _clean_param(value: str | None) -> str | None:
    # An empty value carries nothing and is stored like an absent one (decision 0-23, P6).
    if not value or len(value.encode("utf-8")) > PARAM_LIMIT:
        return None
    return REDACTED if pii_matches(value) else value


def extract_params(query: str | None) -> dict[str, str | None]:
    first = {name: value for name, value in reversed(_form_pairs(query or ""))}
    return {name: _clean_param(first.get(name)) for name in ALLOWED_PARAMS}


def _parse_input(raw: str) -> ParsedUrl:
    stripped = raw.strip(C0_OR_SPACE)
    if stripped.startswith("/"):
        parsed = parse_url(DUMMY_BASE + stripped)
        return ParsedUrl("", None, parsed.path, parsed.query)
    return parse_url(raw)


def clean_url(raw: str) -> dict[str, str | None]:
    parsed = _parse_input(raw)
    host = None
    if parsed.scheme in ("http", "https") and parsed.host:
        stripped = parsed.host.lower().rstrip(".")
        host = _parse_host(stripped, special=True) if stripped else None
    return {"host": host, "path": clean_path(parsed.path), **extract_params(parsed.query)}


def _url_prefix(structure: dict[str, str | None]) -> str:
    return (f"https://{structure['host']}" if structure["host"] else "") + structure["path"]


def _form_encode(value: str) -> str:
    safe = string.ascii_letters + string.digits + "*-._"
    return "".join("+" if char == " " else char if char in safe
                   else "".join(f"%{byte:02X}" for byte in char.encode("utf-8")) for char in value)


def serialize_url(structure: dict[str, str | None]) -> str:
    """Canonical fingerprint representation; independent of the SDK transport cap."""
    query = "&".join(f"{name}={_form_encode(structure[name])}" for name in ALLOWED_PARAMS
                     if structure[name] is not None)
    return _url_prefix(structure) + ("?" + query if query else "")


def _transport_value(value: str) -> str:
    def encode(char: str) -> str:
        if char == " ":
            return "+"
        if char in "%&#+\\" or ord(char) <= 0x1F or 0x7F <= ord(char) <= 0x9F:
            return "".join(f"%{byte:02X}" for byte in char.encode("utf-8"))
        return char
    return "".join(encode(char) for char in value)


def _transport_candidate(structure: dict[str, str | None]) -> str:
    query = "&".join(f"{name}={_transport_value(structure[name])}" for name in ALLOWED_PARAMS
                     if structure[name] is not None)
    return _url_prefix(structure) + ("?" + query if query else "")


def transport_url(structure: dict[str, str | None]) -> tuple[str | None, dict[str, str | None]]:
    """Return transport and the prepared structure a'; never return raw client input."""
    prepared = dict(structure)
    for name in (None, *reversed(ALLOWED_PARAMS)):
        if name is not None:
            prepared = {**prepared, name: None}
        candidate = _transport_candidate(prepared)
        if len(candidate.encode("utf-8")) > FIELD_LIMIT:
            continue
        try:
            if clean_url(candidate) == prepared:
                return candidate, prepared
        except UrlError:
            pass
        # Recleaning must preserve this prepared structure; further loss is not a fallback.
        return None, prepared
    return None, prepared


def fired_segment_rules(raw: str) -> tuple[int | None, ...]:
    return tuple(segment_rule(segment) for segment in path_segments(_parse_input(raw).path))


# --- Referrer and stage 2 ----------------------------------------------------------

def referrer_is_package(raw: str) -> bool:
    try:
        return parse_url(raw).scheme == "android-app"
    except UrlError:
        return False


def referrer_stage1(raw: str) -> str | None:
    try:
        parsed = parse_url(raw)
    except UrlError:
        return None
    if parsed.scheme == "android-app":
        return parsed.host or None
    if parsed.scheme not in ("http", "https") or not parsed.host:
        return None
    # An empty host after normalization (`http://./`) is NULL, never an empty string (privacy.md, Referrer, step 2).
    return parsed.host.lower().removesuffix(".").removeprefix("www.") or None


SOURCES_PATH = Path(__file__).resolve().parents[2] / "referrer-sources.json"


def _load_sources() -> tuple[dict[str, str], dict[str, str]]:
    doc = json.loads(SOURCES_PATH.read_text(encoding="utf-8"))
    hosts = {host: source["name"] for source in doc["sources"] for host in source["hosts"]}
    apps = {app: source["name"] for source in doc["sources"] for app in source["android_apps"]}
    return hosts, apps


def referrer_source(stored: str | None, is_package: bool) -> str | None:
    """Source name of a stage 1 referrer (privacy.md, Referrer, step 4); None without referrer.

    An android-app package matches only exactly: «com.foo.t.me» is not Telegram.
    """
    if stored is None:
        return None
    hosts, apps = _load_sources()
    if is_package:
        return apps.get(stored, stored)
    matches = [key for key in hosts if stored == key or stored.endswith("." + key)]
    return hosts[max(matches, key=len)] if matches else stored


def project_domain_key(domain: str) -> str | None:
    """A project domain in the form of Referrer step 3 (lower case, punycode, no trailing dot, no `www.`)."""
    return referrer_stage1(f"https://{domain}/")


def within_project_domains(host: str, domains: list[str]) -> bool:
    """The one domain function of privacy.md («Домены проекта»): internal referrer and hostname filter."""
    keys = tuple(key for key in (project_domain_key(domain) for domain in domains) if key)
    return any(host == key or host.endswith("." + key) for key in keys)


def referrer_stage2(host: str | None, domains: list[str]) -> str | None:
    internal = host is not None and within_project_domains(host, domains)
    return None if internal else host


def _template_match(path: str, template: str) -> str | None:
    segments, pattern = path_segments(path), path_segments(template)
    rest_allowed = bool(pattern) and pattern[-1] == "*"
    fixed = pattern[:-1] if rest_allowed else pattern
    if len(segments) < len(fixed) or (not rest_allowed and len(segments) != len(fixed)):
        return None
    # Literal segments compare without ASCII case (decision 0-23, P3); the path keeps its case.
    if any(not want.startswith(":") and _ascii_lower(want) != _ascii_lower(have)
           for want, have in zip(fixed, segments)):
        return None
    replaced = tuple(want if want.startswith(":") else have for want, have in zip(fixed, segments))
    return _join(replaced + segments[len(fixed):])


def _ascii_lower(text: str) -> str:
    return "".join(char.lower() if char.isascii() else char for char in text)


def apply_templates(path: str, templates: list[str]) -> str:
    return next((result for result in (_template_match(path, t) for t in templates) if result), path)


# --- Property keys (privacy.md, «Ключи свойств») ---------------------------------

KEY_EXACT = frozenset("name key auth authorization cookie session login address mobile pass".split())
KEY_SUBSTRINGS = tuple("email passw passphrase passcode apikey accesskey secretkey privatekey accesstoken "
                       "refreshtoken authtoken firstname lastname fullname surname username userid "
                       "phonenumber creditcard cardnumber nickname".split())
KEY_TOKENS = frozenset("mail phone tel msisdn pwd secret token ssn iban cvv cvc passport dob birth "
                       "birthday birthdate uid ip".split())
KEY_PAIRS = frozenset(tuple(pair.split()) for pair in (
    "api key,access key,secret key,private key,auth token,access token,refresh token,id token,"
    "session id,session token,session key,card number,cc number,credit card,phone number,"
    "mobile number,mobile phone,ip address,cookie id,cookie value,auth header,login name,login id,"
    "address line,address line1,address line2").split(","))
PERSONAS = frozenset("first last full given family middle display nick user customer client contact "
                     "person owner buyer recipient sender holder account member real".split())
SUBJECTS = frozenset("user customer client account member person contact device visitor subscriber "
                     "buyer patient employee profile player student".split())
PLACES = frozenset("street home billing shipping postal mailing delivery residential email".split())
KEY_RULES = ("exact", "substring", "token", "pair", "person_name", "subject_id", "place_address")


def key_rules(key: str) -> tuple[str, ...]:
    # Empty tokens («user__id», a trailing «_») are dropped before the rules (decision 0-23, P8).
    tokens = [token for token in key.split("_") if token]
    pairs = tuple(zip(tokens, tokens[1:]))
    hits = (
        key in KEY_EXACT,
        any(fragment in key for fragment in KEY_SUBSTRINGS),
        any(token in KEY_TOKENS for token in tokens),
        any(pair in KEY_PAIRS for pair in pairs),
        any(first in PERSONAS and second == "name" for first, second in pairs),
        any(first in SUBJECTS and second == "id" for first, second in pairs),
        any(first in PLACES and second == "address" for first, second in pairs),
    )
    return tuple(rule for rule, hit in zip(KEY_RULES, hits) if hit)


def clean_properties(properties: dict[str, Any]) -> dict[str, Any]:
    return {key: REDACTED if isinstance(value, str) and pii_matches(value) else value
            for key, value in properties.items() if not key_rules(key)}


def stage1_parts(body: dict[str, Any]) -> dict[str, Any]:
    return {
        "url": clean_url(body["url"]) if "url" in body else None,
        "referrer_host": referrer_stage1(body["referrer"]) if "referrer" in body else None,
        "properties": clean_properties(body.get("properties", {})),
        "business_key": body.get("business_key"),
    }


# --- Event validation (privacy.md, «Свойства», «Формат business_key», «Пределы») ---

NAME = re.compile(r"[A-Za-z0-9_.:\-]{1,120}")
EVENT_ID = re.compile(r"[A-Za-z0-9_\-]{16,64}")
# occurred_at: the strict RFC 3339 subset of ADR-0002 п. 5, as in event.schema.json.
OCCURRED_AT = re.compile(
    r"(?:20[2-9][0-9]|2[1-9][0-9]{2}|[3-9][0-9]{3})-(?:0[1-9]|1[0-2])-(?:0[1-9]|[12][0-9]|3[01])"
    r"T(?:[01][0-9]|2[0-3]):[0-5][0-9]:[0-5][0-9](?:\.[0-9]{1,9})?(?:Z|[+-](?:[01][0-9]|2[0-3]):[0-5][0-9])")
PROPERTY_KEY = re.compile(r"[a-z][a-z0-9_]{0,63}")


def business_key_codes(value: str, source_class: str) -> tuple[str, ...]:
    size = len(value.encode("utf-8"))
    violations = (
        ("browser_source", source_class != "trusted_server"),
        ("length", not 1 <= size <= BUSINESS_KEY_LIMIT),
        ("charset", any(not "\x21" <= char <= "\x7e" or char == "@" for char in value)),
        ("jwt", JWT.search(value) is not None),
        ("e164", E164.fullmatch(value) is not None),
    )
    return tuple(code for code, violated in violations if violated)


def _es_number(value: int | float) -> str:
    """ECMAScript Number#toString, as RFC 8785 requires for JCS."""
    if isinstance(value, int) and abs(value) < 2**53:
        return str(value)
    number = float(value)
    if number == 0:
        return "0"
    sign, digits, exponent = Decimal(repr(abs(number))).normalize().as_tuple()
    text, point = "".join(map(str, digits)), exponent + len(digits)
    if len(text) <= point <= 21:
        body = text + "0" * (point - len(text))
    elif 0 < point <= 21:
        body = text[:point] + "." + text[point:]
    elif -6 < point <= 0:
        body = "0." + "0" * -point + text
    else:
        mantissa = text[0] + ("." + text[1:] if len(text) > 1 else "")
        body = f"{mantissa}e{'+' if point - 1 >= 0 else '-'}{abs(point - 1)}"
    return ("-" if number < 0 else "") + body


def _jcs_size(properties: dict[str, Any]) -> int:
    def value_text(value: Any) -> str:
        if isinstance(value, bool):
            return "true" if value else "false"
        return json.dumps(value, ensure_ascii=False) if isinstance(value, str) else _es_number(value)
    items = sorted(properties.items(), key=lambda item: item[0].encode("utf-16-be"))
    body = ",".join(f"{json.dumps(key, ensure_ascii=False)}:{value_text(value)}" for key, value in items)
    return len(("{" + body + "}").encode("utf-8"))


def _value_valid(value: Any) -> bool:
    if isinstance(value, bool):
        return True
    if isinstance(value, str):
        return len(value.encode("utf-8")) <= PROPERTY_STRING_LIMIT
    return isinstance(value, (int, float)) and math.isfinite(value)


def properties_valid(properties: Any) -> bool:
    if not isinstance(properties, dict) or len(properties) > PROPERTIES_MAX:
        return False
    if not all(PROPERTY_KEY.fullmatch(key) for key in properties):
        return False
    return all(_value_valid(value) for value in properties.values()) and _jcs_size(properties) <= PROPERTIES_JCS_LIMIT


def _url_field_valid(event: dict[str, Any], field: str) -> bool:
    value = event.get(field)
    if value is None:
        return True
    if not isinstance(value, str) or len(value.encode("utf-8")) > FIELD_LIMIT:
        return False
    try:
        return field == "referrer" or bool(clean_url(value))
    except UrlError:
        return False


def _matches(event: dict[str, Any], field: str, pattern: re.Pattern[str]) -> bool:
    value = event.get(field)
    return isinstance(value, str) and pattern.fullmatch(value) is not None


def event_valid(event: dict[str, Any]) -> bool:
    """The privacy.md limits plus the required fields of event.schema.json."""
    return (set(event) <= EVENT_FIELDS
            and event.get("schema_version") == 1 and not isinstance(event.get("schema_version"), bool)
            and _matches(event, "event_id", EVENT_ID) and _matches(event, "occurred_at", OCCURRED_AT)
            and _matches(event, "name", NAME)
            and isinstance(event.get("business_key", ""), str)
            and _url_field_valid(event, "url") and _url_field_valid(event, "referrer")
            and properties_valid(event.get("properties", {})))


def _origin_host(origin: str | None) -> str | None:
    return None if origin in (None, "null") else clean_url(origin)["host"]


def hostname_allowed(event: dict[str, Any], context: dict[str, Any]) -> bool:
    domains = context.get("project_domains", [])
    if not context.get("hostname_filter") or context.get("source_class") != "public_browser" or not domains:
        return True
    url_host = clean_url(event["url"])["host"] if "url" in event else None
    hosts = tuple(host for host in (url_host, _origin_host(context.get("origin"))) if host is not None)
    return all(within_project_domains(host, domains) for host in hosts)


def _rejected(status: int, code: str) -> dict[str, Any]:
    return {"result": "rejected", "http_status": status, "error_code": code}


def _no_duplicates(pairs: list[tuple[str, Any]]) -> dict[str, Any]:
    keys = [key for key, _ in pairs]
    if len(keys) != len(set(keys)):
        raise ValueError("duplicate JSON key")
    return dict(pairs)


def _reject_constant(name: str) -> None:
    raise ValueError(f"non-standard JSON constant {name}")


def evaluate_event(data: dict[str, Any]) -> dict[str, Any]:
    raw = data.get("raw_event")
    if raw is not None:
        if len(raw.encode("utf-8")) > EVENT_LIMIT:
            return _rejected(413, "payload_too_large")
        try:
            event = json.loads(raw, object_pairs_hook=_no_duplicates, parse_constant=_reject_constant)
        except ValueError:
            return _rejected(400, "invalid_payload")
    else:
        event = data["event"]
    key = event.get("business_key")
    codes = business_key_codes(key, data["source_class"]) if isinstance(key, str) else ()
    if codes:
        fields = [{"path": "/business_key", "code": code} for code in codes]
        return {**_rejected(400, "invalid_payload"), "details": {"fields": fields}}
    if not event_valid(event):
        return _rejected(400, "invalid_payload")
    if not hostname_allowed(event, data):
        return _rejected(400, "hostname_not_allowed")
    return {"result": "accepted"}

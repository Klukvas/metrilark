"""Fixtures of privacy.md: fixtures/privacy/*.json, checked against privacy_rules.

Every expected value is recomputed from its input by the independent reference
implementation in privacy_rules.py; the self-test mutates copies in memory.
"""
from __future__ import annotations

import copy
import json
from collections import Counter
from pathlib import Path
from typing import Any, Callable

from .common import FIXTURES, NegativeCase, fail, load_json
from .privacy_rules import (
    ALLOWED_PARAMS, HEURISTICS, KEY_RULES, REDACTED, OpaqueUrlError, UrlError, apply_templates, business_key_codes,
    clean_properties, clean_url, evaluate_event, event_valid, fired_segment_rules, form_decode, key_rules,
    SOURCES_PATH, pii_matches, referrer_is_package, referrer_source, referrer_stage1, referrer_stage2,
    serialize_url, stage1_parts, transport_url,
)

PRIVACY = FIXTURES / "privacy"
REQUIRED_FILES = frozenset({
    "url.json", "url_query.json", "url_segments.json", "referrer.json", "pii_keys.json",
    "pii_values.json", "properties.json", "business_key.json", "limits.json",
    "templates.json", "fingerprint.json", "url_transport.json",
})
STAGE1_KEYS = ("url", "referrer_host", "properties", "business_key")


# --- Fixture checks ----------------------------------------------------------------

def _short(value: Any) -> str:
    text = json.dumps(value, ensure_ascii=False)
    return text if len(text) <= 160 else text[:80] + "..." + text[-77:]


def _compare(where: str, label: str, actual: Any, expected: Any) -> None:
    if actual == expected:
        return
    if isinstance(actual, dict) and isinstance(expected, dict) and set(actual) == set(expected):
        for key in sorted(key for key in actual if actual[key] != expected[key]):
            fail(where, f"{label}.{key}: fixture says {_short(expected[key])}, privacy.md gives {_short(actual[key])}")
        return
    fail(where, f"{label}: fixture says {_short(expected)}, privacy.md gives {_short(actual)}")


def _check_canonical(where: str, stored: dict[str, Any], canonical: str) -> None:
    prefix = f"https://{stored['host']}{stored['path']}" if stored["host"] else stored["path"]
    if not canonical.startswith(prefix):
        fail(where, f"canonical form must start with {prefix!r}")
        return
    names = [form_decode(chunk.partition("=")[0]) for chunk in canonical[len(prefix):].lstrip("?").split("&") if chunk]
    if names != [name for name in ALLOWED_PARAMS if stored[name] is not None]:
        fail(where, f"canonical form must list exactly the stored parameters in table order, got {names}")
    _compare(where, "idempotency stage1(canonical)", clean_url(canonical), stored)


def _check_url_case(where: str, case: dict[str, Any], _schemas: object) -> None:
    raw, expected = case["input"]["url"], case["expected"]
    field_code = None
    try:
        actual = clean_url(raw)
    except UrlError as error:
        actual = None
        field_code = "opaque_url" if isinstance(error, OpaqueUrlError) else None
    if "error_code" in expected:
        _compare(where, "error_code", "invalid_payload" if actual is None else actual, expected["error_code"])
        _compare(where, "field_code", field_code, expected.get("field_code"))
        return
    if actual is None:
        fail(where, "privacy.md rejects this url (invalid_payload), the fixture stores it")
        return
    _compare(where, "stored", actual, expected["stored"])
    _check_canonical(where, expected["stored"], expected["canonical"])
    _check_url_repeat(where, actual)
    tag = case.get("rule", "")
    if tag.startswith("segment:") and int(tag.split(":")[1]) not in fired_segment_rules(raw):
        fail(where, f"rule {tag} does not fire on any segment (fired: {fired_segment_rules(raw)})")


def _check_url_repeat(where: str, actual: dict[str, Any]) -> None:
    _compare(where, "idempotency actual stage1", clean_url(serialize_url(actual)), actual)


def _check_transport_case(where: str, case: dict[str, Any], _schemas: object) -> None:
    data = case["input"]
    raw = data.get("sdk_url")
    actual = clean_url(raw) if raw is not None else data["prepared_url"]
    before = copy.deepcopy(actual)
    if raw is not None:
        _check_url_repeat(where, actual)
    transport, prepared = transport_url(actual)
    _compare(where, "transport input immutable", actual, before)
    result = {"transport": transport, "prepared": prepared,
              "input_bytes": len(raw.encode("utf-8")) if raw is not None else None,
              "canonical_bytes": len(serialize_url(actual).encode("utf-8")),
              "transport_bytes": len(transport.encode("utf-8")) if transport is not None else None}
    _compare(where, "SDK transport", result, case["expected"])
    if transport is not None:
        if len(transport.encode("utf-8")) > 2048:
            fail(where, "SDK transport exceeds 2048 bytes")
        _compare(where, "stage1(T(a'))", clean_url(transport), prepared)
    if any(prepared[name] not in (None, actual[name]) for name in ALLOWED_PARAMS):
        fail(where, "SDK may only remove parameters from the cleaned structure")


def _check_referrer_case(where: str, case: dict[str, Any], _schemas: object) -> None:
    data, expected = case["input"], case["expected"]
    stage1 = referrer_stage1(data["referrer"])
    _compare(where, "stage1", stage1, expected["stage1"])
    if "source" in expected:
        _compare(where, "source", referrer_source(stage1, referrer_is_package(data["referrer"])), expected["source"])
    if ("project_domains" in data) != ("stage2" in expected):
        fail(where, "stage2 is expected exactly when project_domains are given")
    elif "project_domains" in data:
        _compare(where, "stage2", referrer_stage2(stage1, data["project_domains"]), expected["stage2"])


def _check_value_tag(where: str, tag: str, data: dict[str, Any], expected: dict[str, Any]) -> None:
    heuristic = tag.split(":", 1)[1]
    for key, value in data.items():
        if isinstance(value, str) and expected.get(key) == REDACTED and value != REDACTED \
                and heuristic not in pii_matches(value):
            fail(where, f"rule {tag} does not match {key!r} (matched: {pii_matches(value)})")


def _check_properties_case(where: str, case: dict[str, Any], _schemas: object) -> None:
    data, expected = case["input"]["properties"], case["expected"]["properties"]
    actual = clean_properties(data)
    _compare(where, "properties", actual, expected)
    _compare(where, "idempotency", clean_properties(actual), actual)
    tag = case.get("rule", "")
    if tag.startswith("key:"):
        rules = key_rules(next(iter(data)))
        if (tag == "key:keep") != (not rules) or (tag != "key:keep" and tag[4:] not in rules):
            fail(where, f"rule {tag} does not match the key (matched: {rules})")
    elif tag.startswith("value:"):
        _check_value_tag(where, tag, data, expected)


def _event_strings(data: dict[str, Any]) -> list[str]:
    event = data.get("event", {})
    values = [event.get(field) for field in ("url", "referrer", "business_key")]
    values += list(event.get("properties", {}).values()) if isinstance(event.get("properties"), dict) else []
    return [value for value in values if isinstance(value, str) and len(value) >= 4]


def _check_raw_schema(where: str, data: dict[str, Any], expected: dict[str, Any], schemas: Any) -> None:
    if schemas is None or expected.get("result") != "accepted":
        return
    for error in schemas.event(json.loads(data["raw_event"])):
        fail(where, f"accepted raw_event does not match event.schema.json: {error}")


def _check_event_schema(where: str, data: dict[str, Any], expected: dict[str, Any], schemas: Any) -> None:
    if "event" not in data:
        _check_raw_schema(where, data, expected, schemas)
        return
    if "schema_valid" not in expected:
        fail(where, "an event case must state schema_valid")
        return
    invalid_outcome = {"result": "rejected", "http_status": 400, "error_code": "invalid_payload"}
    if expected["schema_valid"] is False and any(expected.get(k) != v for k, v in invalid_outcome.items()):
        fail(where, "schema_valid false requires rejected / 400 / invalid_payload")
    event = data["event"]
    rest = {key: value for key, value in event.items() if key != "business_key"}
    if isinstance(event.get("business_key"), str) and event_valid(rest):
        codes = business_key_codes(event["business_key"], "trusted_server")
        if expected["schema_valid"] != (not {"length", "charset"} & set(codes)):
            fail(where, "schema_valid: only length and charset are schema rules (privacy.md, column «Где»)")
    if schemas is not None:
        errors = schemas.event(data["event"])
        if bool(errors) == expected["schema_valid"]:
            fail(where, f"schema_valid is {expected['schema_valid']}, event.schema.json says {errors or 'valid'}")
        if "details" in expected:
            for error in schemas.openapi("ErrorDetails")(expected["details"]):
                fail(where, f"details do not match ErrorDetails: {error}")


def _check_event_case(where: str, case: dict[str, Any], schemas: Any) -> None:
    data, expected = case["input"], case["expected"]
    _compare(where, "outcome", evaluate_event(data), {k: v for k, v in expected.items() if k != "schema_valid"})
    _check_event_schema(where, data, expected, schemas)
    event = data.get("event") or (json.loads(data["raw_event"]) if expected.get("result") == "accepted" else {})
    if expected.get("result") == "accepted" and "url" in event:
        _check_url_repeat(where, clean_url(event["url"]))
    if expected.get("result") == "rejected":
        text = json.dumps(expected, ensure_ascii=False)
        for value in _event_strings(data):
            if value in text:
                fail(where, "a rejection must not echo the submitted value (privacy.md, «Пределы полей»)")


def _check_template_case(where: str, case: dict[str, Any], _schemas: object) -> None:
    data, expected = case["input"], case["expected"]
    cleaned = clean_url(data["url"])
    _check_url_repeat(where, cleaned)
    stage1 = cleaned["path"]
    _compare(where, "stage1_path", stage1, expected["stage1_path"])
    _compare(where, "stage2_path", apply_templates(stage1, data["templates"]), expected["stage2_path"])


def _check_fingerprint_case(where: str, case: dict[str, Any], schemas: Any) -> None:
    data, expected = case["input"], case["expected"]
    stage1 = stage1_parts(data["body"])
    _compare(where, "stage1", stage1, expected["stage1"])
    if stage1["url"] is not None:
        _check_url_repeat(where, stage1["url"])
    requests = data["requests"]
    if len(requests) < 2 or len({json.dumps(request, sort_keys=True) for request in requests}) < 2:
        fail(where, "a replay case needs at least two different request contexts")
    stage2 = [{"referrer_host": referrer_stage2(stage1["referrer_host"], request["project_domains"]),
               "path": apply_templates(stage1["url"]["path"], request["path_templates"]) if stage1["url"] else None}
              for request in requests]
    _compare(where, "stage2", stage2, expected["stage2"])
    if schemas is not None:
        for error in schemas.event(data["body"]):
            fail(where, f"body does not match event.schema.json: {error}")


HANDLERS: tuple[tuple[str, Callable[[str, dict[str, Any], Any], None]], ...] = (
    ("requests", _check_fingerprint_case),
    ("templates", _check_template_case),
    ("sdk_url", _check_transport_case),
    ("prepared_url", _check_transport_case),
    ("url", _check_url_case),
    ("referrer", _check_referrer_case),
    ("event", _check_event_case),
    ("raw_event", _check_event_case),
    ("properties", _check_properties_case),
)

DOC_KEY_EXAMPLES = frozenset((
    "customer_email phone_number session_id refresh_token csrf_token stripe_api_key access_key firstname "
    "customer_first_name display_name current_user_id customer_id device_id billing_address address_line1 "
    "date_of_birth birth_date nickname login zip hotel page_name product_name plan_id order_id auth_method "
    "login_method is_mobile session_duration cookie_consent tokens_used pass_type address_type").split())
KNOWN_TAGS = (frozenset(f"segment:{number}" for number in range(1, 7))
              | frozenset(f"key:{rule}" for rule in KEY_RULES) | {"key:keep"}
              | frozenset(f"value:{heuristic}" for heuristic, _ in HEURISTICS))
REQUIRED_TAGS = {
    "url_segments.json": frozenset(f"segment:{number}" for number in range(1, 7)),
    "pii_keys.json": frozenset(f"key:{rule}" for rule in KEY_RULES) | {"key:keep"},
}
# Every case is mandatory: privacy.md names its examples as required fixtures, and the
# boundaries next to them are what an independent check is for. Deleting a case means
# deleting its id here too, which makes the removal visible in review.
MANDATORY_CASES = {name: frozenset(ids.split()) for name, ids in {
    "business_key.json": (
        "order-id hash-number ord-year uuid-v4 uuid-v7-upper ulid hex-32 hex-64 digits-10 digits-18 card-luhn "
        "iban-form stripe-pi stripe-cs txn shopify-gid len-128 case-upper case-lower plus-7-digits "
        "plus-16-digits phone-no-plus jwt-short-header charset-bounds email space cyrillic tab "
        "trailing-newline del bearer jwt jwt-inside jwt-long e164 e164-8 e164-15 e164-newline e164-spaces "
        "empty len-129 len-129-at cyrillic-130 browser browser-email browser-long-jwt non-string "
    ),
    "fingerprint.json": (
        "other-ip after-midnight config-change "
    ),
    "limits.json": (
        "url-2048 url-2049 url-2048-utf8 url-2050-utf8 referrer-2048-utf8 referrer-2050-utf8 url-unparseable "
        "forbidden-received_at forbidden-accepted_at forbidden-source_class forbidden-organization "
        "forbidden-environment forbidden-visitor forbidden-user_id name-at name-space missing-event-id "
        "bad-occurred-at schema-version-2 event-16384 event-16385 duplicate-top duplicate-property host-own "
        "host-subdomain host-foreign host-lookalike host-normalized host-idn origin-foreign origin-null "
        "origin-own no-domains staging-off server-source path-only-url path-only-foreign-origin host-www-domain "
    ),
    "pii_keys.json": (
        "drop-customer_email drop-phone_number drop-session_id drop-refresh_token drop-csrf_token "
        "drop-stripe_api_key drop-access_key drop-firstname drop-customer_first_name drop-display_name "
        "drop-current_user_id drop-customer_id drop-device_id drop-billing_address drop-address_line1 "
        "drop-date_of_birth drop-birth_date drop-nickname drop-login keep-zip keep-hotel keep-page_name "
        "keep-product_name keep-plan_id keep-order_id keep-auth_method keep-login_method keep-is_mobile "
        "keep-session_duration keep-cookie_consent keep-tokens_used keep-pass_type keep-address_type "
        "drop-name drop-pass drop-auth drop-authorization drop-cookie drop-session drop-key drop-address "
        "drop-mobile drop-password drop-userid drop-username_length drop-email_verified drop-e_mail drop-ip "
        "drop-tel_link drop-passport_number drop-secret_santa drop-ssn drop-ip_address drop-address_line_2 "
        "drop-mobile_phone drop-auth_header drop-id_token drop-cookie_id drop-cc_number drop-user_name "
        "drop-account_name drop-first_last_name drop-shipping_address drop-email_address drop-visitor_id "
        "keep-zip_code keep-iphone_model keep-uuid keep-user_ids keep-name_first keep-key_count keep-user "
        "keep-id keep-gmail_user keep-telegram_handle keep-tip keep-passenger_count keep-mailbox_size "
        "keep-hotel_name keep-account_type keep-user_agent user__id mixed "
    ),
    "pii_values.json": (
        "email email-inside email-short email-no-tld email-tld-1 email-spaces jwt jwt-empty-signature "
        "jwt-short-header bearer bearer-lower bearer-alone bearer-inside card-spaces card-dashes "
        "card-bad-luhn card-in-text card-after-digits card-then-digit card-short-run-kept card-date-range-kept card-long-id-kept iban-spaces iban-gb iban-bad-checksum iban-lowercase phone-intl "
        "phone-local phone-9 phone-8 date dotted-number version ipv4 ipv6 ipv6-loopback ipv4-invalid "
        "ipv4-short uuid-lower uuid-upper uuid-braces hex-32 hex-64 hex-31 secret secret-symbols entropy-3 "
        "entropy-low secret-31 same-char secret-space already-redacted empty-string number-not-checked "
        "boolean several slug-readable slug-tokens slug-ids "
    ),
    "properties.json": (
        "count-30 count-31 key-uppercase key-1 key-64 key-65 key-digit-first key-underscore-first key-hyphen "
        "value-null value-object value-array string-256 string-257 string-256-utf8 string-258-utf8 jcs-4096 "
        "jcs-4097 non-finite "
    ),
    "referrer.json": (
        "host-only www-stripped www2-kept www-once userinfo-port-fragment idn idn-www trailing-dot "
        "trailing-dot-www android-app android-app-path android-app-case android-app-no-host ftp javascript "
        "empty garbage relative no-scheme empty-host empty-host-dot ipv4 ipv6 short-host self self-www self-subdomain "
        "self-subdomain-port lookalike suffix-attack domain-with-www domain-case domain-punycode no-domains "
        "external android-external source-gemini-longest source-subdomain source-lookalike source-unknown "
        "source-android-app source-android-app-unknown-suffix source-none "
    ),
    "templates.json": (
        "slug first-wins count-mismatch no-match star literal-case after-stage1 "
    ),
    "url.json": (
        "basic no-path case default-port-https default-port-http custom-port http-on-443 userinfo fragment "
        "hash-route idn idn-latin punycode-input trailing-dot percent-host ipv4-host ipv6-host whitespace "
        "backslashes no-slashes path-input path-input-query path-input-double-slash path-input-root ftp wss "
        "file custom-scheme about-blank mailto data-url javascript opaque-space scheme-like-host "
        "non-special-path no-scheme bare-word empty empty-host space-in-host port-range port-letters bad-ipv4 "
        "bad-ipv6 trailing-slash collapse dot-segments encoded-dots dots-before-collapse pct-upper "
        "pct-unreserved pct-slash pct-dash-dot-underscore raw-space-quote raw-caret cyrillic-path bad-percent "
        "bad-percent-hex exact-512 truncate-513 already-truncated one-long-segment truncate-whole-segment "
        "truncate-encoded-bytes replace-before-truncate non-special-backslash non-special-backslash-dots "
        "special-backslash encoded-backslash percent-adjacent percent-dot-adjacent percent-hex-adjacent "
        "percent-alone single-encoded-dot mixed-encoded-dots double-encoded-dot custom-empty-path "
        "truncated-marker all-host-dots three-host-dots empty-host-dots empty-host-dot-root ipv4-after-dots "
        "idn-dot-port invalid-ipv4-after-dots custom-encoded-dots custom-mixed-dots idn-japanese-port "
        "literal-braces encoded-braces encoded-caret backslash-limit-512 backslash-limit-513 "
        "host-ideographic-dot host-fullwidth-dot host-halfwidth-dot host-mixed-dots "
        "host-unicode-trailing-dot host-mixed-trailing-dots host-unicode-ipv4 host-unicode-empty-label "
        "host-unicode-leading-empty host-percent-unicode-dot host-unicode-idna-error host-unicode-forbidden-mapped "
    ),
    "url_query.json": (
        "all-allowed-params click-ids other-params plus-is-space percent-utf8 encoded-plus value-case "
        "repeat-first len-128 len-129 len-128-utf8 len-130-utf8 email-value phone-plus-space jwt-value "
        "uuid-value ip-value long-email empty-value no-equals name-case name-encoded first-too-long "
        "slug-value empty-pairs invalid-utf8 already-redacted ampersand-value equals-value hash-value params-in-fragment "
        "path-input-params query-protected-chars query-plus-space empty-first long-first "
    ),
    "url_transport.json": (
        "unicode-six escaped-query controls trailing-space empty-first long-first percent-path "
        "custom-backslash pii boundary-47 boundary-48 drop-ref long-idn unstable-prepared "
    ),
    "url_segments.json": (
        "email-in-path email-encoded phone digits-10 digits-9 digits-8 digits-5 digits-4 date-path page-2 "
        "code-404 at-handle at-encoded ulid ulid-letters ulid-lowercase not-ulid-letter-i ulid-25 alnum-16 "
        "alnum-15 letters-16 hex-31 token-mixed token-lower token-16 token-15 slug-words slug-name "
        "slug-capitalized jwt bearer ipv4 ipv6 uuid hex-32 secret entropy-3 entropy-low card iban "
        "iban-bad-checksum mixed markers slug-long slug-translit slug-uuid-suffix slug-key-shape "
    ),
}.items()}


def _check_case(where: str, case: Any, schemas: Any) -> None:
    missing = {"id", "title", "input", "expected"} - set(case if isinstance(case, dict) else {})
    if missing:
        fail(where, f"case misses {sorted(missing)}")
        return
    if "ambiguity" in case:
        # Ticket 0-23 settled every ambiguity in privacy.md; a new one goes to privacy.md, not here.
        fail(where, "ambiguity marks are not allowed: settle the reading in privacy.md")
    if case.get("rule") is not None and case["rule"] not in KNOWN_TAGS:
        fail(where, f"unknown rule tag {case['rule']!r}")
    handler = next((handler for key, handler in HANDLERS if key in case["input"]), None)
    if handler is None:
        fail(where, f"unknown input shape {sorted(case['input'])}")
        return
    try:
        handler(where, case, schemas)
    except (KeyError, TypeError, ValueError, AttributeError) as error:
        fail(where, f"malformed case: {error!r}")


def _check_coverage(where: str, cases: list[dict[str, Any]]) -> None:
    name = Path(where).name
    present = {case.get("id") for case in cases}
    mandatory = MANDATORY_CASES.get(name, frozenset())
    for case_id in sorted(mandatory - present):
        fail(where, f"mandatory case {case_id!r} is missing")
    for case_id in sorted(present - mandatory, key=str):
        fail(where, f"case {case_id!r} is not in MANDATORY_CASES: add it to the manifest")
    tags = {case.get("rule") for case in cases}
    for tag in sorted(REQUIRED_TAGS.get(name, frozenset()) - tags):
        fail(where, f"no case covers {tag}")
    if name == "pii_keys.json":
        keys = {key for case in cases for key in case["input"].get("properties", {})}
        for key in sorted(DOC_KEY_EXAMPLES - keys):
            fail(where, f"privacy.md example key {key!r} is a mandatory case")
    if name == "pii_values.json":
        positive = {case.get("rule") for case in cases if REDACTED in case["expected"]["properties"].values()}
        for heuristic, _ in HEURISTICS:
            if f"value:{heuristic}" not in positive:
                fail(where, f"no redacting case for heuristic {heuristic}")
    if name == "business_key.json":
        codes = {field["code"] for case in cases for field in case["expected"].get("details", {}).get("fields", [])}
        for code in ("browser_source", "length", "charset", "jwt", "e164"):
            if code not in codes:
                fail(where, f"no case rejects with rule code {code}")


def check_doc(where: str, doc: dict[str, Any], schemas: Any) -> None:
    if not str(doc.get("rule_source", "")).startswith("privacy.md#"):
        fail(where, "rule_source must point into privacy.md")
    cases = doc.get("cases")
    if not isinstance(cases, list) or not cases:
        fail(where, "cases must be a non-empty list")
        return
    for case_id, count in Counter(case.get("id") for case in cases if isinstance(case, dict)).items():
        if count > 1:
            fail(where, f"duplicate case id {case_id!r}")
    for case in cases:
        _check_case(f"{where}#{case.get('id') if isinstance(case, dict) else '?'}", case, schemas)
    try:
        _check_coverage(where, cases)
    except (KeyError, TypeError, AttributeError) as error:
        fail(where, f"coverage check failed on a malformed case: {error!r}")


def _check_fingerprint_vectors() -> None:
    """Cross-check: the stage 1 parts of vectors/fingerprint.json follow the same rules."""
    path = FIXTURES / "vectors" / "fingerprint.json"
    for vector in load_json(path)["vectors"]:
        where = f"vectors/fingerprint.json#{vector['id']} (privacy cross-check)"
        expected = {key: vector["stage1_fingerprint_object"][key] for key in STAGE1_KEYS}
        actual = stage1_parts(vector["payload"])
        _compare(where, "stage1 parts", actual, expected)
        if actual["url"] is not None:
            _check_url_repeat(where, actual["url"])


def check(schemas: Any) -> int:
    """Verify every privacy/*.json case; return the number of cases."""
    files = sorted(PRIVACY.glob("*.json"))
    for name in sorted(REQUIRED_FILES - {path.name for path in files}):
        fail("privacy/", f"missing fixture file {name}")
    total = 0
    for path in files:
        doc = load_json(path)
        check_doc(f"privacy/{path.name}", doc, schemas)
        total += len(doc.get("cases", []))
    _check_fingerprint_vectors()
    _check_sources_table()
    return total


def _check_sources_table() -> None:
    """referrer-sources.json: a version, unique keys, hosts already in stage 1 form (privacy.md, Referrer)."""
    where = "referrer-sources.json"
    doc = load_json(SOURCES_PATH)
    if not isinstance(doc.get("version"), int) or doc["version"] < 1:
        fail(where, "version must be a positive integer")
    hosts = [host for source in doc["sources"] for host in source["hosts"]]
    apps = [app for source in doc["sources"] for app in source["android_apps"]]
    names = [source["name"] for source in doc["sources"]]
    for label, items in (("host", hosts), ("android app", apps), ("source name", names)):
        duplicates = sorted({item for item in items if items.count(item) > 1})
        if duplicates:
            fail(where, f"duplicate {label}s: {duplicates}")
    for host in hosts:
        if referrer_stage1(f"https://{host}/") != host:
            fail(where, f"host {host!r} is not in stage 1 form (lowercase, punycode, no www. or trailing dot)")


# --- Self-test: mutated copies that must fail ----------------------------------------

Mutation = Callable[[dict[str, Any]], dict[str, Any]]


def _edit_case(case_id: str, edit: Callable[[dict[str, Any]], dict[str, Any] | None]) -> Mutation:
    def mutate(doc: dict[str, Any]) -> dict[str, Any]:
        edited = (edit(case) if case["id"] == case_id else case for case in doc["cases"])
        return {**doc, "cases": [case for case in edited if case is not None]}
    return mutate


def _with_expected(**changes: Any) -> Callable[[dict[str, Any]], dict[str, Any]]:
    return lambda case: {**case, "expected": {**case["expected"], **changes}}


def _with_stored(**changes: Any) -> Callable[[dict[str, Any]], dict[str, Any]]:
    return lambda case: {**case, "expected": {**case["expected"],
                                              "stored": {**case["expected"]["stored"], **changes}}}


def _reverse_fields(case: dict[str, Any]) -> dict[str, Any]:
    fields = case["expected"]["details"]["fields"]
    return {**case, "expected": {**case["expected"], "details": {"fields": fields[::-1]}}}


def _echo_value(case: dict[str, Any]) -> dict[str, Any]:
    note = {"path": "/business_key", "code": "jwt", "value": case["input"]["event"]["business_key"]}
    return {**case, "expected": {**case["expected"], "details": {"fields": [note]}}}


def _mutated(file: str, mutate: Mutation) -> Callable[[object], None]:
    def run(schemas: object) -> None:
        doc = copy.deepcopy(load_json(PRIVACY / file))
        check_doc(f"privacy/{file}", mutate(doc), schemas)
    return run


def _url_negatives() -> list[NegativeCase]:
    raw_canonical = "https://example.com/landing?utm_source=newsletter&ref=partner&utm_medium=email" \
                    "&utm_campaign=spring&utm_term=shoes&utm_content=banner"
    untruncated = _with_stored(path="/" + "/".join(["abcdefghij"] * 46) + "/abcdef")
    opaque_stored = {"stored": {"host": None, "path": "/text/plain,Hello", **{name: None for name in ALLOWED_PARAMS}},
                     "canonical": "/text/plain,Hello"}
    return [
        NegativeCase("privacy: path keeps a raw email",
                     _mutated("url_segments.json", _edit_case("email-in-path", _with_stored(path="/u/jane@example.com"))),
                     expect='privacy.md gives "/u/:redacted"'),
        NegativeCase("privacy: ULID segment not replaced",
                     _mutated("url_segments.json", _edit_case("ulid", _with_stored(path="/r/01HF8Z6Q3M5K2N7P9R4S6T8V0W"))),
                     expect='privacy.md gives "/r/:id"'),
        NegativeCase("privacy: unknown rule tag",
                     _mutated("url_segments.json", _edit_case("ulid", lambda case: {**case, "rule": "segment:7"})),
                     expect="unknown rule tag 'segment:7'"),
        NegativeCase("privacy: allowed utm_source dropped",
                     _mutated("url_query.json", _edit_case("all-allowed-params", _with_stored(utm_source=None))),
                     expect="stored.utm_source: fixture says null"),
        NegativeCase("privacy: canonical form lists parameters out of table order",
                     _mutated("url_query.json", _edit_case("all-allowed-params", _with_expected(canonical=raw_canonical))),
                     expect="table order"),
        NegativeCase("privacy: path over 512 bytes not truncated",
                     _mutated("url.json", _edit_case("truncate-513", untruncated)), expect='/:truncated"'),
        NegativeCase("privacy: opaque data: URL stored as a path",
                     _mutated("url.json", _edit_case("data-url", lambda case: {**case, "expected": opaque_stored})),
                     expect="privacy.md rejects this url"),
        NegativeCase("privacy: ^ in a path not percent-encoded",
                     _mutated("url.json", _edit_case("raw-caret", _with_stored(path="/a^b"))),
                     expect='privacy.md gives "/a%5Eb"'),
        NegativeCase("privacy: referrer keeps www.",
                     _mutated("referrer.json", _edit_case("www-stripped", _with_expected(stage1="www.google.com"))),
                     expect='privacy.md gives "google.com"'),
    ]


def _drop_event_id(case: dict[str, Any]) -> dict[str, Any]:
    event = {key: value for key, value in case["input"]["event"].items() if key != "event_id"}
    return {**case, "input": {**case["input"], "event": event},
            "expected": {"result": "accepted", "schema_valid": False}}


def _event_negatives() -> list[NegativeCase]:
    return [
        NegativeCase("privacy: business_key rule codes out of table order",
                     _mutated("business_key.json", _edit_case("browser-long-jwt", _reverse_fields)),
                     expect="outcome.details"),
        NegativeCase("privacy: business_key rejection echoes the value",
                     _mutated("business_key.json", _edit_case("jwt", _echo_value)), expect="must not echo"),
        NegativeCase("privacy: jwt violation marked as a schema error",
                     _mutated("business_key.json", _edit_case("e164", _with_expected(schema_valid=False))),
                     expect="only length and charset are schema rules"),
        NegativeCase("privacy: numeric business_key accepted",
                     _mutated("business_key.json", _edit_case("non-string", lambda case: {
                         **case, "expected": {"result": "accepted", "schema_valid": False}})),
                     expect='outcome: fixture says {"result": "accepted"}'),
        NegativeCase("privacy: mandatory business_key example deleted",
                     _mutated("business_key.json", _edit_case("email", lambda case: None)),
                     expect="mandatory case 'email' is missing"),
        NegativeCase("privacy: schema-invalid event accepted",
                     _mutated("limits.json", _edit_case("host-own", _drop_event_id)),
                     expect="schema_valid false requires rejected"),
        NegativeCase("privacy: empty cases list",
                     _mutated("limits.json", lambda doc: {**doc, "cases": []}), expect="non-empty list"),
    ]


def _properties_negatives() -> list[NegativeCase]:
    kept_input = lambda case: {**case, "expected": {"properties": case["input"]["properties"]}}  # noqa: E731
    return [
        NegativeCase("privacy: PII key session_id kept",
                     _mutated("pii_keys.json", _edit_case("drop-session_id", kept_input)),
                     expect="privacy.md gives {}"),
        NegativeCase("privacy: mandatory example key missing",
                     _mutated("pii_keys.json", _edit_case("keep-hotel", lambda case: None)),
                     expect="'hotel' is a mandatory case"),
        NegativeCase("privacy: UUID property value not redacted",
                     _mutated("pii_values.json", _edit_case("uuid-lower", kept_input)),
                     expect='privacy.md gives "[redacted]"'),
    ]


def negative_cases() -> list[NegativeCase]:
    transport_negatives = [
        NegativeCase("privacy: SDK keeps an unstable URL",
                     _mutated("url_transport.json", _edit_case("unstable-prepared",
                              _with_expected(transport="/a\\b"))), expect="SDK transport"),
        NegativeCase("privacy: SDK drops a parameter at exactly 2048 bytes",
                     _mutated("url_transport.json", _edit_case("boundary-47",
                              _with_expected(transport=None))), expect="SDK transport"),
    ]
    return _url_negatives() + _event_negatives() + _properties_negatives() + transport_negatives

"""Bounded 0-39/0-40 contract checks, not an auth runtime implementation."""

from __future__ import annotations

import copy
import unicodedata
from typing import Any, Callable

from .common import CONTRACTS, FIXTURES, NegativeCase, fail, load_json
from .schemas import Schemas

UNSAFE = frozenset(
    (
        "login",
        "logout",
        "register",
        "confirmRegistration",
        "requestRecovery",
        "confirmRecovery",
        "reauthenticate",
        "confirmEmailChange",
        "updateMe",
        "changePassword",
        "requestEmailChange",
        "cancelEmailChange",
        "revokeMySession",
        "revokeOtherSessions",
        "startGoogle",
        "completeGoogle",
        "disconnectGoogle",
    )
)
# Explicit boundary: the 18 operations of 1-04, the three auth-area
# operations of 1-05 and the five of ADR-0014; tags also include operations owned by later tickets.
UNAVAILABLE_OPS = frozenset(
    (
        "getSession", "login", "logout", "register", "confirmRegistration",
        "requestRecovery", "confirmRecovery", "reauthenticate", "confirmEmailChange",
        "getMe", "updateMe", "changePassword", "requestEmailChange",
        "cancelEmailChange", "listMySessions", "revokeMySession",
        "revokeOtherSessions", "listMySecurityEvents",
        "lookupInvitation", "acceptInvitation", "deleteMe",
        "getAuthMethods", "startGoogle", "completeGoogle", "getMySignInMethods",
        "disconnectGoogle",
    )
)
UNAVAILABLE_REF = {"$ref": "#/components/responses/AuthUnavailable"}
# Auth-area operations without 503 yet (0-40 council, 2:1). 1-05 gave
# lookupInvitation and deleteMe theirs, so the set is empty; the check stays
# for any later operation that joins it.
PENDING_503: frozenset[str] = frozenset()
PENDING_OWNER = "1-05"
BACKLOG = CONTRACTS.parent / "backlog" / "README.md"
RETRY_SCHEMA = {"type": "integer", "minimum": 1, "maximum": 300}
# Address taken before confirmation: 409 already_exists (m3-27, 0-40).
CONFLICT_OPS = ("confirmRegistration", "confirmEmailChange")
CONFLICT_REF = {"$ref": "#/components/responses/Conflict"}
EMAIL_OPS = ("login", "register", "requestRecovery", "requestEmailChange")
PASSWORD_OPS = {
    "confirmRegistration": "password",
    "confirmRecovery": "password",
    "changePassword": "new_password",
}
WHITE_SPACE = (
    "\u0009\u000a\u000b\u000c\u000d\u0020\u0085\u00a0\u1680"
    + "".join(chr(code) for code in range(0x2000, 0x200B))
    + "\u2028\u2029\u202f\u205f\u3000"
)


def operations(document: dict) -> dict[str, dict]:
    return {
        operation["operationId"]: operation
        for path in document["paths"].values()
        for operation in path.values()
        if isinstance(operation, dict) and "operationId" in operation
    }


def check_contract(document: dict) -> None:
    ops = operations(document)
    response_ref = {"$ref": "#/components/responses/AuthUnsupportedMediaType"}
    attached = {
        name for name, op in ops.items() if op["responses"].get("415") == response_ref
    }
    if attached != UNSAFE:
        fail("auth:415", f"expected exactly 17 auth operations, got {sorted(attached)}")
    for name in UNSAFE:
        bad = ops[name]["responses"].get("400")
        if bad and bad != {"$ref": "#/components/responses/AuthBadRequest"}:
            fail(
                "auth:400",
                f"{name}: malformed JSON response must not include wrong Content-Type",
            )
    responses = document["components"]["responses"]
    media = responses.get("AuthUnsupportedMediaType", {})
    media_schema = (
        media.get("content", {}).get("application/json", {}).get("schema", {})
    )
    if media_schema != {
        "allOf": [
            {"$ref": "#/components/schemas/Error"},
            {
                "type": "object",
                "properties": {"code": {"const": "unsupported_media_type"}},
            },
        ]
    }:
        fail(
            "auth:415",
            "JSON Error response must constrain code to unsupported_media_type",
        )
    components = document["components"]["schemas"]
    password = components["Password"]
    if (
        password.get("type") != "string"
        or not password.get("writeOnly")
        or any(key in password for key in ("minLength", "maxLength"))
    ):
        fail("auth:password", "new password must have no raw length bounds")
    for component in ("LoginRequest", "PasswordRequest"):
        credential = components[component]["properties"]["password"]
        if credential.get("minLength") != 1 or "maxLength" in credential:
            fail(
                "auth:password",
                f"{component}: preserve nonempty credentials without raw maximum",
            )
    email = components.get("AuthEmailInput", {})
    if email.get("type") != "string" or any(
        key in email for key in ("format", "maxLength")
    ):
        fail("auth:email", "AuthEmailInput must allow raw strings before normalization")
    for component in ("LoginRequest", "EmailRequest"):
        if components[component]["properties"]["email"] != {
            "$ref": "#/components/schemas/AuthEmailInput"
        }:
            fail("auth:email", f"{component} must use AuthEmailInput")
    # Output Email is deliberately not loosened by the new input component.
    if (
        components["Email"].get("format") != "email"
        or components["Email"].get("maxLength") != 254
    ):
        fail("auth:email-output", "existing Email output constraints changed")


def owner_done(backlog: str, ticket: str) -> bool:
    prefix = f"| {ticket} |"
    for line in backlog.splitlines():
        if line.startswith(prefix):
            return line.rstrip(" |").rsplit("|", 1)[-1].strip().startswith("done")
    fail("auth:503-pending", f"{ticket}: no status row in docs/backlog/README.md")
    return False


def read_backlog() -> str:
    return BACKLOG.read_text(encoding="utf-8")


def check_retry_header(response: dict, name: str) -> dict:
    header = response.get("headers", {}).get("Retry-After", {})
    if header.get("required") is not True:
        fail("auth:503-retry", f"{name}: Retry-After must be required")
    schema = header.get("schema", {})
    if schema != RETRY_SCHEMA:
        fail("auth:503-retry", f"{name}: Retry-After must be integer seconds in 1..300")
    return schema


def check_taken_address(document: dict) -> None:
    ops = operations(document)
    for name in CONFLICT_OPS:
        if ops.get(name, {}).get("responses", {}).get("409") != CONFLICT_REF:
            fail("auth:409-taken", f"{name}: expected 409 Conflict for a taken address")


def check_unavailability(document: dict, schemas: Schemas, backlog: str) -> None:
    ops = operations(document)
    for name in sorted(UNAVAILABLE_OPS):
        if ops.get(name, {}).get("responses", {}).get("503") != UNAVAILABLE_REF:
            fail("auth:503-ref", f"{name}: expected the AuthUnavailable response")
    for name, op in sorted(ops.items()):
        if name not in UNAVAILABLE_OPS and op.get("responses", {}).get("503") == UNAVAILABLE_REF:
            fail("auth:503-ref", f"{name}: AuthUnavailable is only for the auth operations")
    for name in sorted(PENDING_503):
        if name not in ops:
            fail("auth:503-pending", f"{name}: pending operation is missing from the contract")
        elif "503" in ops[name].get("responses", {}):
            fail("auth:503-pending", f"{name}: has 503, move it out of PENDING_503")
    if PENDING_503 and owner_done(backlog, PENDING_OWNER):
        fail("auth:503-pending", f"{PENDING_OWNER} is done but PENDING_503 is not empty")
    responses = document["components"]["responses"]
    check_retry_header(responses.get("Unavailable", {}), "Unavailable")
    response = responses.get("AuthUnavailable", {})
    retry = check_retry_header(response, "AuthUnavailable")
    body = response.get("content", {}).get("application/json", {}).get("schema", {})
    parts = body.get("allOf", [])
    if not parts or parts[0] != {"$ref": "#/components/schemas/Error"}:
        fail("auth:503-body", "AuthUnavailable must reference the existing JSON Error")
        return
    error = document["components"]["schemas"].get("Error", {})
    if "temporarily_unavailable" not in error.get("properties", {}).get("code", {}).get(
        "enum", []
    ):
        fail("auth:503-body", "Error.code enum must keep temporarily_unavailable")
    # This document's Error, so in-memory mutations of Error are validated too.
    validate_body = schemas.inline({"allOf": [error, *parts[1:]]})
    validate_retry = schemas.inline(retry)
    vectors = load_json(FIXTURES / "vectors" / "auth.json")["unavailability"]
    for vector in vectors["body"]:
        if (not validate_body(vector["payload"])) != vector["valid"]:
            fail("auth:503-body", f"{vector['id']}: AuthUnavailable acceptance disagrees")
    for vector in vectors["retry_after"]:
        if (not validate_retry(vector["value"])) != vector["valid"]:
            fail("auth:503-retry", f"{vector['id']}: Retry-After acceptance disagrees")


def request_errors(schemas: Schemas, operation: str, payload: dict) -> list[str]:
    schema = operations(schemas.document)[operation]["requestBody"]["content"][
        "application/json"
    ]["schema"]
    return schemas.inline(schema)(payload)


def check_passwords(doc: dict, schemas: Schemas) -> None:
    for vector in doc["passwords"]:
        value = vector["input"]
        normalized = unicodedata.normalize("NFKC", value)
        length = len(normalized)
        if "normalized" in vector and normalized != vector["normalized"]:
            fail(
                "auth:password-vector",
                f"{vector['id']}: expected NFKC string disagrees",
            )
        if (
            length != vector["normalized_length"]
            or (15 <= length <= 128) != vector["new_length_valid"]
        ):
            fail(
                "auth:password-vector",
                f"{vector['id']}: post-NFKC policy length disagrees",
            )
        # Schema acceptance is independent of the later length/context/offline-filter policy.
        for operation, field in PASSWORD_OPS.items():
            payload: dict[str, Any] = (
                {field: value}
                if field == "new_password"
                else {"token": "A" * 43, field: value}
            )
            if request_errors(schemas, operation, payload):
                fail(
                    "auth:password-wire",
                    f"{operation}/{vector['id']}: raw string rejected",
                )
        for operation in ("login", "reauthenticate"):
            payload = {"password": value}
            if operation == "login":
                payload["email"] = "User@example.com"
            valid = not request_errors(schemas, operation, payload)
            if valid != bool(value):
                fail(
                    "auth:credential-wire",
                    f"{operation}/{vector['id']}: credential acceptance disagrees",
                )
    for operation in (
        "confirmRegistration",
        "confirmRecovery",
        "changePassword",
        "login",
        "reauthenticate",
    ):
        field = PASSWORD_OPS.get(operation, "password")
        payload = {field: 123}
        if operation in ("confirmRegistration", "confirmRecovery"):
            payload["token"] = "A" * 43
        if operation == "login":
            payload["email"] = "User@example.com"
        if not request_errors(schemas, operation, payload):
            fail("auth:password-wire", f"{operation}: non-string password accepted")


def check_emails(doc: dict, schemas: Schemas) -> None:
    for vector in doc["emails"]:
        # These expected forms are boundary oracles for 1-04, not a replacement
        # UTS-46 parser. No stdlib IDNA2003 or Python strip() approximation.
        for operation in EMAIL_OPS:
            payload: dict[str, Any] = {"email": vector["input"]}
            if operation == "login":
                payload["password"] = "existing-password"
            if request_errors(schemas, operation, payload):
                fail(
                    "auth:email-wire",
                    f"{operation}/{vector['id']}: raw input rejected before normalization",
                )
        if "email" in vector:
            normalized = vector["email"]
            local, domain = normalized.split("@")
            if (
                not local.isascii()
                or len(local) > 64
                or len(normalized) > 254
                or not domain.isascii()
                or domain != domain.lower()
                or normalized.lower() != vector["email_canonical"]
            ):
                fail(
                    "auth:email-vector",
                    f"{vector['id']}: invalid expected normalized forms",
                )
            trimmed_local = vector["input"].strip(WHITE_SPACE).split("@")[0]
            if trimmed_local != local:
                fail(
                    "auth:email-vector",
                    f"{vector['id']}: expected local part changed during normalization",
                )
        elif vector.get("field_code") not in ("email_invalid", "email_unsupported"):
            fail(
                "auth:email-vector",
                f"{vector['id']}: missing expected semantic field error",
            )
    for operation in EMAIL_OPS:
        payload = {"email": 123}
        if operation == "login":
            payload["password"] = "existing-password"
        if not request_errors(schemas, operation, payload):
            fail("auth:email-wire", f"{operation}: non-string email accepted")


def check_invitation_display(doc: dict, schemas: Schemas) -> None:
    # UTS-39 expected values are shared with Rust, which executes the algorithm.
    # Here validate the DTO wire shape and retention coupling with real schemas.
    invitation = schemas.inline({"$ref": "#/components/schemas/Invitation"})
    lookup = schemas.inline({"$ref": "#/components/schemas/InvitationLookup"})
    for vector in doc["email_display"]:
        email, display = vector["email"], vector["email_display"]
        if email.split("@")[0] != display.split("@")[0]:
            fail("auth:invitation-display", f"{vector['id']}: local part changed")
        body = {
            "id": "inv_01h2xcejqtf2nbrexx3vqjhp41", "email": email,
            "email_display": display, "role": "viewer", "state": "pending",
            "delivery": "queued", "created_at": "2026-11-14T00:00:00Z",
            "expires_at": "2026-11-21T00:00:00Z",
        }
        found = {
            "organization_name": "Team", "email": email, "email_display": display,
            "role": "viewer", "expires_at": body["expires_at"], "account_exists": False,
        }
        for validate, payload in ((invitation, body), (lookup, found)):
            if validate(payload):
                fail("auth:invitation-display", f"{vector['id']}: valid DTO rejected")
            missing = {k: v for k, v in payload.items() if k != "email_display"}
            if not validate(missing) or not validate({**payload, "email_display": 42}):
                fail("auth:invitation-display", "email_display must be required string/null")
        if not lookup({**found, "email_display": None}):
            fail("auth:invitation-display", "lookup accepted null display with live email")
        retired = {**body, "state": "revoked", "email": None, "email_display": None}
        if invitation(retired):
            fail("auth:invitation-display", "retired DTO rejected")
        for payload in (
            {**retired, "email_display": display},
            {**body, "email_display": None},
            {**body, "email": "not-an-email"},
        ):
            if not invitation(payload):
                fail("auth:invitation-display", "invalid address/retention DTO accepted")


def check_media_vectors(doc: dict) -> None:
    for vector in doc["media"]:
        # Only the existing ADR-0003 §2 ordering; business handlers are not run.
        outcome = (
            403
            if not vector["same_origin"]
            else (
                415
                if (vector["body"] or vector["content_type"] is not None)
                and vector["content_type"] != "application/json"
                else 403 if vector["session"] and not vector["csrf_valid"] else None
            )
        )
        if outcome != vector["status"]:
            fail(
                "auth:media-vector", f"{vector['id']}: ordered boundary gives {outcome}"
            )


def check(schemas: Schemas | None) -> int:
    doc = load_json(FIXTURES / "vectors" / "auth.json")
    check_media_vectors(doc)
    if schemas:
        check_contract(schemas.document)
        check_unavailability(schemas.document, schemas, read_backlog())
        check_taken_address(schemas.document)
        response = schemas.document["components"]["responses"][
            "AuthUnsupportedMediaType"
        ]
        validate = schemas.inline(response["content"]["application/json"]["schema"])
        if validate(
            {"code": "unsupported_media_type", "message": "Unsupported media type"}
        ):
            fail("auth:415", "valid JSON Error response rejected")
        for payload in (
            {"code": "invalid_payload", "message": "Wrong code"},
            {"code": "unsupported_media_type"},
        ):
            if not validate(payload):
                fail("auth:415", "response must enforce Error shape and exact code")
        check_passwords(doc, schemas)
        check_emails(doc, schemas)
        check_invitation_display(doc, schemas)
    counted = sum(len(doc[key]) for key in ("media", "passwords", "emails"))
    if schemas:
        counted += sum(len(values) for values in doc["unavailability"].values())
        counted += len(doc["email_display"])
    return counted


def _mutated_contract(
    mutate: Callable[[dict], None], backlog: str | None = None
) -> Callable[[Any], None]:
    def run(schemas: Schemas) -> None:
        document = copy.deepcopy(schemas.document)
        mutate(document)
        check_contract(document)
        check_unavailability(document, schemas, backlog or read_backlog())
        check_taken_address(document)

    return run


def negative_cases() -> list[NegativeCase]:
    def drop_415(document: dict) -> None:
        del operations(document)["logout"]["responses"]["415"]

    def raw_password_bounds(document: dict) -> None:
        document["components"]["schemas"]["Password"].update(
            minLength=15, maxLength=128
        )

    def raw_credential_bound(document: dict) -> None:
        document["components"]["schemas"]["LoginRequest"]["properties"]["password"][
            "maxLength"
        ] = 128

    def raw_email_format(document: dict) -> None:
        document["components"]["schemas"]["AuthEmailInput"].update(
            format="email", maxLength=254
        )

    def output_loosened(document: dict) -> None:
        document["components"]["schemas"]["Email"].pop("format")

    existing = [
        NegativeCase(name, _mutated_contract(mutate), needs_schema=True, expect=target)
        for name, mutate, target in (
            ("auth: missing logout 415", drop_415, "auth:415"),
            (
                "auth: restored raw new-password bounds",
                raw_password_bounds,
                "auth:password",
            ),
            (
                "auth: restored credential raw maximum",
                raw_credential_bound,
                "auth:password",
            ),
            ("auth: restored raw email format", raw_email_format, "auth:email"),
            ("auth: output Email loosened", output_loosened, "auth:email-output"),
        )
    ]

    def missing_503(name: str) -> Callable[[dict], None]:
        def mutate(document: dict) -> None:
            operations(document)[name]["responses"].pop("503", None)

        return mutate

    def wrong_ref(document: dict) -> None:
        operations(document)["getSession"]["responses"]["503"] = {
            "$ref": "#/components/responses/Unavailable"
        }

    def missing_json_schema(document: dict) -> None:
        document["components"]["responses"]["AuthUnavailable"]["content"][
            "application/json"
        ].pop("schema")

    def missing_message(document: dict) -> None:
        document["components"]["schemas"]["Error"]["required"] = ["code"]

    def code_unpinned(document: dict) -> None:
        schema = document["components"]["responses"]["AuthUnavailable"]["content"][
            "application/json"
        ]["schema"]
        schema["allOf"] = schema["allOf"][:1]

    def enum_dropped(document: dict) -> None:
        codes = document["components"]["schemas"]["Error"]["properties"]["code"]
        codes["enum"] = [c for c in codes["enum"] if c != "temporarily_unavailable"]

    def extra_fields_allowed(document: dict) -> None:
        document["components"]["schemas"]["Error"]["additionalProperties"] = True

    def missing_retry(document: dict) -> None:
        document["components"]["responses"]["AuthUnavailable"]["headers"].pop(
            "Retry-After"
        )

    def retry_optional(response: str) -> Callable[[dict], None]:
        def mutate(document: dict) -> None:
            document["components"]["responses"][response]["headers"]["Retry-After"][
                "required"
            ] = False

        return mutate

    def invalid_retry(key: str, value: Any) -> Callable[[dict], None]:
        def mutate(document: dict) -> None:
            document["components"]["responses"]["AuthUnavailable"]["headers"][
                "Retry-After"
            ]["schema"][key] = value

        return mutate

    def taken_conflict_dropped(name: str) -> Callable[[dict], None]:
        def mutate(document: dict) -> None:
            operations(document)[name]["responses"].pop("409")

        return mutate

    def block_allowed(document: dict) -> None:
        document["components"]["responses"]["AuthUnavailable"]["content"][
            "application/json"
        ]["schema"]["allOf"][1]["properties"].pop("block")

    def extra_auth_fields_allowed(document: dict) -> None:
        document["components"]["responses"]["AuthUnavailable"]["content"][
            "application/json"
        ]["schema"]["allOf"][1]["properties"].pop("details")

    def foreign_operation_uses_auth_503(document: dict) -> None:
        operations(document)["createInvitation"]["responses"]["503"] = UNAVAILABLE_REF

    mutations = [
        (f"auth: missing {name} 503", missing_503(name), "auth:503-ref")
        for name in sorted(UNAVAILABLE_OPS)
    ] + [
        ("auth: 503 uses shared Unavailable", wrong_ref, "auth:503-ref"),
        ("auth: missing 503 JSON schema", missing_json_schema, "auth:503-body"),
        ("auth: missing Error message requirement", missing_message, "auth:503-body"),
        ("auth: 503 code not pinned", code_unpinned, "auth:503-body"),
        ("auth: temporarily_unavailable dropped", enum_dropped, "auth:503-body"),
        ("auth: extra Error fields allowed", extra_fields_allowed, "auth:503-body"),
        ("auth: missing Retry-After", missing_retry, "auth:503-retry"),
        ("auth: optional auth Retry-After", retry_optional("AuthUnavailable"), "auth:503-retry"),
        ("auth: optional shared Retry-After", retry_optional("Unavailable"), "auth:503-retry"),
        ("auth: noninteger Retry-After", invalid_retry("type", "number"), "auth:503-retry"),
        ("auth: zero Retry-After allowed", invalid_retry("minimum", 0), "auth:503-retry"),
        ("auth: excessive Retry-After allowed", invalid_retry("maximum", 301), "auth:503-retry"),
        ("auth: scope or details allowed in 503", extra_auth_fields_allowed, "auth:503-body"),
        ("auth: AuthUnavailable outside auth", foreign_operation_uses_auth_503, "auth:503-ref"),
        *(
            (f"auth: {name} lost 409", taken_conflict_dropped(name), "auth:409-taken")
            for name in CONFLICT_OPS
        ),
        ("auth: block allowed in 503", block_allowed, "auth:503-body"),
    ]
    return existing + [
        NegativeCase(name, _mutated_contract(mutate), needs_schema=True, expect=target)
        for name, mutate, target in mutations
    ]

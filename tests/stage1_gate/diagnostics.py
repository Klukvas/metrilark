"""Bounded, secret-safe evidence; tenant detection always uses original bytes."""
from __future__ import annotations

import html
import json
import re
import urllib.parse
from typing import Any

SENSITIVE = re.compile(r"(?:password|secret|token|csrf|public_id|authorization|cookie)", re.I)


class Redactor:
    def __init__(self) -> None:
        self.secrets: set[str] = set()
        self.fixture_markers: set[str] = set()

    def remember_fixture_markers(self, markers: list[str]) -> None:
        """Only locally generated nonsecret names/property keys bypass entropy detection."""
        for marker in markers:
            if not re.fullmatch(r"(?:gate_(?:private|key)_[ab]_|Gate (?:org|project|key|goal|funnel) [AB] )\d{16,20}", marker):
                raise ValueError("not a generated nonsecret fixture marker")
            self.fixture_markers.add(marker)

    def remember(self, value: Any, field: str = "") -> None:
        if isinstance(value, dict):
            for key, item in value.items():
                self.remember(item, str(key))
        elif isinstance(value, (list, tuple)):
            for item in value:
                self.remember(item, field)
        elif isinstance(value, str) and value and SENSITIVE.search(field):
            if value in {"invalid", "__absent__"}:
                return
            self.secrets.add(value)
            if "cookie" in field.lower():
                for part in value.split(";", 1)[0].split(","):
                    if "=" in part:
                        self.secrets.add(part.split("=", 1)[1].strip())

    def text(self, value: Any, limit: int = 1200) -> str:
        result = str(value)
        for secret in sorted(self.secrets, key=len, reverse=True):
            for variant in {secret, urllib.parse.quote(secret, safe=""), html.escape(secret), json.dumps(secret)[1:-1]}:
                if variant:
                    if len(variant) < 12:
                        result = re.sub(r"(?<![\w-])" + re.escape(variant) + r"(?![\w-])", "[redacted]", result)
                    else:
                        result = result.replace(variant, "[redacted]")
        result = re.sub(r"mlk_(?:(?:prod|stg)_(?:sk|pk|dt)|rt)_[A-Za-z0-9_-]+", "[redacted]", result)
        result = re.sub(r"(?i)(?:bearer\s+)[A-Za-z0-9._~+/-]+=*", "Bearer [redacted]", result)
        result = re.sub(r"\b[A-Za-z0-9_-]{32,}(?:\.[A-Za-z0-9_-]+)*\b",
                        lambda match: match[0] if match[0] in self.fixture_markers else "[redacted]", result)
        # Covers invalid JSON/plain text and URL query assignments too.
        result = re.sub(r'''(?ix)((?:["']?)(?:password|[\w-]*(?:secret|token|csrf)[\w-]*|public_id|cookie|authorization|__Host-mlk_session)(?:["']?)\s*[:=]\s*)(?:"[^"]*"|'[^']*'|[^\s,;&<>}\]]+)''', r"\1[redacted]", result)
        result = re.sub(r"(?i)((?:csrf[_-]?token|raw[_-]?token|password|secret)\s+)[^\s<>,;]+", r"\1[redacted]", result)
        result = re.sub(r"[\w.!#$%&'*+/=?^`{|}~-]+@[\w.-]+", "[email]", result)
        result = re.sub(r"[\x00-\x08\x0b-\x1f\x7f]", "?", result)
        return result[:limit] + ("…" if len(result) > limit else "")

    def value(self, value: Any) -> Any:
        if isinstance(value, dict):
            return {key: self.value(item) for key, item in value.items()}
        if isinstance(value, (list, tuple)):
            return [self.value(item) for item in value]
        return self.text(value) if isinstance(value, str) else value

    def location(self, value: str) -> str:
        try:
            url = urllib.parse.urlsplit(value)
            query = urllib.parse.urlencode([(key, "[redacted]" if SENSITIVE.search(key) else self.text(item))
                                           for key, item in urllib.parse.parse_qsl(url.query, keep_blank_values=True)])
            hostname = url.hostname or ""
            if url.port:
                hostname += f":{url.port}"
            return self.text(urllib.parse.urlunsplit((url.scheme, hostname if url.netloc else "", url.path, query,
                                                    "[redacted]" if url.fragment else "")))
        except ValueError:
            return "[invalid location omitted]"

    def body(self, response: Any) -> str:
        if not response.raw:
            return "[empty body]"
        if response.payload is not None:
            self.remember(response.payload)
            def safe(value: Any) -> Any:
                if isinstance(value, dict):
                    return {key: "[redacted]" if SENSITIVE.search(key) else safe(item) for key, item in value.items()}
                if isinstance(value, list):
                    return [safe(item) for item in value[:12]]
                return value
            return self.text(json.dumps(safe(response.payload), ensure_ascii=False), 600)
        try:
            text = response.raw.decode("utf-8")
        except UnicodeError:
            return f"[binary body omitted: {len(response.raw)} bytes]"
        text = self.text(text, max(1200, len(text)))
        text = re.sub(r"(?is)<(?:script|style)\b[^>]*>.*?</(?:script|style)>", " ", text)
        text = re.sub(r"<[^>]+>", " ", text)
        return self.text(" ".join(html.unescape(text).split()), 600)

    def http(self, method: str, path: str, response: Any = None, error: Exception | None = None) -> dict[str, Any]:
        result: dict[str, Any] = {"method": method, "path": self.location(path),
            "status": response.status if response is not None else None,
            "headers": {name: [] for name in ("cache-control", "location", "content-type", "set-cookie")},
            "body_excerpt": "[no HTTP response]"}
        if response is not None:
            fields = response.header_values or tuple(response.headers.items())
            for name, value in fields:
                name = name.lower()
                if name not in result["headers"]:
                    continue
                if name == "set-cookie":
                    self.remember(value, "cookie")
                    value = value.split("=", 1)[0] + "=[redacted]"
                elif name == "location":
                    value = self.location(value)
                result["headers"][name].append(self.text(value))
            result["body_excerpt"] = self.body(response)
        if error is not None:
            result["transport_error"] = self.text(error)
        return result

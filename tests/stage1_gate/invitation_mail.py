"""Select letters delivered after a request, independent of Mailpit ordering."""
from __future__ import annotations

import json
import re
import runpy
import time
import urllib.request
from pathlib import Path
from typing import Any

_PAGES = runpy.run_path(str(Path(__file__).resolve().parents[2] / "scripts/ci/mailpit_pages.py"))


def messages(mailpit: str, deadline: float | None = None, *, max_pages: int = 100) -> list[dict[str, Any]]:
    return _PAGES["messages"](mailpit, deadline, max_pages=max_pages)


def checkpoint(mailpit: str) -> frozenset[str]:
    return frozenset(message["ID"] for message in messages(mailpit))


def token(mailpit: str, recipient: str, path: str, after: frozenset[str]) -> str:
    deadline = time.monotonic() + 35
    while time.monotonic() < deadline:
        for message in messages(mailpit, deadline):
            if message["ID"] in after or not any(item["Address"].lower() == recipient.lower() for item in message["To"]):
                continue
            remaining = deadline - time.monotonic()
            assert remaining > 0, "Mailpit matching token deadline exceeded"
            with urllib.request.urlopen(mailpit + "/api/v1/message/" + message["ID"], timeout=min(3, remaining)) as response:
                full = json.load(response)
            match = re.search(re.escape(path) + r"#t=([A-Za-z0-9_-]{43})(?![A-Za-z0-9_-])", full.get("Text", ""))
            if match:
                return match[1]
        time.sleep(min(0.15, max(0, deadline - time.monotonic())))
    raise AssertionError("outbox did not deliver a new matching token after the Mailpit checkpoint")

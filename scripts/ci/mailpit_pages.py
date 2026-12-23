"""Bounded, complete Mailpit index reads in first-seen message order."""
from __future__ import annotations

import json
import time
import urllib.request
from typing import Any


def messages(mailpit: str, deadline: float | None = None, *,
             page_size: int = 100, max_pages: int = 100) -> list[dict[str, Any]]:
    """Read every advertised message or fail instead of returning a partial index."""
    assert page_size > 0 and max_pages > 0, "Mailpit pagination requires positive bounds"
    deadline = time.monotonic() + 35 if deadline is None else deadline
    found: dict[str, dict[str, Any]] = {}
    total: int | None = None
    start = 0
    for _ in range(max_pages):
        remaining = deadline - time.monotonic()
        assert remaining > 0, "Mailpit pagination incomplete: deadline exceeded"
        with urllib.request.urlopen(
            f"{mailpit}/api/v1/messages?start={start}&limit={page_size}",
            timeout=min(3, remaining),
        ) as response:
            page = json.load(response)
        assert time.monotonic() < deadline, "Mailpit pagination incomplete: deadline exceeded"
        batch = page["messages"]
        assert isinstance(batch, list), "Mailpit pagination incomplete: invalid messages"
        assert type(page["total"]) is int and page["total"] >= 0, "Mailpit pagination incomplete: invalid total"
        for message in batch:
            assert isinstance(message, dict) and isinstance(message.get("ID"), str), "Mailpit pagination incomplete: invalid message ID"
        if total is not None and page["total"] != total:
            found, total, start = {}, None, 0
            continue
        total = page["total"]
        first_in_batch = {message["ID"]: message for message in reversed(batch)}
        found = found | {
            message["ID"]: first_in_batch[message["ID"]]
            for message in batch if message["ID"] not in found
        }
        if start + len(batch) >= total:
            if len(found) >= total:
                return list(found.values())
        elif batch:
            start += page_size
            continue
        # Offset shifts invalidate the whole pass, but must not renew its budgets.
        found, total, start = {}, None, 0
    raise AssertionError("Mailpit pagination incomplete: page budget exhausted")

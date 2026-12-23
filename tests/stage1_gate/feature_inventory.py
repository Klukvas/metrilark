"""Contract shape fingerprint and named gate scenarios, including unchanged routes."""
from __future__ import annotations

import hashlib
import re
from pathlib import Path
from typing import Any

FEATURES = {
    "CurrentUser": ["flags.identity-isolation", "flags.pending", "flags.trial-first-org"],
    "Invitation": ["invitation.display-vectors", "invitation.roles", "invitation.retired-null", "invitation.token-supersession"],
    "InvitationLookup": ["invitation.display-vectors", "invitation.token-supersession", "mail.invite"],
    "AuditEvent": ["audit.settings-update", "audit.roles-isolation"],
    "AuditDetails": ["audit.settings-update"],
}


def generate(root: Path) -> list[dict[str, Any]]:
    source = (root / "docs/contracts/api.openapi.yaml").read_text()
    result = []
    for name, scenarios in FEATURES.items():
        match = re.search(r"(?m)^    " + name + r":\n.*?(?=^    [A-Za-z]\w*:|\Z)", source, re.S)
        if not match:
            raise ValueError(f"gate DTO feature disappeared: {name}")
        result.append({"schema": name, "contract_evidence": f"docs/contracts/api.openapi.yaml:{source.count(chr(10), 0, match.start()) + 1}",
                       "sha256": hashlib.sha256(match[0].encode()).hexdigest(), "scenarios": scenarios})
    mail_source = "docs/adr/0003-dashboard-auth-sessions.md"
    mail_line = next(number for number, line in enumerate((root / mail_source).read_text().splitlines(), 1) if line.startswith("### 9. "))
    result.append({"feature": "mail-fragment-pages", "paths": ["/confirm-email", "/recover", "/confirm-email-change", "/invite"],
                   "scenarios": ["mail.valid-token-safe-reads", "mail.explicit-validity-proof"],
                   "contract_evidence": f"{mail_source}:{mail_line}"})
    return result

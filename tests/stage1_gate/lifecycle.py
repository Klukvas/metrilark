"""Honest SEEDED lifecycle states with exact restoration and real cancellation.

Only disposable owned fixture rows are changed. These are HTTP admission
fixtures; they are not evidence that the future 4-06 runner made transitions.
"""
from __future__ import annotations

from contextlib import contextmanager
from typing import Any, Iterator

COLUMNS = {
    "organization": ("name", "lifecycle_state", "deletion_requested_at", "fenced_at", "deleted_at"),
    "project": ("name", "lifecycle_state", "deletion_requested_at", "fenced_at", "deleted_at"),
    "deletion_job": ("state", "requested_at", "purge_after", "fenced_at", "fence_acked_at", "purged_at", "completed_at", "cancel_pending_at"),
    "backend_key": ("suspended_at", "revoked_at", "revoke_reason"),
    "public_identifier": ("suspended_at", "revoked_at", "revoke_reason"),
}
STATES = ("deleting.scheduled", "deleting.fenced", "deleting.purging", "deleting.verifying", "deleted")


def selectors(kind: str, target: str) -> dict[str, str]:
    if kind not in ("organization", "project"):
        raise ValueError("unsupported fixture kind")
    project = f"organization_id='{target}'" if kind == "organization" else f"id='{target}'"
    environments = f"SELECT e.id FROM public.environment e JOIN public.project p ON p.id=e.project_id WHERE p.{project}"
    job = f"{kind}_id='{target}' AND kind='{kind}'"
    return {kind: f"id='{target}'", "deletion_job": job,
            "backend_key": f"environment_id IN ({environments})",
            "public_identifier": f"environment_id IN ({environments})"}


@contextmanager
def saved_lifecycle(stack: Any, kind: str, target: str) -> Iterator[None]:
    """Restore all seed-owned columns, including dates and key distinctions."""
    saved = []
    for table, where in selectors(kind, target).items():
        columns = ("id", *COLUMNS[table])
        fields = ",".join(f"'{column}',{column}" for column in columns)
        rows = stack.sql(f"SELECT coalesce(json_agg(json_build_object({fields})),'[]'::json) FROM public.{table} WHERE {where};")
        saved.append((table, rows))
    try:
        yield
    finally:
        statements = []
        for table, rows in saved:
            literal = rows.replace("'", "''")
            assignments = ",".join(f"{column}=r.{column}" for column in COLUMNS[table])
            statements.append(f"UPDATE public.{table} t SET {assignments} FROM json_populate_recordset(NULL::public.{table},'{literal}'::json) r WHERE t.id=r.id;")
        try:
            stack.sql("BEGIN;" + "".join(statements) + "COMMIT;")
        except Exception as error:
            raise RuntimeError("lifecycle fixture restoration failed; dependent phases must stop") from error


def seed_state(stack: Any, kind: str, target: str, state: str) -> None:
    if state not in STATES:
        raise ValueError("unknown seeded state")
    scheduled = state == "deleting.scheduled"
    fenced = "NULL" if scheduled else "now()-interval '1 day'"
    purged = "now()-interval '1 hour'" if state in ("deleting.verifying", "deleted") else "NULL"
    completed = "now()" if state == "deleted" else "NULL"
    purge = "now()+interval '6 days'" if scheduled else "now()-interval '1 day'"
    requested = "now()-interval '1 day'" if scheduled else "now()-interval '8 days'"
    name = ",name=NULL" if state == "deleted" else ""
    where = selectors(kind, target)
    statements = [
        f"UPDATE public.{kind} SET lifecycle_state='{state}',deletion_requested_at={requested},fenced_at={fenced},deleted_at={completed}{name} WHERE id='{target}';",
        f"UPDATE public.deletion_job SET state='{state}',requested_at={requested},purge_after={purge},fenced_at={fenced},fence_acked_at={fenced},purged_at={purged},completed_at={completed},cancel_pending_at=NULL WHERE {where['deletion_job']} AND state <> 'cancelled';",
    ]
    for table in ("backend_key", "public_identifier"):
        reason = "NULL" if scheduled else f"'{kind}_deletion'"
        revoked = "NULL" if scheduled else fenced
        statements.append(f"UPDATE public.{table} SET suspended_at={requested},revoked_at={revoked},revoke_reason={reason} WHERE {where[table]} AND (revoked_at IS NULL OR revoke_reason IN ('project_deletion','organization_deletion'));")
    stack.sql("BEGIN;" + "".join(statements) + "COMMIT;")
    coherent = stack.sql(f"SELECT count(*) FROM public.{kind} t JOIN public.deletion_job j ON j.{kind}_id=t.id WHERE t.id='{target}' AND j.kind='{kind}' AND j.state='{state}' AND t.lifecycle_state=j.state AND (j.fenced_at IS NULL)={'true' if scheduled else 'false'} AND (j.purge_after>now())={'true' if scheduled else 'false'};")
    if coherent != "1":
        raise RuntimeError("seeded lifecycle org/project/job dates are inconsistent")


@contextmanager
def deletion_fixture(stack: Any, owner: Any, kind: str, ids: dict[str, Any], target: str) -> Iterator[str]:
    base = f"/api/v1/orgs/{ids['org_id']}"
    if kind == "project":
        base += f"/projects/{ids['project_id']}"
    path = base + "/deletion"
    title = kind.title()
    owner.seed_stepup()
    try:
        owner.request("POST", path, 202, f"request{title}Deletion")
        with saved_lifecycle(stack, kind, target):
            yield path
    finally:
        # saved_lifecycle returns the actual scheduled job before cancellation.
        # Any failure here stops later phases rather than generating cascades.
        state = stack.sql(f"SELECT lifecycle_state FROM public.{kind} WHERE id='{target}';")
        if state != "active":
            if state != "deleting.scheduled":
                raise RuntimeError("lifecycle fixture did not restore scheduled baseline; stop dependent phases")
            try:
                result = owner.request("DELETE", path, 200, f"cancel{title}Deletion")
                if result["state"] != "active":
                    raise RuntimeError("cancellation did not restore active fixture")
            except Exception as error:
                raise RuntimeError("lifecycle fixture cancellation failed; stop dependent phases") from error

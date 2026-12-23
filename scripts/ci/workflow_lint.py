#!/usr/bin/env python3
"""GitHub Actions hygiene (ADR-0009, «CI»):

* every `uses:` of an action is pinned to a full 40-character commit SHA;
* the workflow grants `permissions: contents: read` at the top and never more;
* no self-hosted runners and no `pull_request_target`;
* no `${{ … }}` expression inside a `run:` script: values go through `env:`,
  otherwise a PR title or label becomes shell code.

SSH from any workflow checks the host key: `StrictHostKeyChecking` is only
ever `yes`, no `ssh-keyscan`, no known-hosts file in /dev/null. A job outside
an `environment` reads no secret but GITHUB_TOKEN.

A deploy workflow (stage 6, docs/plans/stage-6/single-host.md §7) — one named
release.yml or with a job in an `environment` — additionally:

* is triggered only by `workflow_run` and `workflow_dispatch`, never by a pull
  request or a push;
* runs every job in Environment `production`, whose secrets the owner limits to main;
* has one top-level `concurrency` group that never cancels a running deploy;
* gates every job that needs no other job on a green `ci` run for a push of
  this repository (the M8 condition), and never embeds `${{ }}` in part of an `if`;
* has no `continue-on-error` and no `strategy`/matrix;
* checks out the commit `ci` tested, without persisted credentials;
* sets `StrictHostKeyChecking yes` when it uses ssh or scp.

A control workflow with each violation must be rejected.

Usage: python -I scripts/ci/workflow_lint.py .github/workflows   (needs PyYAML)
"""
from __future__ import annotations

import re
import sys
from pathlib import Path

import yaml

PINNED = re.compile(r"^[\w.-]+/[\w./-]+@[0-9a-f]{40}$")
DEPLOY_FILE_NAMES = ("release.yml", "release.yaml")
DEPLOY_TRIGGERS = {"workflow_run", "workflow_dispatch"}
DEPLOY_ENVIRONMENT = "production"
# The job condition of a deploy started by `workflow_run` (contract §7, review M8),
# compared whitespace-normalised and EXACTLY: one added `|| true` or one `&&` turned
# into `||` would let a fork's pull request deploy.
WORKFLOW_RUN_CONDITION = (
    "(github.event_name == 'workflow_run' && "
    "github.event.workflow_run.conclusion == 'success' && "
    "github.event.workflow_run.event == 'push' && "
    "github.event.workflow_run.head_repository.full_name == github.repository) || "
    "github.event_name == 'workflow_dispatch'"
)
# A job with `needs:` runs only after its FIRST need succeeded: no `if:` (GitHub's
# implicit success() of every need), or a conjunction of plain comparisons, at most
# one always(), that includes `needs.<first>.result == 'success'`. No `||`, no `!`
# other than `!=`, no other function or parenthesis.
NEGATION = re.compile(r"!(?!=)")
# Any read of the secrets context except the run's own token, inside an expression.
EXPRESSION = re.compile(r"\$\{\{(.*?)\}\}", re.DOTALL)
SECRET_READ = re.compile(r"\bsecrets\b(?!\.GITHUB_TOKEN\b)")
CHECKOUT_REF = "github.event.workflow_run.head_sha"
HOST_KEY_CHECKING = re.compile(r"StrictHostKeyChecking[\s=]+[\"']?([A-Za-z-]+)", re.IGNORECASE)
NULL_KNOWN_HOSTS = re.compile(r"UserKnownHostsFile[\s=]+[\"']?/dev/null", re.IGNORECASE)
SSH_COMMAND = re.compile(r"(^|[\s;|&(])(ssh|scp)\s")
CONTROL = """
on: {pull_request_target: {}}
permissions: write-all
jobs:
  x:
    runs-on: [self-hosted]
    steps:
      - uses: actions/checkout@v7
      - run: echo "${{ github.event.pull_request.title }}"
"""
# Each line of a broken deploy workflow, one rule each; main() expects all of them.
DEPLOY_CONTROL = """
on:
  pull_request: {}
  workflow_run: {workflows: [ci], types: [completed]}
permissions: {contents: read}
concurrency: {group: deploy, cancel-in-progress: true}
jobs:
  build:
    runs-on: ubuntu-24.04
    steps:
      - uses: actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1
      - run: ssh -o StrictHostKeyChecking=accept-new host deploy
      - run: ssh-keyscan host >> known_hosts
      - run: scp -o UserKnownHostsFile=/dev/null bundle host:/tmp
"""
DEPLOY_CONTROL_PROBLEMS = 10


def walk(node, visit) -> None:
    if isinstance(node, dict):
        for key, value in node.items():
            visit(key, value)
            walk(value, visit)
    elif isinstance(node, list):
        for item in node:
            walk(item, visit)


def trigger_names(workflow: dict) -> set[str]:
    triggers = workflow.get(True, workflow.get("on", {}))  # YAML 1.1 reads `on` as True
    if isinstance(triggers, str):
        return {triggers}
    if isinstance(triggers, (list, dict)):
        return {str(name) for name in triggers}
    return set()


def run_scripts(workflow: dict) -> list[str]:
    scripts: list[str] = []
    walk(workflow.get("jobs", {}), lambda key, value: scripts.append(value)
         if key == "run" and isinstance(value, str) else None)
    return scripts


def jobs_of(workflow: dict) -> dict:
    jobs = workflow.get("jobs", {})
    return jobs if isinstance(jobs, dict) else {}


def is_deploy_workflow(path: Path, workflow: dict) -> bool:
    return path.name in DEPLOY_FILE_NAMES or any(
        isinstance(job, dict) and "environment" in job for job in jobs_of(workflow).values())


def ssh_problems(scripts: list[str]) -> list[str]:
    problems: list[str] = []
    for script in scripts:
        for value in HOST_KEY_CHECKING.findall(script):
            if value.lower() != "yes":
                problems.append(f"StrictHostKeyChecking {value} skips the host key check; only yes is allowed")
        if NULL_KNOWN_HOSTS.search(script):
            problems.append("UserKnownHostsFile /dev/null discards the pinned host key")
        if "ssh-keyscan" in script:
            problems.append("ssh-keyscan learns the host key on first use; pin it from a variable")
    return problems


def environment_name(job: dict) -> object:
    environment = job.get("environment")
    return environment.get("name") if isinstance(environment, dict) else environment


def normalized(text: object) -> str:
    return " ".join(str(text).split())


def job_condition(job: dict) -> str:
    condition = normalized(job.get("if", "")).strip()
    if condition.startswith("${{") and condition.endswith("}}"):
        condition = condition[3:-2].strip()
    return condition


def needs_of(job: dict) -> list[str]:
    needs = job.get("needs") or []
    return [needs] if isinstance(needs, str) else [str(need) for need in needs]


def dependent_condition_problems(name: str, job: dict, gated: set[str]) -> list[str]:
    first = needs_of(job)[0]
    problems: list[str] = []
    if first not in gated:
        problems.append(f"deploy job {name} must need a gated job first, not {first}")
    condition = job_condition(job)
    if not condition:
        return problems
    required = f"needs.{first}.result == 'success'"
    rest = condition.replace("always()", "", 1)
    conjuncts = [part.strip() for part in condition.split("&&")]
    if "||" in condition or NEGATION.search(condition) or "(" in rest or ")" in rest or required not in conjuncts:
        problems.append(f"deploy job {name} must run only after {first} succeeded: its if must be a "
                        f"conjunction with {required} and no ||, ! or other function, got: {condition}")
    return problems


def gate_problems(jobs: dict) -> list[str]:
    """Every job is gated: a job without needs carries WORKFLOW_RUN_CONDITION
    exactly, a job with needs follows a gated job (dependent_condition_problems)."""
    problems: list[str] = []
    gated: set[str] = set()
    pending = dict(jobs)
    while pending:
        ready = [name for name, job in pending.items() if not set(needs_of(job)) & set(pending)]
        if not ready:
            problems += [f"deploy job {name} is in a needs cycle" for name in sorted(pending)]
            break
        for name in ready:
            job = pending.pop(name)
            if needs_of(job):
                found = dependent_condition_problems(name, job, gated)
            elif job_condition(job) != WORKFLOW_RUN_CONDITION:
                found = [f"deploy job {name} lacks the exact workflow_run condition: {WORKFLOW_RUN_CONDITION}"]
            else:
                found = []
            problems += found
            if not found:
                gated.add(name)
    return problems


def deploy_job_problems(name: str, job: dict) -> list[str]:
    problems: list[str] = []
    if environment_name(job) != DEPLOY_ENVIRONMENT:
        problems.append(f"deploy job {name} must run in environment: {DEPLOY_ENVIRONMENT}")
    for step in job.get("steps") or []:
        uses = step.get("uses", "") if isinstance(step, dict) else ""
        if not uses.startswith("actions/checkout@"):
            continue
        with_ = step.get("with") or {}
        if CHECKOUT_REF not in str(with_.get("ref", "")):
            problems.append(f"deploy job {name} must check out ref {CHECKOUT_REF}, the commit ci tested")
        if with_.get("persist-credentials") is not False:
            problems.append(f"deploy job {name} must check out with persist-credentials: false")
    return problems


def strings_of(node) -> list[str]:
    found: list[str] = []
    walk(node, lambda key, value: found.append(value) if isinstance(value, str) else None)
    return found


def secret_without_environment_problems(jobs: dict) -> list[str]:
    """Any workflow: a job outside an Environment reads no secret but GITHUB_TOKEN,
    so a deploy secret can only ever reach a job the Environment gates."""
    problems: list[str] = []
    for name, job in jobs.items():
        if not isinstance(job, dict) or "environment" in job:
            continue
        expressions = [inner for text in strings_of(job) for inner in EXPRESSION.findall(text)]
        # A reusable-workflow call hands secrets over with a job-level key, not an
        # expression: `secrets: inherit` passes every one of them.
        passed = job.get("secrets")
        passes_other_secret = "secrets" in job and not (isinstance(passed, dict) and set(passed) <= {"GITHUB_TOKEN"})
        if passes_other_secret or any(SECRET_READ.search(inner) for inner in expressions):
            problems.append(f"job {name} reads a secret other than GITHUB_TOKEN without an environment")
    return problems


def expression_condition_problems(jobs: dict) -> list[str]:
    """A `${{ }}` inside an `if` that is not the whole expression turns the
    condition into a non-empty string, which GitHub reads as true."""
    problems: list[str] = []

    def visit(key, value) -> None:
        if key != "if" or not isinstance(value, str):
            return
        condition = normalized(value).strip()
        if "${{" not in condition and "}}" not in condition:
            return
        inner = condition[3:-2] if condition.startswith("${{") and condition.endswith("}}") else None
        if inner is None or "${{" in inner or "}}" in inner:
            problems.append(f"if: {condition} embeds ${{{{ }}}}; wrap the whole condition or none of it")

    walk(jobs, visit)
    return problems


def ignored_failure_problems(jobs: dict) -> list[str]:
    """continue-on-error would turn a refused or rolled-back deploy (exit 2-5)
    into success and let smoke and a rollback follow; a matrix runs deploy legs
    in parallel."""
    problems: list[str] = []
    walk(jobs, lambda key, value: problems.append(f"continue-on-error is not allowed in a deploy workflow ({value!r})")
         if key == "continue-on-error" else None)
    for name, job in jobs.items():
        if "strategy" in job:
            problems.append(f"deploy job {name} must not have a strategy or matrix")
    return problems


def deploy_problems(workflow: dict, scripts: list[str]) -> list[str]:
    problems: list[str] = []
    triggers = trigger_names(workflow)
    for trigger in sorted(triggers - DEPLOY_TRIGGERS):
        problems.append(f"deploy workflow trigger {trigger} is not allowed (only workflow_run, workflow_dispatch)")
    concurrency = workflow.get("concurrency")
    if not isinstance(concurrency, dict) or not concurrency.get("group") or concurrency.get("cancel-in-progress") is not False:
        problems.append("deploy workflow needs a top-level concurrency group with cancel-in-progress: false")
    jobs = {name: job for name, job in jobs_of(workflow).items() if isinstance(job, dict)}
    for name, job in jobs.items():
        problems += deploy_job_problems(name, job)
    if "workflow_run" in triggers:
        problems += gate_problems(jobs)
    problems += expression_condition_problems(jobs)
    problems += ignored_failure_problems(jobs)
    uses_ssh = any(SSH_COMMAND.search(script) for script in scripts)
    checks_host_key = any(value.lower() == "yes" for script in scripts for value in HOST_KEY_CHECKING.findall(script))
    if uses_ssh and not checks_host_key:
        problems.append("deploy workflow uses ssh without StrictHostKeyChecking yes")
    return problems


def lint(path: Path, text: str | None = None) -> list[str]:
    workflow = yaml.safe_load(path.read_text() if text is None else text)
    problems: list[str] = []
    if "pull_request_target" in trigger_names(workflow):
        problems.append("pull_request_target is not allowed")
    if workflow.get("permissions") != {"contents": "read"}:
        problems.append(f"top-level permissions must be exactly contents: read, got {workflow.get('permissions')!r}")

    def visit(key, value) -> None:
        if key == "uses" and isinstance(value, str) and not value.startswith("./") and not PINNED.match(value):
            problems.append(f"uses: {value} is not pinned to a full commit SHA")
        if key == "permissions" and value != {"contents": "read"} and value is not workflow.get("permissions"):
            problems.append(f"job permissions widen the default: {value!r}")
        if key == "runs-on" and "self-hosted" in str(value):
            problems.append("self-hosted runners are not allowed")
        if key == "run" and isinstance(value, str) and "${{" in value:
            problems.append(f"expression inside run: ({value.strip()[:60]}…); pass it through env:")

    walk(workflow.get("jobs", {}), visit)
    scripts = run_scripts(workflow)
    problems += ssh_problems(scripts)
    problems += secret_without_environment_problems(jobs_of(workflow))
    if is_deploy_workflow(path, workflow):
        problems += deploy_problems(workflow, scripts)
    return [f"{path}: {problem}" for problem in problems]


def main() -> int:
    if len(lint(Path("control.yml"), CONTROL)) < 5:
        print("workflow lint: the control workflow was not fully rejected, the rules are broken", file=sys.stderr)
        return 1
    if len(lint(Path("release.yml"), DEPLOY_CONTROL)) < DEPLOY_CONTROL_PROBLEMS:
        print("workflow lint: the deploy control workflow was not fully rejected, the rules are broken", file=sys.stderr)
        return 1
    directory = Path(sys.argv[1] if len(sys.argv) > 1 else ".github/workflows")
    files = sorted([*directory.glob("*.yml"), *directory.glob("*.yaml")])
    if not files:
        print(f"workflow lint: no workflows in {directory}", file=sys.stderr)
        return 1
    problems = [problem for path in files for problem in lint(path)]
    for problem in problems:
        print(f"workflow lint: {problem}", file=sys.stderr)
    if not problems:
        print(f"workflow lint: {len(files)} workflow(s) pinned and read-only")
    return 1 if problems else 0


if __name__ == "__main__":
    sys.exit(main())

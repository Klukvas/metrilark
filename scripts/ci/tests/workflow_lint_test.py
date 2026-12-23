"""scripts/ci/workflow_lint.py: the deploy-workflow and SSH rules of stage 6
(docs/plans/stage-6/single-host.md §7) each reject their own violation, and a
compliant deploy workflow passes. Needs PyYAML (the CI venv)."""
from __future__ import annotations

import importlib.util
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parents[3]
SPEC = importlib.util.spec_from_file_location("workflow_lint", ROOT / "scripts/ci/workflow_lint.py")
workflow_lint = importlib.util.module_from_spec(SPEC)
sys.modules["workflow_lint"] = workflow_lint
SPEC.loader.exec_module(workflow_lint)

CHECKOUT = "actions/checkout@3d3c42e5aac5ba805825da76410c181273ba90b1"
CONDITION = (
    "(github.event_name == 'workflow_run' && github.event.workflow_run.conclusion == 'success' && "
    "github.event.workflow_run.event == 'push' && "
    "github.event.workflow_run.head_repository.full_name == github.repository) || "
    "github.event_name == 'workflow_dispatch'"
)
GOOD = f"""
on:
  workflow_run: {{workflows: [ci], types: [completed], branches: [main]}}
  workflow_dispatch: {{}}
permissions:
  contents: read
concurrency:
  group: deploy-production
  cancel-in-progress: false
jobs:
  release:
    if: "{CONDITION}"
    runs-on: ubuntu-24.04
    environment: production
    steps:
      - uses: {CHECKOUT}
        with:
          ref: ${{{{ github.event.workflow_run.head_sha || github.sha }}}}
          persist-credentials: false
      - run: ssh -F "$SSH_CONFIG" target "deploy $SHA"
      - run: echo "  StrictHostKeyChecking yes" >> "$SSH_CONFIG"
  smoke:
    needs: release
    runs-on: ubuntu-24.04
    environment: production
    steps:
      - run: curl -sS "https://$DOMAIN_APP/login"
"""


def lint(text: str, name: str = "release.yml") -> list[str]:
    return workflow_lint.lint(Path(name), text)


def changed(old: str, new: str) -> str:
    assert old in GOOD, old
    return GOOD.replace(old, new, 1)


class DeployWorkflowRules(unittest.TestCase):
    def assert_rejected(self, text: str, fragment: str, name: str = "release.yml") -> None:
        problems = lint(text, name)
        self.assertTrue(any(fragment in problem for problem in problems), problems)

    def test_compliant_deploy_workflow_passes(self) -> None:
        self.assertEqual(lint(GOOD), [])

    def test_pull_request_trigger_rejected(self) -> None:
        self.assert_rejected(changed("  workflow_dispatch: {}", "  workflow_dispatch: {}\n  pull_request: {}"),
                             "trigger pull_request is not allowed")

    def test_pull_request_target_rejected(self) -> None:
        text = changed("  workflow_dispatch: {}", "  workflow_dispatch: {}\n  pull_request_target: {}")
        self.assert_rejected(text, "pull_request_target is not allowed")
        self.assert_rejected(text, "trigger pull_request_target is not allowed")

    def test_push_trigger_rejected(self) -> None:
        self.assert_rejected(changed("  workflow_dispatch: {}", "  workflow_dispatch: {}\n  push: {}"),
                             "trigger push is not allowed")

    def test_unpinned_action_rejected(self) -> None:
        self.assert_rejected(changed(CHECKOUT, "actions/checkout@v7"), "is not pinned to a full commit SHA")

    def test_expression_in_run_rejected(self) -> None:
        self.assert_rejected(changed('"deploy $SHA"', '"deploy ${{ github.sha }}"'), "expression inside run")

    def test_host_size_inline_in_run_rejected(self) -> None:
        self.assert_rejected(changed('"deploy $SHA"', '"deploy $SHA --size ${{ vars.HOST_SIZE }}"'),
                             "expression inside run")

    def test_widened_top_level_permissions_rejected(self) -> None:
        self.assert_rejected(changed("  contents: read\nconcurrency", "  contents: write\nconcurrency"),
                             "top-level permissions")

    def test_widened_job_permissions_rejected(self) -> None:
        self.assert_rejected(changed("    environment: production\n    steps:\n      - uses",
                                     "    environment: production\n    permissions: {actions: read}\n"
                                     "    steps:\n      - uses"),
                             "job permissions widen the default")

    def test_missing_environment_rejected(self) -> None:
        self.assert_rejected(changed("    needs: release\n    runs-on: ubuntu-24.04\n    environment: production\n",
                                     "    needs: release\n    runs-on: ubuntu-24.04\n"),
                             "deploy job smoke must run in environment: production")

    def test_other_environment_rejected(self) -> None:
        self.assert_rejected(changed("    needs: release\n    runs-on: ubuntu-24.04\n    environment: production\n",
                                     "    needs: release\n    runs-on: ubuntu-24.04\n    environment: staging\n"),
                             "deploy job smoke must run in environment: production")

    def test_missing_head_repository_condition_rejected(self) -> None:
        text = changed(" && github.event.workflow_run.head_repository.full_name == github.repository", "")
        self.assert_rejected(text, "lacks the exact workflow_run condition")

    def test_missing_push_event_condition_rejected(self) -> None:
        self.assert_rejected(changed("github.event.workflow_run.event == 'push' && ", ""),
                             "lacks the exact workflow_run condition")

    def test_condition_widened_by_or_true_rejected(self) -> None:
        # Proven bypass of round 1: every part still present, the condition always true.
        self.assert_rejected(changed("github.repository) ||", "github.repository) || true ||"),
                             "lacks the exact workflow_run condition")

    def test_condition_and_turned_into_or_rejected(self) -> None:
        # Proven bypass of round 1: a fork's pull_request ci run would deploy.
        self.assert_rejected(changed("github.event.workflow_run.event == 'push' &&",
                                     "github.event.workflow_run.event == 'push' ||"),
                             "lacks the exact workflow_run condition")

    def test_condition_inside_an_expression_wrapper_passes(self) -> None:
        self.assertEqual(lint(changed(f'if: "{CONDITION}"', f'if: "${{{{ {CONDITION} }}}}"')), [])

    def test_needs_job_with_always_rejected(self) -> None:
        self.assert_rejected(changed("    needs: release\n", "    needs: release\n    if: always()\n"),
                             "deploy job smoke must run only after release succeeded")

    def test_needs_job_with_or_rejected(self) -> None:
        self.assert_rejected(changed("    needs: release\n", "    needs: release\n"
                                     "    if: needs.release.result == 'success' || always()\n"),
                             "deploy job smoke must run only after release succeeded")

    def test_needs_job_with_negation_rejected(self) -> None:
        self.assert_rejected(changed("    needs: release\n", "    needs: release\n"
                                     "    if: always() && !(needs.release.result == 'success')\n"),
                             "deploy job smoke must run only after release succeeded")

    def test_needs_job_with_other_function_rejected(self) -> None:
        self.assert_rejected(changed("    needs: release\n", "    needs: release\n"
                                     "    if: needs.release.result == 'success' && failure()\n"),
                             "deploy job smoke must run only after release succeeded")

    def test_needs_job_accepted_forms_pass(self) -> None:
        for condition in ("needs.release.result == 'success' && needs.release.outputs.mode != 'skip'",
                          "always() && needs.release.result == 'success' && needs.release.outputs.mode == 'deploy'"):
            with self.subTest(condition=condition):
                self.assertEqual(lint(changed("    needs: release\n", f'    needs: release\n    if: "{condition}"\n')), [])

    def test_expression_embedded_in_a_needs_condition_rejected(self) -> None:
        # Round 2 bypass: a partial ${{ }} makes the whole if a non-empty string, always true.
        self.assert_rejected(changed("    needs: release\n", "    needs: release\n    if: \"needs.release.result == "
                                     "'success' && '${{ github.sha }}' != ''\"\n"), "embeds ${{ }}")

    def test_expression_embedded_in_the_first_condition_rejected(self) -> None:
        self.assert_rejected(changed(f'if: "{CONDITION}"', f'if: "{CONDITION} && \'${{{{ github.sha }}}}\' != \'\'"'),
                             "embeds ${{ }}")

    def test_expression_nested_in_a_wrapper_rejected(self) -> None:
        self.assert_rejected(changed(f'if: "{CONDITION}"', f'if: "${{{{ {CONDITION} && \'${{{{ github.sha }}}}\' }}}}"'),
                             "embeds ${{ }}")

    def test_expression_embedded_in_a_step_condition_rejected(self) -> None:
        self.assert_rejected(changed("      - run: curl", "      - if: \"success() && '${{ github.sha }}'\"\n"
                                     "        run: curl"), "embeds ${{ }}")

    def test_continue_on_error_on_a_job_rejected(self) -> None:
        self.assert_rejected(changed("    environment: production\n    steps:\n      - uses",
                                     "    environment: production\n    continue-on-error: true\n"
                                     "    steps:\n      - uses"), "continue-on-error is not allowed")

    def test_continue_on_error_on_a_step_rejected(self) -> None:
        self.assert_rejected(changed('      - run: ssh -F', '      - continue-on-error: true\n        run: ssh -F'),
                             "continue-on-error is not allowed")

    def test_strategy_rejected(self) -> None:
        self.assert_rejected(changed("    environment: production\n    steps:\n      - uses",
                                     "    environment: production\n    strategy: {matrix: {leg: [a, b]}}\n"
                                     "    steps:\n      - uses"), "must not have a strategy")

    def test_secret_in_a_job_without_environment_rejected_in_any_workflow(self) -> None:
        other = """
on: {push: {branches: [main]}}
permissions: {contents: read}
jobs:
  notify:
    runs-on: ubuntu-24.04
    steps:
      - run: ./notify.sh
        env:
          TOKEN: ${{ secrets.DEPLOY_SSH_KEY }}
"""
        self.assert_rejected(other, "reads a secret other than GITHUB_TOKEN without an environment", name="notify.yml")
        self.assert_rejected(other.replace("secrets.DEPLOY_SSH_KEY", "toJSON(secrets)"),
                             "reads a secret other than GITHUB_TOKEN without an environment", name="notify.yml")
        self.assertEqual(lint(other.replace("secrets.DEPLOY_SSH_KEY", "secrets.GITHUB_TOKEN"), name="notify.yml"), [])

    def test_secrets_handed_to_a_reusable_workflow_without_environment(self) -> None:
        call = """
on: {push: {branches: [main]}}
permissions: {contents: read}
jobs:
  notify:
    uses: example/workflows/.github/workflows/notify.yml@0123456789abcdef0123456789abcdef01234567
    secrets: SECRETS
"""
        message = "reads a secret other than GITHUB_TOKEN without an environment"
        self.assert_rejected(call.replace("SECRETS", "inherit"), message, name="notify.yml")
        self.assert_rejected(call.replace("SECRETS", "{key: '${{ secrets.DEPLOY_SSH_KEY }}'}"), message,
                             name="notify.yml")
        self.assert_rejected(call.replace("SECRETS", "{GITHUB_TOKEN: x, other: y}"), message, name="notify.yml")
        self.assertEqual(lint(call.replace("SECRETS", "{GITHUB_TOKEN: '${{ secrets.GITHUB_TOKEN }}'}"),
                              name="notify.yml"), [])

    def test_needs_job_after_ungated_job_rejected(self) -> None:
        text = changed("  smoke:\n    needs: release\n", "  helper:\n    runs-on: ubuntu-24.04\n"
                       "    environment: production\n    steps: [{run: 'true'}]\n  smoke:\n    needs: helper\n")
        self.assert_rejected(text, "deploy job smoke must need a gated job first, not helper")

    def test_checkout_of_default_ref_rejected(self) -> None:
        self.assert_rejected(changed("          ref: ${{ github.event.workflow_run.head_sha || github.sha }}\n", ""),
                             "must check out ref github.event.workflow_run.head_sha")

    def test_persisted_checkout_credentials_rejected(self) -> None:
        self.assert_rejected(changed("persist-credentials: false", "persist-credentials: true"),
                             "persist-credentials: false")

    def test_cancelling_concurrency_rejected(self) -> None:
        self.assert_rejected(changed("cancel-in-progress: false", "cancel-in-progress: true"), "concurrency")

    def test_missing_concurrency_rejected(self) -> None:
        self.assert_rejected(changed("concurrency:\n  group: deploy-production\n  cancel-in-progress: false\n", ""),
                             "concurrency")

    def test_ssh_without_host_key_checking_rejected(self) -> None:
        self.assert_rejected(changed('      - run: echo "  StrictHostKeyChecking yes" >> "$SSH_CONFIG"\n', ""),
                             "uses ssh without StrictHostKeyChecking yes")

    def test_accept_new_rejected(self) -> None:
        self.assert_rejected(changed("StrictHostKeyChecking yes", "StrictHostKeyChecking accept-new"),
                             "StrictHostKeyChecking accept-new")

    def test_disabled_host_key_checking_rejected(self) -> None:
        self.assert_rejected(changed('"deploy $SHA"', '-o StrictHostKeyChecking=no "deploy $SHA"'),
                             "StrictHostKeyChecking no")

    def test_ssh_keyscan_rejected(self) -> None:
        self.assert_rejected(changed('"deploy $SHA"', '"deploy $SHA"; ssh-keyscan host'), "ssh-keyscan")

    def test_null_known_hosts_rejected(self) -> None:
        self.assert_rejected(changed('"deploy $SHA"', '-o UserKnownHostsFile=/dev/null "deploy $SHA"'),
                             "UserKnownHostsFile /dev/null")

    def test_environment_makes_any_file_a_deploy_workflow(self) -> None:
        text = changed("  workflow_dispatch: {}", "  workflow_dispatch: {}\n  pull_request: {}")
        self.assert_rejected(text, "trigger pull_request is not allowed", name="ship.yml")

    def test_ci_workflow_is_not_a_deploy_workflow(self) -> None:
        self.assertEqual(workflow_lint.lint(ROOT / ".github/workflows/ci.yml"), [])

    def test_repository_release_workflow_passes(self) -> None:
        self.assertEqual(workflow_lint.lint(ROOT / ".github/workflows/release.yml"), [])

    def test_control_workflows_fully_rejected(self) -> None:
        self.assertGreaterEqual(len(lint(workflow_lint.CONTROL, "control.yml")), 5)
        self.assertGreaterEqual(len(lint(workflow_lint.DEPLOY_CONTROL)), workflow_lint.DEPLOY_CONTROL_PROBLEMS)


if __name__ == "__main__":
    unittest.main()

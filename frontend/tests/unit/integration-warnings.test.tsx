// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { IntegrationWarnings } from "@/components/integration/integration-warnings";
import type { ProjectRef } from "@/lib/query/keys";

import { diagnostics } from "../../fixtures/dto/diagnostics";
import { environmentsRotated } from "../../fixtures/dto/environments-rotated";
import { expectNoAxeViolations } from "./support/axe";

afterEach(cleanup);

const PROJECT: ProjectRef = { organizationId: "org_01j3tw4000e00800000000005h", projectId: "prj_01j3tw4000e008000000000051" };
const SETTINGS_HREF = `/o/${PROJECT.organizationId}/p/${PROJECT.projectId}/settings`;
const withVersions = diagnostics.cases.find((item) => item.id === "diag-accepted-with-sdk-versions")?.response;
if (!withVersions) throw new Error("Missing diagnostics fixture");
const [filtered, unfiltered] = environmentsRotated.items;
if (!filtered?.hostname_filter_enabled || unfiltered?.hostname_filter_enabled !== false) throw new Error("Unexpected environments fixture");
const [outdatedBrowser, currentNode] = withVersions.sdk_versions;
if (!outdatedBrowser?.outdated || currentNode?.outdated !== false) throw new Error("Unexpected sdk_versions fixture");

describe("no domains", () => {
  it("says the hostname filter does nothing without domains and links to the settings", () => {
    render(<IntegrationWarnings project={PROJECT} environment={filtered} domains={[]} sdkVersions={[]} timezone="Etc/UTC" />);
    expect(screen.getByText("Нет доменов — фильтр hostname не действует.")).toBeTruthy();
    expect(screen.getByRole("link", { name: "Добавить домен в настройках проекта" }).getAttribute("href")).toBe(SETTINGS_HREF);
  });

  it.each([
    ["the filter is off", unfiltered, []],
    ["the project has a domain", filtered, ["example.com"]],
    ["the domains are not loaded yet", filtered, undefined],
    ["the environment is not loaded yet", undefined, []],
  ] as const)("is not shown when %s", (_name, environment, domains) => {
    const { container } = render(<IntegrationWarnings project={PROJECT} environment={environment} domains={domains} sdkVersions={[]} timezone="Etc/UTC" />);
    expect(container.innerHTML).toBe("");
  });
});

describe("SDK versions", () => {
  it("warns about an outdated version with its end of support and leaves a current one alone", () => {
    render(<IntegrationWarnings project={PROJECT} environment={unfiltered} domains={[]} sdkVersions={withVersions.sdk_versions} timezone="Etc/UTC" />);
    expect(screen.getByText("Версия browser 1.4.2 устаревает: поддержка до 1 февр. 2027.")).toBeTruthy();
    expect(screen.getByText(/Браузерные версии не проверяются/)).toBeTruthy();
    expect(screen.queryByText(/node 2\.0\.0/)).toBeNull();
    expect(screen.getAllByRole("listitem")).toHaveLength(1);
  });

  it("shows the end of support in the project timezone", () => {
    render(<IntegrationWarnings project={PROJECT} environment={unfiltered} domains={[]} sdkVersions={withVersions.sdk_versions} timezone="America/Los_Angeles" />);
    expect(screen.getByText("Версия browser 1.4.2 устаревает: поддержка до 31 янв. 2027.")).toBeTruthy();
  });

  it("says nothing of a date when the release has none, and nothing of unchecked versions for a server SDK", () => {
    const serverVersion = { ...currentNode, outdated: true, support_ends_at: null };
    render(<IntegrationWarnings project={PROJECT} environment={unfiltered} domains={[]} sdkVersions={[serverVersion]} timezone="Etc/UTC" />);
    expect(screen.getByText("Версия node 2.0.0 устаревает.")).toBeTruthy();
    expect(screen.queryByText(/не проверяются/)).toBeNull();
  });

  it("is empty when nothing is outdated", () => {
    const { container } = render(<IntegrationWarnings project={PROJECT} environment={unfiltered} domains={[]} sdkVersions={[currentNode]} timezone="Etc/UTC" />);
    expect(container.innerHTML).toBe("");
  });
});

it("lists both warnings together without axe violations", async () => {
  const { container } = render(<IntegrationWarnings project={PROJECT} environment={filtered} domains={[]} sdkVersions={withVersions.sdk_versions} timezone="Etc/UTC" />);
  expect(screen.getAllByRole("listitem")).toHaveLength(2);
  await expectNoAxeViolations(container);
});

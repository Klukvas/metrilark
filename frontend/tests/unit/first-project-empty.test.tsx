// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import {
  ASK_TO_CREATE_PROJECT_TEXT,
  CREATE_PROJECT_LABEL,
  FIRST_PROJECT_TEXT,
  FIRST_PROJECT_TITLE,
  FirstProjectEmpty,
  manageProjectsHref,
} from "@/components/portfolio/first-project-empty";
import { portfolioStaleMarkerText } from "@/lib/reports/freshness";

/**
 * B2 (UI audit, 5-04): the first screen of a new organization says what a
 * project is and leads to creating one; it does not claim stale data when
 * there is simply no data.
 */

const ORGANIZATION = "org_01j3tw4000e00800000000005h";
afterEach(cleanup);

describe("the first-project empty state", () => {
  it.each(["owner", "admin"] as const)("%s: what a project is and a primary «Создать проект» to the management page", (role) => {
    render(<FirstProjectEmpty organizationId={ORGANIZATION} role={role} />);
    expect(screen.getByRole("heading", { name: FIRST_PROJECT_TITLE })).toBeTruthy();
    expect(screen.getByText(FIRST_PROJECT_TEXT)).toBeTruthy();
    expect(screen.getByRole("link", { name: CREATE_PROJECT_LABEL }).getAttribute("href")).toBe(manageProjectsHref(ORGANIZATION));
    expect(screen.queryByText(ASK_TO_CREATE_PROJECT_TEXT)).toBeNull();
  });

  it("a member who may not create: no action, who to ask", () => {
    render(<FirstProjectEmpty organizationId={ORGANIZATION} role="viewer" />);
    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.getByText(ASK_TO_CREATE_PROJECT_TEXT)).toBeTruthy();
  });

  it("role still unknown: the explanation only, no promise either way", () => {
    render(<FirstProjectEmpty organizationId={ORGANIZATION} role={null} />);
    expect(screen.getByText(FIRST_PROJECT_TEXT)).toBeTruthy();
    expect(screen.queryByRole("link")).toBeNull();
    expect(screen.queryByText(ASK_TO_CREATE_PROJECT_TEXT)).toBeNull();
  });
});

describe("the portfolio watermark of an organization without projects", () => {
  it("is null, so no «Данные устарели» marker is printed", () => {
    const report = { generated_at: "2026-11-11T12:00:00Z", freshness: { processed_until: null } };
    expect(portfolioStaleMarkerText(report as never)).toBeNull();
  });
});

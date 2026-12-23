// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { useState } from "react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { InstallSteps } from "@/components/integration/install-steps";
import { EnvironmentManagement } from "@/components/management/environment-view";
import { StepUpProvider } from "@/lib/actions/step-up";
import { createApiClient } from "@/lib/api/client";
import { ingestOriginFrom, type IngestOrigin } from "@/lib/integration/ingest-origin";
import type { Stack } from "@/lib/integration/snippets";
import { CacheEpoch } from "@/lib/query/epoch";
import type { ProjectScope } from "@/lib/query/keys";
import { ServicesContext, type AppServices } from "@/lib/services";
import type { Environment } from "@/lib/url/report-state";

import { environmentsRotated } from "../../fixtures/dto/environments-rotated";
import { expectNoAxeViolations } from "./support/axe";

const ORGANIZATION = "org_01j3tw4000e00800000000005h";
const PROJECT = "prj_01j3tw4000e008000000000051";
const ENVIRONMENTS_PATH = `/api/v1/orgs/${ORGANIZATION}/projects/${PROJECT}/environments`;
const INGEST = ingestOriginFrom({ METRILARK_INGEST_ORIGIN: "https://ingest.example.com" });
/** Any backend key or diagnostic token of the contract (ADR-0003 п. 10). */
const SECRET = /mlk_[a-z]+_(sk|dt)_/i;

const [rotatedProduction, staging] = environmentsRotated.items;
if (!rotatedProduction || !staging) throw new Error("Missing environments fixture");
const previousId = rotatedProduction.previous_public_id?.public_id ?? "";
/** Production before the rotation: the id the rotation later moves to `previous_public_id`. */
const production = { ...rotatedProduction, public_id: previousId, previous_public_id: null };

beforeEach(() => {
  HTMLDialogElement.prototype.showModal = function () { this.setAttribute("open", ""); };
  HTMLDialogElement.prototype.close = function () { this.removeAttribute("open"); };
});
afterEach(() => { cleanup(); vi.unstubAllGlobals(); });

function Harness({ environment, canManage, initialStack, ingestOrigin }: { readonly environment: Environment; readonly canManage: boolean; readonly initialStack: Stack; readonly ingestOrigin: IngestOrigin | null }) {
  const [stack, setStack] = useState(initialStack);
  const scope: ProjectScope = { organizationId: ORGANIZATION, projectId: PROJECT, environment };
  return <InstallSteps scope={scope} stack={stack} onStackChange={setStack} ingestOrigin={ingestOrigin} canManage={canManage} />;
}

function setup({ environment = "production", canManage = true, stack = "js", settings = false, ingestOrigin = INGEST }: { environment?: Environment; canManage?: boolean; stack?: Stack; settings?: boolean; ingestOrigin?: IngestOrigin | null } = {}) {
  const sent: string[] = [];
  const fetcher = vi.fn((request: Request) => {
    const { pathname } = new URL(request.url);
    sent.push(`${request.method} ${pathname}`);
    if (request.method === "GET" && pathname === ENVIRONMENTS_PATH) return Promise.resolve(Response.json({ items: [production, staging] }));
    if (request.method === "POST" && pathname === `${ENVIRONMENTS_PATH}/production/rotate-public-id`) return Promise.resolve(Response.json(rotatedProduction));
    return Promise.resolve(Response.json({ code: "not_found", message: "Not found" }, { status: 404 }));
  });
  const queryClient = new QueryClient({ defaultOptions: { queries: { retry: false } } });
  const services: AppServices = { api: createApiClient(fetcher, "https://app.test/api"), queryClient, epoch: new CacheEpoch(), csrfTokenRef: { current: null }, loseAccess: vi.fn() };
  const view = render(<ServicesContext value={services}><QueryClientProvider client={queryClient}><StepUpProvider>
    {settings
      ? <EnvironmentManagement organizationId={ORGANIZATION} projectId={PROJECT} canManage={canManage} />
      : <Harness environment={environment} canManage={canManage} initialStack={stack} ingestOrigin={ingestOrigin} />}
  </StepUpProvider></QueryClientProvider></ServicesContext>);
  return { ...view, sent };
}

const snippetCode = () => screen.getByTestId("snippet-code").textContent ?? "";

describe("stack", () => {
  it("marks the chosen stack with the product's one selected colour, not the primary button's", () => {
    setup();
    const group = screen.getByRole("radiogroup", { name: "Стек сайта" });
    const chosen = within(group).getByRole("radio", { name: "Обычный JS" });
    expect(chosen.className).toMatch(/bg-selected/u);
    expect(chosen.className).not.toMatch(/bg-primary/u);
    expect(within(group).getByRole("radio", { name: "Next.js" }).className).not.toMatch(/bg-selected/u);
  });

  it("is a radio group the keyboard moves through, and the snippet follows it", async () => {
    setup();
    await waitFor(() => expect(snippetCode()).toContain(previousId));
    const group = screen.getByRole("radiogroup", { name: "Стек сайта" });
    const radio = (name: string) => within(group).getByRole("radio", { name });
    expect(radio("Обычный JS")).toHaveProperty("tabIndex", 0);
    expect(radio("Next.js")).toHaveProperty("tabIndex", -1);
    expect(snippetCode()).toContain("<script async");

    fireEvent.keyDown(radio("Обычный JS"), { key: "ArrowRight" });
    expect(radio("Next.js").getAttribute("aria-checked")).toBe("true");
    expect(radio("Обычный JS").getAttribute("aria-checked")).toBe("false");
    expect(document.activeElement).toBe(radio("Next.js"));
    expect(snippetCode()).toContain('import Script from "next/script";');

    fireEvent.keyDown(radio("Next.js"), { key: "ArrowDown" });
    expect(document.activeElement).toBe(radio("Сервер (Node)"));
    expect(snippetCode()).toContain("new Metrilark(");

    fireEvent.keyDown(radio("Сервер (Node)"), { key: "ArrowRight" });
    expect(document.activeElement).toBe(radio("Обычный JS"));
    fireEvent.keyDown(radio("Обычный JS"), { key: "ArrowLeft" });
    expect(radio("Сервер (Node)").getAttribute("aria-checked")).toBe("true");
    fireEvent.keyDown(radio("Сервер (Node)"), { key: "Home" });
    expect(radio("Обычный JS").getAttribute("aria-checked")).toBe("true");
    fireEvent.keyDown(radio("Обычный JS"), { key: "End" });
    expect(radio("Сервер (Node)").getAttribute("aria-checked")).toBe("true");
    fireEvent.click(radio("Next.js"));
    expect(radio("Next.js").getAttribute("aria-checked")).toBe("true");
  });

  it("opens on the stack it is given", async () => {
    setup({ stack: "server" });
    expect(screen.getByRole("radio", { name: "Сервер (Node)" }).getAttribute("aria-checked")).toBe("true");
    await waitFor(() => expect(snippetCode()).toContain("process.env.METRILARK_BACKEND_KEY"));
  });
});

describe("environment and public id", () => {
  it("names the environment of the screen and explains staging", async () => {
    setup({ environment: "staging" });
    expect(screen.getByText(/Staging/)).toBeTruthy();
    expect(screen.getByText(/staging — проверка установки/)).toBeTruthy();
    await waitFor(() => expect(snippetCode()).toContain(staging.public_id));
    expect(snippetCode()).not.toContain(production.public_id);
    expect(screen.getByTestId("environment-public-id").textContent).toBe(staging.public_id);
  });

  it("puts the public id of its own environment into the snippet", async () => {
    setup();
    await waitFor(() => expect(snippetCode()).toContain(`data-project="${production.public_id}"`));
    expect(snippetCode()).not.toContain(staging.public_id);
  });

  it("after a rotation shows the new id and until when the previous one still works", async () => {
    const { sent } = setup();
    await waitFor(() => expect(snippetCode()).toContain(previousId));
    expect(screen.queryByText(/Предыдущий:/)).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Сменить публичный идентификатор" }));
    const dialog = screen.getByRole("dialog");
    expect(within(dialog).getByText(/ещё 24 часа/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Подтвердить смену идентификатора" }));

    await waitFor(() => expect(snippetCode()).toContain(rotatedProduction.public_id));
    expect(screen.getByTestId("environment-public-id").textContent).toBe(rotatedProduction.public_id);
    expect(screen.getByText(new RegExp(`Предыдущий: ${previousId}; действует до .+\\.`))).toBeTruthy();
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(sent.filter((request) => request.startsWith("POST"))).toEqual([`POST ${ENVIRONMENTS_PATH}/production/rotate-public-id`]);
  });

  it("warns before a repeated rotation that the previous id stops at once", async () => {
    setup();
    await waitFor(() => expect(snippetCode()).toContain(previousId));
    fireEvent.click(screen.getByRole("button", { name: "Сменить публичный идентификатор" }));
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Подтвердить смену идентификатора" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    fireEvent.click(screen.getByRole("button", { name: "Сменить публичный идентификатор" }));
    expect(within(screen.getByRole("dialog")).getByText(new RegExp(`${previousId}.*сразу перестанет действовать`))).toBeTruthy();
  });

  it("offers no rotation to a viewer, but still the instruction", async () => {
    setup({ canManage: false });
    await waitFor(() => expect(snippetCode()).toContain(production.public_id));
    expect(screen.queryByRole("button", { name: "Сменить публичный идентификатор" })).toBeNull();
    expect(screen.getByText(/сменить его может owner или admin/)).toBeTruthy();
  });
});

describe("without the ingest origin (4-03 S7)", () => {
  it.each(["js", "server"] as const)("%s: says the code is unavailable, keeps the public id and its rotation", async (stack) => {
    setup({ ingestOrigin: null, stack });
    await waitFor(() => expect(screen.getByText(/Адрес приёма событий не настроен/)).toBeTruthy());
    expect(screen.queryByTestId("snippet-code")).toBeNull();
    if (stack === "js") expect(screen.getByTestId("environment-public-id").textContent).toBe(production.public_id);
  });
});

describe("snippet", () => {
  it("holds no backend key or token in the browser instruction and copies exactly the code shown", async () => {
    const writeText = vi.fn(() => Promise.resolve());
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText } });
    const { container } = setup();
    await waitFor(() => expect(snippetCode()).toContain(production.public_id));
    for (const stack of ["Обычный JS", "Next.js"]) {
      fireEvent.click(screen.getByRole("radio", { name: stack }));
      expect(container.innerHTML).not.toMatch(SECRET);
      writeText.mockClear();
      await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Скопировать" })); await Promise.resolve(); });
      expect(writeText).toHaveBeenCalledExactlyOnceWith(snippetCode());
      expect(screen.getByRole("status").textContent).toBe("Скопировано");
    }
  });

  it("asks to copy by hand when the clipboard refuses", async () => {
    vi.stubGlobal("navigator", { ...navigator, clipboard: { writeText: () => Promise.reject(new Error("denied")) } });
    setup();
    await waitFor(() => expect(snippetCode()).toContain(production.public_id));
    await act(async () => { fireEvent.click(screen.getByRole("button", { name: "Скопировать" })); await Promise.resolve(); });
    await waitFor(() => expect(screen.getByRole("alert").textContent).toMatch(/скопируйте вручную/));
  });

  it("shows the server snippet without a public id and with the backend key only as a variable name", async () => {
    setup({ stack: "server" });
    await waitFor(() => expect(snippetCode()).toContain("METRILARK_BACKEND_KEY"));
    expect(snippetCode()).not.toMatch(SECRET);
    expect(screen.getByText(/Не вставляйте ключ в браузер/)).toBeTruthy();
  });

  it("has no axe violations", async () => {
    const { container } = setup();
    await waitFor(() => expect(snippetCode()).toContain(production.public_id));
    await expectNoAxeViolations(container);
  });
});

describe("project settings", () => {
  it("rotates through the same component and shows the previous id in place", async () => {
    const { sent } = setup({ settings: true });
    await waitFor(() => expect(screen.getByText(production.public_id)).toBeTruthy());
    const rotate = screen.getAllByRole("button", { name: "Сменить публичный идентификатор" });
    expect(rotate).toHaveLength(2);
    fireEvent.click(rotate[0] as HTMLElement);
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Подтвердить смену идентификатора" }));
    await waitFor(() => expect(screen.getByText(rotatedProduction.public_id)).toBeTruthy());
    expect(screen.getByText(new RegExp(`Предыдущий: ${previousId}; действует до`))).toBeTruthy();
    expect(sent.filter((request) => request.startsWith("POST"))).toEqual([`POST ${ENVIRONMENTS_PATH}/production/rotate-public-id`]);
  });
});

// @vitest-environment jsdom
import {
  cleanup,
  fireEvent,
  render,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { afterEach, describe, expect, it } from "vitest";

import { ProjectConfig } from "@/components/management/project-config";
import type { components } from "@/lib/api/schema.gen";

import { mockEnvironments } from "../../fixtures/dto/auth-management";
import { projectListWith } from "../../fixtures/dto/lifecycle";
import {
  projectWithTimezoneChange,
  settingsWithDomains,
  settingsWithoutDomains,
} from "../../fixtures/dto/project-settings";
import { expectNoAxeViolations } from "./support/axe";
import {
  errorOf,
  ok,
  ORG,
  PROJECT,
  projectsWith,
  recordingServices,
  shellAnswer,
  type Answer,
  type RecordedRequest,
} from "./support/goals-harness";

/**
 * Stage-2 project settings (4-02 S8), not mounted yet: domains saved whole with
 * `If-Match` (412 rereads and keeps what was typed, 428 is a form error, field
 * errors at `/domains/<i>`), the timezone through `updateProject` with its
 * scheduled change, the warning that the hostname filter does nothing without
 * domains, and a read-only view for a viewer.
 */

type Schemas = components["schemas"];
type Settings = Schemas["ProjectSettings"];

afterEach(cleanup);

interface Setup {
  readonly role?: Schemas["Role"];
  readonly settings?: Settings;
  readonly environments?: Schemas["EnvironmentList"];
  readonly projects?: Schemas["ProjectList"];
  readonly answer?: (request: RecordedRequest) => Answer | undefined;
}

const versioned = (settings: Settings): Answer => ({
  status: 200,
  body: settings,
  headers: { ETag: `"${settings.config_version}"` },
});

function setup(options: Setup = {}) {
  const recording = recordingServices(
    (request) =>
      options.answer?.(request) ??
      (request.route === "projects" && options.projects !== undefined
        ? ok(options.projects)
        : undefined) ??
      shellAnswer(request, options.role) ??
      (request.route === "settings"
        ? versioned(options.settings ?? settingsWithDomains)
        : undefined) ??
      (request.route === "environments"
        ? ok(options.environments ?? mockEnvironments)
        : undefined) ??
      (request.method === "PATCH" && request.route === "project"
        ? ok(projectsWith(null).items.find((item) => item.id === PROJECT))
        : undefined) ?? {
        status: 404,
        body: { code: "not_found", message: "Нет такого пути." },
      },
  );
  const canManage = (options.role ?? "owner") !== "viewer";
  const view = render(
    <ProjectConfig
      organizationId={ORG}
      projectId={PROJECT}
      canManage={canManage}
    />,
    { wrapper: recording.wrapper },
  );
  return { ...recording, view };
}

const domains = () => screen.getByRole("region", { name: "Домены" });
/** The timezone part appears once the project list is in. */
const timezone = () => screen.findByRole("region", { name: "Часовой пояс" });
const domainInput = async (index: number) =>
  within(domains()).findByLabelText(`Домен ${index}`);
const setDomain = async (index: number, value: string) =>
  fireEvent.change(await domainInput(index), { target: { value } });
const saveDomains = () =>
  fireEvent.click(
    within(domains()).getByRole("button", { name: "Сохранить домены" }),
  );

describe("ProjectConfig: domains", () => {
  it("shows the saved domains and saves the whole list with If-Match", async () => {
    const { sent } = setup();
    expect(((await domainInput(1)) as HTMLInputElement).value).toBe(
      "example.com",
    );
    expect(((await domainInput(2)) as HTMLInputElement).value).toBe(
      "shop.example.org",
    );
    fireEvent.click(
      within(domains()).getByRole("button", { name: "Добавить домен" }),
    );
    await setDomain(3, "blog.example.net");
    saveDomains();
    await waitFor(() => expect(sent("PATCH", "settings")).toHaveLength(1));
    const [request] = sent("PATCH", "settings");
    expect(request?.headers.get("If-Match")).toBe('"7"');
    expect(request?.body).toEqual({
      domains: ["example.com", "shop.example.org", "blog.example.net"],
    });
    expect(
      await within(domains()).findByText("Домены сохранены."),
    ).toBeTruthy();
  });

  it("saving without a change sends nothing and says there is nothing to save", async () => {
    const { sent } = setup();
    await domainInput(2);
    saveDomains();
    expect(await within(domains()).findByRole("status")).toHaveProperty(
      "textContent",
      "Изменений нет.",
    );
    // An edit taken back is no change either, spaces around a domain included.
    await setDomain(1, "other.example");
    await setDomain(1, " example.com ");
    saveDomains();
    expect(await within(domains()).findByRole("status")).toHaveProperty(
      "textContent",
      "Изменений нет.",
    );
    expect(sent("PATCH", "settings")).toHaveLength(0);
    expect(within(domains()).queryByText("Домены сохранены.")).toBeNull();
  });

  it("«Добавить домен» moves the focus to the new field", async () => {
    setup();
    await domainInput(2);
    fireEvent.click(
      within(domains()).getByRole("button", { name: "Добавить домен" }),
    );
    expect(document.activeElement).toBe(await domainInput(3));
  });

  it("removing a domain sends the list without it; all of them can go", async () => {
    const { sent } = setup();
    await domainInput(1);
    fireEvent.click(
      within(domains()).getByRole("button", { name: "Удалить домен 1" }),
    );
    fireEvent.click(
      within(domains()).getByRole("button", { name: "Удалить домен 1" }),
    );
    expect(within(domains()).queryByLabelText("Домен 1")).toBeNull();
    saveDomains();
    await waitFor(() => expect(sent("PATCH", "settings")).toHaveLength(1));
    expect(sent("PATCH", "settings")[0]?.body).toEqual({ domains: [] });
  });

  it("twenty domains at most: «Добавить домен» stops there", async () => {
    setup({
      settings: {
        ...settingsWithDomains,
        domains: Array.from(
          { length: 19 },
          (_, index) => `site${index}.example.com`,
        ),
      },
    });
    await domainInput(19);
    const add = within(domains()).getByRole<HTMLButtonElement>("button", {
      name: "Добавить домен",
    });
    fireEvent.click(add);
    expect(add.disabled).toBe(true);
    expect(within(domains()).getByText("Не больше 20 доменов.")).toBeTruthy();
  });

  it.each([
    ["an empty domain", "", "Заполните поле или удалите строку."],
    [
      "a domain with a space",
      "my site.com",
      "Домен — без пробелов, например example.com.",
    ],
  ])(
    "%s is refused at its field before any request",
    async (_case, value, error) => {
      const { sent } = setup();
      await setDomain(2, value);
      saveDomains();
      expect(await within(domains()).findByText(error)).toBeTruthy();
      expect((await domainInput(2)).getAttribute("aria-invalid")).toBe("true");
      expect(sent("PATCH", "settings")).toHaveLength(0);
    },
  );

  it("a field error of the API lands at its domain", async () => {
    setup({
      answer: (request) =>
        request.method === "PATCH" && request.route === "settings"
          ? errorOf("err-settings-domain-public-suffix")
          : undefined,
    });
    await setDomain(1, "co.uk");
    saveDomains();
    expect(
      await within(domains()).findByText(
        "Это публичный суффикс, а не домен сайта. Укажите домен целиком, например example.co.uk.",
      ),
    ).toBeTruthy();
    expect((await domainInput(1)).getAttribute("aria-invalid")).toBe("true");
    expect((await domainInput(2)).getAttribute("aria-invalid")).toBeNull();
  });

  it("412: someone saved first — the fresh settings are read, what was typed stays, the retry carries the new ETag", async () => {
    const theirs: Settings = {
      ...settingsWithDomains,
      config_version: 8,
      domains: ["example.com", "landing.example.com"],
    };
    let conflicts = 0;
    let reads = 0;
    const { sent } = setup({
      answer: (request) => {
        if (request.route !== "settings") return undefined;
        if (request.method === "GET") {
          reads += 1;
          return versioned(reads === 1 ? settingsWithDomains : theirs);
        }
        conflicts += 1;
        return conflicts === 1
          ? errorOf("err-settings-version-conflict")
          : versioned({ ...theirs, config_version: 9 });
      },
    });
    await setDomain(2, "store.example.org");
    saveDomains();
    expect(
      await within(domains()).findByText(
        "Настройки уже изменил кто-то другой. Мы загрузили текущие — проверьте их и сохраните снова.",
      ),
    ).toBeTruthy();
    expect(
      await within(domains()).findByText(
        /Сейчас сохранено: example\.com, landing\.example\.com/,
      ),
    ).toBeTruthy();
    expect(((await domainInput(2)) as HTMLInputElement).value).toBe(
      "store.example.org",
    );
    saveDomains();
    await waitFor(() => expect(sent("PATCH", "settings")).toHaveLength(2));
    expect(sent("PATCH", "settings")[1]?.headers.get("If-Match")).toBe('"8"');
    expect(sent("PATCH", "settings")[1]?.body).toEqual({
      domains: ["example.com", "store.example.org"],
    });
  });

  it("428 is an error of the form, not of a field", async () => {
    setup({
      answer: (request) =>
        request.method === "PATCH" && request.route === "settings"
          ? errorOf("err-settings-precondition-required")
          : undefined,
    });
    await setDomain(1, "example.net");
    saveDomains();
    expect(
      await within(domains()).findByText(
        "Не удалось сохранить: неизвестна версия настроек. Обновите страницу и повторите.",
      ),
    ).toBeTruthy();
    expect((await domainInput(1)).getAttribute("aria-invalid")).toBeNull();
  });

  it("a double click sends one request", async () => {
    const { sent } = setup({
      answer: (request) => (request.method === "PATCH" ? "pending" : undefined),
    });
    await setDomain(1, "example.net");
    saveDomains();
    saveDomains();
    await waitFor(() => expect(sent("PATCH", "settings")).toHaveLength(1));
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(sent("PATCH", "settings")).toHaveLength(1);
  });
});

describe("ProjectConfig: the hostname filter without domains", () => {
  const filtered: Schemas["EnvironmentList"] = {
    items: mockEnvironments.items.map((item) =>
      item.name === "production"
        ? { ...item, hostname_filter_enabled: true }
        : item,
    ),
  };

  it("warns at an environment with the filter on when the project has no domains", async () => {
    setup({ settings: settingsWithoutDomains, environments: filtered });
    expect(
      await within(domains()).findByText(
        "Нет доменов — фильтр hostname не действует в среде production.",
      ),
    ).toBeTruthy();
  });

  it("says nothing when the filter is off everywhere or there are domains", async () => {
    setup({ settings: settingsWithoutDomains });
    expect(
      await within(domains()).findByText("Доменов пока нет."),
    ).toBeTruthy();
    expect(
      within(domains()).queryByText(/фильтр hostname не действует/),
    ).toBeNull();
    cleanup();
    setup({ environments: filtered });
    await domainInput(1);
    expect(
      within(domains()).queryByText(/фильтр hostname не действует/),
    ).toBeNull();
  });

  it("does not offer the filter switch: it stays in the environments block", async () => {
    setup({ settings: settingsWithoutDomains, environments: filtered });
    await within(domains()).findByText(/фильтр hostname не действует/);
    expect(
      screen.queryByRole("button", { name: /фильтр hostname/ }),
    ).toBeNull();
  });
});

describe("ProjectConfig: timezone", () => {
  it("is changed through updateProject without If-Match", async () => {
    const { sent } = setup();
    const input = await within(await timezone()).findByLabelText(
      "Новый часовой пояс",
    );
    fireEvent.change(input, { target: { value: "America/New_York" } });
    fireEvent.click(
      within(await timezone()).getByRole("button", {
        name: "Сменить часовой пояс",
      }),
    );
    await waitFor(() => expect(sent("PATCH", "project")).toHaveLength(1));
    const [request] = sent("PATCH", "project");
    expect(request?.body).toEqual({ timezone: "America/New_York" });
    expect(request?.headers.has("If-Match")).toBe(false);
  });

  it("a scheduled change says when it takes effect, at midnight of the current timezone", async () => {
    setup({ projects: projectListWith(projectWithTimezoneChange) });
    expect(
      await within(await timezone()).findByText(/Сейчас: Europe\/Kyiv/),
    ).toBeTruthy();
    expect(
      within(await timezone()).getByText(
        /America\/Los_Angeles вступит в силу в полночь 12 нояб. 2026 по Europe\/Kyiv/,
      ),
    ).toBeTruthy();
  });

  it("a zone this browser does not know shows the ISO instant, not a dash", async () => {
    const unknownZone = {
      ...projectWithTimezoneChange,
      timezone: "Mars/Olympus",
    };
    setup({ projects: projectListWith(unknownZone) });
    expect(
      await within(await timezone()).findByText(
        /вступит в силу в полночь 2026-11-11T22:00:00\.000Z по Mars\/Olympus/,
      ),
    ).toBeTruthy();
  });

  it("503 reports_restoring explains that only the timezone waits", async () => {
    setup({
      answer: (request) =>
        request.method === "PATCH" && request.route === "project"
          ? errorOf("err-update-project-timezone-restoring", {
              "Retry-After": "60",
            })
          : undefined,
    });
    fireEvent.change(
      await within(await timezone()).findByLabelText("Новый часовой пояс"),
      { target: { value: "America/New_York" } },
    );
    fireEvent.click(
      within(await timezone()).getByRole("button", {
        name: "Сменить часовой пояс",
      }),
    );
    expect(
      await within(await timezone()).findByText(
        "Отчёты восстанавливаются после сбоя — часовой пояс пока нельзя сменить. Повторите позже.",
      ),
    ).toBeTruthy();
    expect(
      within(await timezone()).getByText(
        /Название и основная цель меняются как обычно/,
      ),
    ).toBeTruthy();
  });

  it("choosing the current timezone during a scheduled change cancels it and says so", async () => {
    const { sent } = setup({
      projects: projectListWith(projectWithTimezoneChange),
      answer: (request) =>
        request.method === "PATCH" && request.route === "project"
          ? ok({ ...projectWithTimezoneChange, timezone_change: null })
          : undefined,
    });
    fireEvent.change(
      await within(await timezone()).findByLabelText("Новый часовой пояс"),
      { target: { value: "Europe/Kyiv" } },
    );
    fireEvent.click(
      within(await timezone()).getByRole("button", {
        name: "Сменить часовой пояс",
      }),
    );
    await waitFor(() => expect(sent("PATCH", "project")).toHaveLength(1));
    expect(sent("PATCH", "project")[0]?.body).toEqual({
      timezone: "Europe/Kyiv",
    });
    expect(await within(await timezone()).findByRole("status")).toHaveProperty(
      "textContent",
      "Смена часового пояса отменена: остаётся Europe/Kyiv.",
    );
    expect(
      within(await timezone()).queryByText(
        "Смена часового пояса запланирована.",
      ),
    ).toBeNull();
  });

  it("a change that is scheduled says so", async () => {
    setup({
      answer: (request) =>
        request.method === "PATCH" && request.route === "project"
          ? ok(projectWithTimezoneChange)
          : undefined,
    });
    fireEvent.change(
      await within(await timezone()).findByLabelText("Новый часовой пояс"),
      { target: { value: "America/Los_Angeles" } },
    );
    fireEvent.click(
      within(await timezone()).getByRole("button", {
        name: "Сменить часовой пояс",
      }),
    );
    expect(await within(await timezone()).findByRole("status")).toHaveProperty(
      "textContent",
      "Смена часового пояса запланирована.",
    );
  });

  it("the current timezone is not sent again", async () => {
    const { sent } = setup();
    fireEvent.change(
      await within(await timezone()).findByLabelText("Новый часовой пояс"),
      { target: { value: "Europe/Kyiv" } },
    );
    fireEvent.click(
      within(await timezone()).getByRole("button", {
        name: "Сменить часовой пояс",
      }),
    );
    expect(
      await within(await timezone()).findByText(
        "Это уже часовой пояс проекта.",
      ),
    ).toBeTruthy();
    expect(sent("PATCH", "project")).toHaveLength(0);
  });
});

describe("ProjectConfig: roles and accessibility", () => {
  it("a viewer reads domains and timezone without any control", async () => {
    setup({
      role: "viewer",
      projects: projectListWith(projectWithTimezoneChange),
    });
    expect(await within(domains()).findByText("example.com")).toBeTruthy();
    expect(within(domains()).queryByRole("textbox")).toBeNull();
    expect(within(domains()).queryByRole("button")).toBeNull();
    expect(
      await within(await timezone()).findByText(/Сейчас: Europe\/Kyiv/),
    ).toBeTruthy();
    expect(within(await timezone()).queryByRole("textbox")).toBeNull();
    expect(
      screen.getAllByText(
        "Домены и часовой пояс меняют владелец и администраторы.",
      ).length,
    ).toBeGreaterThan(0);
  });

  it("has no accessibility violations", async () => {
    const { view } = setup({
      projects: projectListWith(projectWithTimezoneChange),
    });
    await domainInput(2);
    await within(await timezone()).findByText(/вступит в силу/);
    await expectNoAxeViolations(view.container);
  });
});

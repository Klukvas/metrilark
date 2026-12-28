// @vitest-environment jsdom
import { cleanup, render, screen } from "@testing-library/react";
import { afterEach, describe, expect, it, vi } from "vitest";

import NotFound from "@/app/not-found";

const jar = vi.hoisted(() => ({ values: new Map<string, string>() }));
vi.mock("next/headers", () => ({
  cookies: () => Promise.resolve({ get: (name: string) => jar.values.has(name) ? { value: jar.values.get(name) } : undefined }),
}));

afterEach(() => {
  cleanup();
  jar.values.clear();
  vi.unstubAllEnvs();
});

const isPublic = async (): Promise<boolean> => {
  render(await NotFound());
  return screen.getByRole("heading", { name: "Страница не найдена" }).closest(".public-surface") !== null;
};

describe("the 404 page", () => {
  it("takes the public palette without a session", async () => {
    expect(await isPublic()).toBe(true);
  });

  it("keeps the cabinet's palette when the browser has a session", async () => {
    jar.values.set("__Host-mlk_session", "synthetic");
    expect(await isPublic()).toBe(false);
  });

  it.each([[undefined, false], ["active", false], ["none", true]])("in the mock build with a session cookie «%s» is public: %s", async (value, expected) => {
    vi.stubEnv("METRILARK_MOCK_API", "1");
    if (value !== undefined) jar.values.set("mlk_mock_session", value);
    expect(await isPublic()).toBe(expected);
  });
});

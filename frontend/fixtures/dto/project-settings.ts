import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/project-settings.json";

import { MOCK_ORG_ID, mockProjectsByOrg } from "./session";

/**
 * Stage-2 project settings (4-02 S1, G5). The shared case is a project without
 * domains — the hostname filter has nothing to compare with. The local variants
 * add a project with domains and a later `config_version`, and a project whose
 * timezone change waits for the next local midnight (`Project.timezone_change`).
 */

type Schemas = components["schemas"];

const current = input.cases.find((item) => item.id === "project-settings-current");
if (!current) throw new Error("The shared project-settings fixture is missing");

export const settingsWithoutDomains = current.response as Schemas["ProjectSettings"];

export const settingsWithDomains: Schemas["ProjectSettings"] = {
  ...settingsWithoutDomains,
  config_version: 7,
  domains: ["example.com", "shop.example.org"],
  updated_at: "2026-11-10T12:00:00Z",
  updated_by: { kind: "user", user_id: "usr_01j3tw4000e00800000000002b", user_deleted: false },
};

const [demoProject] = mockProjectsByOrg[MOCK_ORG_ID]?.items ?? [];
if (!demoProject) throw new Error("The shared project fixture is missing");

export const projectWithTimezoneChange: Schemas["Project"] = {
  ...demoProject,
  timezone: "Europe/Kyiv",
  timezone_change: { timezone: "America/Los_Angeles", effective_at: "2026-11-11T22:00:00Z" },
};

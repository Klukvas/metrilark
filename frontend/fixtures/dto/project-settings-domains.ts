import type { components } from "@/lib/api/schema.gen";

import { settingsWithoutDomains } from "./project-settings";

/**
 * Project settings by the number of domains (4-03 S1): none — no `#mlk_diag`
 * link and «нет доменов — фильтр не действует»; one — the link goes there;
 * three — the user picks one, an IDN among them in punycode (`Hostname`).
 */

type ProjectSettings = components["schemas"]["ProjectSettings"];

export { settingsWithoutDomains };

export const settingsWithOneDomain: ProjectSettings = { ...settingsWithoutDomains, config_version: 2, domains: ["example.com"] };

export const settingsWithThreeDomains: ProjectSettings = {
  ...settingsWithoutDomains, config_version: 3, domains: ["example.com", "shop.example.org", "xn--80ak6aa92e.com"],
};

/** By domain count, as the mock build chooses it (`mlk_project_domains=0|1|3`). */
export const settingsByDomainCount: Readonly<Record<string, ProjectSettings>> = {
  "0": settingsWithoutDomains, "1": settingsWithOneDomain, "3": settingsWithThreeDomains,
};

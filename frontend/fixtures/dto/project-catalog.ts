import { portfolio } from "./portfolio";
import type { Portfolio } from "@/lib/reports/types";

/** One identity projection for portfolio rows, switchers, membership and reports. */
export const referenceProjects: readonly Portfolio["projects"][number][] = portfolio.cases.slice(0, 2).flatMap((item) =>
  item.response.projects.map((project, index) => ({ ...project, timezone: index === 1 ? "America/Los_Angeles" : project.timezone })),
);

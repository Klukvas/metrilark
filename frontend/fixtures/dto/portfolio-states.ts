import { portfolio } from "./portfolio";
import { HOSTILE_STRINGS } from "../../e2e-shared/hostile-strings";
import type { Portfolio } from "@/lib/reports/types";

/**
 * `getPortfolioReport` states of the portfolio table (4-02 S4, G5): every
 * collection status, a project without a primary goal, a gap, and a hostile
 * project name, on the closed week of `portfolio-four-projects-compare`.
 */

type Project = Portfolio["projects"][number];
type Status = Project["collection"]["status"];

const base = portfolio.cases[0]?.response;
if (base === undefined) throw new Error("The shared portfolio fixture is missing");
const [blog, shop, docs, landing] = base.projects;
if (blog === undefined || shop === undefined || docs === undefined || landing === undefined) throw new Error("The shared portfolio fixture lost a project");

export const closedWeek: Portfolio = base;

const hostile = HOSTILE_STRINGS[0];
if (hostile === undefined) throw new Error("The shared hostile strings are missing");
export const HOSTILE_PROJECT_NAME = hostile.value;

const withStatus = (project: Project, status: Status, lastAcceptedAt: string | null): Project =>
  ({ ...project, collection: { ...project.collection, status, last_accepted_at: lastAcceptedAt } });

/** Five projects, one per `collection.status`; the docs project has no primary goal, the landing a gap. */
export const everyCollectionStatus: Portfolio = {
  ...base,
  projects: [
    blog,
    shop,
    docs,
    landing,
    { ...withStatus(landing, "never_received", null), project_id: "prj_01j3tw4000e0080000000000a4", name: "Новый сайт", data_gaps: [] },
    { ...withStatus(blog, "check_unavailable", "2026-11-11T09:40:00Z"), project_id: "prj_01j3tw4000e0080000000000a5", name: HOSTILE_PROJECT_NAME, domain: null },
  ],
};

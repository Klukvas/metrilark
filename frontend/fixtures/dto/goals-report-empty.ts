import type { components } from "@/lib/api/schema.gen";
import goalsInput from "@fixtures/dto/goals.json";
import type { Report } from "@/lib/reports/types";

/**
 * `getGoalsReport` of the demo project (`goals.json`: a browser goal and a
 * server goal) and of a project without goals — an honest empty answer, not an
 * error (4-02 S1, G5).
 */

const found = goalsInput.cases.find((item) => item.id === "goals-browser-and-server");
if (!found) throw new Error("The shared goals report fixture is missing");

export const goalsReport = found.response as Report;

const emptyGoals: components["schemas"]["GoalsResult"] = { rows: [] };

export const goalsReportEmpty: Report = { ...goalsReport, data: { ...goalsReport.data, goals: emptyGoals } };

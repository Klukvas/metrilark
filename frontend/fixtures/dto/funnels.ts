import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";
import funnelInput from "@fixtures/dto/funnel.json";

/**
 * `listFunnels` / `getFunnel` of the demo project and their reports (4-02 S1,
 * G5: the contract corpus has funnel reports but no Funnel definitions). The
 * first funnel is the one `funnel.json` reports on (`/pricing` → `signup`), so
 * its report comes from the contract; the rest cover three and eight steps and
 * every window, and their reports are derived from the steps.
 */

type Schemas = components["schemas"];
type Funnel = Schemas["Funnel"];
type StepMatch = Schemas["StepMatch"];
type FunnelResult = Schemas["FunnelResult"];

const CREATED_AT = "2026-10-20T08:00:00Z";
const UPDATED_AT = "2026-11-02T08:00:00Z";

const pricing: StepMatch = { type: "pageview", path: "/pricing" };
const signup: StepMatch = { type: "event", name: "signup" };
const checkout: StepMatch = { type: "event", name: "checkout.start" };

const funnel = (id: string, name: string, steps: readonly StepMatch[], window: Funnel["window"]): Funnel => ({
  id, name, steps: [...steps], window, created_at: CREATED_AT, updated_at: UPDATED_AT,
});

export const contractFunnel = funnel("fnl_01j3tw4000e008000000001w01", "Тарифы → регистрация", [pricing, signup], "visit");
export const threeStepFunnel = funnel("fnl_01j3tw4000e008000000001w02", "Покупка за час", [pricing, signup, checkout], "1h");
export const eightStepFunnel = funnel("fnl_01j3tw4000e008000000001w03", "Путь через документацию", [
  { type: "pageview", path: "/" }, { type: "pageview", path: "/docs" }, { type: "pageview", path: "/docs/install" }, { type: "event", name: "cta:click" },
  pricing, signup, checkout, { type: "event", name: "newsletter_subscribe" },
], "day");
export const sixHourFunnel = funnel("fnl_01j3tw4000e008000000001w04", "Подписка за 6 часов", [{ type: "pageview", path: "/blog" }, { type: "event", name: "cta:click" }, { type: "event", name: "newsletter_subscribe" }], "6h");

export const funnelList: Schemas["FunnelList"] = { items: [contractFunnel, threeStepFunnel, eightStepFunnel, sixHourFunnel] };

const contractCase = funnelInput.cases.find((item) => item.id === "funnel-after-midnight");
if (!contractCase) throw new Error("The shared funnel report fixture is missing");
const contractReport = contractCase.response as Report;

const FIRST_STEP_VISITORS = 1_000;
const STEP_RETENTION = 0.6;

/** Visitor-days per step: each step keeps 60 % of the previous one, so every step shows a loss. */
function derivedResult(definition: Funnel): FunnelResult {
  const counts = definition.steps.reduce<readonly number[]>((acc, _step, index) => [...acc, index === 0 ? FIRST_STEP_VISITORS : Math.round((acc[index - 1] ?? 0) * STEP_RETENTION)], []);
  const first = counts[0] ?? 0;
  const last = counts[counts.length - 1] ?? 0;
  return {
    window: definition.window, unit: "visitor_days", estimate: true,
    steps: definition.steps.map((match, index) => ({
      index: index + 1, match, visitors: counts[index] ?? 0, ...(index === 0 ? {} : { dropoff: (counts[index - 1] ?? 0) - (counts[index] ?? 0) }),
    })),
    conversion_rate: Math.round((last / first) * 10_000) / 10_000, numerator: last, denominator: first, low_sample: false,
  };
}

/** The report of a demo funnel: the contract's for the first one, derived from the steps for the rest. */
export function funnelReportOf(definition: Funnel): Report {
  if (definition.id === contractFunnel.id) return contractReport;
  return { ...contractReport, data: { funnel: derivedResult(definition) } };
}

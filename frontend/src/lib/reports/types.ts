import type { components } from "@/lib/api/schema.gen";

export type Schemas = components["schemas"];
export type Report = Schemas["ReportEnvelope"];
export type Metric = Schemas["ReportMetric"];
export type Portfolio = Schemas["PortfolioReport"];
export type Diagnostics = Schemas["Diagnostics"];
export type ReportContext = {
  readonly project_timezone: string;
  readonly first_analytic_date: string;
};

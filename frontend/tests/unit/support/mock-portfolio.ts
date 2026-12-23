import { createApiClient, unwrap } from "@/lib/api/client";
import type { Portfolio } from "@/lib/reports/types";
import type { DateRange } from "@/lib/url/period";
import { createMockFetch } from "@/mocks/transport";

import { MOCK_ORG_ID } from "../../../fixtures/dto/session";

/** `getPortfolioReport` of the mock build, as the screen asks it: one pair of dates. */
export async function mockPortfolio(range: DateRange, compare: "none" | "previous_period" = "none", organizationId = MOCK_ORG_ID): Promise<Portfolio> {
  const api = createApiClient(createMockFetch(), "https://app.test/api");
  return unwrap(await api.GET("/v1/orgs/{org_id}/reports/portfolio", {
    params: { path: { org_id: organizationId }, query: { environment: "production", from: range.from, to: range.to, compare } },
  }));
}

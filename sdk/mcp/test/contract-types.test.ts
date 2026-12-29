/**
 * Checked by `tsc` (`pnpm typecheck`): each `@ts-expect-error` fails the build
 * once contract drift stops being a type error.
 */
import { describe, expect, it } from "vitest";
import * as z from "zod";
import { contractObject } from "../src/api/responses.js";
import type { components } from "../src/api/schema.gen.js";
import { defined, type Query } from "../src/tools/report-request.js";

type Overview = Query<"getOverviewReport">;
const period = { environment: "production", from: "2026-12-01", to: "2026-12-02" } as const;

describe("contract types", () => {
  it("drops unset query parameters", () => {
    expect(defined<Overview>({ ...period, timezone: undefined })).toEqual(period);
  });

  it("refuses a parameter the contract does not have", () => {
    const query = defined<Overview>({
      ...period,
      // @ts-expect-error a renamed or removed optional parameter
      time_zone: "Etc/UTC",
    });
    expect(query).toBeDefined();
  });

  it("refuses a call that does not name the operation", () => {
    // @ts-expect-error without `<Q>` nothing would be checked
    expect(defined({ ...period })).toBeDefined();
  });

  it("refuses a response field the contract does not have", () => {
    const schema = contractObject<components["schemas"]["BreakdownResult"]>()({
      // @ts-expect-error a renamed block
      items: z.array(z.unknown()),
    });
    expect(schema).toBeDefined();
  });
});

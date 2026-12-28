import { readFileSync } from "node:fs";
import path from "node:path";

import { describe, expect, it } from "vitest";

import { BROWSER_SAMPLE, SERVER_SAMPLE, SERVER_SAMPLE_BODY } from "@/components/start/connect-samples";
import { SAMPLE_FUNNEL_STEPS, SAMPLE_METRICS, SAMPLE_PAGES, SAMPLE_SOURCES } from "@/components/start/sample-data";
import { MOCK_INGEST_ORIGIN } from "@/lib/integration/ingest-origin";
import { buildSnippet } from "@/lib/integration/snippets";

interface EventSchema {
  readonly required: readonly string[];
  readonly properties: Readonly<Record<string, { readonly pattern?: string; readonly const?: unknown }>>;
}

const schema = JSON.parse(readFileSync(path.resolve(import.meta.dirname, "../../../docs/contracts/event.schema.json"), "utf8")) as EventSchema;
const attributesOf = (tag: string) => [...tag.matchAll(/([a-z-]+)="/gu)].map((match) => match[1]);

describe("the code on the start page", () => {
  it("shows the browser tag of the cabinet with placeholders", () => {
    const real = buildSnippet("js", { publicId: `mlk_prod_pk_${"0".repeat(33)}`, ingestOrigin: MOCK_INGEST_ORIGIN });
    expect(attributesOf(BROWSER_SAMPLE)).toEqual(attributesOf(real?.code ?? ""));
    expect(BROWSER_SAMPLE).not.toMatch(/mlk_|metrilark/u);
  });

  it("shows a server event the ingest contract accepts", () => {
    const body: Readonly<Record<string, unknown>> = SERVER_SAMPLE_BODY;
    for (const field of schema.required) expect(body, field).toHaveProperty(field);
    for (const [field, value] of Object.entries(body)) {
      const rule = schema.properties[field];
      expect(rule, field).toBeDefined();
      if (rule?.const !== undefined) expect(value, field).toBe(rule.const);
      if (rule?.pattern !== undefined) expect(value, field).toMatch(new RegExp(rule.pattern, "u"));
    }
    expect(SERVER_SAMPLE).toContain(JSON.stringify(SERVER_SAMPLE_BODY, null, 2));
  });
});

describe("the sample numbers", () => {
  const totalOf = (key: string) => SAMPLE_METRICS.find((metric) => metric.key === key)?.value;

  it.each([["visitors", SAMPLE_SOURCES], ["pageviews", SAMPLE_PAGES]])("the rows add up to the %s of the overview", (key, { rows, other }) => {
    const values = [...rows, ...(other === null ? [] : [other])].map((row) => row.metrics[0]?.value ?? 0);
    expect(values.reduce((sum, value) => sum + value, 0)).toBe(totalOf(key));
  });

  it("every funnel step loses exactly what is missing from the one before", () => {
    for (const [index, step] of SAMPLE_FUNNEL_STEPS.entries()) {
      const previous = SAMPLE_FUNNEL_STEPS[index - 1];
      expect(step.dropoff).toBe(previous === undefined ? undefined : previous.visitors - step.visitors);
    }
  });
});

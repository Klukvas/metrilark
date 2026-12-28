import { readFileSync } from "node:fs";
import path from "node:path";

import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { describe, expect, it } from "vitest";

import { BROWSER_SAMPLE, KEY_PLACEHOLDER, PROJECT_PLACEHOLDER, SERVER_EVENT_PLACEHOLDERS, SERVER_SAMPLE, SERVER_SAMPLE_BODY } from "@/components/start/connect-samples";
import { ConnectSection } from "@/components/start/connect-section";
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

  it("shows a server event the ingest contract accepts once the placeholders are replaced", () => {
    const body: Readonly<Record<string, unknown>> = { ...SERVER_SAMPLE_BODY, event_id: crypto.randomUUID(), occurred_at: new Date().toISOString() };
    expect(Object.keys(body)).toEqual(Object.keys(SERVER_SAMPLE_BODY));
    for (const field of schema.required) expect(body, field).toHaveProperty(field);
    for (const [field, value] of Object.entries(body)) {
      const rule = schema.properties[field];
      expect(rule, field).toBeDefined();
      if (rule?.const !== undefined) expect(value, field).toBe(rule.const);
      if (rule?.pattern !== undefined) expect(value, field).toMatch(new RegExp(rule.pattern, "u"));
    }
    expect(SERVER_SAMPLE).toContain(JSON.stringify(SERVER_SAMPLE_BODY, null, 2));
  });

  it("cannot be sent as it is: the time and the id are placeholders the contract refuses", () => {
    for (const [field, placeholder] of Object.entries(SERVER_EVENT_PLACEHOLDERS)) {
      expect(SERVER_SAMPLE_BODY).toHaveProperty(field, placeholder);
      expect(placeholder, field).not.toMatch(new RegExp(schema.properties[field]?.pattern ?? "", "u"));
    }
    expect(SERVER_SAMPLE).not.toMatch(/\d{4}-\d{2}-\d{2}/u);
  });

  it("names every placeholder in the note under the samples", () => {
    const note = /<p[^>]*>(В примерах [^]*?)<\/p>/u.exec(renderToStaticMarkup(createElement(ConnectSection)))?.[1];
    const samples = `${BROWSER_SAMPLE}\n${SERVER_SAMPLE}`;
    for (const placeholder of ["ingest.example", PROJECT_PLACEHOLDER, KEY_PLACEHOLDER, ...Object.values(SERVER_EVENT_PLACEHOLDERS)]) {
      expect(samples, placeholder).toContain(placeholder);
      expect(note, placeholder).toContain(placeholder);
    }
    expect(samples).toContain('integrity="sha384-…"');
    expect(note).toContain("integrity сокращено");
    // Placeholders are the only capital Cyrillic words of the samples: a new one must be named too.
    for (const word of samples.match(/[А-Я]+(?:_[А-ЯA-Z]+)+/gu) ?? []) expect(note, word).toContain(word);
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

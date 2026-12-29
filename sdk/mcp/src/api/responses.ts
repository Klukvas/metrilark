/**
 * The parts of the responses this server reads. Objects are loose: everything
 * else is passed through to the assistant as data. Every field named here is
 * checked against the generated contract types, so a rename fails the build.
 */
import * as z from "zod";
import { ToolError } from "./errors.js";
import type { components } from "./schema.gen.js";

type Schemas = components["schemas"];

export function contractObject<Contract>() {
  return <Shape extends z.ZodRawShape>(
    shape: Shape & Record<Exclude<keyof Shape, keyof Contract>, never>,
  ) => z.looseObject<Shape>(shape);
}

export const metric = contractObject<Schemas["ReportMetric"]>()({
  key: z.string().regex(/^[a-z_]{1,40}$/),
  value: z.number().nullable(),
  unit: z.string().optional(),
  change: z.number().nullish(),
  change_kind: z.string().optional(),
});
export type Metric = z.infer<typeof metric>;

export const projectList = contractObject<Schemas["ProjectList"]>()({
  items: z.array(
    contractObject<Schemas["Project"]>()({
      id: z.string(),
      name: z.string(),
      timezone: z.string(),
      primary_goal_id: z.string().nullish(),
      lifecycle_state: z.string().optional(),
    }),
  ),
});

export const itemList = z.looseObject({ items: z.array(z.looseObject({})) });

const period = z.looseObject({
  from: z.iso.date(),
  to: z.iso.date(),
  timezone: z.string().max(64).optional(),
  is_current_interval_incomplete: z.boolean().optional(),
});

const blockError = z.looseObject({
  block: z.string().regex(/^[a-z_]{1,40}$/),
  code: z.string().regex(/^[a-z_]{1,64}$/),
});

const dataGaps = z.array(z.unknown());

export interface Envelope {
  readonly period: z.infer<typeof period>;
  readonly data_gaps?: readonly unknown[] | undefined;
  readonly errors?: readonly z.infer<typeof blockError>[] | undefined;
}

// Taken from the contract, so a renamed block is refused at the call sites below.
type Block = Exclude<keyof Schemas["ReportEnvelope"]["data"], "filters" | "comparison">;

/**
 * A report whose `data[block]` is missing is accepted only when `errors[]` says
 * why; otherwise a changed contract would read as an empty result.
 */
function envelope<Name extends Block, Schema extends z.ZodType>(name: Name, block: Schema) {
  const data = z.looseObject({ [name]: block.optional() } as Record<Name, z.ZodOptional<Schema>>);
  return contractObject<Schemas["ReportEnvelope"]>()({
    period,
    data_gaps: dataGaps.optional(),
    errors: z.array(blockError).optional(),
    data,
  }).refine(
    (report) =>
      (report.data as Record<string, unknown>)[name] !== undefined ||
      (report.errors ?? []).some((error) => error.block === name),
  );
}

export const overview = envelope("metrics", z.array(metric));

export const timeseries = envelope(
  "timeseries",
  contractObject<Schemas["TimeseriesResult"]>()({
    unit: z.string(),
    points: z.array(z.looseObject({ value: z.number().nullable() })),
  }),
);

export const breakdown = envelope(
  "breakdown",
  contractObject<Schemas["BreakdownResult"]>()({
    truncated: z.boolean(),
    rows: z.array(z.looseObject({})),
  }),
);

export const goals = envelope(
  "goals",
  contractObject<Schemas["GoalsResult"]>()({
    rows: z.array(z.looseObject({ metrics: z.array(metric) })),
  }),
);

export const funnel = envelope(
  "funnel",
  contractObject<Schemas["FunnelResult"]>()({
    steps: z.array(z.looseObject({ visitors: z.number() })).nullable(),
    conversion_rate: z.number().nullable(),
  }),
);

export const realtime = contractObject<Schemas["RealtimeReport"]>()({
  window: z.looseObject({ from: z.iso.datetime(), to: z.iso.datetime() }),
  minutes: z.array(z.looseObject({ pageviews: z.number().nullable() })),
  pages: z.array(z.looseObject({})),
  sources: z.array(z.looseObject({})),
  data_gaps: dataGaps,
});

export const portfolio = contractObject<Schemas["PortfolioReport"]>()({
  period,
  projects: z.array(contractObject<Schemas["PortfolioProject"]>()({ data_gaps: dataGaps })),
  totals: z.looseObject({ metrics: z.array(metric) }),
});

export function parseResponse<T extends z.ZodType>(schema: T, body: unknown): z.infer<T> {
  const parsed = schema.safeParse(body);
  if (!parsed.success) {
    throw new ToolError(
      "The API response does not match the expected contract: update this checkout.",
    );
  }
  return parsed.data;
}

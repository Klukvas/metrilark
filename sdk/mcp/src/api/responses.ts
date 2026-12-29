/**
 * The parts of the responses this server reads. Objects are loose: everything
 * else is passed through to the assistant as data.
 */
import * as z from "zod";
import { ToolError } from "./errors.js";

export const metric = z.looseObject({
  key: z.string().regex(/^[a-z_]{1,40}$/),
  value: z.number().nullable(),
  unit: z.string().optional(),
  change: z.number().nullish(),
  change_kind: z.string().optional(),
});
export type Metric = z.infer<typeof metric>;

export const projectList = z.looseObject({
  items: z.array(
    z.looseObject({
      id: z.string(),
      name: z.string(),
      timezone: z.string(),
      primary_goal_id: z.string().nullish(),
      lifecycle_state: z.string().optional(),
    }),
  ),
});

export const itemList = z.looseObject({ items: z.array(z.looseObject({})) });

const envelopeFields = {
  period: z.looseObject({
    from: z.iso.date(),
    to: z.iso.date(),
    timezone: z.string().max(64).optional(),
    is_current_interval_incomplete: z.boolean().optional(),
  }),
  data_gaps: z.array(z.unknown()).optional(),
  errors: z
    .array(
      z.looseObject({
        block: z.string().regex(/^[a-z_]{1,40}$/),
        code: z.string().regex(/^[a-z_]{1,64}$/),
      }),
    )
    .optional(),
};

export function envelope<T extends z.ZodType>(data: T) {
  return z.looseObject({ ...envelopeFields, data });
}
export type Envelope = z.infer<z.ZodObject<typeof envelopeFields>>;

export const realtime = z.looseObject({
  window: z.looseObject({ from: z.iso.datetime(), to: z.iso.datetime() }),
  minutes: z.array(z.looseObject({ pageviews: z.number().nullable() })),
  pages: z.array(z.looseObject({})),
  sources: z.array(z.looseObject({})),
});

export const portfolio = z.looseObject({
  ...envelopeFields,
  projects: z.array(z.looseObject({})),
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

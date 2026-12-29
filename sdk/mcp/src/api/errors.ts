import * as z from "zod";

/** A failure whose message is safe to hand to the assistant. */
export class ToolError extends Error {}

// Only machine identifiers are echoed: the server's free-text message never is.
const identifier = z.string().regex(/^[a-z0-9_.[\]]{1,64}$/);
const day = z.iso.date();

const errorBody = z.object({
  code: identifier.optional().catch(undefined),
  details: z
    .object({
      fields: z
        .array(z.object({ path: identifier, code: identifier }))
        .max(10)
        .optional()
        .catch(undefined),
      allowed_period: z.object({ from: day, to: day }).optional().catch(undefined),
    })
    .optional()
    .catch(undefined),
});

type ErrorBody = z.infer<typeof errorBody>;

function parseBody(text: string): ErrorBody {
  try {
    const parsed = errorBody.safeParse(JSON.parse(text));
    return parsed.success ? parsed.data : {};
  } catch (error) {
    // A proxy's HTML error page: the status alone describes it.
    if (error instanceof SyntaxError) return {};
    throw error;
  }
}

function invalidRequest(body: ErrorBody): string {
  const parts = [`The API rejected the request (${body.code ?? "validation_failed"}).`];
  const fields = body.details?.fields ?? [];
  if (fields.length > 0) {
    parts.push(`Fields: ${fields.map((field) => `${field.path}: ${field.code}`).join(", ")}.`);
  }
  const allowed = body.details?.allowed_period;
  if (allowed !== undefined) {
    parts.push(`Allowed period: from=${allowed.from} to=${allowed.to}; retry with these dates.`);
  }
  return parts.join(" ");
}

export function describeApiError(
  status: number,
  text: string,
  retryAfter: number | null,
): ToolError {
  const body = parseBody(text);
  const code = body.code ?? "unknown";
  switch (status) {
    case 401:
      return new ToolError("Read token expired or revoked — create a new one in the panel.");
    case 403:
      return new ToolError(
        `Access denied (${code}): the read token does not work for the organization in METRILARK_ORG.`,
      );
    case 404:
      return new ToolError("Not found: check project_id, goal_id and funnel_id.");
    case 409:
      return new ToolError(`Not available right now (${code}).`);
    case 422:
      return new ToolError(invalidRequest(body));
    case 429:
      return new ToolError(
        `Rate limited by the API. Try again in ${retryAfter === null ? "a minute" : `${String(retryAfter)} s`}.`,
      );
    case 503:
      return new ToolError(`The API is temporarily unavailable (${code}). Try again shortly.`);
    default:
      return new ToolError(`API request failed (HTTP ${String(status)}, code ${code}).`);
  }
}

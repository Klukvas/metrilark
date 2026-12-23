import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/partial-error.json";

// Original contract JSON is shared with Rust; local additions live alongside this file.
export const partial_error = { ...input, cases: input.cases.map((item) => ({ ...item, response: item.response as components["schemas"]["ReportEnvelope"] })) };

import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/breakdown.json";

// Original contract JSON is shared with Rust; local additions live alongside this file.
export const breakdown = { ...input, cases: input.cases.map((item) => ({ ...item, response: item.response as components["schemas"]["ReportEnvelope"] })) };

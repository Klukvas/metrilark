import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/errors.json";

import { breakdown } from "./breakdown";

type ContractError = components["schemas"]["Error"];

export interface ErrorCase {
  readonly id: string;
  readonly title: string;
  readonly operation: string;
  readonly status: number;
  readonly headers: Readonly<Record<string, string>>;
  readonly response: ContractError;
}

// Original contract JSON is shared with Rust; local additions live alongside this file.
export const errors = {
  ...input,
  cases: input.cases.map((item): ErrorCase => ({
    id: item.id, title: item.title, operation: item.operation, status: item.status,
    headers: "headers" in item ? item.headers : {},
    response: item.response as ContractError,
  })),
};

/** Cases the contract corpus does not carry yet; the classifier needs them all the same. */
export const localErrorCases: readonly ErrorCase[] = [
  {
    id: "local-temporarily-unavailable-long-wait",
    title: "503 temporarily_unavailable с Retry-After дольше 10 с: транспорт не повторяет, каждый запрос — цикл экрана (QA 4-01, MAJOR-1)",
    operation: "getOverviewReport",
    status: 503,
    headers: { "Retry-After": "15" },
    response: { code: "temporarily_unavailable", message: "Отчёт временно недоступен. Повторите позже." },
  },
];

export const allErrorCases: readonly ErrorCase[] = [...errors.cases, ...localErrorCases];

const contractSideError = breakdown.cases.find((item) => item.id === "bd-foreign-comparison-internal-error")?.response.errors?.[0];
if (contractSideError === undefined) throw new Error("The shared comparison-side internal_error fixture is missing");

/** `internal_error` of a comparison side (contract since 4-01 S0b, `breakdown.json`). */
export const comparisonServerError: ContractError = contractSideError;

/** A comparison-side code the contract does not know yet: the client keeps it to that side. */
export const futureComparisonError: ContractError = { code: "future_side_code" as ContractError["code"], block: "comparison", message: "Новый код стороны сравнения." };

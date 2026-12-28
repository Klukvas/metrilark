import { sampleBrowserTag } from "@/lib/integration/snippets";

/** Placeholders only: the cabinet shows the same tag with the project's own values. */
export const BROWSER_SAMPLE = sampleBrowserTag("ИДЕНТИФИКАТОР_ПРОЕКТА");

export const SERVER_SAMPLE_BODY = {
  schema_version: 1,
  event_id: "0199a3f2-6c1e-7b40-9d52-3f8e1c7a5b60",
  name: "order_paid",
  occurred_at: "2026-10-14T09:30:00Z",
  business_key: "order-1001",
  properties: { plan: "pro" },
} as const;

/** The request itself, not the server SDK: the package is not on npm yet. */
export const SERVER_SAMPLE = `POST https://ingest.example/v1/events
Authorization: Bearer СЕРВЕРНЫЙ_КЛЮЧ
Content-Type: application/json

${JSON.stringify(SERVER_SAMPLE_BODY, null, 2)}`;

export type Property = string | number | boolean;
export type EventInput = Readonly<{
  name: string;
  event_id?: string;
  occurred_at?: string;
  schema_version?: 1;
  url?: string;
  referrer?: string;
  properties?: Readonly<Record<string, Property>>;
  business_key?: string;
}>;
export type Event = Readonly<
  EventInput & { schema_version: 1; event_id: string; occurred_at: string }
>;
/** `code` is absent when the server sent a rule code this SDK version does not know. */
export type FieldError = Readonly<{ path: string; code?: string }>;
export type EventResult = Readonly<{
  index: number;
  status: "accepted" | "duplicate" | "conflict" | "rejected";
  event_id?: string;
  code?: string;
  details?: Readonly<{ fields?: readonly FieldError[] }>;
  accepted_at?: string;
  original_event_id?: string;
}>;
export type IngestResult = Readonly<{ batch_id?: string; results: readonly EventResult[] }>;
export type DiscardReason =
  | "retry_budget_exhausted"
  | "project_unavailable"
  | "stopped"
  | "invalid_response"
  | "http_error"
  | "event_rejected"
  | "queue_full";
export type Notice =
  | Readonly<{ type: "discard"; count: number; reason: DiscardReason }>
  | Readonly<{ type: "quota_exceeded"; count: number; waitMs: number }>
  | Readonly<{ type: "numeric_identifier_warning"; count: number }>
  | Readonly<{ type: "url_truncation"; count: number; reason: "query_parameter" | "url" }>
  /** A flush hit its deadline or was aborted; `pending` events went back to the queue. */
  | Readonly<{ type: "flush_incomplete"; pending: number }>
  /** A 400 diagnostic_token_invalid turned the token off; later events are ordinary. */
  | Readonly<{ type: "diagnostic_token_disabled" }>
  /** Retry-After was above the 300 s contract ceiling; the wait was capped at 300 s. */
  | Readonly<{ type: "retry_after_out_of_contract"; count: number }>;
export type BatchOutcome = Readonly<{
  httpStatus?: number;
  response?: IngestResult;
  code?: string;
  discarded: number;
}>;
/** `requeued` counts events a deadline or abort returned to the queue. */
export type DeliveryReport = Readonly<{ batches: readonly BatchOutcome[]; requeued?: number }>;
export type Clock = Readonly<{
  wall: () => number;
  monotonic: () => number;
  sleep: (ms: number) => Promise<void>;
}>;
export type WireRequest = Readonly<{
  url: URL;
  body: string;
  headers: Readonly<Record<string, string>>;
  signal: AbortSignal;
  /** Preserve terminal HTTP decisions even when a response body fails or times out. */
  onHeaders?: (response: Omit<WireResponse, "body">) => void;
}>;
export type WireResponse = Readonly<{
  status: number;
  headers: Readonly<Record<string, string>>;
  body: string;
}>;
export type Transport = (request: WireRequest) => Promise<WireResponse>;
export type Resolver = (hostname: string) => Promise<readonly string[]>;

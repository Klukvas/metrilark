import type { components } from "@/lib/api/schema.gen";
import input from "@fixtures/dto/realtime.json";

/** `getRealtimeReport` (3-10): a 30-minute window and a project without a watermark yet. */

type RealtimeReport = components["schemas"]["RealtimeReport"];

export const realtimeCases: readonly { readonly id: string; readonly response: RealtimeReport }[] =
  input.cases.map((item) => ({ id: item.id, response: item.response as RealtimeReport }));

function contractCase(id: string): RealtimeReport {
  const found = realtimeCases.find((item) => item.id === id);
  if (found === undefined) throw new Error(`The realtime fixture ${id} is missing`);
  return found.response;
}

export const realtimeWindow: RealtimeReport = contractCase("realtime-window");
export const realtimeNoWatermark: RealtimeReport = contractCase("realtime-no-watermark");

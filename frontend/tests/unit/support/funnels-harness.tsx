import { render } from "@testing-library/react";
import { vi } from "vitest";

import { FunnelScreen } from "@/app/o/[org]/p/[project]/funnels/[funnel]/funnel-screen";
import { FunnelsScreen } from "@/app/o/[org]/p/[project]/funnels/funnels-screen";
import { FunnelEditor } from "@/components/funnels/funnel-editor";
import type { components } from "@/lib/api/schema.gen";
import type { Report } from "@/lib/reports/types";
import { parseFunnelId, type FunnelId } from "@/lib/url/ids";

import { contractFunnel, funnelList, funnelReportOf } from "../../../fixtures/dto/funnels";
import { goalList } from "../../../fixtures/dto/goals-list";
import { eventNames, ok, ORG, PROJECT, recordingServices, shellAnswer, type Answer, type RecordedRequest } from "./goals-harness";

/**
 * Funnels of 4-02 S7 on a recorded fetch: the editor alone, or a funnel screen
 * with the project's goals, funnels and the funnel's report from the shared
 * fixtures unless a test chooses its own answer.
 */

type Schemas = components["schemas"];
type Funnel = Schemas["Funnel"];

export { ORG, PROJECT };

export interface FunnelSetupOptions {
  readonly role?: Schemas["Role"];
  readonly funnels?: readonly Funnel[];
  readonly goals?: readonly Schemas["Goal"][];
  readonly report?: (funnel: Funnel) => Report;
  readonly answer?: (request: RecordedRequest) => Answer | undefined;
}

const FUNNEL_ITEM = /^funnels\/([^/]+)$/;
const FUNNEL_REPORT = /^reports\/funnels\/([^/]+)$/;
export const CREATED_ID = "fnl_01j3tw4000e008000000001w99";

export function funnelIdOf(value: string): FunnelId {
  const parsed = parseFunnelId(value);
  if (parsed === null) throw new Error(`Not a funnel id: ${value}`);
  return parsed;
}

function funnelAnswer(request: RecordedRequest, options: FunnelSetupOptions): Answer {
  const funnels = options.funnels ?? funnelList.items;
  const find = (id: string | undefined) => funnels.find((item) => item.id === id);
  const item = find(FUNNEL_ITEM.exec(request.route)?.[1]);
  const reported = find(FUNNEL_REPORT.exec(request.route)?.[1]);
  const missing: Answer = { status: 404, body: { code: "not_found", message: "Нет такой воронки." } };
  switch (`${request.method} ${request.route}`) {
    case "GET goals": return ok({ items: options.goals ?? goalList.items });
    case "GET event-names": return ok(eventNames);
    case "GET funnels": return ok({ items: funnels });
    case "GET reports/range-estimate": return ok({ report: "funnel", route: "raw", allowed: true });
    case "POST funnels": return { status: 201, body: { ...contractFunnel, ...(request.body as object), id: CREATED_ID } };
    default:
      if (request.route.startsWith("reports/funnels/")) return reported === undefined ? missing : ok((options.report ?? funnelReportOf)(reported));
      if (item === undefined) return missing;
      if (request.method === "GET") return ok(item);
      if (request.method === "PATCH") return ok({ ...item, ...(request.body as object) });
      if (request.method === "DELETE") return { status: 204, body: null };
      return missing;
  }
}

const answerWith = (options: FunnelSetupOptions) => (request: RecordedRequest): Answer =>
  options.answer?.(request) ?? shellAnswer(request, options.role) ?? funnelAnswer(request, options);

export interface EditorSetup extends FunnelSetupOptions {
  /** The funnel being changed; none — a new one. */
  readonly funnel?: Funnel;
}

export function setupEditor(options: EditorSetup = {}) {
  const recording = recordingServices(answerWith(options));
  const onSaved = vi.fn();
  const onCancel = vi.fn();
  const target = options.funnel === undefined ? null : { funnel: options.funnel, funnelId: funnelIdOf(options.funnel.id) };
  const view = render(<FunnelEditor project={{ organizationId: ORG, projectId: PROJECT }} target={target} goals={options.goals ?? goalList.items}
    eventNames={eventNames?.items ?? []} onSaved={onSaved} onCancel={onCancel} />, { wrapper: recording.wrapper });
  return { ...recording, view, onSaved, onCancel };
}

export function setupFunnelScreen(options: FunnelSetupOptions & { readonly funnelId?: string } = {}) {
  const recording = recordingServices(answerWith(options));
  const view = render(<FunnelScreen organizationId={ORG} projectId={PROJECT} funnelId={funnelIdOf(options.funnelId ?? contractFunnel.id)} />, { wrapper: recording.wrapper });
  return { ...recording, view };
}

export function setupFunnelList(options: FunnelSetupOptions = {}) {
  const recording = recordingServices(answerWith(options));
  const view = render(<FunnelsScreen organizationId={ORG} projectId={PROJECT} />, { wrapper: recording.wrapper });
  return { ...recording, view };
}

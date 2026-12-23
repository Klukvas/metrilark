import { PROJECT_DEFAULT_PERIOD, serializeReportState, type ReportState } from "@/lib/url/report-state";

/**
 * Where the funnel screens lead (4-02 S7): the list, a new funnel and one
 * funnel, each with the screen's report context — period, environment and
 * filters stay the same from screen to screen.
 */

export interface ProjectPath {
  readonly organizationId: string;
  readonly projectId: string;
}

function withContext(path: string, state: ReportState): string {
  const query = serializeReportState(state, { defaultPeriod: PROJECT_DEFAULT_PERIOD }).toString();
  return query === "" ? path : `${path}?${query}`;
}

const funnelsPath = ({ organizationId, projectId }: ProjectPath): string => `/o/${organizationId}/p/${projectId}/funnels`;

export const funnelListHref = (project: ProjectPath, state: ReportState): string => withContext(funnelsPath(project), state);
export const newFunnelHref = (project: ProjectPath, state: ReportState): string => withContext(`${funnelsPath(project)}/new`, state);
export const funnelHref = (project: ProjectPath, funnelId: string, state: ReportState): string => withContext(`${funnelsPath(project)}/${funnelId}`, state);

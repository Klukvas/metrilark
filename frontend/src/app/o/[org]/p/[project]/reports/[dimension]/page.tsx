import type { Metadata } from "next";
import { notFound } from "next/navigation";

import { dimensionLabel } from "@/lib/reports/dimension-labels";
import { parseDimension } from "@/lib/url/report-state";

import { ReportDetailScreen } from "./report-detail-screen";

type Params = Promise<{ org: string; project: string; dimension: string }>;

/** The segment arrives encoded when the browser escaped `:` of `prop:<key>`; anything else is not a dimension. */
function dimensionOf(segment: string): string | null {
  try {
    return parseDimension(decodeURIComponent(segment));
  } catch {
    // A malformed escape is not a dimension: the page answers 404 like any unknown one.
    return null;
  }
}

export async function generateMetadata({ params }: { readonly params: Params }): Promise<Metadata> {
  const dimension = dimensionOf((await params).dimension);
  return { title: dimension === null ? "Отчёт" : dimensionLabel(dimension) };
}

export default async function ReportDetailPage({ params }: { readonly params: Params }) {
  // Organization and project ids are validated by the parent layouts before this renders.
  const { org, project, dimension: segment } = await params;
  const dimension = dimensionOf(segment);
  // An unknown dimension is a missing page, decided before any request.
  if (dimension === null) notFound();
  // A new dimension is a new screen: its «Показать все» and checks start over.
  return <ReportDetailScreen key={dimension} organizationId={org} projectId={project} dimension={dimension} />;
}

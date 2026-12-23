"use client";

import { createContext, useCallback, useContext, useEffect, useId, useState, type ReactNode } from "react";

import { PeriodUnavailable, type FailureViewProps } from "@/components/reports/failure-view";
import { combinePeriodRefusals, type PeriodRefusal } from "@/lib/reports/period-refusals";
import type { ReportFailure } from "@/lib/reports/report-failure";

/**
 * «Период недоступен» once per screen (QA 4-01, MAJOR-2). A period is chosen
 * for the whole screen, so when its reports refuse it with 422 the screen shows
 * one panel with one «Показать за …» above its blocks, and each refusing block
 * only says it has no report. Outside `ScreenPeriod` a block explains the
 * refusal itself, as before.
 */

type ReportRefusal = (blockId: string, refusal: PeriodRefusal | null) => void;

const ScreenPeriodContext = createContext<ReportRefusal | null>(null);

export interface ScreenPeriodProps {
  readonly onShowPeriod: NonNullable<FailureViewProps["onShowPeriod"]>;
  readonly children: ReactNode;
}

export function ScreenPeriod({ onShowPeriod, children }: ScreenPeriodProps) {
  const [refusals, setRefusals] = useState<ReadonlyMap<string, PeriodRefusal>>(() => new Map());
  const report = useCallback<ReportRefusal>((blockId, refusal) => setRefusals((current) => {
    if (refusal === null && !current.has(blockId)) return current;
    const next = new Map(current);
    if (refusal === null) next.delete(blockId);
    else next.set(blockId, refusal);
    return next;
  }), []);
  const combined = combinePeriodRefusals([...refusals.values()]);
  return <ScreenPeriodContext value={report}>
    {combined === null ? null : <PeriodUnavailable failure={{ kind: "period_unavailable", ...combined }} onShowPeriod={onShowPeriod} />}
    {children}
  </ScreenPeriodContext>;
}

/** Hands a block's period refusal to the screen; true when the screen shows it in the block's place. */
export function useScreenPeriodRefusal(failure: ReportFailure | null): boolean {
  const report = useContext(ScreenPeriodContext);
  const blockId = useId();
  const refusal = failure?.kind === "period_unavailable" ? failure : null;
  // Primitives, so an equal refusal of a new render does not register again.
  const code = refusal?.code ?? null;
  const from = refusal?.allowedPeriod?.from ?? null;
  const to = refusal?.allowedPeriod?.to ?? null;
  const maxDays = refusal?.allowedPeriod?.max_days ?? null;
  useEffect(() => {
    if (report === null || code === null) return;
    const allowedPeriod = from === null || to === null || maxDays === null ? null : { from, to, max_days: maxDays };
    report(blockId, { code, allowedPeriod });
    return () => report(blockId, null);
  }, [report, blockId, code, from, to, maxDays]);
  return report !== null && code !== null;
}

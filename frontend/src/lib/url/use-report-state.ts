"use client";

import { usePathname, useRouter, useSearchParams } from "next/navigation";
import { useCallback, useEffect, useMemo } from "react";

import type { Stack } from "@/lib/integration/snippets";
import { DEFAULT_PERIOD, DEFAULT_STACK, isCanonical, parseReportState, parseSearch, parseStack, screenQuery, type ReportState, type ReportStateOptions } from "@/lib/url/report-state";

function hrefOf(pathname: string, params: URLSearchParams): string {
  const query = params.toString();
  return query === "" ? pathname : `${pathname}?${query}`;
}

/**
 * The report context of the current URL. Invalid or non-canonical query
 * values render as their normalized form at once; the address bar is then
 * corrected with `replace`, so Back does not return to the broken URL.
 * A screen with `hasSearch` also keeps its `search`; `update` carries it over
 * unless a new one is given, and a search still being typed replaces its own
 * history entry instead of adding one per value. A screen with `hasStack`
 * keeps its `stack` the same way.
 */
export interface ReportStateChange {
  readonly search?: string;
  readonly stack?: Stack;
  /** Defaults to `push`. */
  readonly history?: "push" | "replace";
}

export function useReportState(options: ReportStateOptions = {}): {
  readonly state: ReportState;
  readonly search: string;
  readonly stack: Stack;
  readonly update: (next: ReportState, change?: ReportStateChange) => void;
} {
  const router = useRouter();
  const pathname = usePathname();
  const searchParams = useSearchParams();
  const raw = searchParams.toString();
  const { defaultPeriod = DEFAULT_PERIOD, hasSearch = false, hasStack = false } = options;
  const state = useMemo(() => parseReportState(new URLSearchParams(raw), { defaultPeriod }), [raw, defaultPeriod]);
  const search = useMemo(() => (hasSearch ? parseSearch(new URLSearchParams(raw)) : ""), [raw, hasSearch]);
  const stack = useMemo(() => (hasStack ? parseStack(new URLSearchParams(raw)) : DEFAULT_STACK), [raw, hasStack]);

  useEffect(() => {
    const params = new URLSearchParams(raw);
    const screen = { defaultPeriod, hasSearch, hasStack };
    if (!isCanonical(params, screen)) {
      router.replace(hrefOf(pathname, screenQuery(parseReportState(params, screen), parseSearch(params), screen, parseStack(params))), { scroll: false });
    }
  }, [raw, pathname, router, defaultPeriod, hasSearch, hasStack]);

  const update = useCallback(
    (next: ReportState, change?: ReportStateChange) => {
      const href = hrefOf(pathname, screenQuery(next, change?.search ?? search, { defaultPeriod, hasSearch, hasStack }, change?.stack ?? stack));
      if (change?.history === "replace") router.replace(href, { scroll: false });
      else router.push(href, { scroll: false });
    },
    [pathname, router, defaultPeriod, hasSearch, hasStack, search, stack],
  );

  return { state, search, stack, update };
}

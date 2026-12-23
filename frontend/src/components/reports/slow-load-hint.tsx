"use client";

import { useEffect, useId, useSyncExternalStore } from "react";

import { useSlowLoad } from "@/lib/time/use-slow-load";

/**
 * One short sentence: about 200 px at `text-sm`, so it stays on one line in any
 * container wider than ~230 px (the narrowest place is the plan dialog at
 * 390 px, ~320 px). The reserved row below is one line high; a longer text
 * would wrap into a second line and push the content down (QA Н-9).
 */
export const SLOW_LOAD_TEXT = "Загрузка идёт дольше обычного.";

/**
 * Hints that are on screen now, in the order they mounted. Only the first
 * carries the sentence, so a screen with several loading blocks says and
 * announces it once; the others keep their empty row.
 */
const mounted: string[] = [];
const listeners = new Set<() => void>();
const notify = (): void => { for (const listener of listeners) listener(); };
const subscribe = (listener: () => void): (() => void) => {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
};
const firstMounted = (): string | undefined => mounted[0];
const noneOnServer = (): undefined => undefined;

function useIsFirstHint(): boolean {
  const id = useId();
  useEffect(() => {
    mounted.push(id);
    notify();
    return () => {
      mounted.splice(mounted.indexOf(id), 1);
      notify();
    };
  }, [id]);
  return useSyncExternalStore(subscribe, firstMounted, noneOnServer) === id;
}

/**
 * The line under a loading block that appears after a delay (QA D-15). Its row
 * is always there (`min-h-5`) and the region is always in the DOM, so the text
 * shifts nothing and a screen reader reads it when it appears. No animation.
 * `runKey` names the load (the scope behind it): a new one restarts the delay.
 */
export function SlowLoadHint({ runKey = "" }: { readonly runKey?: string }) {
  const isSlow = useSlowLoad(runKey);
  const isFirst = useIsFirstHint();
  return <p aria-live="polite" className="min-h-5 text-sm leading-5 text-text-secondary">{isSlow && isFirst ? SLOW_LOAD_TEXT : ""}</p>;
}

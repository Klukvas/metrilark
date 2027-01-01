"use client";

import { createContext, useCallback, useContext, useEffect, useId, useLayoutEffect, useRef, useState, type ReactNode } from "react";

import { FailureView } from "@/components/reports/failure-view";
import type { ReportFailure } from "@/lib/reports/report-failure";

/**
 * One message for a whole screen when every block of it says the same thing:
 * the same failure (a server error is not six alarms), or no data at all (not
 * six «Нет данных»). Like `ScreenPeriod`, the screen speaks once and its blocks
 * stay quiet (under the shared failure they are hidden); if only some blocks
 * fail or are empty, each still speaks for itself. Outside `ScreenStates` a block behaves as before.
 */

/** Failures of the whole answer that mean the same for every block; a refused period or filter is not one. */
/**
 * How long failed blocks keep their skeleton while another block is still
 * loading: long enough for failures that arrive one after another in a burst
 * to collapse into one message, short enough that a block that never answers
 * (the first attempt of a request has no timeout) cannot hide the others'
 * real errors and their «Повторить».
 */
export const FAILURE_HOLD_MS = 3000;

const SHARED_FAILURE_KINDS: ReadonlySet<ReportFailure["kind"]> = new Set(["unavailable", "server_error", "offline", "unknown"]);

interface BlockState {
  readonly failure: ReportFailure | null;
  readonly isEmpty: boolean;
  /** Neither data nor a failure yet: the block still shows its skeleton. */
  readonly isPending: boolean;
  /** False for a block whose data is not «no events» when its report is empty, e.g. the goals list. */
  readonly votesOnEmpty: boolean;
  readonly retry: () => void;
  readonly isRetrying: boolean;
}

interface ScreenStatesApi {
  readonly register: (blockId: string, state: BlockState | null) => void;
  readonly isFailureShown: boolean;
  /** Blocks whose shared-kind failure is in, while another block is still loading and may yet fail the same way: they keep their skeleton, so no alert flashes and is then replaced. */
  readonly heldBlockIds: ReadonlySet<string>;
  readonly isEmptyShown: boolean;
  /** A block's own «Повторить» was pressed: the hold starts over for that block only. */
  readonly noteRetry: (blockId: string) => void;
}

const ScreenStatesContext = createContext<ScreenStatesApi | null>(null);

function sharedFailure(blocks: readonly BlockState[]): BlockState | null {
  const [first] = blocks;
  if (first === undefined || first.failure === null || blocks.length < 2 || !SHARED_FAILURE_KINDS.has(first.failure.kind)) return null;
  const kind = first.failure.kind;
  return blocks.every((block) => block.failure?.kind === kind) ? first : null;
}

const isWholeScreenEmpty = (blocks: readonly BlockState[]): boolean => {
  const voters = blocks.filter((block) => block.votesOnEmpty);
  return voters.length >= 2 && voters.every((block) => block.isEmpty && block.failure === null);
};

const hasSharedKindFailure = (block: BlockState): boolean => block.failure !== null && SHARED_FAILURE_KINDS.has(block.failure.kind);

/**
 * Which blocks keep their skeleton instead of their failure. A failure is held
 * from the moment it appears, for at most FAILURE_HOLD_MS, and only while some
 * block is still loading. A failure already on screen when another block's
 * retry starts is never held again: retrying one block must not hide the
 * alerts and «Повторить» of the others. A block's own retry restarts its hold.
 */
function useFailureHold(blocks: ReadonlyMap<string, BlockState>): { readonly heldBlockIds: ReadonlySet<string>; readonly noteRetry: (blockId: string) => void } {
  const [releasedIds, setReleasedIds] = useState<ReadonlySet<string>>(() => new Set());
  const timers = useRef(new Map<string, ReturnType<typeof setTimeout>>());
  const isAnyPending = [...blocks.values()].some((block) => block.isPending);
  const failing = [...blocks].filter(([, block]) => hasSharedKindFailure(block)).map(([blockId]) => blockId);
  // A failure that stands while nothing loads is final and stays visible; one that went away is forgotten.
  const settled = isAnyPending ? [...releasedIds].filter((blockId) => failing.includes(blockId)) : failing;
  if (settled.length !== releasedIds.size || settled.some((blockId) => !releasedIds.has(blockId))) setReleasedIds(new Set(settled));
  const stopTimer = useCallback((blockId: string) => {
    const timer = timers.current.get(blockId);
    if (timer !== undefined) clearTimeout(timer);
    timers.current.delete(blockId);
  }, []);
  const noteRetry = useCallback((blockId: string) => {
    stopTimer(blockId);
    setReleasedIds((current) => {
      if (!current.has(blockId)) return current;
      const next = new Set(current);
      next.delete(blockId);
      return next;
    });
  }, [stopTimer]);
  useEffect(() => {
    const running = timers.current;
    for (const blockId of running.keys()) if (!failing.includes(blockId) || !isAnyPending) stopTimer(blockId);
    if (!isAnyPending) return;
    for (const blockId of failing) {
      if (releasedIds.has(blockId) || running.has(blockId)) continue;
      running.set(blockId, setTimeout(() => {
        running.delete(blockId);
        setReleasedIds((current) => new Set(current).add(blockId));
      }, FAILURE_HOLD_MS));
    }
    // `failing` is a fresh array each render; its content is covered by `blocks`.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [blocks, isAnyPending, releasedIds, stopTimer]);
  useEffect(() => { const running = timers.current; return () => { running.forEach((timer) => clearTimeout(timer)); running.clear(); }; }, []);
  const heldBlockIds = new Set<string>();
  if (isAnyPending) for (const blockId of failing) if (!releasedIds.has(blockId)) heldBlockIds.add(blockId);
  return { heldBlockIds, noteRetry };
}

export interface ScreenStatesProps {
  /** Shown instead of the blocks that vote on emptiness once all of them are empty. */
  readonly emptyState: ReactNode;
  /** `FailureView`'s title for the shared failure, e.g. «Отчёты не загрузились». */
  readonly failureTitle: string;
  /**
   * The project's zone (null while the project loads). The bar leaves the zone to the report's meta line, which the
   * screen's own message replaces, so the message carries the zone itself: no period is ever shown without its zone.
   */
  readonly timezone: string | null;
  readonly children: ReactNode;
}

export function ScreenStates({ emptyState, failureTitle, timezone, children }: ScreenStatesProps) {
  const [blocks, setBlocks] = useState<ReadonlyMap<string, BlockState>>(() => new Map());
  const register = useCallback((blockId: string, state: BlockState | null) => setBlocks((current) => {
    if (state === null && !current.has(blockId)) return current;
    const next = new Map(current);
    if (state === null) next.delete(blockId);
    else next.set(blockId, state);
    return next;
  }), []);
  const all = [...blocks.values()];
  const { heldBlockIds, noteRetry } = useFailureHold(blocks);
  const shared = sharedFailure(all);
  const isEmptyShown = shared === null && isWholeScreenEmpty(all);
  const retryAll = () => all.forEach((block) => block.retry());
  const api: ScreenStatesApi = { register, isFailureShown: shared !== null, heldBlockIds, isEmptyShown, noteRetry };
  return <ScreenStatesContext value={api}>
    {shared?.failure == null && !isEmptyShown ? null : <div className="flex flex-col gap-1.5">
      <p className="text-xs text-text-secondary">Часовой пояс: {timezone ?? "…"}</p>
      {shared?.failure == null ? emptyState : <FailureView failure={shared.failure} onRetry={retryAll} isRetrying={all.some((block) => block.isRetrying)} title={failureTitle} />}
    </div>}
    {/* Under the one shared failure the blocks are out of sight, not six «Отчёт не загружен»; the same wrapper always, so nothing remounts and their queries and retries keep running. */}
    <div className={shared === null ? "contents" : "hidden"}>{children}</div>
  </ScreenStatesContext>;
}

/** Keeps its children mounted, so their queries keep running, but out of sight while the screen shows its one empty state. */
export function HiddenWhenScreenEmpty({ children }: { readonly children: ReactNode }) {
  const isEmptyShown = useContext(ScreenStatesContext)?.isEmptyShown ?? false;
  return <div className={isEmptyShown ? "hidden" : "contents"}>{children}</div>;
}

export interface BlockStateInput {
  readonly failure: ReportFailure | null;
  readonly isEmpty: boolean;
  readonly isPending: boolean;
  readonly votesOnEmpty: boolean;
  readonly retry: () => void;
  readonly isRetrying: boolean;
}

/** Tells the screen what this block shows; true flags say the screen already shows it in the block's place. */
export function useScreenStates({ failure, isEmpty, isPending, votesOnEmpty, retry, isRetrying }: BlockStateInput): { readonly isFailureShown: boolean; readonly isFailureHeld: boolean; readonly isEmptyShown: boolean; readonly retry: () => void } {
  const api = useContext(ScreenStatesContext);
  const register = api?.register ?? null;
  const blockId = useId();
  const retryRef = useRef(retry);
  useEffect(() => { retryRef.current = retry; });
  // Primitives and the failure's kind, so an equal state of a new render does not register again.
  const kind = failure?.kind ?? null;
  // A layout effect, so the screen's state is in before the browser paints and a block never shows its own alert for one frame.
  useLayoutEffect(() => {
    if (register === null) return;
    register(blockId, { failure, isEmpty, isPending, votesOnEmpty, retry: () => retryRef.current(), isRetrying });
    return () => register(blockId, null);
    // `failure` is identified by its kind and its retry time, which `FailureView` reads from the first block.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [register, blockId, kind, isEmpty, isPending, votesOnEmpty, isRetrying]);
  return {
    isFailureShown: (api?.isFailureShown ?? false) && kind !== null && SHARED_FAILURE_KINDS.has(kind),
    isFailureHeld: (api?.heldBlockIds.has(blockId) ?? false) && kind !== null && SHARED_FAILURE_KINDS.has(kind),
    isEmptyShown: (api?.isEmptyShown ?? false) && isEmpty,
    // The block's own «Повторить»: a retry is a new attempt, so a hold in force starts over.
    retry: () => { api?.noteRetry(blockId); retry(); },
  };
}

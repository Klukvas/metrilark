"use client";

import { useEffect, useRef, useState } from "react";

import { useAction } from "@/lib/actions/use-action";
import { accessLossOf, ApiError } from "@/lib/api/errors";
import { takeTokenFragment, tokenFailureText } from "@/lib/security/token-fragment";

export type TokenGeneration = {
  readonly token: string | null;
  readonly ready: boolean;
  readonly generation: number;
  readonly signal: AbortSignal;
  readonly isCurrent: () => boolean;
};

/** A token never enters a query key, query cache, router state or storage. */
export function useTokenGeneration(): TokenGeneration {
  const [source, setSource] = useState<TokenGeneration>(() => ({ token: null, ready: false, generation: 0, signal: AbortSignal.abort(), isCurrent: () => false }));
  const captured = useRef<{ readonly token: string | null; readonly controller: AbortController } | null>(null);
  const generation = useRef(0);
  const alive = useRef(false);
  useEffect(() => {
    alive.current = true;
    const activate = (token: string | null) => {
      // Stop transport retries before React can render the replacement form.
      captured.current?.controller.abort();
      const current = ++generation.current;
      const controller = new AbortController();
      captured.current = { token, controller };
      const signal = controller.signal;
      const isCurrent = () => alive.current && generation.current === current && !signal.aborted;
      // Keep server and hydration output identical, including StrictMode replay.
      queueMicrotask(() => { if (isCurrent()) setSource({ token, ready: true, generation: current, signal, isCurrent }); });
    };
    const capture = () => activate(takeTokenFragment(window.location, window.history));
    // StrictMode cleanup aborts work too. Its replay must retain the fragment
    // already consumed from history while creating a fresh, active signal.
    if (captured.current === null) capture();
    else if (captured.current.controller.signal.aborted) activate(captured.current.token);
    const onHashChange = (event: HashChangeEvent) => {
      // Native events may queue behind newer URL changes. Consume only the
      // event for the current address, including an explicit fragment removal.
      if (event.newURL !== "" && event.newURL !== window.location.href) return;
      capture();
    };
    window.addEventListener("hashchange", onHashChange);
    return () => { alive.current = false; captured.current?.controller.abort(); window.removeEventListener("hashchange", onHashChange); };
  }, []);
  return source;
}

/** Lives inside a keyed scenario, so a new fragment also drops all action state. */
export function useTokenAction(source: TokenGeneration) {
  const [token, setToken] = useState(source.token);
  const [hadUnavailableResponse, setHadUnavailableResponse] = useState(false);
  const action = useAction();
  const run = (operation: (token: string, isCurrent: () => boolean) => Promise<void>): Promise<void> => action.run(async () => {
    if (token === null || !source.isCurrent()) return;
    try {
      await operation(token, source.isCurrent);
    } catch (error) {
      if (!source.isCurrent() && accessLossOf(error) === null) return;
      if (source.isCurrent() && error instanceof ApiError && error.status === 503) setHadUnavailableResponse(true);
      // Global access-loss handling still receives errors from outdated work.
      throw error;
    }
  });
  const message = action.error instanceof ApiError
    ? tokenFailureText(action.error.code, hadUnavailableResponse)
    : undefined;
  return { action, token, ready: source.ready, run, message, isCurrent: source.isCurrent, forget: () => setToken(null) };
}

"use client";

import { useEffect, useState } from "react";

import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { useServices } from "@/lib/services";

type Intent = components["schemas"]["GoogleStartRequest"]["intent"];

/**
 * Leaves for Google's consent page. `returnTo` is read at the click; the server
 * checks it again and replaces anything outside the dashboard with `/`.
 */
export function useGoogleStart(intent: Intent, returnTo: () => string) {
  const { api } = useServices();
  const action = useAction();
  // A second start would overwrite the flow cookie while the browser is still leaving.
  const [isLeaving, setLeaving] = useState(false);
  // Back from Google may restore this page as it was left.
  useEffect(() => {
    const restore = (event: PageTransitionEvent) => { if (event.persisted) setLeaving(false); };
    window.addEventListener("pageshow", restore);
    return () => window.removeEventListener("pageshow", restore);
  }, []);
  const start = () => void action.run(async () => {
    const started = unwrap(await api.POST("/auth/google/start", { body: { intent, return_to: returnTo() } }));
    window.location.assign(started.authorization_url);
    setLeaving(true);
  });
  return { action, start, disabled: isLeaving || action.pending || action.remaining > 0 };
}

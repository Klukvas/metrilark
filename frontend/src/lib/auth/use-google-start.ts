"use client";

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
  const start = () => void action.run(async () => {
    const started = unwrap(await api.POST("/auth/google/start", { body: { intent, return_to: returnTo() } }));
    window.location.assign(started.authorization_url);
  });
  return { action, start, disabled: action.pending || action.remaining > 0 };
}

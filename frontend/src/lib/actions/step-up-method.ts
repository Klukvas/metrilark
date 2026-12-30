"use client";

import { useQuery, useQueryClient } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { queryKeys } from "@/lib/query/keys";
import { useServices } from "@/lib/services";

export type StepUpMethod = components["schemas"]["MySignInMethods"]["step_up"];

/**
 * How this account confirms an action. The password is assumed until the server
 * says otherwise: it is the usual case, and the server refuses it anyway where
 * there is none. Asked only where a session is known: a signed-out page has no
 * methods to read, and its 401 would end the page's work.
 */
export function useStepUpMethod(): StepUpMethod {
  const { api } = useServices();
  const isSignedIn = useQueryClient().getQueryData(queryKeys.session()) !== undefined;
  const methods = useQuery({ queryKey: ["step-up-method"], enabled: isSignedIn, retry: false, gcTime: 0, queryFn: async ({ signal }) => unwrap(await api.GET("/me/sign-in-methods", { signal })) });
  const method = methods.data?.step_up;
  return method === "google" || method === "recovery" ? method : "password";
}

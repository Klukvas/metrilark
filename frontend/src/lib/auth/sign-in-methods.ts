"use client";

import { useQuery } from "@tanstack/react-query";

import { unwrap } from "@/lib/api/client";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { useServices } from "@/lib/services";

export type SignInMethods = components["schemas"]["MySignInMethods"];

/** Under the account prefix, so every change of the account reads it again. */
export function useSignInMethods(userId: string) {
  const { api, epoch } = useServices();
  return useQuery({ queryKey: ["account", userId, "sign-in-methods"], retry: false, queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/me/sign-in-methods", { signal }))) });
}

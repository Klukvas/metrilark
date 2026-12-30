"use client";

import { useQuery } from "@tanstack/react-query";

import { GoogleMark } from "@/components/auth/google-mark";
import { AuthFeedback, authPanel } from "@/components/auth/ui";
import { publicSecondaryButtonClass } from "@/components/controls";
import { unwrap } from "@/lib/api/client";
import { googleErrorText } from "@/lib/auth/google-texts";
import { useGoogleStart } from "@/lib/auth/use-google-start";
import { useServices } from "@/lib/services";
import { returnPathFromSearch } from "@/lib/session/return-address";

/**
 * «Продолжить с Google» under the sign-in and registration forms. Nothing is
 * drawn unless the server says the sign-in is on; a failed answer hides it too,
 * since the forms above work without Google. Nothing goes to Google before the click.
 */
export function GoogleSignIn() {
  const { api } = useServices();
  const methods = useQuery({ queryKey: ["auth-methods"], retry: false, queryFn: async ({ signal }) => unwrap(await api.GET("/auth/methods", { signal })) });
  const google = useGoogleStart("sign_in", () => returnPathFromSearch(window.location.search));
  if (methods.data?.google !== true) return null;
  return <div className={`${authPanel} mt-5 border-t border-border pt-5`}>
    <AuthFeedback action={google.action} message={googleErrorText(google.action.error, "sign_in")} />
    <button type="button" onClick={google.start} disabled={google.disabled} className={`${publicSecondaryButtonClass} min-h-12 w-full gap-3 px-4 text-text-primary!`}>
      <GoogleMark />
      Продолжить с Google
    </button>
  </div>;
}

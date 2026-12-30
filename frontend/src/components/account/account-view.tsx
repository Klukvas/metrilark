"use client";

import { useQuery } from "@tanstack/react-query";

import { AccountSafety } from "@/components/account/account-safety";
import { EmailChangeForm, PasswordForm, ProfileForm } from "@/components/account/profile-forms";
import { SecurityEventsSection, SessionsSection } from "@/components/account/security-lists";
import { SignInMethodsSection } from "@/components/account/sign-in-methods";
import { QueryState } from "@/components/management/ui";
import { unwrap } from "@/lib/api/client";
import { useSignInMethods } from "@/lib/auth/sign-in-methods";
import type { components } from "@/lib/api/schema.gen";
import { guardEpoch } from "@/lib/query/epoch";
import { queryKeys } from "@/lib/query/keys";
import { useSession } from "@/lib/queries";
import { useServices } from "@/lib/services";

function AccountContents({ session }: { readonly session: components["schemas"]["CurrentSession"] }) {
  const { api, epoch, queryClient } = useServices();
  const profileKey = ["account", session.user.id, "profile"] as const;
  const profile = useQuery({ queryKey: profileKey, retry: false, queryFn: guardEpoch(epoch, async (signal) => unwrap(await api.GET("/me", { signal }))) });
  const signIn = useSignInMethods(session.user.id);
  const refresh = async () => {
    await Promise.all([
      queryClient.invalidateQueries({ queryKey: ["account", session.user.id] }),
      queryClient.invalidateQueries({ queryKey: queryKeys.session() }),
    ]);
  };
  return <div className="flex max-w-4xl flex-col gap-6">
    <header className="flex flex-col gap-2"><h1 className="text-2xl font-semibold">Аккаунт</h1><p className="text-sm text-text-secondary">Профиль, безопасность и доступ к кабинету</p></header>
    <QueryState query={profile}>{profile.data && <ProfileForm user={profile.data} onChanged={refresh} />}</QueryState>
    <div className="grid grid-cols-1 items-start gap-6 lg:grid-cols-2"><PasswordForm methods={signIn.data} onChanged={refresh} /><EmailChangeForm methods={signIn.data} user={session.user} onChanged={refresh} /></div>
    <SignInMethodsSection query={signIn} onChanged={refresh} />
    <SessionsSection userId={session.user.id} />
    <SecurityEventsSection userId={session.user.id} />
    <AccountSafety organizations={session.organizations} />
  </div>;
}

export function AccountView() {
  const session = useSession();
  return session.data ? <AccountContents session={session.data} /> : null;
}

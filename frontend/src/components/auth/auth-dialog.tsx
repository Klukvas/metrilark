"use client";

import { useEffect, useId, useRef, type KeyboardEvent, type MouseEvent, type RefObject } from "react";

import { LoginForm, RegisterForm, useEmailRequest } from "@/components/auth/forms";
import { GoogleSignIn } from "@/components/auth/google-sign-in";

export type AuthTab = "login" | "register";

const TABS: readonly { readonly id: AuthTab; readonly label: string }[] = [
  { id: "login", label: "Вход" },
  { id: "register", label: "Регистрация" },
];

/** Which tab a key selects; `null` leaves the key to the browser. */
function tabForKey(key: string, current: AuthTab): AuthTab | null {
  switch (key) {
    // Two tabs: either arrow, wrapping around, leads to the other one.
    case "ArrowLeft":
    case "ArrowRight": return current === "login" ? "register" : "login";
    case "Home": return "login";
    case "End": return "register";
    default: return null;
  }
}

function AuthTabs({ tab, idPrefix, onTabChange }: { readonly tab: AuthTab; readonly idPrefix: string; readonly onTabChange: (tab: AuthTab) => void }) {
  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const next = tabForKey(event.key, tab);
    if (next === null) return;
    event.preventDefault();
    if (next !== tab) onTabChange(next);
    event.currentTarget.querySelector<HTMLElement>(`[data-tab="${next}"]`)?.focus();
  };
  return <div role="tablist" aria-label="Доступ к аккаунту" onKeyDown={onKeyDown} className="mb-6 grid grid-cols-2 gap-1">
    {TABS.map(({ id, label }) => <button key={id} type="button" role="tab" id={`${idPrefix}-tab-${id}`} data-tab={id}
      aria-selected={id === tab} aria-controls={`${idPrefix}-panel`} tabIndex={id === tab ? 0 : -1}
      onClick={() => { if (id !== tab) onTabChange(id); }}
      className={`min-h-11 rounded-control px-3 text-[0.9375rem] font-semibold ${id === tab ? "bg-selected text-on-selected" : "text-text-secondary hover:bg-surface-raised"}`}>
      {label}
    </button>)}
  </div>;
}

/** Native modal dialog: the browser contains focus, handles Escape and keeps the page behind out of reach. */
function useModal(fallbackFocusRef: RefObject<HTMLElement | null>) {
  const ref = useRef<HTMLDialogElement>(null);
  useEffect(() => {
    const dialog = ref.current;
    const opener = document.activeElement;
    const fallback = fallbackFocusRef.current;
    dialog?.showModal();
    // `showModal` focuses the first control, «Закрыть»; the form marks the field that should have it instead.
    dialog?.querySelector<HTMLElement>("[data-autofocus]")?.focus();
    return () => {
      dialog?.close();
      // A deep link has no opener: the focus goes to the link that opens the same dialog.
      const target = opener instanceof HTMLElement && opener !== document.body ? opener : fallback;
      target?.focus();
    };
  }, [fallbackFocusRef]);
  return ref;
}

interface AuthDialogProps {
  readonly tab: AuthTab;
  readonly onTabChange: (tab: AuthTab) => void;
  readonly onClose: () => void;
  /** Takes the focus on closing when nothing on the page opened the dialog. */
  readonly fallbackFocusRef: RefObject<HTMLElement | null>;
}

export function AuthDialog({ tab, onTabChange, onClose, fallbackFocusRef }: AuthDialogProps) {
  const ref = useModal(fallbackFocusRef);
  const id = useId();
  const registration = useEmailRequest("register");
  const isLetterSent = tab === "register" && registration.sentTo !== null;
  const isPressOnBackdrop = useRef(false);
  const isBackdrop = (event: MouseEvent<HTMLDialogElement>) => event.target === event.currentTarget;

  return <dialog ref={ref} aria-modal="true" aria-labelledby={isLetterSent ? `${id}-sent` : `${id}-tab-${tab}`}
    onCancel={(event) => { event.preventDefault(); onClose(); }}
    // Both ends of the click must be outside: selecting text in a field may end on the backdrop.
    onMouseDown={(event) => { isPressOnBackdrop.current = isBackdrop(event); }}
    onClick={(event) => { if (isPressOnBackdrop.current && isBackdrop(event)) onClose(); }}
    className="auth-dialog m-auto max-h-[calc(100dvh-1rem)] w-[calc(100%-2rem)] max-w-[27.5rem] overflow-y-auto overscroll-contain rounded-card bg-surface text-text-primary max-[480px]:mb-0 max-[480px]:w-full max-[480px]:max-w-none max-[480px]:rounded-b-none max-[480px]:rounded-t-[1.25rem]">
    <div className="px-8 pb-8 pt-6 max-[480px]:pb-[max(2rem,env(safe-area-inset-bottom))] max-[480px]:pl-[max(1rem,env(safe-area-inset-left))] max-[480px]:pr-[max(1rem,env(safe-area-inset-right))] max-[480px]:pt-3">
      <div className="mb-3 flex items-center justify-between gap-4">
        <p className="text-[1.0625rem] font-bold">Metrilark</p>
        <button type="button" onClick={onClose} aria-label="Закрыть" className="-mr-3 max-[480px]:-mr-2 flex size-11 items-center justify-center rounded-control text-text-secondary hover:bg-surface-raised">
          <svg aria-hidden="true" width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" strokeWidth="1.75" strokeLinecap="round"><path d="M1.5 1.5l13 13M14.5 1.5l-13 13" /></svg>
        </button>
      </div>
      {isLetterSent ? null : <AuthTabs tab={tab} idPrefix={id} onTabChange={onTabChange} />}
      <div {...(isLetterSent ? {} : { role: "tabpanel", id: `${id}-panel`, "aria-labelledby": `${id}-tab-${tab}` })}>
        {tab === "login" ? <LoginForm typedEmail={registration} /> : <RegisterForm request={registration} sentTitleId={`${id}-sent`} />}
      </div>
      {isLetterSent ? null : <GoogleSignIn />}
    </div>
  </dialog>;
}

"use client";

import { useEffect, useRef, useState } from "react";

import { visibleDataString } from "@/components/data/data-text";
import { LiveRegion } from "@/components/live-region";
import { ActionFeedback, secondaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import type { components } from "@/lib/api/schema.gen";
import type { ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { approvePropertyKey, denyPropertyKey } from "@/lib/settings/property-registry";

/**
 * Moderation of one key (4-13 S4): «Одобрить» a key waiting in allowlist
 * mode, «Снять запрет» from a manually denied one, «Запретить» an allowed or
 * waiting one. Both are quick and reversible, so neither asks for the
 * password; a `deleted` key has no action — its name is blocked for good.
 * The caller shows nothing at all to a viewer.
 */

type PropertyKeyInfo = components["schemas"]["PropertyKeyInfo"];
type Policy = components["schemas"]["ProjectSettings"]["property_policy"];

type KeyAction = { readonly kind: "approve"; readonly label: string } | { readonly kind: "deny"; readonly label: string };

/** About two seconds of frames to wait for a step-up dialog to close. */
const DIALOG_WAIT_FRAMES = 120;
/** A closing dialog restores focus in an effect cleanup that may run a frame or two after it leaves the DOM. */
const SETTLE_FRAMES = 3;

/** What a finished action says, by what it did to the key. */
const RESULT_TEXT = {
  approve: (key: string, wasDenied: boolean) => (wasDenied ? `Запрет снят: ${key}.` : `Ключ одобрен: ${key}.`),
  deny: (key: string) => `Ключ запрещён: ${key}.`,
} as const;

export function keyActions(item: PropertyKeyInfo, policy: Policy): readonly KeyAction[] {
  switch (item.status) {
    case "pending_approval":
      return [...(policy === "allowlist" ? [{ kind: "approve", label: "Одобрить" } as const] : []), { kind: "deny", label: "Запретить" }];
    case "denied": return [{ kind: "approve", label: "Снять запрет" }];
    case "allowed": return [{ kind: "deny", label: "Запретить" }];
    case "auto_denied": case "excluded": case "deleted": return [];
  }
}

export function PropertyActions({ project, item, policy }: { readonly project: ProjectRef; readonly item: PropertyKeyInfo; readonly policy: Policy }) {
  const services = useServices();
  const action = useAction();
  const [lastKind, setLastKind] = useState<KeyAction["kind"]>("deny");
  const [result, setResult] = useState("");
  const buttonsRef = useRef<HTMLDivElement>(null);
  // Set before React renders, so a second click in the same tick cannot get past the guard.
  const isRunning = useRef(false);
  // The pending focus check; a newer action or an unmount cancels it so only one loop runs and none outlives the row.
  const focusFrame = useRef(0);
  useEffect(() => () => cancelAnimationFrame(focusFrame.current), []);
  const actions = keyActions(item, policy);
  // A finished action may leave a key with no action; its result is still said.
  if (actions.length === 0 && result === "") return null;
  const isBusy = action.pending || action.remaining > 0;
  /**
   * The pressed button is replaced by the opposite one once the registry is read again: keep the keyboard user on this row.
   * A step-up dialog may still be open when the action succeeds; it gives focus back to its opener when it closes, so the
   * check waits for it (bounded) and only then looks at where focus is.
   */
  const keepFocusInRow = (row: HTMLElement | null, framesLeft = DIALOG_WAIT_FRAMES, settled = 0): void => {
    focusFrame.current = requestAnimationFrame(() => {
      const isDialogOpen = document.querySelector("dialog[open]") !== null;
      if (framesLeft > 0 && (isDialogOpen || settled < SETTLE_FRAMES)) { keepFocusInRow(row, framesLeft - 1, isDialogOpen ? 0 : settled + 1); return; }
      // Only focus that was lost is restored: where the user went meanwhile is theirs.
      const active = document.activeElement;
      if (active !== null && active !== document.body && document.contains(active)) return;
      // A key that ends with no action has no button left: the row itself takes focus, never the page.
      (buttonsRef.current?.querySelector("button") ?? row)?.focus();
    });
  };
  const run = (kind: KeyAction["kind"]) => {
    if (isRunning.current || isBusy) return;
    isRunning.current = true;
    cancelAnimationFrame(focusFrame.current);
    const row = buttonsRef.current?.closest("tr") ?? null;
    setLastKind(kind);
    setResult("");
    const shown = visibleDataString(item.key);
    void action.run(async () => {
      await (kind === "approve" ? approvePropertyKey : denyPropertyKey)(services, project, item.key);
      setResult(kind === "approve" ? RESULT_TEXT.approve(shown, item.status === "denied") : RESULT_TEXT.deny(shown));
      keepFocusInRow(row);
    }).finally(() => { isRunning.current = false; });
  };
  return <div className="relative flex flex-col gap-2">
    <div ref={buttonsRef} className="flex flex-wrap gap-2">{actions.map((entry) => <button key={entry.kind} type="button" className={secondaryButtonClass}
      aria-label={`${entry.label}: ${item.key}`} aria-disabled={isBusy || undefined} onClick={() => run(entry.kind)}>{entry.label}</button>)}</div>
    <LiveRegion message={action.pending ? "Выполняем…" : result} />
    <ActionFeedback action={action} operation={lastKind === "approve" ? "approvePropertyKey" : "denyPropertyKey"} />
  </div>;
}

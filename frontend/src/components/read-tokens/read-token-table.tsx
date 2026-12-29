"use client";

import { useEffect, useRef, useState, type ReactNode } from "react";

import { programmaticFocusClass } from "@/components/controls";
import { formatEventTime } from "@/components/management/organization-queries";
import { ActionFeedback, destructiveButtonClass, Dialog } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { unwrap } from "@/lib/api/client";
import { ApiError } from "@/lib/api/errors";
import { tokenStatus, type ReadToken, type TokenStatus } from "@/lib/read-tokens/token-rules";
import { useServices } from "@/lib/services";

const STATUS_LABELS: Record<TokenStatus, string> = { active: "Действует", revoked: "Отозван", expired: "Истёк" };
const HEADINGS = ["Название", "Начало ключа", "Создан", "Действует до", "Последнее использование", "Статус", "Действия"] as const;
const cellClass = "block min-w-0 px-4 py-2 align-top first:pt-4 last:pb-4 xl:table-cell xl:border-t xl:border-border xl:py-4";

interface TableProps {
  readonly organizationId: string;
  readonly tokens: readonly ReadToken[];
  readonly now: number;
  readonly onRevoked: (tokenId: string) => Promise<void>;
}

/** The team table's layout: cards below `xl`, a table from there on. */
export function ReadTokenTable({ organizationId, tokens, now, onRevoked }: TableProps) {
  return <>
    <p className="text-sm text-text-secondary">Время последнего использования обновляется не чаще раза в час.</p>
    <table role="table" className="block w-full border-separate border-spacing-0 text-left text-sm xl:table">
      <caption className="sr-only">Ваши ключи чтения</caption>
      <thead role="rowgroup" className="sr-only xl:not-sr-only xl:table-header-group"><tr role="row">{HEADINGS.map((heading) => <th key={heading} scope="col" className="px-4 pb-3 font-semibold text-text-secondary">{heading}</th>)}</tr></thead>
      <tbody role="rowgroup" className="grid gap-4 xl:table-row-group">{tokens.map((token, position) => <TokenRow key={token.id} position={position} organizationId={organizationId} token={token} status={tokenStatus(token, now)} onRevoked={onRevoked} />)}</tbody>
    </table>
  </>;
}

/** The heading travels with the cell where the header row is hidden. */
function Cell({ label, children }: { readonly label: string; readonly children: ReactNode }) {
  return <td role="cell" className={`${cellClass} tabular-nums`}><span className="text-text-secondary xl:hidden">{label}: </span>{children}</td>;
}

const Moment = ({ value }: { readonly value: string }) => <time dateTime={value}>{formatEventTime(value)}</time>;

type RowProps = Pick<TableProps, "organizationId" | "onRevoked"> & { readonly token: ReadToken; readonly status: TokenStatus; readonly position: number };

function TokenRow({ organizationId, token, status, position, onRevoked }: RowProps) {
  const [confirming, setConfirming] = useState(false);
  const [revokedHere, setRevokedHere] = useState(false);
  const nameRef = useRef<HTMLHeadingElement>(null);
  const isRevokedHere = revokedHere && status === "revoked";
  // The button that opened the dialog leaves with the revoked row, and the reread list may move the row.
  useEffect(() => { if (isRevokedHere) nameRef.current?.focus(); }, [isRevokedHere, position]);
  const revoked = async () => {
    setConfirming(false);
    setRevokedHere(true);
    await onRevoked(token.id);
  };
  return <tr role="row" className="grid min-w-0 rounded-card border border-border bg-surface xl:table-row xl:rounded-none xl:border-0">
    <td role="cell" className={cellClass}><h2 ref={nameRef} tabIndex={-1} className={`font-semibold [overflow-wrap:anywhere] ${programmaticFocusClass}`}>{token.name}</h2></td>
    <Cell label="Начало ключа"><span className="font-mono">{token.display_prefix}…</span></Cell>
    <Cell label="Создан"><Moment value={token.created_at} /></Cell>
    <Cell label="Действует до"><Moment value={token.expires_at} /></Cell>
    <Cell label="Последнее использование">{token.last_used_at === null ? "ещё не использовался" : <Moment value={token.last_used_at} />}</Cell>
    <Cell label="Статус">{STATUS_LABELS[status]}</Cell>
    <td role="cell" className={cellClass}>
      {status === "active" && <button type="button" className={destructiveButtonClass} aria-label={`Отозвать ключ «${token.name}»`} onClick={() => setConfirming(true)}>Отозвать</button>}
      {isRevokedHere && <p role="status" className="sr-only">Ключ «{token.name}» отозван.</p>}
      {confirming && <RevokeDialog organizationId={organizationId} token={token} onClose={() => setConfirming(false)} onRevoked={revoked} />}
    </td>
  </tr>;
}

function RevokeDialog({ organizationId, token, onClose, onRevoked }: { readonly organizationId: string; readonly token: ReadToken; readonly onClose: () => void; readonly onRevoked: () => Promise<void> }) {
  const { api } = useServices();
  const action = useAction();
  const revoke = () => void action.run(async () => {
    try {
      unwrap(await api.DELETE("/v1/orgs/{org_id}/read-tokens/{token_id}", { params: { path: { org_id: organizationId, token_id: token.id } } }));
    } catch (error) {
      // 404: already gone (the janitor removed it), so only the list on screen is stale.
      if (!(error instanceof ApiError && error.status === 404)) throw error;
    }
    await onRevoked();
  });
  return <Dialog title={`Отозвать ключ «${token.name}»?`} onClose={onClose}>
    <div className="space-y-4">
      <p>Отзыв нельзя отменить. Программа с этим ключом потеряет доступ к отчётам со следующего запроса.</p>
      <ActionFeedback action={action} operation="revokeReadToken" />
      <button type="button" className={destructiveButtonClass} disabled={action.pending || action.remaining > 0} onClick={revoke}>Подтвердить отзыв ключа</button>
    </div>
  </Dialog>;
}

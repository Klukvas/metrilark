"use client";

import Link from "next/link";
import { useEffect, useId, useRef, useState } from "react";

import { DataText } from "@/components/data/data-text";
import { projectSettingsHref } from "@/components/integration/integration-warnings";
import { clockTime, ServerTokenPanel } from "@/components/integration/server-token";
import { ActionFeedback, inputClass, primaryButtonClass, secondaryButtonClass } from "@/components/management/ui";
import { useReportDeleting } from "@/components/reports/lifecycle-gate";
import { useAction } from "@/lib/actions/use-action";
import { isHostname } from "@/lib/integration/contract-patterns";
import { diagnosticUrl, openDiagnosticSite, type DiagnosticUrl } from "@/lib/integration/diagnostic-link";
import type { IngestOrigin } from "@/lib/integration/ingest-origin";
import { issueDiagnosticToken, type DiagnosticSourceClass, type DiagnosticToken } from "@/lib/integration/integration-queries";
import type { ProjectScope } from "@/lib/query/keys";
import { classifyReportFailure } from "@/lib/reports/report-failure";
import type { Diagnostics } from "@/lib/reports/types";
import { useServices } from "@/lib/services";

/**
 * The diagnostic check of the connection screen (4-03 S4). A token is a
 * one-time secret (4-03 R11): the browser token goes straight into the
 * `#mlk_diag` link opened from script and is never rendered; the server token
 * is shown once and only for the scope it was issued for, so changing the
 * environment or project drops it. Without project domains no link is built
 * (R7). Both kinds share one action: one request at a time and one cooldown
 * for the project's limit of 20 tokens an hour.
 */

type ReasonCode = NonNullable<Diagnostics["reason_code"]>;

/** R12: the reason in words; the code stays on a second line for support. */
const TOKEN_REASONS: Partial<Record<ReasonCode, string>> = {
  diagnostic_token_expired: "Срок токена истёк.",
  diagnostic_token_exhausted: "Токен принял 10 событий.",
  diagnostic_token_replaced: "Выдан новый токен, прежний погашен.",
  diagnostic_token_mismatch: "Токен другой среды.",
};

const SOURCE_LABELS: Readonly<Record<DiagnosticSourceClass, string>> = { public_browser: "Браузер", trusted_server: "Сервер" };

/** A value that belongs to the scope it was issued for. */
interface Scoped<T> {
  readonly scopeKey: string;
  readonly value: T;
}

interface DiagnosticCheckProps {
  readonly scope: ProjectScope;
  /** Owner or admin: may issue tokens. */
  readonly canManage: boolean;
  /** The project's domains (`useProjectDomains`); undefined while loading. */
  readonly domains: readonly string[] | undefined;
  readonly diagnostics: Diagnostics | undefined;
  readonly timezone: string;
  readonly ingestOrigin: IngestOrigin | null;
  /** The domains could not be loaded: offer a repeat instead of waiting for them forever. */
  readonly onRetryDomains?: (() => void) | undefined;
}

const scopeKeyOf = (scope: ProjectScope): string => `${scope.organizationId}/${scope.projectId}/${scope.environment}`;

export function DiagnosticCheck({ scope, canManage, domains, diagnostics, timezone, ingestOrigin, onRetryDomains }: DiagnosticCheckProps) {
  const titleId = useId();
  const services = useServices();
  const action = useAction();
  const scopeKey = scopeKeyOf(scope);
  const currentScopeKey = useRef(scopeKey);
  useEffect(() => { currentScopeKey.current = scopeKey; }, [scopeKey]);
  const validDomains = (domains ?? []).filter(isHostname);
  const [chosenDomain, setChosenDomain] = useState<string | null>(null);
  const domain = chosenDomain !== null && validDomains.includes(chosenDomain) ? chosenDomain : validDomains[0];
  const [openedLink, setOpenedLink] = useState<Scoped<DiagnosticUrl> | null>(null);
  const [serverToken, setServerToken] = useState<Scoped<DiagnosticToken> | null>(null);
  const [isLinkBroken, setIsLinkBroken] = useState(false);
  // Another environment or project: forget what was issued for the previous one at once.
  if (openedLink !== null && openedLink.scopeKey !== scopeKey) setOpenedLink(null);
  if (serverToken !== null && serverToken.scopeKey !== scopeKey) setServerToken(null);
  const failure = action.error === null ? null : classifyReportFailure(action.error, { receivedAt: 0, isOnline: true });
  useReportDeleting(failure?.kind === "deleting" ? failure : null);

  const issue = (sourceClass: DiagnosticSourceClass, linkDomain?: string) => void action.run(async () => {
    const issuedFor = scopeKey;
    setIsLinkBroken(false);
    const token = await issueDiagnosticToken(services, scope, sourceClass);
    if (currentScopeKey.current !== issuedFor) return;
    if (sourceClass === "trusted_server") { setServerToken({ scopeKey: issuedFor, value: token }); return; }
    const url = linkDomain === undefined ? null : diagnosticUrl(linkDomain, token.token);
    if (url === null) { setIsLinkBroken(true); return; }
    openDiagnosticSite(url);
    setOpenedLink({ scopeKey: issuedFor, value: url });
  });

  const hasTokenReason = diagnostics?.reason_code != null && TOKEN_REASONS[diagnostics.reason_code] !== undefined;
  const issueLabel = hasTokenReason ? "Выдать новый токен" : "Выдать токен";
  const isBlocked = action.pending || action.remaining > 0;
  return <section className="report-panel flex flex-col gap-4" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading mb-0">Проверка подключения</h2>
    <p className="text-sm text-text-secondary">Токен проверки действует 15 минут и принимает 10 событий. События проверки не входят в отчёты.</p>
    {diagnostics ? <TokenReason reasonCode={diagnostics.reason_code ?? null} canManage={canManage} /> : null}
    {diagnostics?.active_checks.length ? <ul className="flex flex-col gap-1 text-sm">{diagnostics.active_checks.map((check) =>
      <li key={check.source_class}>{SOURCE_LABELS[check.source_class]}: ждём событие до {clockTime(check.expires_at, timezone)}.</li>)}</ul> : null}
    {!canManage ? <p className="text-sm text-text-secondary">Проверку запускает администратор.</p> : <>
      <div className="flex flex-col gap-2"><h3 className="text-sm font-semibold">Браузер</h3>
        <BrowserIssue scope={scope} domains={domains} onRetryDomains={onRetryDomains} validDomains={validDomains} domain={domain} onChooseDomain={setChosenDomain}
          label={`${issueLabel} и открыть сайт`} isBlocked={isBlocked} onIssue={() => issue("public_browser", domain)} />
        {openedLink?.scopeKey === scopeKey ? <div className="flex flex-wrap items-center gap-3 text-sm">
          <p>Сайт открыт в новой вкладке. Если вкладка не появилась, разрешите всплывающие окна.</p>
          <button type="button" className={secondaryButtonClass} onClick={() => openDiagnosticSite(openedLink.value)}>Открыть сайт ещё раз</button>
        </div> : null}
        {isLinkBroken ? <p role="alert" className="text-sm text-danger">Не удалось построить ссылку проверки. Выдайте токен ещё раз.</p> : null}
      </div>
      <div className="flex flex-col gap-2"><h3 className="text-sm font-semibold">Сервер</h3>
        <button type="button" className={`${secondaryButtonClass} self-start`} disabled={isBlocked} onClick={() => issue("trusted_server")}>{issueLabel} для сервера</button>
        {serverToken?.scopeKey === scopeKey ? <ServerTokenPanel token={serverToken.value} ingestOrigin={ingestOrigin} timezone={timezone} onHide={() => setServerToken(null)} /> : null}
      </div>
      <ActionFeedback action={action} operation="createDiagnosticToken" />
    </>}
  </section>;
}

function TokenReason({ reasonCode, canManage }: { readonly reasonCode: ReasonCode | null; readonly canManage: boolean }) {
  const text = reasonCode === null ? undefined : TOKEN_REASONS[reasonCode];
  if (reasonCode === null || text === undefined) return null;
  return <div className="flex flex-col gap-1 rounded-control border border-warning bg-warning-subtle p-3 text-sm">
    <p className="font-semibold">{text}</p>
    <p>{canManage ? "Выдайте новый токен и повторите проверку." : "Новый токен выдаёт администратор."}</p>
    <p className="text-xs text-text-secondary">Код причины: <code><DataText value={reasonCode} /></code></p>
  </div>;
}

interface BrowserIssueProps {
  readonly scope: ProjectScope;
  readonly domains: readonly string[] | undefined;
  readonly onRetryDomains: (() => void) | undefined;
  readonly validDomains: readonly string[];
  readonly domain: string | undefined;
  readonly onChooseDomain: (domain: string) => void;
  readonly label: string;
  readonly isBlocked: boolean;
  readonly onIssue: () => void;
}

/** The browser token needs a project domain to open: none means no link at all (R7). */
function BrowserIssue({ scope, domains, onRetryDomains, validDomains, domain, onChooseDomain, label, isBlocked, onIssue }: BrowserIssueProps) {
  const selectId = useId();
  if (domains === undefined && onRetryDomains !== undefined) return <div role="alert" className="flex flex-wrap items-center gap-3 text-sm">
    <p>Не удалось загрузить домены проекта, поэтому ссылку проверки открыть нельзя.</p>
    <button type="button" className={secondaryButtonClass} onClick={onRetryDomains}>Повторить</button>
  </div>;
  if (domains === undefined) return <p className="text-sm text-text-secondary">Загружаем домены проекта…</p>;
  if (domain === undefined) return <div className="flex flex-col gap-1 text-sm">
    <p>Добавьте домен проекта, чтобы открыть сайт для проверки.</p>
    <Link className="self-start underline" href={projectSettingsHref(scope)}>Добавить домен</Link>
  </div>;
  return <div className="flex flex-col gap-2">
    {validDomains.length > 1
      ? <div className="flex flex-col gap-1.5"><label htmlFor={selectId} className="text-sm font-semibold">Домен сайта</label>
        <select id={selectId} className={inputClass} value={domain} onChange={(event) => onChooseDomain(event.target.value)}>{validDomains.map((item) => <option key={item} value={item}>{item}</option>)}</select></div>
      : <p className="text-sm">Откроется сайт {domain} со ссылкой проверки.</p>}
    <button type="button" className={`${primaryButtonClass} self-start`} disabled={isBlocked} onClick={onIssue}>{label}</button>
  </div>;
}

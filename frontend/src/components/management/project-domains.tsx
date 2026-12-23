"use client";

import { useId, useRef, useState, type FormEvent } from "react";

import { DataText } from "@/components/data/data-text";
import { ActionFeedback, inputClass, panelClass, primaryButtonClass, QueryState, secondaryButtonClass } from "@/components/management/ui";
import { useAction } from "@/lib/actions/use-action";
import { ApiError } from "@/lib/api/errors";
import type { components } from "@/lib/api/schema.gen";
import { useEnvironments } from "@/lib/integration/integration-queries";
import type { ProjectRef } from "@/lib/query/keys";
import { useServices } from "@/lib/services";
import { useFocusAdded } from "@/lib/ui/use-focus-added";
import { domainError, MAX_DOMAINS } from "@/lib/settings/domain-draft";
import { updateProjectSettings, useProjectSettings, type VersionedSettings } from "@/lib/settings/settings-queries";

/**
 * The project's domains (4-02 S8, R11): saved whole with `If-Match` through
 * `updateProjectSettings`. A 412 rereads the settings and keeps what was typed
 * so it can be saved again on top of them; a 428 is an error of the form; the
 * API's `/domains/<i>` errors stay with the domain they were about. The
 * hostname filter itself is switched in the environments block — here only
 * the warning that it does nothing without domains (ADR-0004 п. 9).
 */

type Environment = components["schemas"]["Environment"];

interface DomainRow {
  readonly key: string;
  readonly value: string;
}

/** What the last submit checked: the rows' keys in that order, and the form's own errors by key. */
interface Submitted {
  readonly keys: readonly string[];
  readonly errors: Readonly<Record<string, string>>;
}

const NOTHING_SUBMITTED: Submitted = { keys: [], errors: {} };

const isVersionConflict = (error: unknown): boolean => error instanceof ApiError && error.code === "version_conflict";

/** The same domains in the same order: saving them would only raise `config_version`. */
const isSameList = (domains: readonly string[], saved: readonly string[]): boolean =>
  domains.length === saved.length && domains.every((domain, index) => domain === saved[index]);

type SaveStatus = "saved" | "unchanged";
const SAVE_STATUS_TEXT: Readonly<Record<SaveStatus, string>> = { saved: "Домены сохранены.", unchanged: "Изменений нет." };

function FilterWarning({ environments, domainCount }: { readonly environments: readonly Environment[]; readonly domainCount: number }) {
  const filtered = environments.filter((item) => item.hostname_filter_enabled).map((item) => item.name);
  if (domainCount > 0 || filtered.length === 0) return null;
  const where = filtered.length === 1 ? `в среде ${filtered.join("")}` : `в средах ${filtered.join(", ")}`;
  return <p className="rounded-control border border-warning bg-warning-subtle p-3 text-sm">Нет доменов — фильтр hostname не действует {where}.</p>;
}

function SavedDomains({ domains }: { readonly domains: readonly string[] }) {
  if (domains.length === 0) return <p className="text-sm text-text-secondary">Доменов пока нет.</p>;
  return <ul className="flex flex-col gap-1 text-sm">{domains.map((domain) => <li key={domain}><DataText value={domain} className="[overflow-wrap:anywhere]" /></li>)}</ul>;
}

function DomainField({ row, number, error, onChange, onRemove }: {
  readonly row: DomainRow; readonly number: number; readonly error: string | undefined; readonly onChange: (value: string) => void; readonly onRemove: () => void;
}) {
  const id = useId();
  return <li className="flex flex-wrap items-end gap-2">
    <div className="flex min-w-0 flex-1 basis-56 flex-col gap-1.5">
      <label htmlFor={id} className="text-sm font-semibold">Домен {number}</label>
      <input id={id} className={inputClass} value={row.value} autoComplete="off" spellCheck={false} placeholder="example.com" onChange={(event) => onChange(event.target.value)}
        aria-invalid={error ? true : undefined} aria-describedby={error ? `${id}-error` : undefined} />
      {error ? <p id={`${id}-error`} className="text-sm text-danger">{error}</p> : null}
    </div>
    <button type="button" className={secondaryButtonClass} onClick={onRemove}>Удалить{" "}<span className="sr-only">домен {number}</span></button>
  </li>;
}

function DomainsForm({ project, versioned }: { readonly project: ProjectRef; readonly versioned: VersionedSettings }) {
  const services = useServices();
  const action = useAction();
  const nextKey = useRef(0);
  const { listRef, focusAdded } = useFocusAdded<HTMLUListElement>();
  const saved = versioned.settings.domains;
  // Null until the first edit: the form shows what is saved, also after a reread.
  const [edited, setEdited] = useState<readonly DomainRow[] | null>(null);
  const [submitted, setSubmitted] = useState<Submitted>(NOTHING_SUBMITTED);
  const [status, setStatus] = useState<SaveStatus | null>(null);
  const rows = edited ?? saved.map((value, index) => ({ key: `saved-${index}`, value }));
  const edit = (next: readonly DomainRow[]) => { setEdited(next); setStatus(null); };
  const add = () => { nextKey.current += 1; edit([...rows, { key: `added-${nextKey.current}`, value: "" }]); focusAdded(); };
  const errorOf = (row: DomainRow): string | undefined => {
    const at = submitted.keys.indexOf(row.key);
    return at < 0 ? undefined : submitted.errors[row.key] ?? action.fieldError(`domains/${at}`);
  };

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    const errors = Object.fromEntries(rows.flatMap((row) => {
      const error = domainError(row.value);
      return error === undefined ? [] : [[row.key, error] as const];
    }));
    setSubmitted({ keys: rows.map((row) => row.key), errors });
    if (Object.keys(errors).length > 0) return;
    const domains = rows.map((row) => row.value.trim());
    if (isSameList(domains, saved)) {
      setEdited(null);
      setStatus("unchanged");
      return;
    }
    void action.run(async () => {
      await updateProjectSettings(services, project, versioned.etag, { domains });
      setEdited(null);
      setStatus("saved");
    });
  };

  const isFull = rows.length >= MAX_DOMAINS;
  return <form noValidate className="flex flex-col gap-3" onSubmit={submit}>
    {rows.length === 0 ? <p className="text-sm text-text-secondary">Доменов пока нет.</p>
      : <ul ref={listRef} className="flex flex-col gap-3">{rows.map((row, index) => <DomainField key={row.key} row={row} number={index + 1} error={errorOf(row)}
        onChange={(value) => edit(rows.map((item) => (item.key === row.key ? { ...item, value } : item)))} onRemove={() => edit(rows.filter((item) => item.key !== row.key))} />)}</ul>}
    <div className="flex flex-wrap items-center gap-3">
      <button type="button" className={secondaryButtonClass} disabled={isFull} onClick={add}>Добавить домен</button>
      {isFull ? <p className="text-sm text-text-secondary">Не больше {MAX_DOMAINS} доменов.</p> : null}
    </div>
    <ActionFeedback action={action} operation="updateProjectSettings" />
    {isVersionConflict(action.error) && edited !== null
      ? <p className="text-sm">Сейчас сохранено: {saved.length === 0 ? "доменов нет" : saved.join(", ")}.</p> : null}
    {status === null ? null : <p role="status" className="text-sm">{SAVE_STATUS_TEXT[status]}</p>}
    <button type="submit" className={`${primaryButtonClass} self-start`} disabled={action.pending || action.remaining > 0}>Сохранить домены</button>
  </form>;
}

export function ProjectDomains({ project, canManage }: { readonly project: ProjectRef; readonly canManage: boolean }) {
  const titleId = useId();
  const settings = useProjectSettings(project);
  const environments = useEnvironments(project);
  const versioned = settings.data;
  return <section aria-labelledby={titleId} className={panelClass}>
    <h2 id={titleId} className="text-xl font-semibold">Домены</h2>
    <p className="text-sm text-text-secondary">Домены сайта, поддомены входят. По ним работают фильтр hostname и правило внутреннего referrer.</p>
    {versioned === undefined ? null : <FilterWarning environments={environments.data?.items ?? []} domainCount={versioned.settings.domains.length} />}
    <QueryState query={settings}>
      {versioned === undefined ? null : canManage ? <DomainsForm project={project} versioned={versioned} /> : <SavedDomains domains={versioned.settings.domains} />}
    </QueryState>
    {canManage ? null : <p className="text-xs text-text-secondary">Домены и часовой пояс меняют владелец и администраторы.</p>}
  </section>;
}

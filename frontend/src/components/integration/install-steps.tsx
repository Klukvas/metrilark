"use client";

import { useId, useRef, type KeyboardEvent } from "react";

import { SnippetBlock } from "@/components/integration/snippet-block";
import { PreviousPublicId, PublicIdRotation } from "@/components/management/public-id-rotation";
import { ErrorBlock } from "@/components/states";
import type { IngestOrigin } from "@/lib/integration/ingest-origin";
import { useEnvironments, type Environment } from "@/lib/integration/integration-queries";
import { buildSnippet, STACKS, type Stack } from "@/lib/integration/snippets";
import type { ProjectScope } from "@/lib/query/keys";

/**
 * The customer's steps «среда → стек → инструкция» (4-03 S3). The environment
 * is the one of the screen's `ContextBar`; the stack comes from the URL
 * (`stack=`, 4-03 R9) through `stack`/`onStackChange`. Browser snippets carry
 * the environment's public id only: no backend key, no diagnostic token.
 */

const STACK_LABELS: Readonly<Record<Stack, string>> = { js: "Обычный JS", nextjs: "Next.js", server: "Сервер (Node)" };
const ENVIRONMENT_LABELS = { production: "Production", staging: "Staging" } as const;

interface InstallStepsProps {
  readonly scope: ProjectScope;
  readonly stack: Stack;
  readonly onStackChange: (stack: Stack) => void;
  /** Null when the ingest origin is not configured: the instruction then says so instead of a snippet. */
  readonly ingestOrigin: IngestOrigin | null;
  /** Owner or admin: may rotate the public id. */
  readonly canManage: boolean;
}

export function InstallSteps({ scope, stack, onStackChange, ingestOrigin, canManage }: InstallStepsProps) {
  const titleId = useId();
  return <section className="report-panel" aria-labelledby={titleId}>
    <h2 id={titleId} className="report-heading">Как подключить события</h2>
    <ol className="flex flex-col gap-6">
      <li className="flex flex-col gap-2"><h3 className="text-sm font-semibold">1. Среда</h3>
        <p className="text-sm">Инструкция для среды {ENVIRONMENT_LABELS[scope.environment]}. Среду меняет переключатель вверху экрана.</p>
        <p className="text-sm text-text-secondary">production — рабочий трафик, staging — проверка установки. У каждой среды свой публичный идентификатор.</p>
      </li>
      <li className="flex flex-col gap-2"><h3 className="text-sm font-semibold">2. Стек</h3><StackPicker stack={stack} onChange={onStackChange} /></li>
      <li className="flex flex-col gap-3"><h3 className="text-sm font-semibold">3. Инструкция</h3>
        <Instruction scope={scope} stack={stack} ingestOrigin={ingestOrigin} canManage={canManage} />
      </li>
    </ol>
  </section>;
}

const NEXT_KEYS: ReadonlySet<string> = new Set(["ArrowRight", "ArrowDown"]);
const PREVIOUS_KEYS: ReadonlySet<string> = new Set(["ArrowLeft", "ArrowUp"]);

/** The stack index a key moves to from `index`, or null for any other key (WAI-ARIA radio group: arrows wrap). */
function movedIndex(key: string, index: number): number | null {
  if (NEXT_KEYS.has(key)) return (index + 1) % STACKS.length;
  if (PREVIOUS_KEYS.has(key)) return (index - 1 + STACKS.length) % STACKS.length;
  if (key === "Home") return 0;
  if (key === "End") return STACKS.length - 1;
  return null;
}

/** A radio group with a roving tab stop: selection follows focus, as with native radios. */
function StackPicker({ stack, onChange }: { readonly stack: Stack; readonly onChange: (stack: Stack) => void }) {
  const radios = useRef<(HTMLButtonElement | null)[]>([]);
  const onKeyDown = (event: KeyboardEvent<HTMLButtonElement>, index: number) => {
    const target = movedIndex(event.key, index);
    const next = target === null ? undefined : STACKS[target];
    if (target === null || next === undefined) return;
    event.preventDefault();
    onChange(next);
    radios.current[target]?.focus();
  };
  return <div role="radiogroup" aria-label="Стек сайта" className="flex flex-wrap gap-2">
    {STACKS.map((item, index) => {
      const isChecked = item === stack;
      return <button key={item} ref={(element) => { radios.current[index] = element; }} type="button" role="radio" aria-checked={isChecked} tabIndex={isChecked ? 0 : -1}
        onClick={() => onChange(item)} onKeyDown={(event) => onKeyDown(event, index)}
        className={`min-h-11 rounded-control border px-4 text-sm ${isChecked ? "border-selected-indicator bg-selected font-semibold text-on-selected" : "border-control-border bg-surface"}`}>{STACK_LABELS[item]}</button>;
    })}
  </div>;
}

/** Shown in place of a snippet when the web process has no `METRILARK_INGEST_ORIGIN` (4-03 S7). */
export const INGEST_NOT_CONFIGURED = "Адрес приёма событий не настроен, поэтому код установки сейчас недоступен. Статус и проверка подключения работают. Напишите в поддержку Metrilark.";

function Instruction({ scope, stack, ingestOrigin, canManage }: { readonly scope: ProjectScope; readonly stack: Stack; readonly ingestOrigin: IngestOrigin | null; readonly canManage: boolean }) {
  const environments = useEnvironments(scope);
  const label = `Код для стека ${STACK_LABELS[stack]}`;
  const notConfigured = <p className="text-sm text-text-secondary">{INGEST_NOT_CONFIGURED}</p>;
  if (stack === "server") {
    if (ingestOrigin === null) return notConfigured;
    const snippet = buildSnippet("server", { publicId: "", ingestOrigin });
    return snippet ? <SnippetBlock key={stack} snippet={snippet} label={label} /> : null;
  }
  if (environments.isPending) return <p aria-busy="true" className="text-sm text-text-secondary">Загружаем публичный идентификатор…</p>;
  if (environments.isError) return <ErrorBlock context="general" error={environments.error} onRetry={() => void environments.refetch()} />;
  const environment = environments.data.items.find((item) => item.name === scope.environment);
  if (environment && ingestOrigin === null) return <><PublicIdPanel scope={scope} environment={environment} canManage={canManage} />{notConfigured}</>;
  const snippet = environment && ingestOrigin ? buildSnippet(stack, { publicId: environment.public_id, ingestOrigin }) : null;
  if (!environment || !snippet) return <p role="alert" className="text-sm text-danger">Публичный идентификатор среды недоступен. Повторите загрузку позже.</p>;
  return <>
    <PublicIdPanel scope={scope} environment={environment} canManage={canManage} />
    <SnippetBlock key={stack} snippet={snippet} label={label} />
  </>;
}

function PublicIdPanel({ scope, environment, canManage }: { readonly scope: ProjectScope; readonly environment: Environment; readonly canManage: boolean }) {
  return <div className="flex flex-col gap-2">
    <p className="text-sm">Публичный идентификатор среды — он уже вставлен в код ниже:</p>
    <p data-testid="environment-public-id" className="break-all font-mono text-sm">{environment.public_id}</p>
    <PreviousPublicId environment={environment} />
    {canManage
      ? <div className="flex flex-wrap gap-3"><PublicIdRotation project={scope} environment={environment} /></div>
      : <p className="text-sm text-text-secondary">Идентификатор не секретный; сменить его может owner или admin.</p>}
  </div>;
}

"use client";

import { useEffect, useId, useState, type FormEvent } from "react";

import { utf8Length } from "@/lib/reports/filter-groups";
import { MAX_SEARCH_BYTES } from "@/lib/url/report-state";

/**
 * The server-side `search` of a breakdown (D16): what is typed goes to the URL
 * 300 ms after the last keystroke or at once on Enter, so Back/Forward bring
 * the search back with the screen. One search is one history entry: the first
 * value sent while typing adds it, later values replace it, and the next entry
 * starts after Enter, leaving the box or a URL change from outside. A value
 * over 512 bytes is not sent.
 */

export const SEARCH_DELAY_MS = 300;

/** How a sent value enters the browser history. */
export type SearchHistory = "push" | "replace";

export interface ReportSearchProps {
  /** `search` of the URL, "" without one. */
  readonly search: string;
  readonly onSearch: (search: string, history: SearchHistory) => void;
}

const isSendable = (value: string): boolean => utf8Length(value) <= MAX_SEARCH_BYTES;

export function ReportSearch({ search, onSearch }: ReportSearchProps) {
  const inputId = useId();
  const hintId = useId();
  const errorId = useId();
  const [draft, setDraft] = useState(search);
  // The URL value the draft last followed, and the value this box last sent to the URL.
  const [seen, setSeen] = useState(search);
  const [sent, setSent] = useState(search);
  // This search already has its history entry: the next values replace it.
  const [hasEntry, setHasEntry] = useState(false);
  if (search !== seen) {
    setSeen(search);
    // Our own answer arriving keeps what was typed since; Back/Forward replace it.
    if (search !== sent) { setSent(search); setDraft(search); setHasEntry(false); }
  }
  const isTooLong = !isSendable(draft);
  const history: SearchHistory = hasEntry ? "replace" : "push";

  useEffect(() => {
    if (draft === sent || !isSendable(draft)) return;
    const timer = setTimeout(() => { setSent(draft); setHasEntry(true); onSearch(draft, history); }, SEARCH_DELAY_MS);
    return () => clearTimeout(timer);
  }, [draft, sent, history, onSearch]);

  const submit = (event: FormEvent<HTMLFormElement>) => {
    event.preventDefault();
    // Enter finishes this search: what is typed next is a new one.
    setHasEntry(false);
    if (draft === sent || !isSendable(draft)) return;
    setSent(draft);
    onSearch(draft, history);
  };

  return <form role="search" aria-label="Поиск по значениям" onSubmit={submit} className="flex min-w-0 flex-col gap-1">
    <label htmlFor={inputId} className="text-xs text-text-secondary">Поиск по значениям</label>
    <input id={inputId} type="search" value={draft} onChange={(event) => setDraft(event.target.value)} onBlur={() => setHasEntry(false)} autoComplete="off" spellCheck={false}
      aria-invalid={isTooLong || undefined} aria-describedby={isTooLong ? `${hintId} ${errorId}` : hintId}
      className="min-h-11 w-full max-w-md rounded-control border border-control-border bg-surface px-2 text-sm" />
    <p id={hintId} className="text-xs text-text-secondary">Без учёта регистра; ищет только среди значений с названием.</p>
    {isTooLong ? <p id={errorId} role="alert" className="text-sm text-danger">Запрос длиннее {MAX_SEARCH_BYTES} байт — сократите его.</p> : null}
  </form>;
}

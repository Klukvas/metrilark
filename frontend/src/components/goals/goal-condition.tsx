import { DataText } from "@/components/data/data-text";
import type { StepMatch } from "@/lib/goals/goal-draft";

/**
 * A goal's condition in words: «Просмотр страницы /pricing», «Событие signup ·
 * браузер», «Событие invoice.paid · подтверждено сервером». Paths and names
 * are data and go through `DataText`.
 */
export function GoalCondition({ match }: { readonly match: StepMatch }) {
  if (match.type === "pageview") return <span>Просмотр страницы <DataText value={match.path ?? ""} className="[overflow-wrap:anywhere]" /></span>;
  const source = match.source_class === "trusted_server" ? "подтверждено сервером" : "браузер";
  return <span>Событие <DataText value={match.name ?? ""} className="[overflow-wrap:anywhere]" /> · {source}</span>;
}

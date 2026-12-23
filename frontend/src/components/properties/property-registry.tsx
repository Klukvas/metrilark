"use client";

import { useId, useState } from "react";

import { programmaticFocusRingClass } from "@/components/controls";
import { DataText } from "@/components/data/data-text";
import { HIT_AREA_CONTROL_CLASS, HitArea } from "@/components/data/hit-area";
import { ScrollRegion } from "@/components/data/scroll-region";
import { panelClass, QueryState, destructiveButtonClass } from "@/components/management/ui";
import { PropertyActions } from "@/components/properties/property-actions";
import { PropertyDeletionDialog } from "@/components/properties/property-deletion-dialog";
import { PropertyDeletionStatus } from "@/components/properties/property-deletion-status";
import { PropertyKeyHoldBanner } from "@/components/properties/property-key-hold-banner";
import type { components } from "@/lib/api/schema.gen";
import type { ProjectScope } from "@/lib/query/keys";
import { canManage, useOrganizationRole } from "@/lib/session/project-role";
import { markDeletion } from "@/lib/settings/deletion-param";
import { usePropertyKeys, useProjectSettings } from "@/lib/settings/settings-queries";
import {
  FLAG_LABELS, MAX_DELETION_KEYS, registryCount, registryDateTime, registryRange, removedKeyLabel, STATUS_LABELS, VALUE_TYPE_LABELS,
} from "@/lib/settings/property-texts";

/**
 * The property key registry of one environment (4-13 S4): every key with its
 * status, value types, volume and flags, in `open` and `allowlist` mode.
 * Owner and admin moderate keys and may delete keys' data after the fact;
 * a viewer reads only. A key on hold after a restore is not in the list at
 * all — the banner says one exists, without its name. The deletion being
 * followed comes from `?deletion=` (R7) or from the dialog just now.
 */

type Schemas = components["schemas"];
type PropertyKeyList = Schemas["PropertyKeyList"];
type PropertyKeyInfo = Schemas["PropertyKeyInfo"];
type Policy = Schemas["ProjectSettings"]["property_policy"];

const cellClass = "px-3 py-2 align-top";

function RegistryFacts({ registry }: { readonly registry: PropertyKeyList }) {
  const removed = registry.removed_keys ?? [];
  return <div className="flex flex-col gap-2 text-sm">
    <p className="text-text-secondary">{registry.registry_updated_at === null ? "Время обновления реестра неизвестно." : `Реестр обновлён ${registryDateTime(registry.registry_updated_at)}.`}</p>
    {registry.over_project_limit ? <p className="rounded-control border border-warning bg-warning-subtle p-3">В проекте больше 100 ключей: лишние запрещены автоматически. Удалите или запретите ненужные ключи.</p> : null}
    {removed.length > 0 ? <p>Ключи, убранные правилами защиты персональных данных за сутки (значения не сохранены): {removed.map((item, index) => <span key={item.key}>
      {index > 0 ? ", " : null}<DataText value={removedKeyLabel(item.key)} /> — {registryCount(item.count)}
    </span>)}.</p> : null}
  </div>;
}

function KeyRow({ item, scope, policy, isManager, hasValueTypes, isSelected, canSelectMore, onSelect }: {
  readonly item: PropertyKeyInfo; readonly scope: ProjectScope; readonly policy: Policy; readonly isManager: boolean; readonly hasValueTypes: boolean;
  readonly isSelected: boolean; readonly canSelectMore: boolean; readonly onSelect: (isSelected: boolean) => void;
}) {
  const flags = (Object.keys(FLAG_LABELS) as (keyof typeof FLAG_LABELS)[]).filter((flag) => item.flags[flag]);
  const checkboxId = useId();
  const seen = registryRange(item.first_seen_on, item.last_seen_on);
  return <tr tabIndex={-1} className={`border-b border-border last:border-b-0 ${programmaticFocusRingClass} focus:outline-offset-[-2px]`}>
    {isManager ? <td className={cellClass}>{item.status === "deleted" ? null : <span className="relative inline-flex"><input id={checkboxId} type="checkbox" className={HIT_AREA_CONTROL_CLASS} checked={isSelected} disabled={!isSelected && !canSelectMore}
      aria-label={`Выбрать для удаления: ${item.key}`} onChange={(event) => onSelect(event.target.checked)} /><HitArea controlId={checkboxId} /></span>}</td> : null}
    <th scope="row" className={`${cellClass} min-w-40 text-left font-semibold [overflow-wrap:break-word]`}><DataText value={item.key} /></th>
    <td className={cellClass}>{STATUS_LABELS[item.status]}{flags.length > 0 ? <ul className="mt-1 text-xs text-text-secondary">{flags.map((flag) => <li key={flag}>{FLAG_LABELS[flag]}</li>)}</ul> : null}</td>
    {hasValueTypes ? <td className={cellClass}>{item.value_types.length === 0 ? "—" : item.value_types.map((type) => VALUE_TYPE_LABELS[type]).join(", ")}</td> : null}
    <td className={`${cellClass} text-right tabular-nums`}>{registryCount(item.events_7d)}</td>
    <td className={`${cellClass} text-right tabular-nums`}>{item.max_daily_cardinality === null || item.max_daily_cardinality === undefined ? "—" : registryCount(item.max_daily_cardinality)}</td>
    <td className={`${cellClass} text-right tabular-nums`}>{registryCount(item.redacted_values_7d ?? 0)}</td>
    <td className={`${cellClass} whitespace-nowrap`}>{seen}</td>
    {isManager ? <td className={cellClass}><PropertyActions project={scope} item={item} policy={policy} /></td> : null}
  </tr>;
}

function KeyTable({ registry, scope, policy, isManager, selected, onSelect }: {
  readonly registry: PropertyKeyList; readonly scope: ProjectScope; readonly policy: Policy; readonly isManager: boolean;
  readonly selected: readonly string[]; readonly onSelect: (key: string, isSelected: boolean) => void;
}) {
  // A column of dashes for every key says nothing, so it is left out until some key has value types.
  const hasValueTypes = registry.items.some((item) => item.value_types.length > 0);
  return <ScrollRegion label="ключи свойств" hint>
    <table className="w-full min-w-[52rem] border-collapse text-sm">
      <caption className="sr-only">Ключи свойств</caption>
      <thead><tr className="border-b border-border text-left text-text-secondary">
        {isManager ? <th scope="col" className={cellClass}><span className="sr-only">Выбор</span></th> : null}
        <th scope="col" className={cellClass}>Ключ</th><th scope="col" className={cellClass}>Статус</th>{hasValueTypes ? <th scope="col" className={cellClass}>Типы значений</th> : null}
        <th scope="col" className={`${cellClass} max-sm:whitespace-nowrap text-right`}>Событий за 7 дней</th><th scope="col" className={`${cellClass} max-sm:whitespace-nowrap text-right`}>Значений в сутки, макс.</th>
        <th scope="col" className={`${cellClass} relative max-sm:whitespace-nowrap text-right`}><span aria-hidden="true">Заменено защитой, 7 дней</span><span className="sr-only">Заменено правилами защиты персональных данных за 7 дней</span></th><th scope="col" className={`${cellClass} max-sm:whitespace-nowrap`}>Первое и последнее появление</th>
        {isManager ? <th scope="col" className={cellClass}>Действия</th> : null}
      </tr></thead>
      <tbody>{registry.items.map((item) => <KeyRow key={item.key} item={item} scope={scope} policy={policy} isManager={isManager} hasValueTypes={hasValueTypes}
        isSelected={selected.includes(item.key)} canSelectMore={selected.length < MAX_DELETION_KEYS} onSelect={(isSelected) => onSelect(item.key, isSelected)} />)}</tbody>
    </table>
  </ScrollRegion>;
}

const REGISTRY_TITLE = "Ключи свойств";

/**
 * `hasHeading={false}` on a page whose h1 already says «Ключи свойств»: a
 * second heading with the same words is noise for a screen reader, so the
 * section keeps only its name.
 */
export function PropertyRegistry({ scope, deletionId: initialDeletionId, hasHeading = true }: {
  readonly scope: ProjectScope; readonly deletionId: string | null; readonly hasHeading?: boolean;
}) {
  const registry = usePropertyKeys(scope);
  const settings = useProjectSettings(scope);
  const role = useOrganizationRole(scope.organizationId);
  const [selected, setSelected] = useState<readonly string[]>([]);
  const [isDialogOpen, setDialogOpen] = useState(false);
  const [deletionId, setDeletionId] = useState(initialDeletionId);
  const isManager = canManage(role);
  const policy = settings.data?.settings.property_policy ?? "open";
  const select = (key: string, isSelected: boolean) => setSelected((current) => (isSelected ? [...current, key] : current.filter((item) => item !== key)));
  const items = registry.data?.items ?? [];

  return <div className="flex flex-col gap-6">
    {registry.data?.property_key_hold ? <PropertyKeyHoldBanner /> : null}
    {deletionId === null ? null : <PropertyDeletionStatus project={scope} deletionId={deletionId} />}
    <section aria-label={REGISTRY_TITLE} className={panelClass}>
      {hasHeading ? <h2 className="text-lg font-semibold">{REGISTRY_TITLE}</h2> : null}
      <p className="text-sm text-text-secondary">{policy === "allowlist"
        ? "Режим разрешённого списка: новый ключ ждёт одобрения и до него не попадает в отчёты."
        : "Открытый режим: новые ключи попадают в отчёты сразу; ненужные можно запретить."}</p>
      <QueryState query={registry} runKey={`${scope.projectId}/${scope.environment}`} isEmpty={items.length === 0} empty="Ключей свойств пока нет: события со свойствами в эту среду ещё не приходили.">
        {registry.data === undefined ? null : <>
          <RegistryFacts registry={registry.data} />
          <KeyTable registry={registry.data} scope={scope} policy={policy} isManager={isManager} selected={selected} onSelect={select} />
          {isManager ? <div className="flex flex-col gap-1">
            <button type="button" className={`${destructiveButtonClass} self-start`} disabled={selected.length === 0} onClick={() => setDialogOpen(true)}>
              Удалить данные ключей{selected.length > 0 ? ` (${selected.length})` : ""}…
            </button>
            <p className="text-xs text-text-secondary">Выберите от 1 до {MAX_DELETION_KEYS} ключей. Удаление необратимо; запрет ключа — обратим.</p>
          </div> : null}
        </>}
      </QueryState>
    </section>
    {isDialogOpen ? <PropertyDeletionDialog project={scope} keys={selected} onClose={() => setDialogOpen(false)} onRequested={(deletion) => {
      markDeletion(deletion.id);
      setDeletionId(deletion.id);
      setSelected([]);
      setDialogOpen(false);
    }} /> : null}
  </div>;
}

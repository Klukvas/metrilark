"use client";

import type { ReactNode } from "react";

import { SUBSCRIPTION_STATE_TEXT } from "@/components/billing/subscription-facts";
import { DataText } from "@/components/data/data-text";
import { ROLE_LABELS } from "@/components/management/role-labels";
import { usePlans } from "@/lib/billing/billing-queries";
import {
  auditCount, auditDateTime, changedFieldsText, ENVIRONMENT_LABELS, KEY_SCOPE_LABELS, MEMBER_REMOVAL_REASONS, NO_EXPIRY_LABEL, NO_PLAN_LABEL,
  PROPERTY_POLICY_LABELS, SUBSCRIPTION_CHANGE_SOURCES, type AuditDetails,
} from "@/lib/audit/audit-texts";

/**
 * An audit entry's `details` in words (4-13 S5). The contract keeps them to
 * ids, enums, numbers and dates — no IP, User-Agent or free text — and each
 * action carries only its own fields, so one row per present field (or pair
 * of fields, «было → стало») renders every action without a table per action.
 */

interface DetailRow { readonly label: string; readonly value: ReactNode }
type RowOf = (details: AuditDetails) => DetailRow | null;

const MISSING = "—";
const change = (from: ReactNode, to: ReactNode): ReactNode => <>{from} → {to}</>;
const has = (details: AuditDetails, ...keys: readonly (keyof AuditDetails)[]) => keys.some((key) => details[key] !== undefined);

function PlanName({ planId }: { readonly planId: string | null | undefined }) {
  const plans = usePlans().data?.items;
  if (planId === null || planId === undefined) return <>{NO_PLAN_LABEL}</>;
  const plan = plans?.find((item) => item.id === planId);
  return plan === undefined ? <>Тариф</> : <DataText value={plan.name} />;
}

const roleRow: RowOf = (details) => has(details, "from_role", "to_role")
  ? { label: "Роль", value: change(details.from_role ? ROLE_LABELS[details.from_role] : MISSING, details.to_role ? ROLE_LABELS[details.to_role] : MISSING) } : null;
const reasonRow: RowOf = ({ reason }) => reason === undefined ? null : { label: "Причина", value: MEMBER_REMOVAL_REASONS[reason] };
const fieldsRow: RowOf = ({ fields }) => fields === undefined ? null : { label: "Изменено", value: changedFieldsText(fields) };
const policyRow: RowOf = ({ property_policy: policy }) => policy === undefined ? null : { label: "Режим ключей свойств", value: PROPERTY_POLICY_LABELS[policy] };
const configRow: RowOf = ({ config_version: version }) => version === undefined ? null : { label: "Версия настроек", value: auditCount(version) };
const environmentRow: RowOf = ({ environment }) => environment === undefined ? null : { label: "Окружение", value: ENVIRONMENT_LABELS[environment] };
const scopesRow: RowOf = ({ scopes }) => scopes === undefined ? null : { label: "Права ключа", value: scopes.map((scope) => KEY_SCOPE_LABELS[scope]).join(", ") };
const keyRow: RowOf = ({ display_suffix: suffix }) => suffix === undefined ? null : { label: "Ключ", value: <>…<DataText value={suffix} /></> };
const expiresRow: RowOf = ({ expires_at: expiresAt }) => expiresAt === undefined ? null : { label: "Действует до", value: expiresAt === null ? NO_EXPIRY_LABEL : auditDateTime(expiresAt) };
const stateRow: RowOf = (details) => has(details, "from", "to")
  ? { label: "Состояние подписки", value: change(details.from ? SUBSCRIPTION_STATE_TEXT[details.from] : MISSING, details.to ? SUBSCRIPTION_STATE_TEXT[details.to] : MISSING) } : null;
const sourceRow: RowOf = ({ source }) => source === undefined ? null : { label: "Источник", value: SUBSCRIPTION_CHANGE_SOURCES[source] };
const planRow: RowOf = (details) => has(details, "from_plan_id", "to_plan_id")
  ? { label: "Тариф", value: change(<PlanName planId={details.from_plan_id} />, <PlanName planId={details.to_plan_id} />) } : null;
const creditRow: RowOf = ({ events }) => events === undefined ? null : { label: "Начислено событий", value: auditCount(events) };
const windowRow: RowOf = ({ window_start: start }) => start === undefined ? null : { label: "Окно учёта с", value: auditDateTime(start) };
const reasonCodeRow: RowOf = ({ reason_code: code }) => code === undefined ? null : { label: "Код причины", value: <DataText value={code} /> };
const keysRow: RowOf = ({ keys_count: count }) => count === undefined ? null : { label: "Ключей свойств", value: auditCount(count) };

const ROWS: readonly RowOf[] = [
  roleRow, reasonRow, fieldsRow, policyRow, configRow, environmentRow, scopesRow, keyRow, expiresRow,
  stateRow, sourceRow, planRow, creditRow, windowRow, reasonCodeRow, keysRow,
];

export function AuditDetailsList({ details }: { readonly details: AuditDetails }) {
  const rows = ROWS.map((row) => row(details)).filter((row): row is DetailRow => row !== null);
  if (rows.length === 0) return null;
  return <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-3 gap-y-1 text-sm">
    {rows.map((row) => <div key={row.label} className="contents">
      <dt className="text-text-secondary">{row.label}</dt>
      <dd className="[overflow-wrap:anywhere]">{row.value}</dd>
    </div>)}
  </dl>;
}

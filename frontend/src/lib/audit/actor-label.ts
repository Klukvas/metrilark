import type { components } from "@/lib/api/schema.gen";

/**
 * Who did it, in words (`ActorRef`; 4-13): a user by name, a deleted user as
 * «Удалённый пользователь» — the name is gone with the account — and the
 * system, the operator and the payment provider by role. Shared by the audit
 * journal and the key deletion status.
 */

type ActorRef = components["schemas"]["ActorRef"];

export const DELETED_USER_LABEL = "Удалённый пользователь";

const KIND_LABELS = {
  user: "Пользователь",
  system: "Система",
  operator: "Оператор Metrilark",
  provider: "Платёжный провайдер",
} as const satisfies Record<ActorRef["kind"], string>;

export function actorLabel(actor: ActorRef): string {
  if (actor.kind !== "user") return KIND_LABELS[actor.kind];
  if (actor.user_deleted === true) return DELETED_USER_LABEL;
  return actor.name ?? KIND_LABELS.user;
}

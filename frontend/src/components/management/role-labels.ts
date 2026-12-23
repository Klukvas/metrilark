import type { components } from "@/lib/api/schema.gen";

type Role = components["schemas"]["Role"];

export const ROLE_LABELS: Readonly<Record<Role, string>> = {
  viewer: "Наблюдатель",
  admin: "Администратор",
  owner: "Владелец",
};

export function readRole(value: FormDataEntryValue | null): Role {
  if (value === "owner" || value === "admin" || value === "viewer") return value;
  throw new Error("Выберите роль.");
}

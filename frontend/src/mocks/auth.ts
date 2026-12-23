import { z } from "@/lib/validation";
import type { components } from "@/lib/api/schema.gen";
import { MOCK_NOW } from "../../fixtures/dto/auth-management";
import { readState, writeState, response, failure, mockId, setSignedIn, cookie, type Mail } from "./state";

type Schemas = components["schemas"];
const emailInput = z.object({ email: z.email() });
const tokenInput = z.object({ token: z.string().min(1), password: z.string().optional(), name: z.string().optional() });
const loginInput = z.object({ email: z.email(), password: z.string().min(1) });

function queueMail(recipient: string, path: string): Response {
  const state = readState();
  const sequence = state.sequence + 1;
  const mail: Mail = { recipient, path, token: `mock_${String(sequence).padStart(38, "0")}` };
  writeState({ ...state, sequence, mail: [...state.mail, mail], session: path === "/confirm-email-change" ? { ...state.session, user: { ...state.session.user, email_change_pending: true } } : state.session });
  return response(202);
}

function confirm(path: string, body: unknown): Response {
  const parsed = tokenInput.safeParse(body);
  if (!parsed.success) return failure(422, "validation_failed");
  const state = readState();
  const mail = state.mail.find((item) => item.token === parsed.data.token && item.path === path);
  if (!mail || state.consumedTokens.includes(mail.token)) return failure(422, "token_invalid");
  const user = { ...state.session.user, ...(path === "/recover" || path === "/confirm-email-change" ? { email_change_pending: false } : {}), email: mail.recipient, ...(parsed.data.name ? { name: parsed.data.name } : {}) };
  let session: Schemas["CurrentSession"] = { ...state.session, user };
  if (path === "/confirm-email") session = { ...session, organizations: [] };
  if (path === "/invite" && mail.organizationId) {
    const organization = state.organizations.find((item) => item.id === mail.organizationId);
    const invitation = state.invitations[mail.organizationId]?.items.find((item) => item.id === mail.invitationId);
    if (!organization || !invitation) return failure(422, "token_invalid");
    const member: Schemas["Member"] = { user_id: mockId("usr", state.sequence + 1), email: mail.recipient, name: parsed.data.name ?? null, user_deleted: false, role: invitation.role, joined_at: MOCK_NOW };
    session = { ...session, user: { ...user, id: member.user_id }, organizations: [{ ...organization, role: invitation.role }] };
    writeState({ ...state, session, sequence: state.sequence + 1,
      invitations: { ...state.invitations, [organization.id]: { items: (state.invitations[organization.id]?.items ?? []).map((item) => item.id === invitation.id ? { ...item, state: "accepted" } : item) } },
      members: { ...state.members, [organization.id]: { items: [...(state.members[organization.id]?.items ?? []), member] } }, consumedTokens: [...state.consumedTokens, mail.token] });
  } else {
    writeState({ ...state, session, consumedTokens: [...state.consumedTokens, mail.token] });
  }
  setSignedIn(true);
  return path === "/confirm-email-change" ? response(204) : response(200, session);
}

export function handleAuth(method: string, path: string, body: unknown): Response | undefined {
  const state = readState();
  if (method === "POST" && path === "/auth/login") {
    const parsed = loginInput.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    if (parsed.data.password === "wrong-password") return failure(401, "invalid_credentials");
    const session = { ...state.session, user: { ...state.session.user, email: parsed.data.email } };
    writeState({ ...state, session, reauthenticated: false }); setSignedIn(true);
    return response(200, session);
  }
  if (method === "POST" && ["/auth/register", "/auth/recovery", "/me/email"].includes(path)) {
    const parsed = emailInput.safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    return queueMail(parsed.data.email, path === "/auth/register" ? "/confirm-email" : path === "/auth/recovery" ? "/recover" : "/confirm-email-change");
  }
  const confirmation = { "/auth/register/confirm": "/confirm-email", "/auth/recovery/confirm": "/recover", "/auth/email/confirm": "/confirm-email-change", "/auth/invitations/accept": "/invite" }[path];
  if (method === "POST" && confirmation) return confirm(confirmation, body);
  if (method === "POST" && path === "/auth/invitations/lookup") {
    const parsed = tokenInput.safeParse(body);
    if (!parsed.success) return failure(422, "token_invalid");
    const mail = state.mail.find((item) => item.token === parsed.data.token && item.path === "/invite");
    if (!mail || state.consumedTokens.includes(mail.token)) return failure(422, "token_invalid");
    const organization = state.organizations.find((item) => item.id === mail.organizationId);
    const invitation = state.invitations[mail.organizationId ?? ""]?.items.find((item) => item.id === mail.invitationId);
    return response(200, { organization_name: organization?.name ?? "Metrilark Demo", role: invitation?.role ?? "viewer", email: mail.recipient, email_display: invitation?.email_display ?? mail.recipient, expires_at: "2026-11-21T10:00:00Z", account_exists: false } satisfies Schemas["InvitationLookup"]);
  }
  if (method === "POST" && path === "/auth/reauth") {
    writeState({ ...state, reauthenticated: true });
    return response(200, { reauth_at: MOCK_NOW, valid_until: "2026-11-14T10:10:00Z" } satisfies Schemas["ReauthResult"]);
  }
  if (method === "POST" && path === "/auth/logout") { setSignedIn(false); return response(204); }
  if (cookie("mlk_mock_session") === "none") return undefined;
  if (path === "/me" && method === "GET") return response(200, state.session.user);
  if (path === "/me" && method === "PATCH") {
    const parsed = z.object({ name: z.string().nullable() }).safeParse(body);
    if (!parsed.success) return failure(422, "validation_failed");
    const user = { ...state.session.user, name: parsed.data.name };
    writeState({ ...state, session: { ...state.session, user } }); return response(200, user);
  }
  if (path === "/me" && method === "DELETE") {
    const organizations = state.session.organizations.filter((item) => item.role === "owner");
    if (organizations.length > 0) return failure(409, "sole_owner", { organizations: organizations.map((item) => item.id) });
    setSignedIn(false); return response(204);
  }
  if (path === "/me/email" && method === "DELETE") {
    writeState({ ...state, session: { ...state.session, user: { ...state.session.user, email_change_pending: false } }, mail: state.mail.filter((item) => item.path !== "/confirm-email-change") }); return response(204);
  }
  if (path === "/me/password" && method === "POST") {
    writeState({ ...state, session: { ...state.session, user: { ...state.session.user, email_change_pending: false } } }); return response(204);
  }
  if (path === "/me/sessions" && method === "GET") return response(200, state.sessions);
  if (path === "/me/security-events" && method === "GET") return response(200, { items: [] });
  if (path === "/me/sessions/revoke-others" && method === "POST") {
    writeState({ ...state, sessions: { items: state.sessions.items.filter((item) => item.current) } }); return response(204);
  }
  if (path.startsWith("/me/sessions/") && method === "DELETE") {
    writeState({ ...state, sessions: { items: state.sessions.items.filter((item) => !path.endsWith(item.id)) } }); return response(204);
  }
  return undefined;
}

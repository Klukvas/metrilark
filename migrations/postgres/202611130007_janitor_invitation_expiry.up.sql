-- Ticket 1-05: cp_janitor closes pending invitations past their expiry that no
-- tenancy write touched, so their addresses are scrubbed 30 days after closing
-- (ADR-0008 п. 1). Applied 0001-0006 stay unchanged. SELECT (id, state,
-- closed_at) already comes from 0003; this adds only the missing columns, so
-- the down migration never takes back a 0003 grant.
SET LOCAL ROLE cp_owner;
GRANT SELECT ("expires_at") ON TABLE public."invitation" TO "cp_janitor";
GRANT UPDATE ("closed_at", "state") ON TABLE public."invitation" TO "cp_janitor";
RESET ROLE;

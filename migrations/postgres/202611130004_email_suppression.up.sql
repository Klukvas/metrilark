-- Ticket 1-04 owns only suppression; applied 1-03 migrations remain immutable.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE TABLE public.email_suppression (
  address_hmac bytea PRIMARY KEY CHECK (octet_length(address_hmac)=32),
  reason text NOT NULL CHECK (reason IN ('hard_bounce','complaint')),
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL DEFAULT (now()+interval '13 months')
);
ALTER TABLE public.email_suppression OWNER TO cp_owner;
ALTER TABLE public.email_suppression ALTER COLUMN address_hmac SET STATISTICS 0;
REVOKE ALL ON TABLE public.email_suppression FROM PUBLIC;
GRANT SELECT (address_hmac,reason,created_at,expires_at), INSERT (address_hmac,reason,created_at,expires_at), UPDATE (address_hmac,reason,created_at,expires_at) ON public.email_suppression TO cp_api;
GRANT SELECT (address_hmac,reason,created_at,expires_at), DELETE ON public.email_suppression TO cp_janitor;
GRANT SELECT (address_hmac,reason,created_at,expires_at), DELETE ON public.email_suppression TO cp_operator_cli;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

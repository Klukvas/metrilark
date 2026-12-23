-- 4-08 S14. The stand and the eventual provider integration own their rows.
-- A NULL polled_at means the provider has never been polled successfully.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;
CREATE TABLE public.email_bounce_cursor (
  provider text PRIMARY KEY CHECK (provider <> ''),
  cursor text NOT NULL DEFAULT '',
  polled_at timestamptz,
  last_error text CHECK (last_error IN ('provider_unavailable','invalid_page','timeout'))
);
ALTER TABLE public.email_bounce_cursor OWNER TO cp_owner;
ALTER TABLE public.email_bounce_cursor ALTER COLUMN cursor SET STATISTICS 0;
REVOKE ALL ON TABLE public.email_bounce_cursor FROM PUBLIC;
GRANT SELECT (provider,cursor,polled_at,last_error), UPDATE (provider,cursor,polled_at,last_error) ON public.email_bounce_cursor TO cp_api;
RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

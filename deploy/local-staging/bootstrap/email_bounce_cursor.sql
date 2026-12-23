-- Local staging stand (4-14 S7, decision D-12, finding B2-12): the bounce
-- feed cursor of the `fake` mail provider. The migration of 4-08 creates
-- email_bounce_cursor without rows (data-model.md); a test or this stand
-- seeds the `fake` row, as its owner cp_owner. Until 4-08 is merged the table
-- does not exist and this file does nothing. Run by scripts/dev/staging-up.sh
-- after the control-plane migrations; repeatable. 4-08 completes the row's
-- columns if its table needs more than the provider.
\set ON_ERROR_STOP on
BEGIN;
SET LOCAL ROLE cp_owner;
DO $$
BEGIN
  IF to_regclass('public.email_bounce_cursor') IS NOT NULL THEN
    INSERT INTO public.email_bounce_cursor (provider) VALUES ('fake')
    ON CONFLICT (provider) DO NOTHING;
  END IF;
END
$$;
COMMIT;

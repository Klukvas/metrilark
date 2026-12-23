-- 4-04 S2: undo the billing schema skeleton.
-- Refuses instead of losing meaning: an active billing_write pause or a paid
-- tier still referenced would otherwise be dropped silently or fail on a FK.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

DO $down$
BEGIN
  IF EXISTS (SELECT 1 FROM public.maintenance_pause WHERE job = 'billing_write') THEN
    RAISE EXCEPTION USING ERRCODE = 'P0001',
      MESSAGE = 'billing_schema down refused: maintenance_pause has a billing_write row; release it (DELETE) before rolling back';
  END IF;
  IF EXISTS (SELECT 1 FROM public.plan_version WHERE plan_id IN ('paid_100k','paid_1m','paid_5m','paid_10m'))
     OR EXISTS (SELECT 1 FROM public.subscription WHERE plan_id IN ('paid_100k','paid_1m','paid_5m','paid_10m')) THEN
    RAISE EXCEPTION USING ERRCODE = 'P0001',
      MESSAGE = 'billing_schema down refused: paid tiers are referenced by plan_version or subscription';
  END IF;
END
$down$;

REVOKE ALL ON TABLE public."billing_idempotency" FROM "cp_api", "cp_janitor", "cp_readonly";
DROP TABLE IF EXISTS public.billing_idempotency;

REVOKE ALL ON TABLE public."billing_rate" FROM "cp_api", "cp_janitor", "cp_readonly";
DROP TABLE IF EXISTS public.billing_rate;

REVOKE ALL ON TABLE public."provider_outbox" FROM "cp_api", "cp_janitor", "cp_readonly";
DROP TABLE IF EXISTS public.provider_outbox;

REVOKE ALL ON TABLE public."checkout" FROM "cp_api", "cp_janitor", "cp_readonly";
DROP TABLE IF EXISTS public.checkout;

REVOKE ALL ON TABLE public."webhook_inbox" FROM "cp_api", "cp_janitor", "cp_readonly";
DROP TABLE IF EXISTS public.webhook_inbox;

REVOKE SELECT ("provider", "provider_ref", "scheduled_plan_id"),
  INSERT ("provider", "provider_ref", "scheduled_plan_id"),
  UPDATE ("provider", "provider_ref", "scheduled_plan_id")
  ON TABLE public."subscription" FROM "cp_api";
REVOKE SELECT ("provider", "scheduled_plan_id") ON TABLE public."subscription" FROM "cp_readonly";
ALTER TABLE public.subscription
  DROP COLUMN IF EXISTS scheduled_plan_id,
  DROP COLUMN IF EXISTS provider_ref,
  DROP COLUMN IF EXISTS provider;

DELETE FROM public.plan WHERE id IN ('paid_100k','paid_1m','paid_5m','paid_10m');
REVOKE SELECT ("price_minor", "currency", "provider_price_ref")
  ON TABLE public."plan" FROM "cp_api";
REVOKE SELECT ("price_minor", "currency", "provider_price_ref")
  ON TABLE public."plan" FROM "cp_readonly";
ALTER TABLE public.plan
  DROP CONSTRAINT IF EXISTS plan_price_currency_pair,
  DROP COLUMN IF EXISTS provider_price_ref,
  DROP COLUMN IF EXISTS currency,
  DROP COLUMN IF EXISTS price_minor;

REVOKE SELECT ("autodelete_warned_at"), INSERT ("autodelete_warned_at"), UPDATE ("autodelete_warned_at")
  ON TABLE public."organization" FROM "cp_api";
REVOKE SELECT ("autodelete_warned_at"), INSERT ("autodelete_warned_at")
  ON TABLE public."organization" FROM "cp_operator_cli";
REVOKE SELECT ("autodelete_warned_at") ON TABLE public."organization" FROM "cp_readonly";
REVOKE SELECT ("autodelete_warned_at") ON TABLE public."organization" FROM "cp_collector";
ALTER TABLE public.organization DROP COLUMN IF EXISTS autodelete_warned_at;

ALTER TABLE public.maintenance_pause DROP CONSTRAINT maintenance_pause_job_check;
ALTER TABLE public.maintenance_pause ADD CONSTRAINT maintenance_pause_job_check
  CHECK (job IN ('retention','deletion_runner','billing_timers','reports','all'));

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

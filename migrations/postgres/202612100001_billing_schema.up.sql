-- 4-04 S2: billing schema skeleton (no function bodies).
-- Expand only: every new column on an existing table is NULL, so N-1
-- binaries keep working on this schema. Grants follow the data-model role
-- rows letter for letter; provider references and the checkout URL are in
-- the sensitive registry (cp_readonly does not read them).
-- cp_deletion_runner and cp_failover stay without grants here (4-06, 4-07).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

-- Restore-time "billing read-only" pause (ADR-0008 p. 14, 4-12 A-4).
ALTER TABLE public.maintenance_pause DROP CONSTRAINT maintenance_pause_job_check;
ALTER TABLE public.maintenance_pause ADD CONSTRAINT maintenance_pause_job_check
  CHECK (job IN ('retention','deletion_runner','billing_timers','reports','billing_write','all'));

-- Day-60 auto-deletion letter marker (ADR-0007 p. 15); never cleared.
ALTER TABLE public.organization ADD COLUMN autodelete_warned_at timestamptz;

-- Catalog prices stay NULL until the owner decides them (O-5, D-6).
ALTER TABLE public.plan
  ADD COLUMN price_minor bigint CHECK (price_minor IS NULL OR price_minor >= 0),
  ADD COLUMN currency text CHECK (currency IS NULL OR char_length(currency) = 3),
  ADD COLUMN provider_price_ref text CHECK (provider_price_ref IS NULL OR char_length(provider_price_ref) BETWEEN 1 AND 255),
  ADD CONSTRAINT plan_price_currency_pair CHECK ((price_minor IS NULL) = (currency IS NULL));
ALTER TABLE public.plan ALTER COLUMN currency SET STATISTICS 0;
ALTER TABLE public.plan ALTER COLUMN provider_price_ref SET STATISTICS 0;

-- Paid tiers (D-7): staging_limit = max(Q / 10, 10 000) (ADR-0004 p. 7).
INSERT INTO public.plan (id, name, included_events, stop_point_pct, trusted_stop_pct, tolerance, staging_limit, self_serve)
VALUES
  ('paid_100k', 'paid_100k', 100000, 120, 150, 20000, 10000, true),
  ('paid_1m', 'paid_1m', 1000000, 120, 150, 20000, 100000, true),
  ('paid_5m', 'paid_5m', 5000000, 120, 150, 20000, 500000, true),
  ('paid_10m', 'paid_10m', 10000000, 120, 150, 20000, 1000000, true);

ALTER TABLE public.subscription
  ADD COLUMN provider text CHECK (provider IS NULL OR provider ~ '^[a-z][a-z0-9_]{0,31}$'),
  ADD COLUMN provider_ref text CHECK (provider_ref IS NULL OR char_length(provider_ref) BETWEEN 1 AND 255),
  ADD COLUMN scheduled_plan_id text REFERENCES public.plan(id);
ALTER TABLE public.subscription ALTER COLUMN provider SET STATISTICS 0;
ALTER TABLE public.subscription ALTER COLUMN provider_ref SET STATISTICS 0;
ALTER TABLE public.subscription ALTER COLUMN scheduled_plan_id SET STATISTICS 0;

-- Signed provider events, idempotent by (provider, provider_event_id).
CREATE TABLE public.webhook_inbox (
  provider text NOT NULL CHECK (provider ~ '^[a-z][a-z0-9_]{0,31}$'),
  provider_event_id text NOT NULL CHECK (char_length(provider_event_id) BETWEEN 1 AND 255),
  received_at timestamptz NOT NULL DEFAULT now(),
  processed_at timestamptz,
  payload_hash bytea NOT NULL CHECK (octet_length(payload_hash) = 32),
  PRIMARY KEY (provider, provider_event_id),
  CHECK (processed_at IS NULL OR processed_at >= received_at)
);
CREATE INDEX webhook_inbox_processed_at_idx ON public.webhook_inbox (processed_at)
  WHERE processed_at IS NOT NULL;
ALTER TABLE public.webhook_inbox OWNER TO cp_owner;
REVOKE ALL ON TABLE public.webhook_inbox FROM PUBLIC;
ALTER TABLE public.webhook_inbox ALTER COLUMN provider SET STATISTICS 0;
ALTER TABLE public.webhook_inbox ALTER COLUMN provider_event_id SET STATISTICS 0;
ALTER TABLE public.webhook_inbox ALTER COLUMN payload_hash SET STATISTICS 0;

-- A payment attempt. Identifiers, state, error code and time only (S-15):
-- the URL lives only while pending; one pending per organization (S-4).
CREATE TABLE public.checkout (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  plan_id text NOT NULL REFERENCES public.plan(id),
  state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','completed','failed','expired')),
  provider text NOT NULL CHECK (provider ~ '^[a-z][a-z0-9_]{0,31}$'),
  provider_session_ref text CHECK (provider_session_ref IS NULL OR char_length(provider_session_ref) BETWEEN 1 AND 255),
  url text CHECK (url IS NULL OR char_length(url) BETWEEN 1 AND 2048),
  error_code text CHECK (error_code IS NULL OR error_code IN ('payment_failed','provider_error')),
  created_at timestamptz NOT NULL DEFAULT now(),
  expires_at timestamptz NOT NULL,
  terminal_at timestamptz,
  CONSTRAINT checkout_url_only_pending CHECK (state = 'pending' OR url IS NULL),
  CONSTRAINT checkout_error_only_failed CHECK (state = 'failed' OR error_code IS NULL),
  CONSTRAINT checkout_expires_within_24h CHECK (expires_at > created_at AND expires_at <= created_at + interval '24 hours'),
  CONSTRAINT checkout_terminal_iff_not_pending CHECK ((state = 'pending') = (terminal_at IS NULL)),
  CHECK (terminal_at IS NULL OR terminal_at >= created_at)
);
CREATE UNIQUE INDEX checkout_one_pending_per_org ON public.checkout (organization_id)
  WHERE state = 'pending';
CREATE INDEX checkout_organization_idx ON public.checkout (organization_id, created_at);
CREATE INDEX checkout_terminal_at_idx ON public.checkout (terminal_at)
  WHERE terminal_at IS NOT NULL;
ALTER TABLE public.checkout OWNER TO cp_owner;
REVOKE ALL ON TABLE public.checkout FROM PUBLIC;
ALTER TABLE public.checkout ALTER COLUMN plan_id SET STATISTICS 0;
ALTER TABLE public.checkout ALTER COLUMN state SET STATISTICS 0;
ALTER TABLE public.checkout ALTER COLUMN provider SET STATISTICS 0;
ALTER TABLE public.checkout ALTER COLUMN provider_session_ref SET STATISTICS 0;
ALTER TABLE public.checkout ALTER COLUMN url SET STATISTICS 0;
ALTER TABLE public.checkout ALTER COLUMN error_code SET STATISTICS 0;

-- Provider calls after COMMIT with retry (ADR-0007 p. 6; ADR-0008 p. 13).
-- held: restore quarantine until reconciliation (4-07, D-10).
CREATE TABLE public.provider_outbox (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  deletion_job_id uuid REFERENCES public.deletion_job(id) ON DELETE RESTRICT,
  kind text NOT NULL CHECK (kind IN ('cancel_now','cancel_at_period_end','resume')),
  provider text NOT NULL CHECK (provider ~ '^[a-z][a-z0-9_]{0,31}$'),
  provider_ref text NOT NULL CHECK (char_length(provider_ref) BETWEEN 1 AND 255),
  state text NOT NULL DEFAULT 'pending' CHECK (state IN ('pending','done','failed','held')),
  attempts integer NOT NULL DEFAULT 0 CHECK (attempts >= 0),
  next_attempt_at timestamptz NOT NULL DEFAULT now(),
  last_error_code text CHECK (last_error_code IS NULL OR last_error_code ~ '^[a-z][a-z0-9_]{0,63}$'),
  created_at timestamptz NOT NULL DEFAULT now(),
  done_at timestamptz,
  CHECK (state <> 'done' OR done_at IS NOT NULL),
  CHECK (state IN ('done','failed') OR done_at IS NULL),
  CHECK (done_at IS NULL OR done_at >= created_at)
);
-- Fence and deletion-request rows are idempotent per deletion job.
CREATE UNIQUE INDEX provider_outbox_job_kind ON public.provider_outbox (deletion_job_id, kind)
  WHERE deletion_job_id IS NOT NULL;
CREATE INDEX provider_outbox_due_idx ON public.provider_outbox (next_attempt_at)
  WHERE state = 'pending';
CREATE INDEX provider_outbox_organization_idx ON public.provider_outbox (organization_id);
CREATE INDEX provider_outbox_done_at_idx ON public.provider_outbox (done_at)
  WHERE done_at IS NOT NULL;
ALTER TABLE public.provider_outbox OWNER TO cp_owner;
REVOKE ALL ON TABLE public.provider_outbox FROM PUBLIC;
ALTER TABLE public.provider_outbox ALTER COLUMN kind SET STATISTICS 0;
ALTER TABLE public.provider_outbox ALTER COLUMN provider SET STATISTICS 0;
ALTER TABLE public.provider_outbox ALTER COLUMN provider_ref SET STATISTICS 0;
ALTER TABLE public.provider_outbox ALTER COLUMN state SET STATISTICS 0;
ALTER TABLE public.provider_outbox ALTER COLUMN last_error_code SET STATISTICS 0;

-- Payment mutation rate counter (OpenAPI RateLimited; 4-12 S-4, A2-7).
CREATE TABLE public.billing_rate (
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  kind text NOT NULL CHECK (kind IN ('mutation','preview')),
  created_at timestamptz NOT NULL DEFAULT now()
);
CREATE INDEX billing_rate_organization_kind_created_idx
  ON public.billing_rate (organization_id, kind, created_at);
ALTER TABLE public.billing_rate OWNER TO cp_owner;
REVOKE ALL ON TABLE public.billing_rate FROM PUBLIC;
ALTER TABLE public.billing_rate ALTER COLUMN kind SET STATISTICS 0;

-- Idempotency-Key of payment mutations for 24 h (D-8): the request hash, not
-- a response snapshot; a replay answers with the current checkout/subscription.
CREATE TABLE public.billing_idempotency (
  organization_id uuid NOT NULL REFERENCES public.organization(id) ON DELETE RESTRICT,
  key uuid NOT NULL,
  operation text NOT NULL CHECK (operation IN ('createCheckout','changePlan')),
  request_hash bytea NOT NULL CHECK (octet_length(request_hash) = 32),
  checkout_id uuid REFERENCES public.checkout(id) ON DELETE SET NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  PRIMARY KEY (organization_id, key),
  CHECK (operation = 'createCheckout' OR checkout_id IS NULL)
);
CREATE INDEX billing_idempotency_created_at_idx ON public.billing_idempotency (created_at);
ALTER TABLE public.billing_idempotency OWNER TO cp_owner;
REVOKE ALL ON TABLE public.billing_idempotency FROM PUBLIC;
ALTER TABLE public.billing_idempotency ALTER COLUMN operation SET STATISTICS 0;
ALTER TABLE public.billing_idempotency ALTER COLUMN request_hash SET STATISTICS 0;

-- organization: column grants follow the model's I(−…)/U(−…) clauses.
GRANT SELECT ("autodelete_warned_at"), INSERT ("autodelete_warned_at"), UPDATE ("autodelete_warned_at")
  ON TABLE public."organization" TO "cp_api";
GRANT SELECT ("autodelete_warned_at"), INSERT ("autodelete_warned_at")
  ON TABLE public."organization" TO "cp_operator_cli";
GRANT SELECT ("autodelete_warned_at") ON TABLE public."organization" TO "cp_readonly";
GRANT SELECT ("autodelete_warned_at") ON TABLE public."organization" TO "cp_collector";

GRANT SELECT ("price_minor", "currency", "provider_price_ref")
  ON TABLE public."plan" TO "cp_api";
GRANT SELECT ("price_minor", "currency", "provider_price_ref")
  ON TABLE public."plan" TO "cp_readonly";

GRANT SELECT ("provider", "provider_ref", "scheduled_plan_id"),
  INSERT ("provider", "provider_ref", "scheduled_plan_id"),
  UPDATE ("provider", "provider_ref", "scheduled_plan_id")
  ON TABLE public."subscription" TO "cp_api";
GRANT SELECT ("provider", "scheduled_plan_id") ON TABLE public."subscription" TO "cp_readonly";

GRANT SELECT ("provider", "provider_event_id", "received_at", "processed_at", "payload_hash"),
  INSERT ("provider", "provider_event_id", "received_at", "processed_at", "payload_hash"),
  UPDATE ("provider", "provider_event_id", "received_at", "processed_at", "payload_hash")
  ON TABLE public."webhook_inbox" TO "cp_api";
GRANT SELECT ("provider", "provider_event_id", "processed_at"), DELETE
  ON TABLE public."webhook_inbox" TO "cp_janitor";
GRANT SELECT ("provider", "provider_event_id", "received_at", "processed_at", "payload_hash")
  ON TABLE public."webhook_inbox" TO "cp_readonly";

GRANT SELECT ("id", "organization_id", "plan_id", "state", "provider", "provider_session_ref", "url", "error_code", "created_at", "expires_at", "terminal_at"),
  INSERT ("id", "organization_id", "plan_id", "state", "provider", "provider_session_ref", "url", "error_code", "created_at", "expires_at", "terminal_at"),
  UPDATE ("id", "organization_id", "plan_id", "state", "provider", "provider_session_ref", "url", "error_code", "created_at", "expires_at", "terminal_at")
  ON TABLE public."checkout" TO "cp_api";
GRANT SELECT ("id", "state", "terminal_at"), DELETE ON TABLE public."checkout" TO "cp_janitor";
GRANT SELECT ("id", "organization_id", "plan_id", "state", "provider", "error_code", "created_at", "expires_at", "terminal_at")
  ON TABLE public."checkout" TO "cp_readonly";

GRANT SELECT ("id", "organization_id", "deletion_job_id", "kind", "provider", "provider_ref", "state", "attempts", "next_attempt_at", "last_error_code", "created_at", "done_at"),
  INSERT ("id", "organization_id", "deletion_job_id", "kind", "provider", "provider_ref", "state", "attempts", "next_attempt_at", "last_error_code", "created_at", "done_at"),
  UPDATE ("id", "organization_id", "deletion_job_id", "kind", "provider", "provider_ref", "state", "attempts", "next_attempt_at", "last_error_code", "created_at", "done_at")
  ON TABLE public."provider_outbox" TO "cp_api";
GRANT SELECT ("id", "state", "done_at"), DELETE ON TABLE public."provider_outbox" TO "cp_janitor";
GRANT SELECT ("id", "organization_id", "deletion_job_id", "kind", "provider", "state", "attempts", "next_attempt_at", "last_error_code", "created_at", "done_at")
  ON TABLE public."provider_outbox" TO "cp_readonly";

GRANT SELECT ("organization_id", "kind", "created_at"), INSERT ("organization_id", "kind", "created_at")
  ON TABLE public."billing_rate" TO "cp_api";
GRANT SELECT ("created_at"), DELETE ON TABLE public."billing_rate" TO "cp_janitor";
GRANT SELECT ("organization_id", "kind", "created_at") ON TABLE public."billing_rate" TO "cp_readonly";

GRANT SELECT ("organization_id", "key", "operation", "request_hash", "checkout_id", "created_at"),
  INSERT ("organization_id", "key", "operation", "request_hash", "checkout_id", "created_at")
  ON TABLE public."billing_idempotency" TO "cp_api";
GRANT SELECT ("created_at"), DELETE ON TABLE public."billing_idempotency" TO "cp_janitor";
GRANT SELECT ("organization_id", "key", "operation", "request_hash", "checkout_id", "created_at")
  ON TABLE public."billing_idempotency" TO "cp_readonly";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

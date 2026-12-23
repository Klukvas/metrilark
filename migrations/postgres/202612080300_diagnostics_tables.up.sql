-- 3-06 S1: diagnostic token, ingest outcome and SDK version tables.
-- Functions and EXECUTE grants: 202612080301. cp_deletion_runner stays NOLOGIN.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE TABLE public.diagnostic_token (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  source_class text NOT NULL CHECK (source_class IN ('public_browser', 'trusted_server')),
  token_hash bytea NOT NULL CHECK (octet_length(token_hash) = 32),
  expires_at timestamptz NOT NULL,
  used_event_tags bytea[] NOT NULL DEFAULT '{}'::bytea[]
    CHECK (array_position(used_event_tags, NULL) IS NULL AND cardinality(used_event_tags) <= 10),
  replaced_at timestamptz,
  last_outcome text CHECK (
    last_outcome IS NULL OR last_outcome IN (
      'accepted',
      'diagnostic_token_expired',
      'diagnostic_token_exhausted',
      'diagnostic_token_replaced',
      'diagnostic_token_mismatch',
      'invalid_payload',
      'payload_too_large',
      'invalid_occurred_at',
      'event_too_old',
      'hostname_not_allowed',
      'event_name_blocked',
      'quota_exceeded',
      'rate_limited',
      'temporarily_unavailable'
    )
  ),
  last_attempt_at timestamptz,
  created_by uuid NOT NULL REFERENCES public."user"(id) ON DELETE RESTRICT,
  created_at timestamptz NOT NULL DEFAULT now(),
  UNIQUE (token_hash),
  CHECK (isfinite(expires_at) AND isfinite(created_at)),
  CHECK (replaced_at IS NULL OR (isfinite(replaced_at) AND replaced_at >= created_at)),
  CHECK (last_attempt_at IS NULL OR isfinite(last_attempt_at)),
  CHECK ((last_outcome IS NULL) = (last_attempt_at IS NULL))
);
CREATE UNIQUE INDEX diagnostic_token_active_uniq
  ON public.diagnostic_token (project_id, environment_id, source_class)
  WHERE replaced_at IS NULL;
ALTER TABLE public.diagnostic_token OWNER TO cp_owner;
REVOKE ALL ON TABLE public.diagnostic_token FROM PUBLIC;
ALTER TABLE public.diagnostic_token ALTER COLUMN token_hash SET STATISTICS 0;
ALTER TABLE public.diagnostic_token ALTER COLUMN used_event_tags SET STATISTICS 0;
ALTER TABLE public.diagnostic_token ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.diagnostic_token ALTER COLUMN last_outcome SET STATISTICS 0;

CREATE TABLE public.ingest_outcome_hourly (
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  source_class text NOT NULL CHECK (source_class IN ('public_browser', 'trusted_server')),
  hour_utc timestamptz NOT NULL,
  outcome text NOT NULL CHECK (outcome IN (
    'accepted',
    'invalid_payload',
    'payload_too_large',
    'invalid_occurred_at',
    'event_too_old',
    'hostname_not_allowed',
    'event_name_blocked',
    'diagnostic_token_invalid',
    'quota_exceeded',
    'rate_limited',
    'temporarily_unavailable'
  )),
  events bigint NOT NULL CHECK (events >= 0),
  PRIMARY KEY (project_id, environment_id, source_class, hour_utc, outcome),
  CHECK (isfinite(hour_utc) AND hour_utc = date_trunc('hour', hour_utc AT TIME ZONE 'UTC') AT TIME ZONE 'UTC')
);
ALTER TABLE public.ingest_outcome_hourly SET (fillfactor = 70);
ALTER TABLE public.ingest_outcome_hourly OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ingest_outcome_hourly FROM PUBLIC;
ALTER TABLE public.ingest_outcome_hourly ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.ingest_outcome_hourly ALTER COLUMN outcome SET STATISTICS 0;

CREATE TABLE public.ingest_last (
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  source_class text NOT NULL CHECK (source_class IN ('public_browser', 'trusted_server')),
  last_accepted_at timestamptz,
  last_rejected_at timestamptz,
  last_reject_code text CHECK (
    last_reject_code IS NULL OR last_reject_code IN (
      'invalid_payload',
      'payload_too_large',
      'invalid_occurred_at',
      'event_too_old',
      'hostname_not_allowed',
      'event_name_blocked',
      'diagnostic_token_invalid',
      'quota_exceeded',
      'rate_limited',
      'temporarily_unavailable'
    )
  ),
  PRIMARY KEY (project_id, environment_id, source_class),
  CHECK (last_accepted_at IS NULL OR isfinite(last_accepted_at)),
  CHECK (last_rejected_at IS NULL OR isfinite(last_rejected_at)),
  CHECK ((last_reject_code IS NULL) = (last_rejected_at IS NULL))
);
ALTER TABLE public.ingest_last OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ingest_last FROM PUBLIC;
ALTER TABLE public.ingest_last ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.ingest_last ALTER COLUMN last_reject_code SET STATISTICS 0;

CREATE TABLE public.ingest_outcome_flush (
  instance_id text PRIMARY KEY CHECK (instance_id ~ '^[a-z0-9-]{1,64}$'),
  flushed_at timestamptz NOT NULL DEFAULT now(),
  CHECK (isfinite(flushed_at))
);
ALTER TABLE public.ingest_outcome_flush OWNER TO cp_owner;
REVOKE ALL ON TABLE public.ingest_outcome_flush FROM PUBLIC;
ALTER TABLE public.ingest_outcome_flush ALTER COLUMN instance_id SET STATISTICS 0;

CREATE TABLE public.sdk_release (
  sdk_name text NOT NULL CHECK (sdk_name IN ('browser', 'node')),
  major smallint NOT NULL CHECK (major >= 0),
  minor smallint NOT NULL CHECK (minor >= 0),
  patch smallint NOT NULL CHECK (patch >= 0),
  released_at timestamptz NOT NULL,
  support_ends_at timestamptz,
  PRIMARY KEY (sdk_name, major, minor, patch),
  CHECK (isfinite(released_at)),
  CHECK (support_ends_at IS NULL OR (isfinite(support_ends_at) AND support_ends_at >= released_at))
);
ALTER TABLE public.sdk_release OWNER TO cp_owner;
REVOKE ALL ON TABLE public.sdk_release FROM PUBLIC;
ALTER TABLE public.sdk_release ALTER COLUMN sdk_name SET STATISTICS 0;

CREATE TABLE public.sdk_version_seen (
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  environment_id uuid NOT NULL REFERENCES public.environment(id) ON DELETE RESTRICT,
  source_class text NOT NULL CHECK (source_class IN ('public_browser', 'trusted_server')),
  sdk_name text NOT NULL CHECK (sdk_name IN ('browser', 'node')),
  major smallint NOT NULL CHECK (major >= 0),
  minor smallint NOT NULL CHECK (minor >= 0),
  patch smallint NOT NULL CHECK (patch >= 0),
  first_seen_at timestamptz NOT NULL,
  last_seen_at timestamptz NOT NULL,
  hours_seen integer NOT NULL CHECK (hours_seen >= 1),
  PRIMARY KEY (project_id, environment_id, source_class, sdk_name, major, minor, patch),
  FOREIGN KEY (sdk_name, major, minor, patch)
    REFERENCES public.sdk_release (sdk_name, major, minor, patch),
  CHECK (
    (source_class = 'public_browser' AND sdk_name = 'browser')
    OR (source_class = 'trusted_server' AND sdk_name = 'node')
  ),
  CHECK (isfinite(first_seen_at) AND isfinite(last_seen_at) AND last_seen_at >= first_seen_at),
  CHECK (
    first_seen_at = date_trunc('hour', first_seen_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
    AND last_seen_at = date_trunc('hour', last_seen_at AT TIME ZONE 'UTC') AT TIME ZONE 'UTC'
  )
);
ALTER TABLE public.sdk_version_seen OWNER TO cp_owner;
REVOKE ALL ON TABLE public.sdk_version_seen FROM PUBLIC;
ALTER TABLE public.sdk_version_seen ALTER COLUMN source_class SET STATISTICS 0;
ALTER TABLE public.sdk_version_seen ALTER COLUMN sdk_name SET STATISTICS 0;

CREATE TABLE public.sdk_seen_flush (
  instance_id text PRIMARY KEY CHECK (instance_id ~ '^[a-z0-9-]{1,64}$'),
  flushed_at timestamptz NOT NULL DEFAULT now(),
  CHECK (isfinite(flushed_at))
);
ALTER TABLE public.sdk_seen_flush OWNER TO cp_owner;
REVOKE ALL ON TABLE public.sdk_seen_flush FROM PUBLIC;
ALTER TABLE public.sdk_seen_flush ALTER COLUMN instance_id SET STATISTICS 0;

-- Stage-1 role grants for additive tables (cp_deletion_runner deferred to 4-06).
GRANT SELECT (
  id, project_id, environment_id, source_class, expires_at, used_event_tags,
  replaced_at, last_outcome, last_attempt_at, created_by, created_at
) ON TABLE public.diagnostic_token TO cp_api;
GRANT INSERT (
  id, project_id, environment_id, source_class, token_hash, expires_at,
  used_event_tags, replaced_at, last_outcome, last_attempt_at, created_by, created_at
) ON TABLE public.diagnostic_token TO cp_api;
GRANT UPDATE (replaced_at) ON TABLE public.diagnostic_token TO cp_api;

GRANT SELECT (
  id, project_id, environment_id, source_class, expires_at, used_event_tags,
  replaced_at, last_outcome, last_attempt_at, created_by, created_at
) ON TABLE public.diagnostic_token TO cp_janitor;
GRANT DELETE ON TABLE public.diagnostic_token TO cp_janitor;

GRANT SELECT (
  id, project_id, environment_id, source_class, expires_at, used_event_tags,
  replaced_at, last_outcome, last_attempt_at, created_by, created_at
) ON TABLE public.diagnostic_token TO cp_readonly;

GRANT SELECT (
  project_id, environment_id, source_class, hour_utc, outcome, events
) ON TABLE public.ingest_outcome_hourly TO cp_api, cp_readonly, cp_janitor;
GRANT DELETE ON TABLE public.ingest_outcome_hourly TO cp_janitor;

GRANT SELECT (
  project_id, environment_id, source_class,
  last_accepted_at, last_rejected_at, last_reject_code
) ON TABLE public.ingest_last TO cp_api, cp_readonly;

GRANT SELECT (instance_id, flushed_at) ON TABLE public.ingest_outcome_flush TO cp_api, cp_readonly, cp_janitor;
GRANT DELETE ON TABLE public.ingest_outcome_flush TO cp_janitor;

GRANT SELECT (
  project_id, environment_id, source_class, sdk_name, major, minor, patch,
  first_seen_at, last_seen_at, hours_seen
) ON TABLE public.sdk_version_seen TO cp_api, cp_readonly, cp_janitor;
GRANT DELETE ON TABLE public.sdk_version_seen TO cp_janitor;

GRANT SELECT (
  sdk_name, major, minor, patch, released_at, support_ends_at
) ON TABLE public.sdk_release TO cp_api, cp_readonly;

GRANT SELECT (instance_id, flushed_at) ON TABLE public.sdk_seen_flush TO cp_api, cp_readonly, cp_janitor;
GRANT DELETE ON TABLE public.sdk_seen_flush TO cp_janitor;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

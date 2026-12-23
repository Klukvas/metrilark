-- 3-02 S2: event_name_registry DDL and registry grants for introduced CP roles.
-- property_key_registry table/trigger stay with 1-03; cp_deletion_runner stays NOLOGIN.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE TABLE public."event_name_registry" (
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  name text NOT NULL,
  events_7d bigint NOT NULL DEFAULT 0 CHECK (events_7d >= 0),
  source_class text NOT NULL CHECK (source_class IN ('public_browser','trusted_server')),
  first_seen_on date NOT NULL,
  last_seen_on date NOT NULL,
  probable_identifier boolean NOT NULL DEFAULT false,
  over_daily_limit boolean NOT NULL DEFAULT false,
  PRIMARY KEY (project_id, name)
);
ALTER TABLE public."event_name_registry" OWNER TO cp_owner;
REVOKE ALL ON TABLE public."event_name_registry" FROM PUBLIC;
ALTER TABLE public."event_name_registry" ALTER COLUMN "name" SET STATISTICS 0;

GRANT SELECT ("project_id", "name", "events_7d", "source_class", "first_seen_on", "last_seen_on", "probable_identifier", "over_daily_limit") ON TABLE public."event_name_registry" TO "cp_api";
GRANT SELECT ("project_id", "name", "events_7d", "source_class", "first_seen_on", "last_seen_on", "probable_identifier", "over_daily_limit") ON TABLE public."event_name_registry" TO "cp_readonly";

GRANT SELECT ("events_7d", "first_seen_on", "high_cardinality", "key", "last_seen_on", "max_daily_cardinality", "probable_identifier", "project_id", "redacted_values_7d", "status", "value_types") ON TABLE public."property_key_registry" TO "cp_collector";
GRANT INSERT ("events_7d", "first_seen_on", "high_cardinality", "key", "last_seen_on", "max_daily_cardinality", "probable_identifier", "project_id", "redacted_values_7d", "status", "value_types") ON TABLE public."property_key_registry" TO "cp_collector";
GRANT UPDATE ("events_7d", "first_seen_on", "high_cardinality", "key", "last_seen_on", "max_daily_cardinality", "probable_identifier", "project_id", "redacted_values_7d", "status", "value_types") ON TABLE public."property_key_registry" TO "cp_collector";
GRANT DELETE ON TABLE public."property_key_registry" TO "cp_collector";

GRANT SELECT ("project_id", "name", "events_7d", "source_class", "first_seen_on", "last_seen_on", "probable_identifier", "over_daily_limit") ON TABLE public."event_name_registry" TO "cp_collector";
GRANT INSERT ("project_id", "name", "events_7d", "source_class", "first_seen_on", "last_seen_on", "probable_identifier", "over_daily_limit") ON TABLE public."event_name_registry" TO "cp_collector";
GRANT UPDATE ("project_id", "name", "events_7d", "source_class", "first_seen_on", "last_seen_on", "probable_identifier", "over_daily_limit") ON TABLE public."event_name_registry" TO "cp_collector";
GRANT DELETE ON TABLE public."event_name_registry" TO "cp_collector";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

-- 3-05 S1: goal / funnel tables and project.primary_goal_id.
-- cp_deletion_runner stays NOLOGIN without grants (stage gate rule 6 / 4-06).
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

CREATE TABLE public.goal (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  definition jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CHECK (isfinite(created_at) AND isfinite(updated_at) AND updated_at >= created_at),
  CHECK (
    jsonb_typeof(definition) = 'object'
    AND jsonb_typeof(definition -> 'name') = 'string'
    AND char_length(definition ->> 'name') BETWEEN 1 AND 100
    AND jsonb_typeof(definition -> 'match') = 'object'
    AND definition -> 'match' ? 'type'
  )
);
CREATE UNIQUE INDEX goal_project_match_uniq
  ON public.goal (project_id, (definition -> 'match'));
-- Expression-index jsonb keys must ship with attstattarget 0 (cp_catalog).
ALTER INDEX public.goal_project_match_uniq ALTER COLUMN 2 SET STATISTICS 0;
CREATE INDEX goal_project_id_idx ON public.goal (project_id);
ALTER TABLE public.goal OWNER TO cp_owner;
REVOKE ALL ON TABLE public.goal FROM PUBLIC;
ALTER TABLE public.goal ALTER COLUMN definition SET STATISTICS 0;

CREATE TABLE public.funnel (
  id uuid PRIMARY KEY DEFAULT uuidv7(),
  project_id uuid NOT NULL REFERENCES public.project(id) ON DELETE RESTRICT,
  definition jsonb NOT NULL,
  created_at timestamptz NOT NULL DEFAULT now(),
  updated_at timestamptz NOT NULL DEFAULT now(),
  CHECK (isfinite(created_at) AND isfinite(updated_at) AND updated_at >= created_at),
  CHECK (
    jsonb_typeof(definition) = 'object'
    AND jsonb_typeof(definition -> 'name') = 'string'
    AND char_length(definition ->> 'name') BETWEEN 1 AND 100
    AND jsonb_typeof(definition -> 'steps') = 'array'
    AND jsonb_array_length(definition -> 'steps') BETWEEN 2 AND 8
    AND (definition ->> 'window') IN ('visit', '1h', '6h', 'day')
  )
);
CREATE INDEX funnel_project_id_idx ON public.funnel (project_id);
ALTER TABLE public.funnel OWNER TO cp_owner;
REVOKE ALL ON TABLE public.funnel FROM PUBLIC;
ALTER TABLE public.funnel ALTER COLUMN definition SET STATISTICS 0;

ALTER TABLE public.project
  ADD COLUMN primary_goal_id uuid REFERENCES public.goal(id) ON DELETE SET NULL;

GRANT SELECT ("id", "project_id", "definition", "created_at", "updated_at"),
  INSERT ("id", "project_id", "definition", "created_at", "updated_at"),
  UPDATE ("id", "project_id", "definition", "created_at", "updated_at"),
  DELETE ON TABLE public."goal" TO "cp_api";
GRANT SELECT ("id", "project_id", "definition", "created_at", "updated_at")
  ON TABLE public."goal" TO "cp_readonly";

GRANT SELECT ("id", "project_id", "definition", "created_at", "updated_at"),
  INSERT ("id", "project_id", "definition", "created_at", "updated_at"),
  UPDATE ("id", "project_id", "definition", "created_at", "updated_at"),
  DELETE ON TABLE public."funnel" TO "cp_api";
GRANT SELECT ("id", "project_id", "definition", "created_at", "updated_at")
  ON TABLE public."funnel" TO "cp_readonly";

GRANT SELECT ("primary_goal_id"), INSERT ("primary_goal_id"), UPDATE ("primary_goal_id")
  ON TABLE public."project" TO "cp_api";
GRANT SELECT ("primary_goal_id"), INSERT ("primary_goal_id")
  ON TABLE public."project" TO "cp_operator_cli";
GRANT SELECT ("primary_goal_id") ON TABLE public."project" TO "cp_readonly";
GRANT SELECT ("primary_goal_id") ON TABLE public."project" TO "cp_collector";

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;

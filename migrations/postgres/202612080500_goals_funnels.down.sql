-- 3-05 S1: drop goal / funnel and project.primary_goal_id.
GRANT CREATE ON SCHEMA public TO cp_owner;
SET LOCAL ROLE cp_owner;

REVOKE SELECT ("primary_goal_id"), INSERT ("primary_goal_id"), UPDATE ("primary_goal_id")
  ON TABLE public."project" FROM "cp_api";
REVOKE SELECT ("primary_goal_id"), INSERT ("primary_goal_id")
  ON TABLE public."project" FROM "cp_operator_cli";
REVOKE SELECT ("primary_goal_id") ON TABLE public."project" FROM "cp_readonly";
REVOKE SELECT ("primary_goal_id") ON TABLE public."project" FROM "cp_collector";

ALTER TABLE public.project DROP COLUMN IF EXISTS primary_goal_id;

REVOKE ALL ON TABLE public."funnel" FROM "cp_api";
REVOKE ALL ON TABLE public."funnel" FROM "cp_readonly";
DROP TABLE IF EXISTS public.funnel;

REVOKE ALL ON TABLE public."goal" FROM "cp_api";
REVOKE ALL ON TABLE public."goal" FROM "cp_readonly";
DROP TABLE IF EXISTS public.goal;

RESET ROLE;
REVOKE CREATE ON SCHEMA public FROM cp_owner;
